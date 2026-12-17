package main

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
	sdkauth "github.com/router-for-me/CLIProxyAPI/v8/sdk/auth"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/auth"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/usage"
)

type roundTrip func(*http.Request) (*http.Response, error)

func (f roundTrip) RoundTrip(r *http.Request) (*http.Response, error) { return f(r) }

func TestHistoryIsBoundedAndContainsNoRequestSecrets(t *testing.T) {
	h := &requestHistory{started: time.Now(), bindings: func() []safeAccount { return nil }, resolve: func(index, id string) string {
		if id == "known" {
			return "index"
		}
		return index
	}}
	for i := 0; i < historyLimit+20; i++ {
		h.HandleUsage(context.Background(), usage.Record{AuthID: "known", APIKey: "never-key", Source: "never-source", Model: "fixture", Fail: usage.Failure{Body: "never-error"}, ResponseHeaders: http.Header{"Secret": []string{"never-header"}}, Detail: usage.Detail{TotalTokens: 10}})
	}
	h.mu.Lock()
	if len(h.samples) != historyLimit {
		t.Fatal(len(h.samples))
	}
	h.mu.Unlock()
	w := httptest.NewRecorder()
	c, _ := gin.CreateTestContext(w)
	h.serve(c)
	raw := w.Body.String()
	for _, secret := range []string{"never-key", "never-source", "never-error", "never-header"} {
		if strings.Contains(raw, secret) {
			t.Fatal("secret in telemetry")
		}
	}
	var result struct {
		Samples []requestSample `json:"samples"`
	}
	if json.Unmarshal(w.Body.Bytes(), &result) != nil || len(result.Samples) != historyLimit || result.Samples[0].Index != "index" {
		t.Fatal("bad history")
	}
}

func TestCreditsRequireVerifiableProviderGrant(t *testing.T) {
	now := time.Now()
	codex := `{"credits":[{"id":"good","status":"available","reset_type":"codex_rate_limits","expires_at":"2099-01-01T00:00:00Z"},{"id":"expired","status":"available","reset_type":"codex_rate_limits","expires_at":"2000-01-01T00:00:00Z"},{"id":"billing","status":"available","reset_type":"balance","expires_at":"2099-01-01T00:00:00Z"}]}`
	list, known := decodeCredits("codex", []byte(codex), now)
	if !known || len(list) != 1 || list[0].ID != "good" {
		t.Fatal(list, known)
	}
	claude := `{"cedar_ember":{"eligible":true,"grants":[{"id":"weekly","resets_left":2,"usable_now":true,"type":"weekly"},{"id":"paused","resets_left":5,"usable_now":true,"paused":true},{"id":"../bad","resets_left":1,"usable_now":true}]}}`
	list, known = decodeCredits("claude", []byte(claude), now)
	if !known || len(list) != 1 || list[0].Count != 2 {
		t.Fatal(list, known)
	}
	for _, provider := range []string{"claude", "codex"} {
		if _, known = decodeCredits(provider, []byte(`{"balance":500,"credits":500}`), now); known {
			t.Fatal("billing was treated as resets")
		}
	}
	if list, known = decodeCredits("antigravity", []byte(claude), now); known || list != nil {
		t.Fatal("antigravity parsed provider reset grants", list)
	}
}

func TestAntigravitySignInCheckUsesBearerOnly(t *testing.T) {
	a := &auth.Auth{Provider: "antigravity", Metadata: map[string]any{"access_token": "test-only"}}
	h, err := oauthHeaders(a)
	if err != nil || len(h) != 1 || h.Get("Authorization") != "Bearer test-only" {
		t.Fatal(h, err)
	}
	if usageURL(a) != "https://www.googleapis.com/oauth2/v2/userinfo?alt=json" {
		t.Fatal(usageURL(a))
	}
	if r := creditResponse(a, nil, false); r["known"] != false || r["redeemable"] != false {
		t.Fatal(r)
	}
}

