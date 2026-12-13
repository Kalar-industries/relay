package main

import (
	"bytes"
	"encoding/json"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"syscall"
	"testing"

	"github.com/router-for-me/CLIProxyAPI/v8/sdk/config"
)

const (
	oldClientKey = "old-client-key-0123456789"
	oldAdminKey  = "old-admin-key-0123456789"
	claudeAPIKey = "sk-ant-fixture-0123456789"
)

type migration struct {
	relayPath, relayAuth string
	oldPath, oldAuth     string
	oldPort              int
}

func privateDir(t *testing.T, path string) string {
	t.Helper()
	if err := os.Mkdir(path, 0700); err != nil {
		t.Fatal(err)
	}
	return path
}

func writePrivate(t *testing.T, path string, raw []byte) {
	t.Helper()
	if err := os.WriteFile(path, raw, 0600); err != nil {
		t.Fatal(err)
	}
}

func freePort(t *testing.T) int {
	t.Helper()
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port
}

func relayDocument(port int, auth, client, admin string) map[string]any {
	return map[string]any{
		"config-version": 8,
		"server":         map[string]any{"host": "127.0.0.1", "port": port},
		"access":         map[string]any{"api-keys": []any{client}},
		"management":     map[string]any{"secret-key": admin},
		"oauth":          map[string]any{"auth-dir": auth},
		"routing":        map[string]any{"strategy": "fill-first", "session-affinity": true},
	}
}

var legacyOld = `port: {{port}}
auth-dir: {{auth}}
api-keys: ["` + oldClientKey + `"]
remote-management:
  secret-key: ` + oldAdminKey + `
routing:
  strategy: fill-first
  session-affinity: true
  session-affinity-ttl: 1h
request-retry: 2
max-retry-interval: 30
disable-cooling: true
models:
  catalog: /opt/fixture/catalog.json
claude-api-key:
  - api-key: ` + claudeAPIKey + `
    base-url: http://127.0.0.1:9
    priority: 5
    headers: {X-Fixture: "1"}
    models:
      - {name: claude-fixture-1, alias: fixture-sonnet}
  - api-key: ` + claudeAPIKey + `-second
oauth-model-alias:
  claude:
    - {name: claude-fixture-2, alias: fixture-opus}
oauth-excluded-models:
  codex: [gpt-fixture-mini]
gemini-api-key:
  - api-key: gemini-fixture
`

var v8Old = `config-version: 8
server: {port: {{port}}}
access: {api-keys: ["` + oldClientKey + `"]}
management: {secret-key: ` + oldAdminKey + `}
oauth:
  auth-dir: {{auth}}
  model-alias:
    claude:
      - {name: claude-fixture-2, alias: fixture-opus}
routing:
  strategy: fill-first
  session-affinity: true
  session-affinity-ttl: 1h
  retry: {request-retry: 2}
  cooldown: {disable-cooling: true}
api-keys:
  claude:
    - base-url: http://127.0.0.1:9
      priority: 5
      keys:
        - api-key: ` + claudeAPIKey + `
`

func newMigration(t *testing.T, old string) *migration {
	t.Helper()
	root := t.TempDir()
	m := &migration{
		relayPath: filepath.Join(privateDir(t, filepath.Join(root, "Relay")), "config.yaml"),
		oldPath:   filepath.Join(privateDir(t, filepath.Join(root, "old")), "config.yaml"),
		oldPort:   freePort(t),
	}
	m.relayAuth = privateDir(t, filepath.Join(root, "Relay", "auth"))
	m.oldAuth = privateDir(t, filepath.Join(root, "old", "oauth"))
	raw, _ := json.Marshal(relayDocument(freePort(t), m.relayAuth, clientKey, adminKey))
	writePrivate(t, m.relayPath, raw)
	old = strings.NewReplacer("{{port}}", strconv.Itoa(m.oldPort), "{{auth}}", m.oldAuth).Replace(old)
	writePrivate(t, m.oldPath, []byte(old))
	return m
}

