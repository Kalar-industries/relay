package main

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/router-for-me/CLIProxyAPI/v8/sdk/config"
	"golang.org/x/crypto/bcrypt"
	"golang.org/x/sys/unix"
	"gopkg.in/yaml.v3"
)

const (
	defaultCorePort = 8317
	maxAccountBytes = 1 << 20
)

var movableProviders = []string{"claude", "codex"}

type relayConfig struct {
	path string
	doc  map[string]any
	cfg  *config.Config
	lock *os.File
}

type oldCore struct {
	cfg     *config.Config
	authDir string
	port    int
}

func openRelay(path string) (*relayConfig, error) {
	snap, err := load(path)
	if err != nil {
		return nil, fmt.Errorf("relay config: %w", err)
	}
	raw, err := readPrivate(snap.path)
	if err != nil {
		return nil, fmt.Errorf("relay config: %w", err)
	}
	var doc map[string]any
	if json.Unmarshal(raw, &doc) != nil {
		return nil, errors.New("relay config must be the JSON document written by Relay")
	}
	lock, err := lockAuthDir(snap.cfg.AuthDir)
	if err != nil {
		return nil, errors.New("relay is running; quit Relay before you migrate")
	}
	return &relayConfig{path: snap.path, doc: doc, cfg: snap.cfg, lock: lock}, nil
}

func (r *relayConfig) save() error {
	raw, err := json.MarshalIndent(r.doc, "", "  ")
	if err != nil {
		return err
	}
	if _, err = config.ParseConfigBytes(raw); err != nil {
		return errors.New("migrated relay config is not valid; nothing was written")
	}
	return writePrivateAtomic(r.path, append(raw, '\n'))
}

func openOld(path string) (*oldCore, error) {
	path, err := filepath.Abs(path)
	if err != nil {
		return nil, err
	}
	raw, err := readPrivate(path)
	if err != nil {
		return nil, fmt.Errorf("old config: %w", err)
	}
	cfg, err := config.ParseConfigBytes(raw)
	if err != nil {
		return nil, errors.New("old config is not valid")
	}
	dir := cfg.AuthDir
	if rest, ok := strings.CutPrefix(dir, "~/"); ok {
		home, err := os.UserHomeDir()
		if err != nil {
			return nil, err
		}
		dir = filepath.Join(home, rest)
	} else if dir != "" && !filepath.IsAbs(dir) {
		dir = filepath.Join(filepath.Dir(path), dir)
	}
	port := cfg.Port
	if port == 0 {
		port = defaultCorePort
	}
	return &oldCore{cfg: cfg, authDir: filepath.Clean(dir), port: port}, nil
}

func (o *oldCore) online() bool {
	hosts := []string{"127.0.0.1"}
	if h := o.cfg.Host; h != "" && h != "127.0.0.1" && h != "localhost" && h != "0.0.0.0" && h != "::" {
		hosts = append(hosts, h)
	}
	for _, host := range hosts {
		conn, err := net.DialTimeout("tcp", net.JoinHostPort(host, strconv.Itoa(o.port)), 500*time.Millisecond)
		if err == nil {
			conn.Close()
			return true
		}
	}
	return false
}

func (o *oldCore) reusedBy(keys ...string) bool {
	for _, key := range keys {
		if slices.Contains(o.cfg.APIKeys, key) {
			return true
		}
		if secret := o.cfg.RemoteManagement.SecretKey; secret != "" && (secret == key || bcrypt.CompareHashAndPassword([]byte(secret), []byte(key)) == nil) {
			return true
		}
	}
	return false
}

func relayKeys(doc map[string]any) []string {
	var keys []string
	if access, ok := doc["access"].(map[string]any); ok {
		if list, ok := access["api-keys"].([]any); ok {
			for _, key := range list {
				if s, ok := key.(string); ok {
					keys = append(keys, s)
				}
			}
		}
	}
	if management, ok := doc["management"].(map[string]any); ok {
		if s, ok := management["secret-key"].(string); ok {
			keys = append(keys, s)
		}
	}
	return keys
}

func asTree(value any) (any, error) {
	raw, err := yaml.Marshal(value)
	if err != nil {
		return nil, err
	}
	var tree any
	if err = yaml.Unmarshal(raw, &tree); err != nil {
		return nil, err
	}
	return tree, nil
}

