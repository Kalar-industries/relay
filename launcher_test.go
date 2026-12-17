package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
)

const (
	clientKey = "client-key-0123456789"
	adminKey  = "admin-key-0123456789"
	origin    = "http://127.0.0.1:1420"
)

type fixture struct {
	path      string
	authDir   string
	snap      *snapshot
	engine    *gin.Engine
	logins    *loginManager
	cancel    context.CancelFunc
	mu        sync.Mutex
	callbacks []map[string]string
	sessions  atomic.Int32
}

func writeConfig(t *testing.T, dir string, keys []string, secret string) (string, string) {
	t.Helper()
	auth := filepath.Join(dir, "auth")
	raw, _ := json.Marshal(map[string]any{"port": 1, "auth-dir": auth, "api-keys": keys, "remote-management": map[string]any{"secret-key": secret}})
	path := filepath.Join(dir, "config.yaml")
	if err := os.WriteFile(path, raw, 0600); err != nil {
		t.Fatal(err)
	}
	return path, auth
}

func newFixture(t *testing.T, keys []string, lifetime time.Duration) *fixture {
	t.Helper()
	gin.SetMode(gin.TestMode)
	f := &fixture{}
	f.path, f.authDir = writeConfig(t, t.TempDir(), keys, adminKey)
	snap, err := load(f.path)
	if err != nil {
		t.Fatal(err)
	}
	f.snap = snap
	ctx, cancel := context.WithCancel(context.Background())
	f.cancel = cancel
	f.engine = gin.New()
	f.logins = newLoginManager(ctx, f.engine, lifetime)
	f.logins.providers = map[string]provider{}
	for path, p := range providers {
		p.port = "0"
		f.logins.providers[path] = p
	}
	install(f.engine, snap, f.logins)
	f.engine.Use(func(c *gin.Context) {
		c.Header("Access-Control-Allow-Origin", "*")
		c.Header("Access-Control-Allow-Methods", "GET, POST, PUT, PATCH, DELETE, OPTIONS")
		c.Next()
	})
	session := func(c *gin.Context) {
		if c.GetHeader("Authorization") != "Bearer "+adminKey || c.Query("is_webui") != "false" {
			c.Status(http.StatusUnauthorized)
			return
		}
		c.JSON(http.StatusOK, gin.H{"status": "ok", "state": fmt.Sprintf("state-%d", f.sessions.Add(1))})
	}
	for path := range providers {
		f.engine.GET(path, session)
	}
	f.engine.POST(oauthCallback.path, func(c *gin.Context) {
		var body map[string]string
		_ = c.ShouldBindJSON(&body)
		f.mu.Lock()
		f.callbacks = append(f.callbacks, body)
		f.mu.Unlock()
		c.JSON(http.StatusOK, gin.H{"status": "ok"})
	})
	f.engine.GET("/v1/models", func(c *gin.Context) { c.JSON(http.StatusOK, gin.H{"data": []string{}}) })
	f.engine.POST("/v1/chat/completions", func(c *gin.Context) {
		c.Header("Content-Type", "text/event-stream")
		for i := range 3 {
			_, _ = fmt.Fprintf(c.Writer, "data: %d\n\n", i)
			c.Writer.Flush()
		}
	})
	f.engine.GET("/v0/management/config", func(c *gin.Context) { c.JSON(http.StatusOK, gin.H{}) })
	f.engine.GET("/v0/management/usage", func(c *gin.Context) { c.Status(http.StatusOK) })
	t.Cleanup(func() { cancel(); f.logins.wait() })
	return f
}

func (f *fixture) serve(method, target string, headers ...string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(method, target, nil)
	for i := 0; i+1 < len(headers); i += 2 {
		req.Header.Add(headers[i], headers[i+1])
	}
	res := httptest.NewRecorder()
	f.engine.ServeHTTP(res, req)
	return res
}

func (f *fixture) attempt(name string) *attempt {
	f.logins.mu.Lock()
	defer f.logins.mu.Unlock()
	return f.logins.active[name]
}

