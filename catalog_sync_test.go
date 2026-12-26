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
	"time"

	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
)

type syncFixture struct {
	*catalogSync
	mu                       sync.Mutex
	files                    map[string]string
	accounts, before, served string
	smokeCode                int
	smokeBody                string
	refreshes, smokes        []string
	refreshed                bool
	releases                 int
	rejectFirst, unavailable bool
}

const baseClaude = `[{"id":"old"}]`

func newSyncFixture(t *testing.T) *syncFixture {
	t.Helper()
	dir := privateDir(t, filepath.Join(t.TempDir(), "catalog-sync"))
	f := &syncFixture{catalogSync: &catalogSync{dir: dir, linked: "v8.1.23"}, files: map[string]string{generalFile: testModels(map[string]string{"claude": baseClaude}), devinFile: testDevin, codexFile: testCodex}, accounts: `[{"provider":"claude"}]`, before: baseClaude, served: `[{"id":"old"},{"id":"new"}]`, smokeCode: 200, smokeBody: "{}"}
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
			if err != nil && !os.IsNotExist(err) || r.Method != "POST" {
				t.Error("missing catalog or invalid method")
			}
			f.refreshes = append(f.refreshes, string(raw))
			if f.unavailable {
				w.WriteHeader(503)
				return
			}
			if f.rejectFirst {
				f.rejectFirst = false
				w.WriteHeader(502)
				io.WriteString(w, `{"catalogs":{"catalog":{"error":"invalid"},"codex-catalog":{},"devin-catalog":{}}}`)
				return
			}
			f.refreshed = string(raw) != testModels(map[string]string{"claude": baseClaude})
			io.WriteString(w, `{"catalogs":{"catalog":{"refreshed":true},"codex-catalog":{"refreshed":true},"devin-catalog":{"refreshed":true}}}`)
		case "/v1/models":
			served := f.before
			if f.refreshed {
				served = f.served
			}
			fmt.Fprintf(w, `{"data":%s}`, served)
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
	got, err := f.check(t.Context(), time.Now().UTC())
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
	if !slices.Equal(f.smokes, []string{"/v1/responses code", "/v1/chat/completions gem", "/v1/messages new"}) || len(state.LastRun.Smoked) != 3 || len(state.Held) > 0 {
		t.Fatal(f.smokes, state.LastRun)
	}
}

func TestSyncMissingPaidTierIsInformational(t *testing.T) {
	f := newSyncFixture(t)
	f.accounts = `[{"provider":"codex","plan_type":"free"}]`
	f.served = baseClaude
	f.files[generalFile] = testModels(map[string]string{"claude": baseClaude, "codex-pro": `[{"id":"paid"}]`})
	state := f.checkRun(t, applied)
	if len(f.refreshes) != 1 || len(f.smokes) != 0 || len(state.Held) != 0 || state.CoreUpgrade != nil ||
		!slices.Equal(state.LastRun.ServedMissing, []modelRef{{"codex-pro", "paid"}}) {
		t.Fatal(state)
	}
}