func routingSection(cfg *config.Config) (map[string]any, error) {
	tree, err := asTree(cfg.Routing)
	if err != nil {
		return nil, err
	}
	routing, _ := tree.(map[string]any)
	if routing == nil {
		routing = map[string]any{}
	}
	nonzero := func(fields map[string]any) map[string]any {
		for name, value := range fields {
			if value == 0 || value == false {
				delete(fields, name)
			}
		}
		return fields
	}
	if retry := nonzero(map[string]any{
		"request-retry":         cfg.RequestRetry,
		"max-retry-credentials": cfg.MaxRetryCredentials,
		"max-retry-interval":    cfg.MaxRetryInterval,
	}); len(retry) > 0 {
		routing["retry"] = retry
	}
	if cooldown := nonzero(map[string]any{
		"disable-cooling":                  cfg.DisableCooling,
		"save-cooldown-status":             cfg.SaveCooldownStatus,
		"transient-error-cooldown-seconds": cfg.TransientErrorCooldownSeconds,
	}); len(cooldown) > 0 {
		routing["cooldown"] = cooldown
	}
	if cfg.ForceModelPrefix {
		routing["force-model-prefix"] = true
	}
	return routing, nil
}

func claudeGroups(cfg *config.Config) ([]any, error) {
	groups := make([]any, 0, len(cfg.ClaudeKey))
	for _, key := range cfg.ClaudeKey {
		tree, err := asTree(key)
		if err != nil {
			return nil, err
		}
		entry, _ := tree.(map[string]any)
		for field, value := range entry {
			if empty(value) {
				delete(entry, field)
			}
		}
		group := map[string]any{"keys": []any{entry}}
		if base, _ := entry["base-url"].(string); base != "" {
			group["base-url"] = base
		}
		delete(entry, "base-url")
		groups = append(groups, group)
	}
	return groups, nil
}

func empty(value any) bool {
	switch v := value.(type) {
	case nil:
		return true
	case string:
		return v == ""
	case []any:
		return len(v) == 0
	case map[string]any:
		return len(v) == 0
	}
	return false
}

func skippedProviders(cfg *config.Config) []string {
	var skipped []string
	for name, count := range map[string]int{
		"gemini-api-key":       len(cfg.GeminiKey),
		"interactions-api-key": len(cfg.InteractionsKey),
		"codex-api-key":        len(cfg.CodexKey),
		"xai-api-key":          len(cfg.XAIKey),
		"meta-api-key":         len(cfg.MetaKey),
		"vertex-api-key":       len(cfg.VertexCompatAPIKey),
		"openai-compatibility": len(cfg.OpenAICompatibility),
	} {
		if count > 0 {
			skipped = append(skipped, name)
		}
	}
	slices.Sort(skipped)
	return skipped
}

func customCatalogs(cfg *config.Config) int {
	count := 0
	for _, source := range []string{cfg.Models.Catalog, cfg.Models.CodexCatalog, cfg.Models.DevinCatalog} {
		if source != "" && source != "embed" {
			count++
		}
	}
	return count
}

func setOrDelete(section map[string]any, key string, value any, present bool) {
	if present {
		section[key] = value
	} else {
		delete(section, key)
	}
}

func migrateConfig(relay *relayConfig, old *oldCore) ([]string, error) {
	if old.reusedBy(relayKeys(relay.doc)...) {
		return nil, errors.New("relay keys match a key of the old proxy; run -rotate-client-key, or move the Relay config away and start Relay to create new keys")
	}
	routing, err := routingSection(old.cfg)
	if err != nil {
		return nil, err
	}
	groups, err := claudeGroups(old.cfg)
	if err != nil {
		return nil, err
	}
	aliases, err := asTree(old.cfg.OAuthModelAlias)
	if err != nil {
		return nil, err
	}
	excluded, err := asTree(old.cfg.OAuthExcludedModels)
	if err != nil {
		return nil, err
	}
	oauth, ok := relay.doc["oauth"].(map[string]any)
	if !ok {
		return nil, errors.New("relay config has no oauth section")
	}
	relay.doc["routing"] = routing
	if len(groups) > 0 {
		relay.doc["api-keys"] = map[string]any{"claude": groups}
	} else {
		delete(relay.doc, "api-keys")
	}
	setOrDelete(oauth, "model-alias", aliases, len(old.cfg.OAuthModelAlias) > 0)
	setOrDelete(oauth, "excluded-models", excluded, len(old.cfg.OAuthExcludedModels) > 0)
	if err = relay.save(); err != nil {
		return nil, err
	}
	notes := []string{
		"Migrated routing (" + cmpOr(old.cfg.Routing.Strategy, "default strategy") + ")",
		fmt.Sprintf("Migrated %d Claude API key(s)", len(groups)),
		fmt.Sprintf("Migrated model aliases for %d channel(s) and exclusions for %d channel(s)", len(old.cfg.OAuthModelAlias), len(old.cfg.OAuthExcludedModels)),
		"Kept Relay's own client and management keys",
	}
	if n := customCatalogs(old.cfg); n > 0 {
		notes = append(notes, fmt.Sprintf("Relay uses embedded model catalogs; %d custom catalog source(s) not imported", n))
	}
	if skipped := skippedProviders(old.cfg); len(skipped) > 0 {
		notes = append(notes, "Not imported: "+strings.Join(skipped, ", "))
	}
	return notes, nil
}