func (m *migration) run(t *testing.T, mode maintenance) (string, error) {
	t.Helper()
	var out bytes.Buffer
	err := runMaintenance(m.relayPath, mode, &out)
	text := out.String()
	if err != nil {
		text += err.Error()
	}
	for _, secret := range []string{oldClientKey, oldAdminKey, claudeAPIKey, clientKey, adminKey, m.relayAuth, m.oldAuth, "claude-a", "codex-b"} {
		if strings.Contains(text, secret) {
			t.Fatalf("output leaked %q: %s", secret, text)
		}
	}
	return out.String(), err
}

func parsed(t *testing.T, path string) *config.Config {
	t.Helper()
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	cfg, err := config.ParseConfigBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return cfg
}

func TestMigrateConfigCarriesSupportedSectionsAndNoKeys(t *testing.T) {
	for name, old := range map[string]string{"legacy": legacyOld, "v8": v8Old} {
		t.Run(name, func(t *testing.T) {
			m := newMigration(t, old)
			before := parsed(t, m.relayPath)
			out, err := m.run(t, maintenance{migrateFrom: m.oldPath})
			if err != nil {
				t.Fatal(err)
			}
			want, got := parsed(t, m.oldPath), parsed(t, m.relayPath)
			for field, pair := range map[string][2]any{
				"routing":         {want.Routing, got.Routing},
				"request-retry":   {want.RequestRetry, got.RequestRetry},
				"retry-interval":  {want.MaxRetryInterval, got.MaxRetryInterval},
				"disable-cooling": {want.DisableCooling, got.DisableCooling},
				"claude keys":     {want.ClaudeKey, got.ClaudeKey},
				"model alias":     {want.OAuthModelAlias, got.OAuthModelAlias},
				"excluded models": {want.OAuthExcludedModels, got.OAuthExcludedModels},
				"port":            {before.Port, got.Port},
				"auth dir":        {before.AuthDir, got.AuthDir},
				"client keys":     {[]string{clientKey}, got.APIKeys},
			} {
				if !reflect.DeepEqual(pair[0], pair[1]) {
					t.Errorf("%s: want %#v, got %#v", field, pair[0], pair[1])
				}
			}
			if len(got.ClaudeKey) == 0 || got.Routing.SessionAffinityTTL != "1h" || len(got.GeminiKey) != 0 {
				t.Errorf("unexpected migrated shape: %d claude keys, ttl %q, %d gemini", len(got.ClaudeKey), got.Routing.SessionAffinityTTL, len(got.GeminiKey))
			}
			if bcryptMatches(got.RemoteManagement.SecretKey, oldAdminKey) || !bcryptMatches(got.RemoteManagement.SecretKey, adminKey) {
				t.Error("management key changed")
			}
			raw, _ := os.ReadFile(m.relayPath)
			if bytes.Contains(raw, []byte(oldClientKey)) || bytes.Contains(raw, []byte(oldAdminKey)) {
				t.Error("old keys copied into the relay config")
			}
			if name == "legacy" && (!strings.Contains(out, "Not imported: gemini-api-key") || !strings.Contains(out, "1 custom catalog")) {
				t.Errorf("report missed skipped sections: %s", out)
			}
			if info, _ := os.Stat(m.relayPath); info.Mode().Perm() != 0600 {
				t.Errorf("relay config mode %v", info.Mode().Perm())
			}
			if _, err := m.run(t, maintenance{migrateFrom: m.oldPath}); err != nil {
				t.Fatal(err)
			}
			if again, _ := os.ReadFile(m.relayPath); !bytes.Equal(raw, again) {
				t.Error("second migration changed the relay config")
			}
			if _, err := load(m.relayPath); err != nil {
				t.Errorf("launcher rejects migrated config: %v", err)
			}
		})
	}
}

func bcryptMatches(hash, key string) bool {
	return (&managementKey{hash: []byte(hash)}).verify(key)
}