func TestClaudeResetAvailability(t *testing.T) {
	for _, test := range []struct {
		input string
		known bool
	}{
		{`{"eligible":false,"grants":[]}`, true},
		{`{"eligible":false,"grants":[{"id":"inactive","resets_left":2,"usable_now":true}]}`, true},
		{`{"eligible":true,"grants":[]}`, true},
		{`{"eligible":true}`, false},
		{`{"eligible":null,"grants":[]}`, false},
		{`{"grants":[]}`, false},
	} {
		list, known := decodeCredits("claude", []byte(`{"cedar_ember":`+test.input+`}`), time.Now())
		if len(list) != 0 || known != test.known {
			t.Errorf("%s: got %d usable grants, known=%v", test.input, len(list), known)
		}
	}
}

func TestSafeTransportRejectsPrivateAndRedirects(t *testing.T) {
	target := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { t.Error("private endpoint reached") }))
	defer target.Close()
	if _, err := safeClient(false).Get(target.URL); err == nil {
		t.Fatal("private endpoint accepted")
	}
	calls := 0
	redirect := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { calls++; http.Redirect(w, r, target.URL, 302) }))
	defer redirect.Close()
	res, err := safeClient(true).Get(redirect.URL)
	if err != nil {
		t.Fatal(err)
	}
	res.Body.Close()
	if res.StatusCode != 302 || calls != 1 {
		t.Fatal("redirect followed")
	}
}

func TestRedeemBindsAccountCreditAndStableRetry(t *testing.T) {
	manager := auth.NewManager(nil, nil, nil)
	a, err := manager.Register(context.Background(), &auth.Auth{ID: "fixture.json", Index: "idx", FileName: "fixture.json", Provider: "codex", Metadata: map[string]any{"access_token": "fixture-token", "account_id": "fixture-account"}})
	if err != nil {
		t.Fatal(err)
	}
	a, _ = manager.GetByID(a.ID)
	requests := []string{}
	f := &featureAPI{manager: manager, http: &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		if r.Header.Get("Authorization") != "Bearer fixture-token" || r.Header.Get("chatgpt-account-id") != "fixture-account" {
			t.Fatal("wrong identity")
		}
		body := `{"credits":[{"id":"credit-a","status":"available","reset_type":"codex_rate_limits","expires_at":"2099-01-01T00:00:00Z"}]}`
		if r.Method == "POST" {
			raw, _ := io.ReadAll(r.Body)
			requests = append(requests, string(raw))
			body = `{"code":"nothing_to_reset"}`
		}
		return &http.Response{StatusCode: 200, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{}}, nil
	})}}
	list, _ := decodeCredits("codex", []byte(`{"credits":[{"id":"credit-a","status":"available","reset_type":"codex_rate_limits","expires_at":"2099-01-01T00:00:00Z"}]}`), time.Now())
	confirm := identity(binding(a), list[0].ID, "1", list[0].Expires)
	call := func(id, credit, confirmation string) int {
		raw, _ := json.Marshal(accountInput{Index: a.Index, Identity: id, Credit: credit, Confirm: confirmation})
		w := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(w)
		c.Request = httptest.NewRequest("POST", "/relay/redeem", strings.NewReader(string(raw)))
		f.redeem(c)
		return w.Code
	}
	if call("stale", "credit-a", confirm) != 409 || call(binding(a), "different", confirm) != 409 || len(requests) != 0 {
		t.Fatal("stale confirmation reached consume")
	}
	for i := 0; i < 2; i++ {
		if code := call(binding(a), "credit-a", confirm); code != 200 {
			t.Fatal(code)
		}
	}
	if len(requests) != 2 || requests[0] != requests[1] || !strings.Contains(requests[0], "redeem_request_id") {
		t.Fatal("retry identity changed")
	}
}

func TestModelSwitchesRejectConflictingOAuthOverrides(t *testing.T) {
	dir := t.TempDir()
	file := filepath.Join(dir, "fixture.json")
	if err := os.WriteFile(file, []byte(`{"type":"claude","excluded_models":["old*"]}`), 0600); err != nil {
		t.Fatal(err)
	}
	raw := []byte(`{"oauth":{"relay-disabled-models":{"claude":{"model":{"excluded":["model"]}}}}}`)
	if checkModelOverrides(modelSwitchProviders(raw), dir, nil) == nil {
		t.Fatal("account override bypassed provider switch")
	}
	if err := os.WriteFile(file, []byte(`{"type":"claude","disabled":true,"excluded_models":["old*"]}`), 0600); err != nil {
		t.Fatal(err)
	}
	if err := checkModelOverrides(modelSwitchProviders(raw), dir, nil); err != nil {
		t.Fatal(err)
	}
}

