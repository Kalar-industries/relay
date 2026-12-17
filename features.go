package main

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"

	"github.com/gin-gonic/gin"
	sdkauth "github.com/router-for-me/CLIProxyAPI/v8/sdk/auth"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/auth"
)

const responseLimit = 2 << 20

type featureAPI struct {
	engine    *gin.Engine
	manager   *auth.Manager
	http      *http.Client
	snap      *snapshot
	accountMu sync.Mutex
	aicodeMu  sync.Mutex
	aicode    map[string]aicodeToken
}

type aicodeToken struct {
	value   string
	expires time.Time
}

type accountInput struct {
	Index    string   `json:"auth_index"`
	Identity string   `json:"identity"`
	Action   string   `json:"action"`
	Label    string   `json:"label"`
	Disabled bool     `json:"disabled"`
	Confirm  string   `json:"confirm"`
	Model    string   `json:"model"`
	Enabled  *bool    `json:"enabled"`
	Credit   string   `json:"credit"`
	Models   []string `json:"models"`
}

func installFeatures(engine *gin.Engine, snap *snapshot, manager *auth.Manager, history *requestHistory) {
	f := &featureAPI{engine: engine, manager: manager, http: safeClient(false), snap: snap}
	snap.hub = f.hubLookup
	history.resolve = func(index, id string) string {
		for _, a := range manager.List() {
			if index != "" && a.Index == index || index == "" && id != "" && a.ID == id {
				return a.Index
			}
		}
		return ""
	}
	history.bindings = func() []safeAccount {
		now := time.Now()
		out := make([]safeAccount, 0)
		for _, a := range manager.List() {
			item := safeAccount{Index: a.Index, Identity: binding(a), Provider: a.Provider, Disabled: a.Disabled, ConfigIndex: -1, KeyIndex: -1}
			if a.FileName != "" {
				item.Name = filepath.Base(a.FileName)
			} else {
				index, err := strconv.Atoi(a.Attributes["config_index"])
				if err != nil || index < 0 || a.Attributes["api_key"] == "" {
					continue
				}
				item.ConfigIndex = index
				if a.Provider == "claude" && (index >= len(snap.cfg.ClaudeKey) || snap.cfg.ClaudeKey[index].APIKey != a.Attributes["api_key"]) {
					continue
				}
				if a.Attributes["compat_name"] != "" {
					item.Provider = "openai-compatibility"
					i := item.ConfigIndex
					if i >= 0 && i < len(snap.cfg.OpenAICompatibility) {
						for j, k := range snap.cfg.OpenAICompatibility[i].APIKeyEntries {
							if k.APIKey == a.Attributes["api_key"] {
								item.KeyIndex = j
								break
							}
						}
					}
				}
			}
			models := cliproxy.GlobalModelRegistry().GetModelsForClient(a.ID)
			sources := sourceModels(a, models)
			if a.FileName != "" {
				item.ModelAccess, _ = f.modelAccess(a, sources)
			} else if a.Provider == "claude" {
				item.SourceModels = sources
			}
			for _, model := range models {
				item.Models = append(item.Models, model.ID)
			}
			item.Cooldowns = auth.CooldownSnapshotForAuth(a, now)
			for i := range item.Cooldowns {
				item.Cooldowns[i].ModelKey = safeModel(item.Cooldowns[i].ModelKey)
			}
			out = append(out, item)
		}
		return out
	}

	engine.GET("/relay/requests", func(c *gin.Context) { history.serve(c) })
	engine.GET("/relay/version", func(c *gin.Context) { c.JSON(200, gin.H{"sdk_version": sdkVersion()}) })
	engine.GET("/relay/update", f.update)
	engine.POST("/relay/probe", f.probe)
	engine.POST("/relay/account", f.account)
	engine.POST("/relay/credits", f.credits)
	engine.POST("/relay/redeem", f.redeem)
}