func TestSyncChangedEntryRetriesHold(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.smokeCode = 404
	f.smokeBody = `{"error":"unknown model"}`
	state := f.checkRun(t, partial)
	if state.CoreUpgrade == nil || state.CoreUpgrade.Target != "v8.1.38" {
		t.Fatal(state)
	}
	f.served = baseClaude
	f.accounts = "[]"
	if state = f.checkRun(t, unchanged); state.CoreUpgrade != nil {
		t.Fatal(state)
	}
	f.accounts = `[{"provider":"claude"}]`
	f.smokeCode = 200
	f.files[generalFile] = strings.Replace(f.files[generalFile], `"new"`, `"new","display_name":"Updated"`, 1)
	f.served = `[{"id":"old"},{"id":"new"}]`
	state = f.checkRun(t, applied)
	if len(state.Held) != 0 || state.CoreUpgrade != nil || len(f.smokes) != 2 {
		t.Fatal(state)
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
	f.served = baseClaude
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
			if state.Held[modelRef{"claude", "new"}].Reason != reason || state.CoreUpgrade == nil {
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
	f.served = baseClaude
	f.rejectFirst = true
	f.files[generalFile] = testModels(map[string]string{"claude": baseClaude, "copilot": `[{"id":"new"}]`})
	state := f.checkRun(t, partial)
	if state.CoreUpgrade == nil || state.Held[modelRef{"copilot", "new"}].Reason != coreRejected {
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
	if len(state.Pending) != 0 || state.Held[modelRef{"claude", "new"}].Reason != smokeFailed || len(f.refreshes) != 2 || strings.Contains(f.refreshes[1], "new") {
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

func TestRemovalGuardExpiresPerFile(t *testing.T) {
	f := newSyncFixture(t)
	old := `[{"id":"a"},{"id":"b"},{"id":"c"},{"id":"d"},{"id":"e"}]`
	writePrivate(t, filepath.Join(f.dir, generalFile), []byte(testModels(map[string]string{"claude": old})))
	f.before, f.served = old, old
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"a"},{"id":"b"},{"id":"c"}]`})
	f.files[devinFile] = `{"devin":[{"id":"worker"},{"id":"another"}]}`
	state := f.checkRun(t, partial)
	file := state.Files[generalFile]
	if file.RejectedSHA256 == "" || state.Files[devinFile].SHA256 != digest([]byte(f.files[devinFile])) || file.SHA256 == file.RejectedSHA256 {
		t.Fatal(state.Files)
	}
	f.checkRun(t, rejected)
	file.RejectedAt = time.Now().Add(-24 * time.Hour)
	state.Files[generalFile] = file
	if err := state.save(f.dir); err != nil {
		t.Fatal(err)
	}
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"a"},{"id":"b"},{"id":"d"}]`})
	changed := f.checkRun(t, rejected)
	if !changed.Files[generalFile].RejectedAt.After(file.RejectedAt) {
		t.Fatal("different removals reused the old interval")
	}
	if err := state.save(f.dir); err != nil {
		t.Fatal(err)
	}
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"a"},{"id":"b"},{"id":"c"}]`, "gemini": `[{"id":"added"}]`})
	state = f.checkRun(t, applied)
	if state.Files[generalFile].SHA256 != digest([]byte(f.files[generalFile])) || state.Files[generalFile].RejectedSHA256 != "" {
		t.Fatal(state.Files)
	}
}

func TestCoreDowngradeRetriesAllHolds(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.smokeCode = 400
	state := f.checkRun(t, partial)
	state.Core.Linked = "v8.1.38"
	if err := state.save(f.dir); err != nil {
		t.Fatal(err)
	}
	f.smokeCode = 200
	state = f.checkRun(t, applied)
	if len(state.Held) != 0 || len(f.smokes) != 2 || state.Core.Linked != f.linked {
		t.Fatal(state)
	}
}

func TestUnknownSectionsUseActiveAccountAliases(t *testing.T) {
	for alias, section := range map[string]string{"muse": "meta", "gemini-interactions": "gemini", "kimi-ai": "kimi", "kimi.ai": "kimi", "kimi.com": "kimi", "grok": "xai", "x-ai": "xai", "qwen": "qwen"} {
		f := newSyncFixture(t)
		f.accounts = fmt.Sprintf(`[{"provider":%q}]`, alias)
		accounts, err := f.api.accounts(t.Context())
		if err != nil {
			t.Fatal(err)
		}
		state := syncState{UnknownSections: []string{section}}
		state.signal(accounts, nil)
		if state.CoreUpgrade == nil || state.CoreUpgrade.Reason != unknownSection {
			t.Fatal(alias)
		}
		state.signal(map[string]bool{}, nil)
		if state.CoreUpgrade != nil {
			t.Fatal(alias)
		}
	}
}

func TestCrashRecoveryHasOutcome(t *testing.T) {
	f := newSyncFixture(t)
	state, err := readSyncState(f.dir, f.linked)
	if err != nil {
		t.Fatal(err)
	}
	active, err := readActive(f.dir, &state)
	if err != nil {
		t.Fatal(err)
	}
	stage := privateDir(t, filepath.Join(f.dir, ".staging"))
	for name, c := range active {
		writePrivate(t, filepath.Join(stage, name), c.raw)
	}
	if err = beginSwap(f.dir, active, &state); err != nil {
		t.Fatal(err)
	}
	if _, err = recoverCatalogs(f.dir); err != nil {
		t.Fatal(err)
	}
	state, err = readSyncState(f.dir, f.linked)
	if err != nil || state.LastRun.Outcome != rolledBack || state.LastRun.FinishedAt.IsZero() {
		t.Fatal(state, err)
	}
}

func TestTransientRefreshDoesNotRejectNewModels(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.unavailable = true
	state := f.checkRun(t, fetchFailed)
	if len(f.refreshes) != 1 || len(state.Held) != 0 || state.CoreUpgrade != nil || state.Files[generalFile].SHA256 != digest([]byte(f.files[generalFile])) {
		t.Fatal(state, f.refreshes)
	}
	f.unavailable = false
	state = f.checkRun(t, applied)
	if len(f.refreshes) != 2 || !slices.Equal(f.smokes, []string{"/v1/messages new"}) || len(state.LastRun.Added) != 1 {
		t.Fatal(state, f.refreshes, f.smokes)
	}
}

func TestNewlyServedExistingEntryUsesSection(t *testing.T) {
	f := newSyncFixture(t)
	f.before = "[]"
	f.served = baseClaude
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old","display_name":"Updated"}]`})
	state := f.checkRun(t, applied)
	if !slices.Equal(f.smokes, []string{"/v1/messages old"}) || !slices.Equal(state.LastRun.Added, []modelRef{{"claude", "old"}}) {
		t.Fatal(f.smokes, state.LastRun)
	}
}