func TestClaudeResetUsesOnlySelectedOrganization(t *testing.T) {
	manager := auth.NewManager(nil, nil, nil)
	a, err := manager.Register(context.Background(), &auth.Auth{ID: "claude.json", FileName: "claude.json", Provider: "claude", Metadata: map[string]any{"access_token": "fixture-claude", "organization_uuid": "12345678-1234-1234-1234-123456789012"}})
	if err != nil {
		t.Fatal(err)
	}
	a, _ = manager.GetByID(a.ID)
	requests := []string{}
	f := &featureAPI{manager: manager, http: &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		body := `{"cedar_ember":{"eligible":true,"grants":[{"id":"grant","resets_left":2,"usable_now":true,"type":"weekly"}]}}`
		if r.Method == "POST" {
			if r.URL.String() != "https://api.anthropic.com/api/organizations/12345678-1234-1234-1234-123456789012/reset_rate_limits" {
				t.Fatal("wrong organization endpoint")
			}
			raw, _ := io.ReadAll(r.Body)
			requests = append(requests, string(raw))
			body = `{"result":"not_limited"}`
		}
		return &http.Response{StatusCode: 200, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{}}, nil
	})}}
	confirm := identity(binding(a), "grant", "2", "")
	for i := 0; i < 2; i++ {
		data, _ := json.Marshal(accountInput{Index: a.Index, Identity: binding(a), Credit: "grant", Confirm: confirm})
		w := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(w)
		c.Request = httptest.NewRequest("POST", "/relay/redeem", strings.NewReader(string(data)))
		f.redeem(c)
		if w.Code != 200 {
			t.Fatal(w.Code)
		}
	}
	if len(requests) != 2 || requests[0] != requests[1] || !strings.Contains(requests[0], `"program":"cedar_ember"`) {
		t.Fatal("unstable claim")
	}
}

func TestUpdateChecksOnlyValidStableRelease(t *testing.T) {
	for _, tc := range []struct {
		status int
		body   string
		ok     bool
	}{
		{200, `{"tag_name":"v8.1.24","html_url":"https://github.com/router-for-me/CLIProxyAPI/releases/tag/v8.1.24"}`, true},
		{200, `{"tag_name":"v8.1.24","prerelease":true,"html_url":"https://github.com/router-for-me/CLIProxyAPI/releases/tag/v8.1.24"}`, false},
		{200, `{"tag_name":"v8.1.24","html_url":"https://example.com/release"}`, false},
		{503, `{}`, false},
	} {
		f := &featureAPI{http: &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
			if r.URL.String() != "https://api.github.com/repos/router-for-me/CLIProxyAPI/releases/latest" || r.Header.Get("Authorization") != "" {
				t.Fatal("unsafe update request")
			}
			return &http.Response{StatusCode: tc.status, Body: io.NopCloser(strings.NewReader(tc.body)), Header: http.Header{}}, nil
		})}}
		_, err := f.latest(context.Background())
		if (err == nil) != tc.ok {
			t.Fatal(tc, err)
		}
	}
}

func TestResetRetryIdentitySurvivesRuntimeRegistration(t *testing.T) {
	a := &auth.Auth{ID: "fixture.json", Provider: "codex", Metadata: map[string]any{"account_id": "account-a"}, RegistrationEpoch: 1}
	credit := resetCredit{ID: "grant", Count: 2}
	before := resetRequestID(a, credit)
	a.RegistrationEpoch = 20
	if resetRequestID(a, credit) != before {
		t.Fatal("runtime registration changed retry id")
	}
	a.Metadata["account_id"] = "account-b"
	if resetRequestID(a, credit) == before {
		t.Fatal("different account shared retry id")
	}
}