func safeClient(local bool) *http.Client {
	transport := &http.Transport{Proxy: nil, TLSHandshakeTimeout: 5 * time.Second, ResponseHeaderTimeout: 15 * time.Second}
	transport.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
		host, port, err := net.SplitHostPort(address)
		if err != nil {
			return nil, err
		}
		ips, err := net.DefaultResolver.LookupIPAddr(ctx, host)
		if err != nil {
			return nil, err
		}
		if len(ips) == 0 {
			return nil, errors.New("no address")
		}
		for _, ip := range ips {
			addr, _ := netip.AddrFromSlice(ip.IP)
			reserved := false
			for _, prefix := range blockedNetworks {
				if prefix.Contains(addr.Unmap()) {
					reserved = true
					break
				}
			}
			if reserved || ip.Zone != "" || !ip.IP.IsGlobalUnicast() || ip.IP.IsPrivate() || ip.IP.IsLoopback() || ip.IP.IsLinkLocalUnicast() {
				if !local || !ip.IP.IsLoopback() {
					return nil, errors.New("address blocked")
				}
			}
		}
		return (&net.Dialer{Timeout: 5 * time.Second}).DialContext(ctx, network, net.JoinHostPort(ips[0].IP.String(), port))
	}
	return &http.Client{Transport: transport, Timeout: 20 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
}

func (f *featureAPI) request(ctx context.Context, client *http.Client, method, target string, headers http.Header, body any) (int, json.RawMessage, error) {
	var data []byte
	var err error
	if body != nil {
		data, err = json.Marshal(body)
		if err != nil {
			return 0, nil, err
		}
	}
	req, err := http.NewRequestWithContext(ctx, method, target, bytes.NewReader(data))
	if err != nil {
		return 0, nil, err
	}
	req.Header = headers.Clone()
	req.Header.Set("Accept", "application/json")
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	res, err := client.Do(req)
	if err != nil {
		return 0, nil, errors.New("provider request failed")
	}
	defer res.Body.Close()
	raw, err := io.ReadAll(io.LimitReader(res.Body, responseLimit+1))
	if err != nil || len(raw) > responseLimit {
		return res.StatusCode, nil, errors.New("invalid provider response")
	}
	if res.StatusCode < 200 || res.StatusCode >= 300 {
		return res.StatusCode, nil, nil
	}
	if !json.Valid(raw) {
		return res.StatusCode, nil, errors.New("invalid provider response")
	}
	return res.StatusCode, raw, nil
}

func binding(a *auth.Auth) string {
	return identity(a.ID, a.Index, meta(a, "account_id"), meta(a, "organization_uuid"), strconv.FormatUint(a.RegistrationEpoch, 10))
}
func meta(a *auth.Auth, key string) string { s, _ := a.Metadata[key].(string); return s }
func (f *featureAPI) selected(c *gin.Context, disabled bool) (*auth.Auth, accountInput, bool) {
	var in accountInput
	dec := json.NewDecoder(io.LimitReader(c.Request.Body, 8193))
	dec.DisallowUnknownFields()
	if c.Request.ContentLength > 8192 || dec.Decode(&in) != nil || in.Index == "" || dec.Decode(&struct{}{}) != io.EOF {
		c.AbortWithStatus(400)
		return nil, in, false
	}
	for _, a := range f.manager.List() {
		if a.Index == in.Index {
			if a.Disabled && !disabled || in.Identity != "" && in.Identity != binding(a) {
				c.AbortWithStatus(409)
				return nil, in, false
			}
			return a, in, true
		}
	}
	c.AbortWithStatus(404)
	return nil, in, false
}
func oauthHeaders(a *auth.Auth) (http.Header, error) {
	token := meta(a, "access_token")
	if token == "" {
		return nil, errors.New("sign in again")
	}
	h := http.Header{"Authorization": []string{"Bearer " + token}}
	switch a.Provider {
	case "claude":
		h.Set("anthropic-beta", "oauth-2025-04-20")
	case "codex":
		account := meta(a, "account_id")
		if account == "" {
			return nil, errors.New("account identity unavailable")
		}
		h.Set("chatgpt-account-id", account)
	case "antigravity":
	default:
		return nil, errors.New("unsupported account")
	}
	return h, nil
}
func usageURL(a *auth.Auth) string {
	switch a.Provider {
	case "claude":
		return "https://api.anthropic.com/api/oauth/usage?cedar_ember=1&skip_spend=1"
	case "antigravity":
		return "https://www.googleapis.com/oauth2/v2/userinfo?alt=json"
	}
	return "https://chatgpt.com/backend-api/wham/usage"
}