func (f *fixture) recorded() []map[string]string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]map[string]string(nil), f.callbacks...)
}

func TestPolicyTableIsExplicit(t *testing.T) {
	for r, kind := range policy {
		if strings.ContainsAny(r.path, "*:") || !strings.HasPrefix(r.path, "/") {
			t.Errorf("route %v is not an exact path", r)
		}
		if _, ok := providers[r.path]; ok != (kind == loginAccess) {
			t.Errorf("route %v login provider mismatch", r)
		}
	}
	f := newFixture(t, []string{clientKey}, time.Minute)
	for _, tc := range []struct{ method, path string }{
		{http.MethodGet, "/v0/management/usage"},
		{http.MethodPost, "/v1/models"},
		{http.MethodGet, "/v1/models/"},
		{http.MethodPost, oauthCallback.path},
		{http.MethodGet, "/management.html"},
	} {
		if got := f.serve(tc.method, tc.path, "Authorization", "Bearer "+adminKey).Code; got != http.StatusNotFound {
			t.Errorf("%s %s = %d, want 404", tc.method, tc.path, got)
		}
	}
}

func TestCredentialsAreIndependentAndUnambiguous(t *testing.T) {
	f := newFixture(t, []string{clientKey}, time.Minute)
	for _, tc := range []struct {
		name    string
		path    string
		want    int
		headers []string
	}{
		{"client bearer", "/v1/models", 200, []string{"Authorization", "Bearer " + clientKey}},
		{"client x-api-key", "/v1/models", 200, []string{"X-Api-Key", clientKey}},
		{"anonymous", "/v1/models", 401, nil},
		{"management key on client route", "/v1/models", 401, []string{"Authorization", "Bearer " + adminKey}},
		{"two sources", "/v1/models", 401, []string{"Authorization", "Bearer " + clientKey, "X-Api-Key", clientKey}},
		{"duplicate header", "/v1/models", 401, []string{"X-Api-Key", clientKey, "X-Api-Key", clientKey}},
		{"google header", "/v1/models", 401, []string{"X-Api-Key", clientKey, "X-Goog-Api-Key", clientKey}},
		{"basic scheme", "/v1/models", 401, []string{"Authorization", "Basic " + clientKey}},
		{"padded key", "/v1/models", 401, []string{"Authorization", "Bearer " + clientKey + " "}},
		{"query key", "/v1/models?key=" + clientKey, 401, []string{"Authorization", "Bearer " + clientKey}},
		{"management bearer", "/v0/management/config", 200, []string{"Authorization", "Bearer " + adminKey}},
		{"management header", "/v0/management/config", 200, []string{"X-Management-Key", adminKey}},
		{"client key on management route", "/v0/management/config", 401, []string{"Authorization", "Bearer " + clientKey}},
		{"management via x-api-key", "/v0/management/config", 401, []string{"X-Api-Key", adminKey}},
		{"management two sources", "/v0/management/config", 401, []string{"Authorization", "Bearer " + adminKey, "X-Management-Key", adminKey}},
		{"wrong management key after cache", "/v0/management/config", 401, []string{"X-Management-Key", adminKey + "x"}},
	} {
		if got := f.serve(http.MethodGet, tc.path, tc.headers...).Code; got != tc.want {
			t.Errorf("%s: got %d, want %d", tc.name, got, tc.want)
		}
	}
	empty := newFixture(t, nil, time.Minute)
	for _, key := range []string{clientKey, adminKey, ""} {
		if got := empty.serve(http.MethodGet, "/v1/models", "Authorization", "Bearer "+key).Code; got != 401 {
			t.Errorf("empty key list accepted %q: %d", key, got)
		}
	}
}