func cmpOr(value, fallback string) string {
	if value == "" {
		return fallback
	}
	return value
}

type account struct {
	name, provider string
}

func accountsIn(dir string) ([]account, int, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, 0, errors.New("cannot list account directory")
	}
	var found []account
	others := 0
	for _, entry := range entries {
		if !entry.Type().IsRegular() || !strings.HasSuffix(entry.Name(), ".json") {
			if !entry.IsDir() {
				others++
			}
			continue
		}
		provider := accountType(filepath.Join(dir, entry.Name()))
		if slices.Contains(movableProviders, provider) {
			found = append(found, account{entry.Name(), provider})
		} else {
			others++
		}
	}
	return found, others, nil
}

func accountType(path string) string {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return ""
	}
	defer file.Close()
	raw, err := io.ReadAll(io.LimitReader(file, maxAccountBytes+1))
	if err != nil || len(raw) > maxAccountBytes {
		return ""
	}
	var fields struct {
		Type string `json:"type"`
	}
	if json.Unmarshal(raw, &fields) != nil {
		return ""
	}
	return fields.Type
}

func sameVolume(a, b string) (bool, error) {
	var sa, sb syscall.Stat_t
	if syscall.Stat(a, &sa) != nil || syscall.Stat(b, &sb) != nil {
		return false, errors.New("cannot inspect account directories")
	}
	return sa.Dev == sb.Dev, nil
}

func openHolders(dir string) (bool, error) {
	out, err := exec.Command("/usr/sbin/lsof", "-Fp", "+d", dir).Output()
	var exit *exec.ExitError
	if err != nil && !(errors.As(err, &exit) && exit.ExitCode() == 1) {
		return false, errors.New("cannot check open account files")
	}
	self := "p" + strconv.Itoa(os.Getpid())
	for line := range strings.Lines(string(out)) {
		line = strings.TrimSpace(line)
		if strings.HasPrefix(line, "p") && line != self {
			return true, nil
		}
	}
	return false, nil
}

func moveAccounts(from, to string) (map[string]int, int, error) {
	if same, err := sameVolume(from, to); err != nil {
		return nil, 0, err
	} else if !same {
		return nil, 0, errors.New("account directories are on different volumes; refusing to copy credentials")
	}
	for _, dir := range []string{from, to} {
		busy, err := openHolders(dir)
		if err != nil {
			return nil, 0, err
		}
		if busy {
			return nil, 0, errors.New("another process has an account directory open; quit both proxies first")
		}
	}
	found, others, err := accountsIn(from)
	if err != nil {
		return nil, 0, err
	}
	for _, a := range found {
		if _, err := os.Lstat(filepath.Join(to, a.name)); !errors.Is(err, os.ErrNotExist) {
			return nil, 0, errors.New("an account file with the same name already exists at the destination; nothing was moved")
		}
	}
	var moved []account
	rollback := func(cause error) (map[string]int, int, error) {
		for _, a := range moved {
			if unix.RenamexNp(filepath.Join(to, a.name), filepath.Join(from, a.name), unix.RENAME_EXCL) != nil {
				return nil, 0, errors.New("move failed and rollback was incomplete; check both account directories")
			}
		}
		return nil, 0, cause
	}
	for _, a := range found {
		dest := filepath.Join(to, a.name)
		if unix.RenamexNp(filepath.Join(from, a.name), dest, unix.RENAME_EXCL) != nil {
			return rollback(errors.New("account move failed; moved files were restored"))
		}
		moved = append(moved, a)
		if err := restrict(dest); err != nil {
			return rollback(errors.New("cannot make a moved account private; moved files were restored"))
		}
	}
	counts := map[string]int{}
	for _, a := range moved {
		counts[a.provider]++
	}
	return counts, others, nil
}

func restrict(path string) error {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return err
	}
	defer file.Close()
	return file.Chmod(0600)
}