const (
	antigravityClientID     = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com"
	antigravityClientSecret = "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"
	googleTokenURL          = "https://oauth2.googleapis.com/token"
	aicodeScope             = "https://www.googleapis.com/auth/aicode"
	aicodeQuotaURL          = sdkauth.AntigravityAICodeBaseURL + sdkauth.AntigravityAICodeFetchQuotaStatusPath
)

func (f *featureAPI) aicodeToken(ctx context.Context, a *auth.Auth, refresh string) (token, key string, rejected bool) {
	sum := sha256.Sum256([]byte(refresh))
	key = a.Index + ":" + hex.EncodeToString(sum[:])
	f.aicodeMu.Lock()
	cached, ok := f.aicode[key]
	f.aicodeMu.Unlock()
	if ok && time.Now().Before(cached.expires) {
		return cached.value, key, false
	}
	form := url.Values{"client_id": {antigravityClientID}, "client_secret": {antigravityClientSecret}, "refresh_token": {refresh}, "grant_type": {"refresh_token"}, "scope": {aicodeScope}}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, googleTokenURL, strings.NewReader(form.Encode()))
	if err != nil {
		return "", key, false
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	req.Header.Set("User-Agent", sdkauth.AntigravityUserAgent())
	res, err := f.http.Do(req)
	if err != nil {
		return "", key, false
	}
	defer res.Body.Close()
	var body struct {
		AccessToken string `json:"access_token"`
		ExpiresIn   int64  `json:"expires_in"`
		Scope       string `json:"scope"`
		Error       string `json:"error"`
	}
	_ = json.NewDecoder(io.LimitReader(res.Body, responseLimit)).Decode(&body)
	if res.StatusCode == http.StatusUnauthorized || res.StatusCode == http.StatusForbidden || res.StatusCode == http.StatusBadRequest && body.Error == "invalid_grant" {
		return "", key, true
	}
	if res.StatusCode != http.StatusOK || body.AccessToken == "" || body.Scope != aicodeScope {
		return "", key, false
	}
	if body.ExpiresIn > 60 {
		f.aicodeMu.Lock()
		if f.aicode == nil {
			f.aicode = map[string]aicodeToken{}
		}
		f.aicode[key] = aicodeToken{body.AccessToken, time.Now().Add(time.Duration(body.ExpiresIn-60) * time.Second)}
		f.aicodeMu.Unlock()
	}
	return body.AccessToken, key, false
}

func (f *featureAPI) antigravityQuota(ctx context.Context, a *auth.Auth) (int, json.RawMessage, bool) {
	refresh := meta(a, "refresh_token")
	if refresh == "" {
		return 0, nil, false
	}
	token, key, rejected := f.aicodeToken(ctx, a, refresh)
	if rejected {
		return http.StatusUnauthorized, json.RawMessage(`{}`), true
	}
	if token == "" {
		return 0, nil, false
	}
	h := http.Header{"Authorization": {"Bearer " + token}, "User-Agent": {sdkauth.AntigravityUserAgent()}}
	status, raw, err := f.request(ctx, f.http, http.MethodGet, aicodeQuotaURL, h, nil)
	if err == nil && status == http.StatusOK {
		return status, raw, true
	}
	if status == http.StatusUnauthorized {
		f.aicodeMu.Lock()
		delete(f.aicode, key)
		f.aicodeMu.Unlock()
	}
	return 0, nil, false
}