func TestHubOnlyAllowsProviderUsageReads(t *testing.T) {
	m := auth.NewManager(nil, nil, nil)
	a, err := m.Register(context.Background(), &auth.Auth{ID: "demo.json", FileName: "demo.json", Provider: "codex", Metadata: map[string]any{"access_token": "test-only", "account_id": "sample"}})
	if err != nil {
		t.Fatal(err)
	}
	a, _ = m.GetByID(a.ID)
	calls := 0
	f := featureAPI{manager: m, http: &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		calls++
		if r.Header.Get("Authorization") != "Bearer test-only" || r.Header.Get("Chatgpt-Account-Id") != "sample" || r.Header.Get("Cookie") != "" || r.Method != "GET" || r.URL.String() != usageURL(a) {
			t.Fatal("unexpected hub request")
		}
		return &http.Response{StatusCode: 200, Body: io.NopCloser(strings.NewReader(`{"rate_limit":{}}`))}, nil
	})}}
	for _, tc := range []struct {
		method, target string
		status         int
	}{
		{"GET", usageURL(a), 200}, {"POST", codexCreditsURL + "/consume", 404}, {"GET", "https://api.anthropic.com/api/oauth/usage", 404}, {"GET", usageURL(a) + "?q=1", 404}, {"GET", "http://127.0.0.1", 404},
	} {
		body, _ := json.Marshal(gin.H{"method": tc.method, "auth_index": a.Index, "url": tc.target, "header": gin.H{"Authorization": "Bearer $TOKEN$", "Cookie": "ignored"}})
		w := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(w)
		c.Request = httptest.NewRequest("POST", hubCall, strings.NewReader(string(body)))
		f.hubLookup(c)
		if w.Code != tc.status || (tc.status == 200 && !strings.Contains(w.Body.String(), "rate_limit")) {
			t.Fatal(tc, w.Code)
		}
	}
	if calls != 1 {
		t.Fatal(calls)
	}
}

func TestClientFamilyDoesNotEchoRequestData(t *testing.T) {
	for agent, want := range map[string]string{
		"claude-cli/1.0 private": "Claude Code",
		"codex_cli_rs/2.0":       "Codex",
		"private-codex/secret":   "Responses",
		"unrecognized":           "Responses",
	} {
		r := httptest.NewRequest("POST", "/v1/responses", nil)
		r.Header.Set("User-Agent", agent)
		if clientFamily(r) != want {
			t.Errorf("expected %s", want)
		}
	}
	if clientFamily(httptest.NewRequest("POST", "/other", nil)) != "Unknown" {
		t.Fatal("unknown path")
	}
}

func TestSwitchRulesRestoreCredentialOverridesAndRejectDrift(t *testing.T) {
	metadata := map[string]any{
		"excluded_models":      []string{"old-*", "private", "target"},
		"relay_model_switches": accountSwitches{Base: []string{"old-*", "private"}, Off: []string{"target"}},
	}
	global := []string{"other-*"}
	s, ok := switchesFor(metadata, global)
	if !ok {
		t.Fatal("valid credential rules rejected")
	}
	s.Off = nil
	if got := strings.Join(s.rules(global), ","); got != "old-*,private" {
		t.Fatal(got)
	}
	metadata["excluded_models"] = []string{"new-*", "target"}
	if _, ok := switchesFor(metadata, global); ok {
		t.Fatal("accepted changed exclusions")
	}
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "a.json"), []byte(`{"type":"claude","excluded_models":["target"],"relay_model_switches":{"off":["target"]}}`), 0600); err != nil {
		t.Fatal(err)
	}
	if checkModelOverrides(nil, dir, map[string][]string{"claude": global}) == nil {
		t.Fatal("silently bypassed changed inherited rules")
	}
}

