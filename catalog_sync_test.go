package main

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
)

type syncFixture struct {
	*catalogSync
	mu                sync.Mutex
	files             map[string]string
	accounts, served  string
	smokeCode         int
	smokeBody         string
	refreshes, smokes []string
	releases          int
	rejectFirst       bool
}

const baseClaude = `[{"id":"old"}]`

func newSyncFixture(t *testing.T) *syncFixture {
	t.Helper()
	dir := privateDir(t, filepath.Join(t.TempDir(), "catalog-sync"))
	f := &syncFixture{catalogSync: &catalogSync{dir: dir, linked: "v8.1.23"}, files: map[string]string{generalFile: testModels(map[string]string{"claude": baseClaude}), devinFile: testDevin, codexFile: testCodex}, accounts: `[{"provider":"claude"}]`, served: `[{"id":"old"},{"id":"new"}]`, smokeCode: 200, smokeBody: "{}"}
	for name, data := range f.files {
		writePrivate(t, filepath.Join(dir, name), []byte(data))
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		f.mu.Lock()
		defer f.mu.Unlock()
		key := r.Header.Get("Authorization")
		expected := ""
		switch {
		case strings.HasPrefix(r.URL.Path, "/v1/"):
			expected = "Bearer " + clientKey
		case strings.Contains(r.URL.Path, "/management/"):
			expected = "Bearer " + adminKey
		}
		if key != expected {
			t.Errorf("wrong key on %s", r.URL.Path)
			w.WriteHeader(401)
			return
		}
		switch r.URL.Path {
		case "/v0/management/auth-files":
			fmt.Fprintf(w, `{"files":%s}`, f.accounts)
		case "/v8/management/models/refresh":
			raw, err := os.ReadFile(filepath.Join(dir, generalFile))
			if err != nil || r.Method != "POST" {
				t.Error("missing catalog or invalid method")
			}
			f.refreshes = append(f.refreshes, string(raw))
			if f.rejectFirst && len(f.refreshes) == 1 {
				w.WriteHeader(502)
				io.WriteString(w, `{"catalogs":{"catalog":{"error":"invalid"},"codex-catalog":{},"devin-catalog":{}}}`)
				return
			}
			io.WriteString(w, `{"catalogs":{"catalog":{"refreshed":true},"codex-catalog":{"refreshed":true},"devin-catalog":{"refreshed":true}}}`)
		case "/v1/models":
			fmt.Fprintf(w, `{"data":%s}`, f.served)
		case "/v1/messages", "/v1/chat/completions", "/v1/responses":
			var body struct {
				Model    string
				Max      int `json:"max_tokens"`
				Output   int `json:"max_output_tokens"`
				Input    string
				Messages []struct{ Content string }
			}
			if json.NewDecoder(r.Body).Decode(&body) != nil || r.Method != "POST" {
				t.Error("bad smoke request")
			}
			if r.URL.Path == "/v1/responses" {
				if body.Output != 16 || body.Input == "" {
					t.Error("bad responses request")
				}
			} else if body.Max != 1 || len(body.Messages) != 1 {
				t.Error("bad messages request")
			}
			f.smokes = append(f.smokes, r.URL.Path+" "+body.Model)
			w.WriteHeader(f.smokeCode)
			io.WriteString(w, f.smokeBody)
		case "/repos/router-for-me/CLIProxyAPI/releases/latest":
			f.releases++
			io.WriteString(w, `{"tag_name":"v8.1.38","html_url":"https://github.com/router-for-me/CLIProxyAPI/releases/tag/v8.1.38"}`)
		default:
			data, ok := f.files[filepath.Base(r.URL.Path)]
			if !ok {
				w.WriteHeader(503)
				return
			}
			io.WriteString(w, data)
		}
	}))
	t.Cleanup(server.Close)
	f.api = catalogAPI{base: server.URL, management: adminKey, client: clientKey, http: server.Client()}
	upstream, _ := url.Parse(server.URL)
	f.upstream = &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		req := r.Clone(r.Context())
		req.URL.Scheme, req.URL.Host = upstream.Scheme, upstream.Host
		return server.Client().Transport.RoundTrip(req)
	})}
	return f
}