func (f *featureAPI) probe(c *gin.Context) {
	a, _, ok := f.selected(c, false)
	if !ok {
		return
	}
	if a.Provider == "antigravity" {
		if status, raw, ok := f.antigravityQuota(c.Request.Context(), a); ok {
			result := gin.H{"status_code": status, "body": raw, "identity": binding(a)}
			if status == http.StatusOK {
				result["resets"] = creditResponse(a, nil, false)
			}
			c.JSON(200, result)
			return
		}
	}
	h, err := oauthHeaders(a)
	target := usageURL(a)
	client := f.http
	apiKey := a.Attributes["api_key"]
	if apiKey != "" {
		base := a.Attributes["base_url"]
		if base == "" && a.Provider == "claude" {
			base = "https://api.anthropic.com"
		}
		u, e := url.Parse(base)
		if e != nil || u.Hostname() == "" || u.User != nil || u.RawQuery != "" || u.Fragment != "" {
			c.AbortWithStatus(400)
			return
		}
		local := u.Hostname() == "localhost" || net.ParseIP(u.Hostname()).IsLoopback()
		if u.Scheme != "https" && !(local && u.Scheme == "http") {
			c.AbortWithStatus(400)
			return
		}
		client = safeClient(local)
		target = strings.TrimRight(base, "/") + "/models"
		h = http.Header{"Authorization": []string{"Bearer " + apiKey}}
		if a.Provider == "claude" {
			h = http.Header{"x-api-key": []string{apiKey}, "anthropic-version": []string{"2023-06-01"}}
			target = strings.TrimRight(base, "/") + "/v1/models"
		}
		err = nil
	}
	if err != nil {
		c.JSON(200, gin.H{"status_code": 0, "identity": binding(a), "reason": "no_usage_access"})
		return
	}
	status, raw, err := f.request(c.Request.Context(), client, "GET", target, h, nil)
	if err != nil {
		c.JSON(200, gin.H{"status_code": 0, "identity": binding(a)})
		return
	}
	if apiKey != "" {
		raw = json.RawMessage(`{}`)
	}
	if raw == nil {
		raw = json.RawMessage(`{}`)
	}
	result := gin.H{"status_code": status, "body": raw, "identity": binding(a)}
	if apiKey == "" && status == http.StatusOK {
		var credits []resetCredit
		var known bool
		switch a.Provider {
		case "claude":
			credits, known = accountCredits(a, raw)
		case "codex":
			credits, known = f.readCredits(c, a)
		}
		result["resets"] = creditResponse(a, credits, known)
	}
	c.JSON(200, result)
}

func (f *featureAPI) account(c *gin.Context) {
	f.accountMu.Lock()
	defer f.accountMu.Unlock()
	a, in, ok := f.selected(c, true)
	if !ok {
		return
	}
	if in.Action == "clear-local" {
		if in.Identity == "" || in.Confirm != "clear-local:"+a.Index {
			c.AbortWithStatus(http.StatusBadRequest)
			return
		}
		current, found := f.manager.GetByID(a.ID)
		if !found || binding(current) != in.Identity || len(auth.CooldownSnapshotForAuth(current, time.Now())) == 0 {
			c.AbortWithStatus(http.StatusConflict)
			return
		}
		updated, _, err := f.manager.ResetQuota(c.Request.Context(), a.ID)
		if err != nil {
			c.AbortWithStatus(http.StatusInternalServerError)
			return
		}
		if updated == nil || binding(updated) != in.Identity {
			c.AbortWithStatus(http.StatusConflict)
			return
		}
		c.JSON(http.StatusOK, gin.H{"ok": true})
		return
	}
	if a.FileName == "" || a.Attributes["api_key"] != "" || in.Identity == "" {
		c.AbortWithStatus(400)
		return
	}
	name := filepath.Base(a.FileName)
	if name == "." || name == "/" {
		c.AbortWithStatus(400)
		return
	}
	var method, path string
	var body any
	switch in.Action {
	case "model", "models":
		targets := []string{in.Model}
		if in.Action == "models" {
			targets = in.Models
		}
		if in.Action == "model" && in.Models != nil || in.Action == "models" && in.Model != "" || !exactModels(targets) || in.Enabled == nil || in.Label != "" || in.Confirm != "" || in.Disabled || in.Credit != "" {
			c.AbortWithStatus(400)
			return
		}
		method, path = "PATCH", "/v0/management/auth-files/fields"
		body, ok = f.changeModels(a, in, targets)
		if !ok {
			c.AbortWithStatus(409)
			return
		}
	case "label":
		if len(in.Label) > 128 || strings.ContainsFunc(in.Label, unicode.IsControl) {
			c.AbortWithStatus(400)
			return
		}
		method, path, body = "PATCH", "/v0/management/auth-files/fields", gin.H{"name": name, "auth_index": a.Index, "label": in.Label}
	case "enabled":
		_, rulesValid := switchesFor(a.Metadata, f.snap.cfg.OAuthExcludedModels[a.Provider])
		if !in.Disabled && (!rulesValid || f.snap.switched[a.Provider] && strings.TrimSpace(a.Attributes["excluded_models"]) != "") {
			c.JSON(409, gin.H{"error": "Account model exclusions conflict with provider switches"})
			return
		}
		method, path, body = "PATCH", "/v0/management/auth-files/status", gin.H{"name": name, "auth_index": a.Index, "disabled": in.Disabled}
	case "delete":
		if in.Confirm != name {
			c.AbortWithStatus(400)
			return
		}
		method, path = "DELETE", "/v0/management/auth-files?name="+url.QueryEscape(name)+"&auth_index="+url.QueryEscape(a.Index)
	default:
		c.AbortWithStatus(400)
		return
	}
	raw, _ := json.Marshal(body)
	r := httptest.NewRequest(method, path, bytes.NewReader(raw)).WithContext(internal(c.Request.Context(), route{method, strings.Split(path, "?")[0]}))
	r.Header = c.Request.Header.Clone()
	r.RemoteAddr = "127.0.0.1:1"
	w := httptest.NewRecorder()
	f.engine.ServeHTTP(w, r)
	c.JSON(w.Code, gin.H{"ok": w.Code >= 200 && w.Code < 300})
}