func TestAntigravityProbeReadsQuotaWithCachedAICodeToken(t *testing.T) {
	const quota = `{"quotaSummary":{"groups":[{"displayName":"Gemini Models","buckets":[{"bucketId":"gemini-weekly","refreshWindowLabel":"weekly","remainingFraction":1,"resetTime":"2026-12-24T18:38:00Z"}]}]}}`
	manager := auth.NewManager(nil, nil, nil)
	register := func(id string, metadata map[string]any) *auth.Auth {
		a, err := manager.Register(context.Background(), &auth.Auth{ID: id, FileName: id, Provider: "antigravity", Metadata: metadata})
		if err != nil {
			t.Fatal(err)
		}
		a, _ = manager.GetByID(a.ID)
		return a
	}
	fresh := register("fresh.json", map[string]any{"access_token": "access-fresh", "refresh_token": "refresh-fresh"})
	revoked := register("revoked.json", map[string]any{"access_token": "access-revoked", "refresh_token": "refresh-revoked"})
	legacy := register("legacy.json", map[string]any{"access_token": "access-legacy", "refresh_token": "refresh-legacy"})
	bare := register("bare.json", map[string]any{"access_token": "access-bare"})
	calls := map[string]int{}
	reply := func(status int, body string) (*http.Response, error) {
		return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{}}, nil
	}
	f := &featureAPI{manager: manager, http: &http.Client{Transport: roundTrip(func(r *http.Request) (*http.Response, error) {
		switch r.URL.String() {
		case googleTokenURL:
			if r.Method != http.MethodPost || r.Header.Get("Content-Type") != "application/x-www-form-urlencoded" || r.ParseForm() != nil {
				t.Fatal("bad token request")
			}
			if r.PostForm.Get("client_id") != antigravityClientID || r.PostForm.Get("grant_type") != "refresh_token" || r.PostForm.Get("scope") != aicodeScope {
				t.Fatal("bad token form", r.PostForm)
			}
			refresh := r.PostForm.Get("refresh_token")
			calls["token:"+refresh]++
			switch refresh {
			case "refresh-fresh":
				return reply(200, `{"access_token":"aicode-fresh","expires_in":3599,"scope":"`+aicodeScope+`"}`)
			case "refresh-revoked":
				return reply(400, `{"error":"invalid_grant"}`)
			}
			return reply(200, `{"access_token":"wide","expires_in":3599,"scope":"https://www.googleapis.com/auth/cloud-platform"}`)
		case aicodeQuotaURL:
			calls["quota"]++
			if r.Header.Get("Authorization") != "Bearer aicode-fresh" || r.Header.Get("User-Agent") != sdkauth.AntigravityUserAgent() {
				t.Fatal("bad quota request", r.Header)
			}
			return reply(200, quota)
		case usageURL(fresh):
			calls["userinfo:"+r.Header.Get("Authorization")]++
			return reply(200, `{"email":"user@example.com"}`)
		}
		t.Fatal("unexpected request", r.URL)
		return nil, nil
	})}}
	probe := func(a *auth.Auth) (float64, string) {
		raw, _ := json.Marshal(accountInput{Index: a.Index})
		w := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(w)
		c.Request = httptest.NewRequest("POST", "/relay/probe", strings.NewReader(string(raw)))
		f.probe(c)
		var out struct {
			Status float64         `json:"status_code"`
			Body   json.RawMessage `json:"body"`
		}
		if w.Code != 200 || json.Unmarshal(w.Body.Bytes(), &out) != nil {
			t.Fatal(w.Code, w.Body.String())
		}
		return out.Status, string(out.Body)
	}
	for range 2 {
		if status, body := probe(fresh); status != 200 || body != quota {
			t.Fatal(status, body)
		}
	}
	if calls["token:refresh-fresh"] != 1 || calls["quota"] != 2 {
		t.Fatal("aicode token not reused", calls)
	}
	if status, _ := probe(revoked); status != 401 || calls["userinfo:Bearer access-revoked"] != 0 {
		t.Fatal("revoked grant was not a sign-in failure", status, calls)
	}
	for _, a := range []*auth.Auth{legacy, bare} {
		if status, body := probe(a); status != 200 || !strings.Contains(body, "user@example.com") {
			t.Fatal(a.ID, status, body)
		}
	}
	if calls["userinfo:Bearer access-legacy"] != 1 || calls["userinfo:Bearer access-bare"] != 1 || calls["quota"] != 2 {
		t.Fatal("fallback did not check sign-in", calls)
	}
}