func TestCORSIsExplicitThroughStreams(t *testing.T) {
	f := newFixture(t, []string{clientKey}, time.Minute)
	res := f.serve(http.MethodPost, "/v1/chat/completions", "Authorization", "Bearer "+clientKey, "Origin", origin)
	if res.Code != 200 || res.Body.String() != "data: 0\n\ndata: 1\n\ndata: 2\n\n" {
		t.Fatalf("stream: %d %q", res.Code, res.Body)
	}
	if got := res.Header().Values("Access-Control-Allow-Origin"); len(got) != 1 || got[0] != origin {
		t.Errorf("stream allow-origin %v", got)
	}
	if res.Header().Get("Access-Control-Allow-Methods") != "" || res.Header().Get("Vary") != "Origin" {
		t.Errorf("stream headers %v", res.Header())
	}
	res = f.serve(http.MethodGet, "/v1/models", "Authorization", "Bearer "+clientKey)
	if res.Header().Get("Access-Control-Allow-Origin") != "" {
		t.Errorf("no-origin response leaked allow-origin %v", res.Header())
	}
	res = f.serve(http.MethodGet, "/v1/models", "Authorization", "Bearer bad", "Origin", origin)
	if res.Code != 401 || res.Header().Get("Access-Control-Allow-Origin") != origin {
		t.Errorf("rejected response cors %d %v", res.Code, res.Header())
	}
	for _, bad := range [][]string{{"Origin", "https://evil.example"}, {"Origin", "null"}, {"Origin", origin, "Origin", origin}} {
		res = f.serve(http.MethodGet, "/v1/models", append([]string{"Authorization", "Bearer " + clientKey}, bad...)...)
		if res.Code != 403 || res.Header().Get("Access-Control-Allow-Origin") != "" {
			t.Errorf("origin %v: %d %v", bad, res.Code, res.Header())
		}
	}
	res = f.serve(http.MethodOptions, "/v0/management/auth-files/fields", "Origin", origin, "Access-Control-Request-Method", "PATCH")
	if res.Code != 204 || res.Header().Get("Access-Control-Allow-Methods") != "PATCH, OPTIONS" || res.Header().Get("Access-Control-Allow-Origin") != origin {
		t.Errorf("preflight %d %v", res.Code, res.Header())
	}
	for _, tc := range [][]string{{"/v1/models", "DELETE"}, {"/v0/management/usage", "GET"}} {
		if got := f.serve(http.MethodOptions, tc[0], "Origin", origin, "Access-Control-Request-Method", tc[1]).Code; got != 404 {
			t.Errorf("preflight %v = %d", tc, got)
		}
	}
}