type releaseInfo struct {
	Installed string `json:"installed"`
	Latest    string `json:"latest"`
	URL       string `json:"url"`
}

func (f *featureAPI) update(c *gin.Context) {
	result, err := f.latest(c.Request.Context())
	if err != nil {
		c.JSON(502, gin.H{"error": "Stable release check failed"})
		return
	}
	c.JSON(200, result)
}

func (f *featureAPI) latest(ctx context.Context) (releaseInfo, error) {
	status, raw, err := f.request(ctx, f.http, "GET", "https://api.github.com/repos/router-for-me/CLIProxyAPI/releases/latest", http.Header{"User-Agent": []string{"Relay-update-check"}}, nil)
	var release struct {
		Tag   string `json:"tag_name"`
		URL   string `json:"html_url"`
		Draft bool   `json:"draft"`
		Pre   bool   `json:"prerelease"`
	}
	if err != nil || status != 200 || json.Unmarshal(raw, &release) != nil || release.Draft || release.Pre || !strings.HasPrefix(release.URL, "https://github.com/router-for-me/CLIProxyAPI/releases/tag/") || !stableTag.MatchString(release.Tag) {
		return releaseInfo{}, errors.New("stable release check failed")
	}
	return releaseInfo{sdkVersion(), release.Tag, release.URL}, nil
}

type safeAccount struct {
	ModelAccess  []modelAccess       `json:"model_access,omitempty"`
	SourceModels []string            `json:"source_models,omitempty"`
	Cooldowns    []auth.CooldownView `json:"cooldowns"`
	Models       []string            `json:"models"`
	Index        string              `json:"auth_index"`
	Identity     string              `json:"identity"`
	Name         string              `json:"name"`
	Provider     string              `json:"provider"`
	Disabled     bool                `json:"disabled"`
	ConfigIndex  int                 `json:"config_index"`
	KeyIndex     int                 `json:"key_index"`
}

var blockedNetworks = []netip.Prefix{
	netip.MustParsePrefix("0.0.0.0/8"), netip.MustParsePrefix("100.64.0.0/10"), netip.MustParsePrefix("192.0.0.0/24"), netip.MustParsePrefix("192.0.2.0/24"), netip.MustParsePrefix("198.18.0.0/15"), netip.MustParsePrefix("198.51.100.0/24"), netip.MustParsePrefix("203.0.113.0/24"), netip.MustParsePrefix("240.0.0.0/4"), netip.MustParsePrefix("2001:db8::/32"), netip.MustParsePrefix("64:ff9b::/96"), netip.MustParsePrefix("64:ff9b:1::/48"), netip.MustParsePrefix("2002::/16"),
}

var stableTag = regexp.MustCompile(`^v[0-9]+\.[0-9]+\.[0-9]+$`)