func TestSyncPrefixedAndAliasFailuresKeepCatalogHolds(t *testing.T) {
	f := newSyncFixture(t)
	registry := cliproxy.GlobalModelRegistry()
	registry.RegisterClient(t.Name(), "claude", []*cliproxy.ModelInfo{{ID: "work/alias", OAuthAliasSource: "source"}})
	t.Cleanup(func() { registry.UnregisterClient(t.Name()) })
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"},{"id":"source"}]`})
	f.served = `[{"id":"old"},{"id":"work/new"},{"id":"work/alias"},{"id":"zzz-unmapped"}]`
	f.smokeCode = 404
	state := f.checkRun(t, partial)
	if !slices.Equal(f.smokes, []string{"/v1/messages work/alias", "/v1/messages work/new"}) ||
		len(state.Held) != 2 || state.Held[modelRef{"claude", "new"}].Reason != smokeFailed ||
		state.Held[modelRef{"claude", "source"}].Reason != smokeFailed {
		t.Fatal(state, f.smokes)
	}
	f.checkRun(t, unchanged)
}

func TestSyncOnlyChangedRoutesAreTested(t *testing.T) {
	f := newSyncFixture(t)
	f.before = "[]"
	f.served = `[{"id":"old"},{"id":"unmapped"}]`
	f.files[generalFile] = testModels(map[string]string{"claude": baseClaude, "gemini": `[{"id":"other"}]`})
	f.smokeCode = 400
	state := f.checkRun(t, applied)
	if len(f.smokes) != 0 || len(state.Held) != 0 || len(state.LastRun.Added) != 2 {
		t.Fatal(f.smokes, state.LastRun)
	}
}

func TestSyncResumedJobSmokesModelsTheLostRefreshPublished(t *testing.T) {
	f := newSyncFixture(t)
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	f.unavailable = true
	f.checkRun(t, fetchFailed)
	f.unavailable = false
	f.before = f.served
	f.smokeCode = 400
	state := f.checkRun(t, partial)
	if !slices.Equal(f.smokes, []string{"/v1/messages new"}) {
		t.Fatal(f.smokes)
	}
	if _, held := state.Held[modelRef{"claude", "new"}]; !held {
		t.Fatal(state.Held)
	}
}

func TestSyncPendingSurvivesMissingRoute(t *testing.T) {
	for _, remove := range []bool{false, true} {
		f := newSyncFixture(t)
		f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
		f.served = `[{"id":"old"},{"id":"work/new"}]`
		f.smokeCode = 429
		f.checkRun(t, applied)
		f.served = baseClaude
		state := f.checkRun(t, unchanged)
		if !slices.Equal(state.Pending, []modelRef{{"claude", "new"}}) || len(f.smokes) != 1 {
			t.Fatal(state, f.smokes)
		}
		if remove {
			f.files[generalFile] = testModels(map[string]string{"claude": baseClaude})
			state = f.checkRun(t, applied)
		} else {
			f.served = `[{"id":"work/new"}]`
			f.smokeCode = 200
			state = f.checkRun(t, unchanged)
			if !slices.Equal(f.smokes, []string{"/v1/messages work/new", "/v1/messages work/new"}) {
				t.Fatal(f.smokes)
			}
		}
		if len(state.Pending) != 0 {
			t.Fatal(state)
		}
	}
}

func TestSyncRecordsEarlyFailure(t *testing.T) {
	f := newSyncFixture(t)
	writePrivate(t, filepath.Join(f.dir, generalFile), []byte("{"))
	check, _ := f.start(t.Context())
	<-check.done
	state, err := readSyncState(f.dir, f.linked)
	run := state.LastRun
	if err != nil || !run.StartedAt.Equal(check.startedAt) || run.FinishedAt.IsZero() || run.Message == "" || run.Outcome != rejected {
		t.Fatal(run, err)
	}
}

func TestSyncFirstRunRollbackRefreshesEmbeddedCatalog(t *testing.T) {
	f := newSyncFixture(t)
	for name := range f.files {
		if err := os.Remove(filepath.Join(f.dir, name)); err != nil {
			t.Fatal(err)
		}
	}
	f.rejectFirst = true
	f.checkRun(t, rolledBack)
	if len(f.refreshes) != 2 || f.refreshes[1] != "" {
		t.Fatal(f.refreshes)
	}
}