func describeMove(verb string, counts map[string]int, others int) string {
	parts := make([]string, 0, len(movableProviders))
	total := 0
	for _, provider := range movableProviders {
		parts = append(parts, fmt.Sprintf("%d %s", counts[provider], provider))
		total += counts[provider]
	}
	return fmt.Sprintf("%s %d account(s) (%s); left %d other file(s) in place", verb, total, strings.Join(parts, ", "), others)
}

func transferAccounts(relay *relayConfig, old *oldCore, toRelay bool) (string, error) {
	if !filepath.IsAbs(old.authDir) {
		return "", errors.New("old config has no account directory")
	}
	if old.online() {
		return "", errors.New("old proxy is still running; quit it before you move accounts")
	}
	info, err := os.Lstat(old.authDir)
	if err != nil {
		return "", errors.New("old account directory not found")
	}
	if err = private(info, true); err != nil {
		return "", fmt.Errorf("old account directory: %w", err)
	}
	lock, err := lockAuthDir(old.authDir)
	if err != nil {
		return "", errors.New("old account directory is locked by another process")
	}
	defer lock.Close()
	if toRelay {
		counts, others, err := moveAccounts(old.authDir, relay.cfg.AuthDir)
		if err != nil {
			return "", err
		}
		return describeMove("Moved into Relay", counts, others), nil
	}
	counts, others, err := moveAccounts(relay.cfg.AuthDir, old.authDir)
	if err != nil {
		return "", err
	}
	return describeMove("Returned to the old proxy", counts, others), nil
}

func rotateClientKey(relay *relayConfig) (string, error) {
	access, ok := relay.doc["access"].(map[string]any)
	if !ok {
		return "", errors.New("relay config has no access section")
	}
	var buf [32]byte
	if _, err := rand.Read(buf[:]); err != nil {
		return "", err
	}
	access["api-keys"] = []any{hex.EncodeToString(buf[:])}
	if err := relay.save(); err != nil {
		return "", err
	}
	return "Replaced the client key. Start Relay and select Copy API key to read it", nil
}

func writePrivateAtomic(path string, raw []byte) error {
	var suffix [8]byte
	if _, err := rand.Read(suffix[:]); err != nil {
		return err
	}
	temp := path + ".tmp-" + hex.EncodeToString(suffix[:])
	file, err := os.OpenFile(temp, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0600)
	if err != nil {
		return errors.New("cannot write relay config")
	}
	_, err = io.Copy(file, bytes.NewReader(raw))
	if err == nil {
		err = file.Sync()
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err == nil {
		err = os.Rename(temp, path)
	}
	if err != nil {
		os.Remove(temp)
		return errors.New("cannot write relay config")
	}
	return nil
}

type maintenance struct {
	migrateFrom, returnTo string
	importAccounts        bool
	rotate                bool
}

func (m maintenance) requested() bool {
	return m.migrateFrom != "" || m.returnTo != "" || m.importAccounts || m.rotate
}

func runMaintenance(path string, m maintenance, out io.Writer) error {
	modes := 0
	for _, on := range []bool{m.migrateFrom != "", m.returnTo != "", m.rotate} {
		if on {
			modes++
		}
	}
	if modes != 1 || m.importAccounts && m.migrateFrom == "" {
		return errors.New("use one of -migrate-from (optionally with -import-accounts), -return-accounts-to or -rotate-client-key")
	}
	relay, err := openRelay(path)
	if err != nil {
		return err
	}
	defer relay.lock.Close()
	var notes []string
	switch {
	case m.rotate:
		note, err := rotateClientKey(relay)
		if err != nil {
			return err
		}
		notes = append(notes, note)
	case m.returnTo != "":
		old, err := openOld(m.returnTo)
		if err != nil {
			return err
		}
		note, err := transferAccounts(relay, old, false)
		if err != nil {
			return err
		}
		notes = append(notes, note)
	default:
		old, err := openOld(m.migrateFrom)
		if err != nil {
			return err
		}
		if m.importAccounts && old.online() {
			return errors.New("old proxy is still running; quit it before you move accounts")
		}
		if notes, err = migrateConfig(relay, old); err != nil {
			return err
		}
		if m.importAccounts {
			note, err := transferAccounts(relay, old, true)
			if err != nil {
				fmt.Fprintln(out, strings.Join(notes, "\n"))
				return fmt.Errorf("config migrated, accounts not moved: %w", err)
			}
			notes = append(notes, note)
		}
	}
	fmt.Fprintln(out, strings.Join(notes, "\n"))
	return nil
}