func TestLoadRejectsUnsafeFilesWithoutChangingThem(t *testing.T) {
	dir := t.TempDir()
	path, auth := writeConfig(t, dir, []string{clientKey}, adminKey)
	if err := os.Mkdir(auth, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(auth, 0755); err != nil {
		t.Fatal(err)
	}
	if _, err := load(path); err == nil {
		t.Error("accepted 0755 auth directory")
	}
	if info, _ := os.Stat(auth); info.Mode().Perm() != 0755 {
		t.Errorf("auth directory mode changed to %v", info.Mode().Perm())
	}
	if err := os.Chmod(auth, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, 0640); err != nil {
		t.Fatal(err)
	}
	if _, err := load(path); err == nil {
		t.Error("accepted group-readable config")
	}
	if info, _ := os.Stat(path); info.Mode().Perm() != 0640 {
		t.Errorf("config mode changed to %v", info.Mode().Perm())
	}
	if err := os.Chmod(path, 0600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "link.yaml")
	if err := os.Symlink(path, link); err != nil {
		t.Fatal(err)
	}
	if _, err := load(link); err == nil {
		t.Error("accepted symlinked config")
	}
	same, _ := writeConfig(t, t.TempDir(), []string{adminKey}, adminKey)
	if _, err := load(same); err == nil || !strings.Contains(err.Error(), "differ") {
		t.Errorf("accepted management key equal to client key: %v", err)
	}
	broken := filepath.Join(t.TempDir(), "broken.yaml")
	_ = os.WriteFile(broken, []byte("api-keys: [\""+clientKey+"\"\nport: ["), 0600)
	if _, err := load(broken); err == nil || strings.Contains(err.Error(), clientKey) {
		t.Errorf("parse error leaked or passed: %v", err)
	}
}

func TestChangedConfigDeniesUntilRestart(t *testing.T) {
	f := newFixture(t, []string{clientKey}, time.Minute)
	original, _ := os.ReadFile(f.path)
	_ = os.WriteFile(f.path, append(original, '\n'), 0600)
	for _, headers := range [][]string{{"Authorization", "Bearer " + clientKey}, {"Authorization", "Bearer " + adminKey}} {
		if got := f.serve(http.MethodGet, "/v1/models", headers...).Code; got != 401 {
			t.Errorf("changed config served %d", got)
		}
	}
	_ = os.WriteFile(f.path, original, 0600)
	if got := f.serve(http.MethodGet, "/v1/models", "Authorization", "Bearer "+clientKey).Code; got != 401 {
		t.Errorf("reverted config served %d", got)
	}
}

func get(t *testing.T, a *attempt, target string) int {
	t.Helper()
	code, _ := page(t, a, target)
	return code
}

func page(t *testing.T, a *attempt, target string) (int, string) {
	t.Helper()
	client := &http.Client{Timeout: 5 * time.Second}
	res, err := client.Get("http://" + a.addr + target)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	raw, _ := io.ReadAll(res.Body)
	if res.Header.Get("Content-Type") != "text/html; charset=utf-8" || res.Header.Get("X-Content-Type-Options") != "nosniff" || res.Header.Get("Cache-Control") != "no-store" {
		t.Fatalf("callback headers %v", res.Header)
	}
	return res.StatusCode, string(raw)
}

func closed(t *testing.T, addr string) {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		conn, err := net.DialTimeout("tcp", addr, 100*time.Millisecond)
		if err != nil {
			return
		}
		conn.Close()
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatalf("listener %s still open", addr)
}

func (f *fixture) login(t *testing.T, path string) *attempt {
	t.Helper()
	res := f.serve(http.MethodGet, path+"?is_webui=true", "Authorization", "Bearer "+adminKey)
	var body struct{ State string }
	if res.Code != 200 || json.Unmarshal(res.Body.Bytes(), &body) != nil || res.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("login %s: %d %s", path, res.Code, res.Body)
	}
	a := f.attempt(providers[path].name)
	if a == nil || a.state != body.State {
		t.Fatalf("attempt not registered for %s", path)
	}
	return a
}

func TestOAuthCallbackValidatesStateAndDispatchesOnce(t *testing.T) {
	for _, path := range []string{"/v0/management/codex-auth-url", "/v0/management/antigravity-auth-url"} {
		p := providers[path]
		f := newFixture(t, []string{clientKey}, time.Minute)
		if got := f.serve(http.MethodGet, path, "Authorization", "Bearer "+clientKey).Code; got != 401 {
			t.Fatalf("client key started %s login: %d", p.name, got)
		}
		a := f.login(t, path)
		_, port, _ := net.SplitHostPort(a.addr)
		code, body := page(t, a, p.path+"?state=wrong-reflected&code=x")
		if code != 400 || !strings.Contains(body, "Sign-in did not complete") || strings.Contains(body, "reflected") {
			t.Fatalf("rejected callback page %d %q", code, body)
		}
		for _, bad := range []string{
			p.path + "?state=wrong&code=x",
			p.path + "?state=" + a.state,
			p.path + "?state=" + a.state + "&code=x&error=y",
			p.path + "?state=" + a.state + "&state=" + a.state + "&code=x",
			"/callback?state=" + a.state + "&code=x",
		} {
			if got := get(t, a, bad); got != 400 {
				t.Errorf("%s = %d", bad, got)
			}
		}
		req, _ := http.NewRequest(http.MethodGet, "http://"+a.addr+p.path+"?state="+a.state+"&code=x", nil)
		req.Host = "evil.example:" + port
		if res, err := http.DefaultClient.Do(req); err != nil || res.StatusCode != 400 {
			t.Errorf("foreign host accepted: %v %v", res, err)
		}
		if len(f.recorded()) != 0 {
			t.Fatalf("invalid callbacks dispatched: %v", f.recorded())
		}
		code, body = page(t, a, p.path+"?state="+a.state+"&code=secret-code")
		if code != 200 || !strings.Contains(body, "Signed in to Relay") || strings.Contains(body, "secret-code") || strings.Contains(body, a.state) {
			t.Fatalf("valid callback = %d %q", code, body)
		}
		closed(t, a.addr)
		calls := f.recorded()
		if len(calls) != 1 || calls[0]["provider"] != p.name || calls[0]["state"] != a.state || calls[0]["code"] != "secret-code" {
			t.Fatalf("dispatch %v", calls)
		}
		f.cancel()
		f.logins.wait()
	}
}