func TestMigrateRefusesKeysSharedWithOldProxy(t *testing.T) {
	for _, keys := range [][2]string{{oldClientKey, adminKey}, {clientKey, oldAdminKey}, {oldAdminKey, adminKey + "x"}} {
		m := newMigration(t, legacyOld)
		raw, _ := json.Marshal(relayDocument(freePort(t), m.relayAuth, keys[0], keys[1]))
		writePrivate(t, m.relayPath, raw)
		if _, err := m.run(t, maintenance{migrateFrom: m.oldPath}); err == nil || !strings.Contains(err.Error(), "match a key") {
			t.Errorf("accepted reused keys: %v", err)
		}
		if after, _ := os.ReadFile(m.relayPath); !bytes.Equal(raw, after) {
			t.Error("refused migration changed the relay config")
		}
	}
}

func writeAccount(t *testing.T, dir, name, kind string) string {
	t.Helper()
	path := filepath.Join(dir, name)
	raw, _ := json.Marshal(map[string]any{"type": kind, "access_token": "synthetic", "refresh_token": "synthetic"})
	if err := os.WriteFile(path, raw, 0644); err != nil {
		t.Fatal(err)
	}
	return path
}

func inode(t *testing.T, path string) uint64 {
	t.Helper()
	info, err := os.Lstat(path)
	if err != nil {
		t.Fatal(err)
	}
	return info.Sys().(*syscall.Stat_t).Ino
}

func listing(t *testing.T, dir string) []string {
	t.Helper()
	entries, _ := os.ReadDir(dir)
	var names []string
	for _, e := range entries {
		names = append(names, e.Name())
	}
	return names
}

func TestImportMovesAccountsOnlyUnderExclusiveOwnership(t *testing.T) {
	m := newMigration(t, legacyOld)
	claude := writeAccount(t, m.oldAuth, "claude-a.json", "claude")
	codex := writeAccount(t, m.oldAuth, "codex-b.json", "codex")
	writeAccount(t, m.oldAuth, "gemini-c.json", "gemini")
	writePrivate(t, filepath.Join(m.oldAuth, "notes.txt"), []byte("x"))
	privateDir(t, filepath.Join(m.oldAuth, "logs"))
	if err := os.Symlink(claude, filepath.Join(m.oldAuth, "link.json")); err != nil {
		t.Fatal(err)
	}
	ids := map[string]uint64{"claude-a.json": inode(t, claude), "codex-b.json": inode(t, codex)}
	oldBefore, relayBefore := listing(t, m.oldAuth), listing(t, m.relayAuth)
	configBefore, _ := os.ReadFile(m.relayPath)
	unchanged := func(stage string) {
		t.Helper()
		if !reflect.DeepEqual(listing(t, m.oldAuth), oldBefore) || !reflect.DeepEqual(listing(t, m.relayAuth), relayBefore) {
			t.Fatalf("%s moved files", stage)
		}
	}
	importing := maintenance{migrateFrom: m.oldPath, importAccounts: true}

	listener, err := net.Listen("tcp", "127.0.0.1:"+strconv.Itoa(m.oldPort))
	if err != nil {
		t.Fatal(err)
	}
	if _, err := m.run(t, importing); err == nil || !strings.Contains(err.Error(), "still running") {
		t.Errorf("imported while old proxy listened: %v", err)
	}
	listener.Close()
	if after, _ := os.ReadFile(m.relayPath); !bytes.Equal(configBefore, after) {
		t.Error("refused import changed the relay config")
	}
	unchanged("online old proxy")

	relayLock, err := lockAuthDir(m.relayAuth)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := m.run(t, importing); err == nil || !strings.Contains(err.Error(), "relay is running") {
		t.Errorf("imported while relay ran: %v", err)
	}
	relayLock.Close()
	unchanged("running relay")

	held, _ := os.Open(codex)
	holder := exec.Command("/bin/sleep", "30")
	holder.Stdin = held
	if err := holder.Start(); err != nil {
		t.Fatal(err)
	}
	held.Close()
	if _, err := m.run(t, importing); err == nil || !strings.Contains(err.Error(), "open") {
		t.Errorf("imported while another process held an account: %v", err)
	}
	holder.Process.Kill()
	holder.Wait()
	unchanged("open account file")

	clash := writeAccount(t, m.relayAuth, "codex-b.json", "codex")
	if _, err := m.run(t, importing); err == nil || !strings.Contains(err.Error(), "same name") {
		t.Errorf("imported over an existing account: %v", err)
	}
	os.Remove(clash)
	unchanged("name clash")

	out, err := m.run(t, importing)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out, "Moved into Relay 2 account(s) (1 claude, 1 codex); left 3 other file(s)") {
		t.Errorf("report: %s", out)
	}
	for name, id := range ids {
		if _, err := os.Lstat(filepath.Join(m.oldAuth, name)); !os.IsNotExist(err) {
			t.Errorf("%s still in old directory", name)
		}
		moved := filepath.Join(m.relayAuth, name)
		if inode(t, moved) != id {
			t.Errorf("%s was copied, not moved", name)
		}
		if info, _ := os.Stat(moved); info.Mode().Perm() != 0600 {
			t.Errorf("%s mode %v", name, info.Mode().Perm())
		}
	}
	if got := listing(t, m.oldAuth); !reflect.DeepEqual(got, []string{"gemini-c.json", "link.json", "logs", "notes.txt"}) {
		t.Errorf("old directory after import: %v", got)
	}

	configAfterImport, _ := os.ReadFile(m.relayPath)
	out, err = m.run(t, maintenance{returnTo: m.oldPath})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out, "Returned to the old proxy 2 account(s)") {
		t.Errorf("fallback report: %s", out)
	}
	for name, id := range ids {
		if inode(t, filepath.Join(m.oldAuth, name)) != id {
			t.Errorf("%s not returned by move", name)
		}
	}
	if len(listing(t, m.relayAuth)) != 0 {
		t.Errorf("relay kept accounts after fallback: %d", len(listing(t, m.relayAuth)))
	}
	if after, _ := os.ReadFile(m.relayPath); !bytes.Equal(configAfterImport, after) {
		t.Error("fallback changed the relay config")
	}
}