func (f *syncFixture) checkRun(t *testing.T, want runOutcome) syncState {
	t.Helper()
	got, err := f.run(t.Context())
	if err != nil || got.Outcome != want {
		t.Fatalf("want %s got %+v, %v", want, got, err)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	raw, err := readPrivate(filepath.Join(f.dir, "state.json"))
	var state syncState
	if err != nil || json.Unmarshal(raw, &state) != nil || state.Version != 2 || state.LastRun.Outcome != want {
		t.Fatalf("state: %s %v", raw, err)
	}
	for name, file := range state.Files {
		data, err := readPrivate(filepath.Join(f.dir, name))
		if err != nil || file.SHA256 != fmt.Sprintf("%x", sha256.Sum256(data)) {
			t.Errorf("incorrect digest for %s", name)
		}
		if want == applied || want == partial || want == unchanged {
			confirmed, err := readPrivate(filepath.Join(f.dir, name+".confirmed"))
			if err != nil || string(confirmed) != string(data) || file.SHA256 != file.ConfirmedSHA256 {
				t.Errorf("bad confirmed %s", name)
			}
		}
	}
	return state
}

func TestSyncUnchangedMigratesStateAndRecoversCrash(t *testing.T) {
	f := newSyncFixture(t)
	writePrivate(t, filepath.Join(f.dir, "state.json"), []byte(`{"confirmed_digests":{"/stale/models.json":"old"},"pending_smoke":true}`))
	backup := privateDir(t, filepath.Join(f.dir, ".rollback"))
	for name, data := range f.files {
		writePrivate(t, filepath.Join(backup, name), []byte(data))
	}
	writePrivate(t, filepath.Join(f.dir, generalFile), []byte("bad"))
	staging := privateDir(t, filepath.Join(f.dir, ".staging"))
	writePrivate(t, filepath.Join(staging, "junk"), nil)
	state := f.checkRun(t, unchanged)
	if len(state.Files) != 3 || len(f.refreshes) != 1 || f.refreshes[0] != f.files[generalFile] {
		t.Fatal("failed to restore and refresh")
	}
	for _, dir := range []string{backup, staging} {
		if _, err := os.Stat(dir); !os.IsNotExist(err) {
			t.Error("leftover directory", dir)
		}
	}
	f.checkRun(t, unchanged)
	if f.releases != 1 || len(f.refreshes) != 1 || len(f.smokes) != 0 {
		t.Fatal("repeated work")
	}
}

func TestSyncSmokesOncePerServedID(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`, "codex-team": `[{"id":"code"}]`, "codex-plus": `[{"id":"code"}]`, "gemini": `[{"id":"gem"}]`})
	f.accounts = `[{"provider":"claude"},{"provider":"codex"},{"provider":"gemini"}]`
	f.served = `[{"id":"old"},{"id":"new"},{"id":"code"},{"id":"gem"}]`
	state := f.checkRun(t, applied)
	if !slices.Equal(f.smokes, []string{"/v1/messages new", "/v1/responses code", "/v1/chat/completions gem"}) || len(state.LastRun.Smoked) != 3 || len(state.Held) > 0 {
		t.Fatal(f.smokes, state.LastRun)
	}
}

func TestSyncMissingModelRetriesChangedEntry(t *testing.T) {
	f := newSyncFixture(t)
	old := f.files[generalFile]
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"},{"id":"bad"}]`})
	state := f.checkRun(t, partial)
	if len(f.refreshes) != 3 || f.refreshes[1] != old || strings.Contains(f.refreshes[2], "bad") || !strings.Contains(f.refreshes[2], "new") || len(f.smokes) != 1 {
		t.Fatal("rollback or retry", f.refreshes, f.smokes)
	}
	if state.Held["bad"].Reason != servedMissing || state.CoreUpgrade == nil || state.CoreUpgrade.Target != "v8.1.38" || len(state.LastRun.Added) != 1 {
		t.Fatal(state)
	}
	f.accounts = "[]"
	if state = f.checkRun(t, unchanged); state.CoreUpgrade != nil {
		t.Fatal("no account should request a model upgrade", state)
	}
	f.accounts = `[{"provider":"claude"}]`
	f.served = `[{"id":"old"},{"id":"new"},{"id":"bad"}]`
	f.checkRun(t, unchanged)
	f.files[generalFile] = strings.Replace(f.files[generalFile], `"bad"`, `"bad","display_name":"Updated"`, 1)
	state = f.checkRun(t, applied)
	if len(state.Held) != 0 || state.CoreUpgrade != nil || len(f.smokes) != 2 {
		t.Fatal("did not retry changed model", state)
	}
}

func TestSyncDeferredThenSuccess(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.smokeCode = 429
	state := f.checkRun(t, applied)
	if len(state.Pending) != 1 || state.CoreUpgrade != nil || len(f.refreshes) != 1 {
		t.Fatal(state)
	}
	f.smokeCode = 200
	state = f.checkRun(t, unchanged)
	if len(state.Pending) != 0 || len(f.smokes) != 2 || len(f.refreshes) != 1 {
		t.Fatal(state)
	}
}

func TestSyncRejectedOrUnavailable(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(nil)
	f.checkRun(t, rejected)
	delete(f.files, generalFile)
	f.checkRun(t, fetchFailed)
	if len(f.refreshes) > 0 {
		t.Fatal("refreshed rejected catalog")
	}
}

func TestSyncOnlyActiveProviders(t *testing.T) {
	f := newSyncFixture(t)
	f.accounts = `[{"provider":"claude"},{"provider":"devin","disabled":true}]`
	f.files[devinFile] = `{"devin":[{"id":"worker"},{"id":"old"},{"id":"unserved"}]}`
	f.files[generalFile] = testModels(map[string]string{"claude": baseClaude, "gemini-cli": `[{"id":"gem"}]`, "copilot": `[{"id":"unserved"}]`})
	state := f.checkRun(t, applied)
	if len(f.smokes) > 0 || state.CoreUpgrade != nil || !slices.Equal(state.UnknownSections, []string{"gemini-cli"}) {
		t.Fatal(state)
	}
	f.accounts = `[{"provider":"gemini-cli"}]`
	f.linked = "v8.1.38"
	state = f.checkRun(t, unchanged)
	if state.CoreUpgrade == nil || state.CoreUpgrade.Reason != unknownSection || state.CoreUpgrade.Target != "" {
		t.Fatal(state)
	}
}