func TestOAuthAttemptsExpireReplaceAndShutDown(t *testing.T) {
	f := newFixture(t, []string{clientKey}, 200*time.Millisecond)
	expired := f.login(t, "/v0/management/anthropic-auth-url")
	closed(t, expired.addr)
	<-expired.done
	if calls := f.recorded(); len(calls) != 1 || calls[0]["error"] != "cancelled" || calls[0]["state"] != expired.state {
		t.Fatalf("expiry dispatch %v", calls)
	}

	f = newFixture(t, []string{clientKey}, time.Minute)
	first := f.login(t, "/v0/management/anthropic-auth-url")
	second := f.login(t, "/v0/management/anthropic-auth-url")
	other := f.login(t, "/v0/management/codex-auth-url")
	gemini := f.login(t, "/v0/management/antigravity-auth-url")
	closed(t, first.addr)
	if first.state == second.state || f.attempt("anthropic") != second || f.attempt("codex") != other || f.attempt("antigravity") != gemini {
		t.Fatal("second attempt did not replace the first for the same provider only")
	}
	if calls := f.recorded(); len(calls) != 1 || calls[0]["state"] != first.state || calls[0]["error"] != "cancelled" {
		t.Fatalf("replacement dispatch %v", calls)
	}

	var wg sync.WaitGroup
	for range 8 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			f.serve(http.MethodGet, "/v0/management/anthropic-auth-url", "Authorization", "Bearer "+adminKey)
		}()
	}
	wg.Wait()

	f.cancel()
	f.logins.wait()
	closed(t, second.addr)
	closed(t, other.addr)
	closed(t, gemini.addr)
	if f.attempt("anthropic") != nil || f.attempt("codex") != nil || f.attempt("antigravity") != nil {
		t.Error("attempts remain after shutdown")
	}
	if got := f.serve(http.MethodGet, "/v0/management/codex-auth-url", "Authorization", "Bearer "+adminKey).Code; got != 503 {
		t.Errorf("login after shutdown = %d", got)
	}
}

func TestExclusiveAuthDirectory(t *testing.T) {
	dir := t.TempDir()
	first, err := lockAuthDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer first.Close()
	if second, err := lockAuthDir(dir); err == nil {
		second.Close()
		t.Fatal("two launchers acquired the same auth directory")
	}
	if err := first.Close(); err != nil {
		t.Fatal(err)
	}
	next, err := lockAuthDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	next.Close()
}

func TestLocalCatalogs(t *testing.T) {
	root := t.TempDir()
	if m, err := localCatalogs(root); err != nil || m.Catalog != "embed" || m.CodexCatalog != "embed" {
		t.Fatal("expected embedded defaults")
	}
	dir := privateDir(t, filepath.Join(root, "catalog-sync"))
	first := filepath.Join(dir, "models.json")
	second := filepath.Join(dir, "codex_client_models.json")
	writePrivate(t, first, []byte("{}"))
	if _, err := localCatalogs(root); err == nil {
		t.Fatal("accepted incomplete catalog pair")
	}
	writePrivate(t, second, []byte("{}"))
	writePrivate(t, filepath.Join(dir, "devin_models.json"), []byte("{}"))
	if m, err := localCatalogs(root); err != nil || m.Catalog != first || m.CodexCatalog != second {
		t.Fatal("expected private local sources")
	}
	if err := os.Chmod(second, 0644); err != nil {
		t.Fatal(err)
	}
	if _, err := localCatalogs(root); err == nil {
		t.Fatal("accepted shared catalog")
	}
}