func TestRotateClientKeyKeepsEverythingElse(t *testing.T) {
	m := newMigration(t, legacyOld)
	if _, err := m.run(t, maintenance{migrateFrom: m.oldPath}); err != nil {
		t.Fatal(err)
	}
	before := parsed(t, m.relayPath)
	out, err := m.run(t, maintenance{rotate: true})
	if err != nil {
		t.Fatal(err)
	}
	after := parsed(t, m.relayPath)
	if len(after.APIKeys) != 1 || len(after.APIKeys[0]) != 64 || after.APIKeys[0] == clientKey || strings.Contains(out, after.APIKeys[0]) {
		t.Fatalf("rotation result %d keys, output %q", len(after.APIKeys), out)
	}
	after.APIKeys = before.APIKeys
	after.RemoteManagement.SecretKey = before.RemoteManagement.SecretKey
	if !reflect.DeepEqual(before.Routing, after.Routing) || !reflect.DeepEqual(before.ClaudeKey, after.ClaudeKey) || before.Port != after.Port {
		t.Error("rotation changed other settings")
	}
	lock, _ := lockAuthDir(m.relayAuth)
	defer lock.Close()
	if _, err := m.run(t, maintenance{rotate: true}); err == nil {
		t.Error("rotated while relay ran")
	}
}

func TestMaintenanceModesAreExclusive(t *testing.T) {
	m := newMigration(t, legacyOld)
	for _, mode := range []maintenance{
		{importAccounts: true},
		{migrateFrom: m.oldPath, rotate: true},
		{migrateFrom: m.oldPath, returnTo: m.oldPath},
		{returnTo: m.oldPath, importAccounts: true},
	} {
		if _, err := m.run(t, mode); err == nil || !strings.Contains(err.Error(), "use one of") {
			t.Errorf("%+v accepted: %v", mode, err)
		}
	}
}
