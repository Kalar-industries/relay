package main

import (
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/api"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/api/handlers"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/config"
	"github.com/sirupsen/logrus"
	"golang.org/x/crypto/bcrypt"
)

const maxConfigBytes = 4 << 20

func main() {
	checkUpdate := flag.Bool("check-update", false, "check upstream stable release without installing")
	version := flag.Bool("version", false, "show linked SDK version without loading settings")
	path := flag.String("config", "", "private config path")
	local := flag.Bool("local-model", false, "sync and verify local model catalogs")
	watch := flag.Bool("exit-on-stdin-close", false, "stop when the desktop app closes its pipe")
	var m maintenance
	flag.StringVar(&m.migrateFrom, "migrate-from", "", "copy routing, Claude API keys and model aliases from an old proxy config into -config")
	flag.BoolVar(&m.importAccounts, "import-accounts", false, "with -migrate-from, move Claude and Codex accounts into Relay")
	flag.StringVar(&m.returnTo, "return-accounts-to", "", "move Claude and Codex accounts back to the old proxy config's account directory")
	flag.BoolVar(&m.rotate, "rotate-client-key", false, "replace the client API key in -config")
	flag.Parse()
	if *version {
		_ = json.NewEncoder(os.Stdout).Encode(map[string]string{"sdk_version": sdkVersion()})
		return
	}
	if *checkUpdate {
		result, err := (&featureAPI{http: safeClient(false)}).latest(context.Background())
		if err != nil {
			fmt.Fprintln(os.Stderr, "Stable release check failed")
			os.Exit(1)
		}
		_ = json.NewEncoder(os.Stdout).Encode(result)
		return
	}
	syscall.Umask(0077)
	logrus.SetOutput(io.Discard)
	if m.requested() {
		if *local || *watch {
			fmt.Fprintln(os.Stderr, "maintenance flags cannot be combined with -local-model or -exit-on-stdin-close")
			os.Exit(2)
		}
		if err := runMaintenance(*path, m, os.Stdout); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	var lifetime io.Reader
	if *watch {
		lifetime = os.Stdin
	}
	if err := run(*path, *local, lifetime); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(path string, local bool, lifetime io.Reader) error {
	snap, err := load(path)
	if err != nil {
		return err
	}
	auth, err := lockAuthDir(snap.cfg.AuthDir)
	if err != nil {
		return err
	}
	defer auth.Close()
	if len(snap.cfg.OAuthExcludedModels) > 0 {
		if err = checkModelOverrides(nil, snap.cfg.AuthDir, snap.cfg.OAuthExcludedModels); err != nil {
			return err
		}
	}
	if err = os.Unsetenv("MANAGEMENT_PASSWORD"); err != nil {
		return err
	}
	var catalogs *catalogSync
	if local {
		catalogs, err = prepareCatalogSync(snap)
		if err != nil {
			return err
		}
	}
	return serve(snap, lifetime, catalogs)
}

func serve(snap *snapshot, lifetime io.Reader, catalogs *catalogSync) error {
	dir, err := os.MkdirTemp("", "cpa-launcher-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(dir)
	runtimePath := filepath.Join(dir, "runtime.yaml")
	if err = os.WriteFile(runtimePath, []byte("{}\n"), 0600); err != nil {
		return err
	}
	if err = config.SaveConfigPreserveComments(runtimePath, snap.cfg); err != nil {
		return err
	}
	signals, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, os.Interrupt)
	defer stop()
	ctx, cancel := context.WithCancel(signals)
	defer cancel()
	if lifetime != nil {
		go func() {
			_, _ = io.Copy(io.Discard, lifetime)
			cancel()
		}()
	}
	history := &requestHistory{started: time.Now()}
	var logins *loginManager
	option := api.WithEngineConfigurator(func(engine *gin.Engine) {
		logins = newLoginManager(ctx, engine, loginLifetime)
		install(engine, snap, logins)
	})
	routes := api.WithRouterConfigurator(func(engine *gin.Engine, base *handlers.BaseAPIHandler, _ *config.Config) {
		installFeatures(engine, snap, base.AuthManager, history)
		if catalogs != nil {
			engine.POST("/relay/catalog-sync", func(c *gin.Context) {
				check, alreadyRunning := catalogs.start(ctx)
				if check == nil {
					c.AbortWithStatus(503)
					return
				}
				c.JSON(202, gin.H{"started_at": check.startedAt, "already_running": alreadyRunning})
			})
		}
	})
	var background sync.WaitGroup
	hooks := cliproxy.Hooks{OnAfterStart: func(*cliproxy.Service) {
		if catalogs != nil {
			background.Go(func() { catalogs.schedule(ctx) })
		}
	}}
	service, err := cliproxy.NewBuilder().WithHooks(hooks).WithConfig(snap.cfg).WithConfigPath(runtimePath).WithServerOptions(option, routes, api.WithMiddleware(history.captureClient)).Build()
	if err != nil {
		return err
	}
	service.RegisterUsagePlugin(history)
	err = service.Run(ctx)
	stopping := ctx.Err() != nil
	cancel()
	background.Wait()
	if logins != nil {
		logins.wait()
	}
	if stopping && errors.Is(err, context.Canceled) {
		return nil
	}
	return err
}

func lockAuthDir(path string) (*os.File, error) {
	dir, err := os.OpenFile(path, os.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return nil, err
	}
	if err := syscall.Flock(int(dir.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		dir.Close()
		return nil, fmt.Errorf("cannot lock auth directory for exclusive use: %w", err)
	}
	return dir, nil
}

type snapshot struct {
	hub        gin.HandlerFunc
	switched   map[string]bool
	path       string
	digest     [sha256.Size]byte
	cfg        *config.Config
	clientKeys [][]byte
	management *managementKey
	stale      atomic.Bool
}

func load(path string) (*snapshot, error) {
	if path == "" {
		return nil, errors.New("require -config")
	}
	path, err := filepath.Abs(path)
	if err != nil {
		return nil, err
	}
	raw, err := readPrivate(path)
	if err != nil {
		return nil, fmt.Errorf("config: %w", err)
	}
	cfg, err := config.ParseConfigBytes(raw)
	if err != nil {
		return nil, errors.New("config is not valid")
	}
	if cfg.Port < 1 || cfg.Port > 65535 || !filepath.IsAbs(cfg.AuthDir) || cfg.RemoteManagement.SecretKey == "" {
		return nil, errors.New("require port, absolute auth directory and management secret")
	}
	snap := &snapshot{switched: modelSwitchProviders(raw), path: path, digest: sha256.Sum256(raw), cfg: cfg, management: &managementKey{hash: []byte(cfg.RemoteManagement.SecretKey)}}
	for _, key := range cfg.APIKeys {
		if strings.TrimSpace(key) != key || key == "" {
			return nil, errors.New("client API keys must be non-empty without surrounding spaces")
		}
		if bcrypt.CompareHashAndPassword(snap.management.hash, []byte(key)) == nil {
			return nil, errors.New("management secret must differ from every client API key")
		}
		snap.clientKeys = append(snap.clientKeys, []byte(key))
	}
	cfg.Host = "127.0.0.1"
	cfg.TrustedProxies = nil
	cfg.RemoteManagement.AllowRemote = false
	cfg.RemoteManagement.DisableControlPanel = true
	cfg.CommercialMode = true
	cfg.RequestLog = false
	cfg.WebsocketAuth = true
	cfg.Pprof.Enable = false
	cfg.Discovery.Enabled = false
	cfg.Plugins.Enabled = false
	if err = os.MkdirAll(cfg.AuthDir, 0700); err != nil {
		return nil, err
	}
	info, err := os.Lstat(cfg.AuthDir)
	if err != nil {
		return nil, err
	}
	if err = private(info, true); err != nil {
		return nil, fmt.Errorf("auth directory: %w", err)
	}
	if err = checkModelOverrides(snap.switched, cfg.AuthDir, nil); err != nil {
		return nil, err
	}
	return snap, nil
}

func (s *snapshot) changed() bool {
	if s.stale.Load() {
		return true
	}
	raw, err := readPrivate(s.path)
	if err != nil || sha256.Sum256(raw) != s.digest {
		s.stale.Store(true)
		return true
	}
	return false
}

func readPrivate(path string) ([]byte, error) {
	return readPrivateLimit(path, maxConfigBytes)
}

func readPrivateLimit(path string, limit int) ([]byte, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, withoutPath(err)
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return nil, withoutPath(err)
	}
	if err = private(info, false); err != nil {
		return nil, err
	}
	raw, err := io.ReadAll(io.LimitReader(file, int64(limit)+1))
	if err == nil && len(raw) > limit {
		err = fmt.Errorf("larger than %d bytes", limit)
	}
	return raw, withoutPath(err)
}

func withoutPath(err error) error {
	var pathErr *os.PathError
	if errors.As(err, &pathErr) {
		return pathErr.Err
	}
	return err
}

func private(info os.FileInfo, dir bool) error {
	owner, ok := info.Sys().(*syscall.Stat_t)
	switch {
	case !ok || int(owner.Uid) != os.Getuid():
		return errors.New("must be owned by the current user")
	case dir && (!info.IsDir() || info.Mode().Perm() != 0700):
		return errors.New("must be a real directory with mode 0700")
	case !dir && (!info.Mode().IsRegular() || info.Mode().Perm()&0077 != 0):
		return errors.New("must be a regular file without group or other access")
	}
	return nil
}

type managementKey struct {
	hash     []byte
	accepted atomic.Pointer[[sha256.Size]byte]
}

func (m *managementKey) verify(key string) bool {
	sum := sha256.Sum256([]byte(key))
	if known := m.accepted.Load(); known != nil && subtle.ConstantTimeCompare(known[:], sum[:]) == 1 {
		return true
	}
	if bcrypt.CompareHashAndPassword(m.hash, []byte(key)) != nil {
		return false
	}
	m.accepted.Store(&sum)
	return true
}

func localCatalogs(root string) (config.ModelCatalogs, error) {
	models := config.ModelCatalogs{Catalog: "embed", CodexCatalog: "embed", DevinCatalog: "embed"}
	dir := filepath.Join(root, "catalog-sync")
	info, err := os.Lstat(dir)
	if errors.Is(err, os.ErrNotExist) {
		return models, nil
	}
	if err != nil || private(info, true) != nil {
		return models, errors.New("catalog-sync must be a private directory")
	}
	missing := 0
	for name, field := range map[string]*string{generalFile: &models.Catalog, codexFile: &models.CodexCatalog, devinFile: &models.DevinCatalog} {
		path := filepath.Join(dir, name)
		info, err := os.Lstat(path)
		if errors.Is(err, os.ErrNotExist) {
			missing++
		} else if err != nil || private(info, false) != nil {
			return models, fmt.Errorf("missing or unsafe local catalog: %s", name)
		}
		*field = path
	}
	if missing != 0 && missing != len(catalogSources) {
		return models, errors.New("incomplete catalog set")
	}
	return models, nil
}