func TestSyncRetriesAfterUpgrade(t *testing.T) {
	for _, reason := range []holdReason{coreRejected, smokeFailed} {
		t.Run(string(reason), func(t *testing.T) {
			f := newSyncFixture(t)
			f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
			if reason == coreRejected {
				f.rejectFirst = true
			} else {
				f.smokeCode = 404
				f.smokeBody = `{"error":"unknown provider for model"}`
			}
			state := f.checkRun(t, partial)
			if state.Held["new"].Reason != reason || state.CoreUpgrade == nil {
				t.Fatal(state)
			}
			f.linked = "v8.1.38"
			f.smokeCode = 200
			state = f.checkRun(t, applied)
			if len(state.Held) > 0 || state.CoreUpgrade != nil {
				t.Fatal(state)
			}
		})
	}
}

func TestSyncCoreRejectsInactiveProvider(t *testing.T) {
	f := newSyncFixture(t)
	f.accounts = "[]"
	f.rejectFirst = true
	f.files[generalFile] = testModels(map[string]string{"claude": baseClaude, "copilot": `[{"id":"new"}]`})
	state := f.checkRun(t, partial)
	if state.CoreUpgrade == nil || state.Held["new"].Reason != coreRejected {
		t.Fatal(state)
	}
	f.linked = "v8.1.38"
	state = f.checkRun(t, applied)
	if state.CoreUpgrade != nil || len(state.Held) != 0 || len(f.smokes) != 0 {
		t.Fatal(state)
	}
}

func TestSyncDeferredFailureWithdrawsModel(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.smokeCode = 503
	f.checkRun(t, applied)
	f.smokeCode = 400
	f.smokeBody = `{"error":"unsupported model"}`
	state := f.checkRun(t, partial)
	if len(state.Pending) != 0 || state.Held["new"].Reason != smokeFailed || len(f.refreshes) != 2 || strings.Contains(f.refreshes[1], "new") {
		t.Fatal(state, f.refreshes)
	}
}

func TestSharedFailureHoldsAllSections(t *testing.T) {
	f := newSyncFixture(t)
	f.accounts = `[{"provider":"claude"},{"provider":"antigravity"}]`
	f.files[generalFile] = testModels(map[string]string{
		"claude": `[{"id":"old"},{"id":"new"}]`, "antigravity": `[{"id":"new"}]`,
	})
	f.smokeCode = 400
	state := f.checkRun(t, partial)
	raw, err := readPrivate(filepath.Join(f.dir, generalFile))
	if err != nil || strings.Contains(string(raw), "new") || len(state.Held) != 2 || len(f.smokes) != 1 || state.CoreUpgrade != nil {
		t.Fatalf("live=%s held=%v smokes=%v upgrade=%v", raw, state.Held, f.smokes, state.CoreUpgrade)
	}
	f.checkRun(t, unchanged)
	if len(f.smokes) != 1 {
		t.Fatal("retried held ID")
	}
}

func TestServedNamespaces(t *testing.T) {
	f := newSyncFixture(t)
	f.accounts = `[{"provider":"copilot"},{"provider":"devin"}]`
	f.files[generalFile] = testModels(map[string]string{"claude": baseClaude, "copilot": `[{"id":"new"}]`})
	f.files[devinFile] = `{"devin":[{"id":"worker"},{"id":"new"}]}`
	f.served = `[{"id":"old"},{"id":"copilot/new"},{"id":"devin/new"}]`
	state := f.checkRun(t, applied)
	if state.CoreUpgrade != nil || len(state.Held) != 0 || !slices.Equal(f.smokes, []string{"/v1/chat/completions copilot/new", "/v1/chat/completions devin/new"}) {
		t.Fatal(state, f.smokes)
	}
}

func TestEmbeddedBaseline(t *testing.T) {
	f := newSyncFixture(t)
	for name := range f.files {
		if err := os.Remove(filepath.Join(f.dir, name)); err != nil {
			t.Fatal(err)
		}
	}
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.checkRun(t, applied)
	if !slices.Equal(f.smokes, []string{"/v1/messages new"}) {
		t.Fatal(f.smokes)
	}
}

func TestAccountErrorDoesNotRetry(t *testing.T) {
	for _, code := range []int{401, 403} {
		f := newSyncFixture(t)
		f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
		f.smokeCode = code
		state := f.checkRun(t, applied)
		if len(state.Pending) != 0 || state.CoreUpgrade != nil || len(state.LastRun.Smoked) != 1 || state.LastRun.Smoked[0].Status != "account_error" {
			t.Fatal(state)
		}
		f.checkRun(t, unchanged)
		if len(f.smokes) != 1 {
			t.Fatal(f.smokes)
		}
	}
}

func TestSmallSectionRename(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"new"}]`})
	f.checkRun(t, applied)
}
