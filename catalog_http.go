package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"time"
)

type catalogAPI struct {
	base, management, client string
	http                     *http.Client
}

func (a catalogAPI) request(ctx context.Context, method, path, key string, body []byte) (int, []byte, error) {
	req, err := http.NewRequestWithContext(ctx, method, a.base+path, bytes.NewReader(body))
	if err != nil {
		return 0, nil, err
	}
	req.Header.Set("Authorization", "Bearer "+key)
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	if path == "/v1/messages" {
		req.Header.Set("Anthropic-Version", "2023-06-01")
	}
	return boundedResponse(a.http, req)
}

func boundedResponse(client *http.Client, req *http.Request) (int, []byte, error) {
	resp, err := client.Do(req)
	if err != nil {
		return 0, nil, err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxCatalogBytes+1))
	if len(data) > maxCatalogBytes {
		return resp.StatusCode, nil, errors.New("catalog size limit exceeded")
	}
	return resp.StatusCode, data, err
}

func (a catalogAPI) accounts(ctx context.Context) (map[string]bool, error) {
	var body struct {
		Files []struct {
			Provider, Status string
			Disabled         bool
		}
	}
	code, data, err := a.request(ctx, "GET", "/v0/management/auth-files", a.management, nil)
	if err != nil || code != 200 || json.Unmarshal(data, &body) != nil || body.Files == nil {
		return nil, errors.New("cannot read active accounts")
	}
	active := map[string]bool{}
	for _, f := range body.Files {
		if !f.Disabled && f.Status != "disabled" {
			active[strings.ToLower(f.Provider)] = true
		}
	}
	return active, nil
}

func (a catalogAPI) served(ctx context.Context) (map[string]bool, error) {
	var body struct{ Data []struct{ ID string } }
	code, data, err := a.request(ctx, "GET", "/v1/models", a.client, nil)
	if err != nil || code != 200 || json.Unmarshal(data, &body) != nil || body.Data == nil {
		return nil, errors.New("cannot read served models")
	}
	ids := map[string]bool{}
	for _, m := range body.Data {
		ids[m.ID] = true
	}
	return ids, nil
}

func (a catalogAPI) refresh(ctx context.Context) ([]string, error) {
	var body struct {
		Catalogs map[string]struct {
			Error   string
			Skipped bool
		}
	}
	code, data, err := a.request(ctx, "POST", "/v8/management/models/refresh", a.management, nil)
	if err != nil || json.Unmarshal(data, &body) != nil {
		return nil, errors.New("core refresh unavailable")
	}
	var failed []string
	for _, spec := range catalogSources {
		status, ok := body.Catalogs[spec.refreshKey]
		if !ok || status.Skipped {
			return nil, errors.New("core did not refresh local catalogs")
		}
		if status.Error != "" {
			failed = append(failed, spec.name)
		}
	}
	if len(failed) > 0 {
		return failed, errors.New("core rejected " + strings.Join(failed, ", "))
	}
	if code != 200 {
		return nil, fmt.Errorf("core refresh HTTP %d", code)
	}
	return nil, nil
}

func (a catalogAPI) smoke(ctx context.Context, ref modelRef) (smokeResult, string) {
	path := "/v1/chat/completions"
	payload := map[string]any{"model": ref.ID, "max_tokens": 1, "messages": []map[string]string{{"role": "user", "content": "Hi"}}}
	switch providerFor(ref.Section) {
	case "claude":
		path = "/v1/messages"
	case "codex":
		path = "/v1/responses"
		payload = map[string]any{"model": ref.ID, "input": "Hi", "max_output_tokens": 16}
	}
	raw, _ := json.Marshal(payload)
	code, data, err := a.request(ctx, "POST", path, a.client, raw)
	result := smokeResult{modelRef: ref, Code: code, Status: smokeDeferred}
	text := strings.ToLower(string(data))
	switch {
	case err != nil, code >= 500, code == 429, code == 408:
	case code >= 200 && code < 300:
		result.Status = smokeOK
	case strings.Contains(text, "quota"), strings.Contains(text, "timeout"), strings.Contains(text, "rate limit"):
	case code == 400 || code == 404:
		result.Status = smokeFailure
		if (strings.Contains(text, "model") || strings.Contains(text, "provider")) &&
			(strings.Contains(text, "unknown") || strings.Contains(text, "unsupported") || strings.Contains(text, "not supported") || strings.Contains(text, "not found") || strings.Contains(text, "does not exist")) {
			return result, unsupportedModel
		}
		return result, fmt.Sprintf("HTTP %d", code)
	}
	return result, ""
}

func (s *catalogSync) fetch(ctx context.Context, spec catalogSpec) (*catalog, string, error) {
	var invalid error
	for _, url := range spec.urls {
		req, err := http.NewRequestWithContext(ctx, "GET", url, nil)
		if err != nil {
			return nil, "", err
		}
		code, data, err := boundedResponse(s.upstream, req)
		if err != nil || code != 200 {
			continue
		}
		c, err := parseCatalog(spec.name, data)
		if err == nil {
			return c, url, nil
		}
		invalid = err
	}
	if invalid != nil {
		return nil, "", invalid
	}
	return nil, "", errFetch
}

var errFetch = errors.New("no upstream available")

func (s *catalogSync) checkRelease(ctx context.Context, state *syncState) {
	if time.Since(state.Core.LatestCheckedAt) < 6*time.Hour {
		return
	}
	state.Core.LatestCheckedAt = time.Now().UTC()
	if release, err := (&featureAPI{http: s.upstream}).latest(ctx); err == nil {
		state.Core.Latest = release.Latest
	}
}
