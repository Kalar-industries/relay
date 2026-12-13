package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"runtime/debug"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/usage"
)

const historyLimit = 4096
const historyAge = time.Hour

type requestSample struct {
	Client string    `json:"client"`
	Index  string    `json:"auth_index"`
	At     time.Time `json:"at"`
	Failed bool      `json:"failed"`
	Tokens int64     `json:"tokens"`
	Model  string    `json:"model"`
}

type requestHistory struct {
	mu       sync.Mutex
	clients  map[string]string
	traces   [historyLimit]string
	cursor   int
	started  time.Time
	samples  []requestSample
	resolve  func(string, string) string
	bindings func() []safeAccount
}

func clientFamily(r *http.Request) string {
	agent, _, _ := strings.Cut(r.UserAgent(), "/")
	switch strings.ToLower(agent) {
	case "codex_cli_rs", "codex-cli", "codex_vscode":
		return "Codex"
	case "claude-cli", "claude-code":
		return "Claude Code"
	case "opencode":
		return "OpenCode"
	case "curl":
		return "curl"
	}
	switch r.URL.Path {
	case "/v1/chat/completions":
		return "Chat Completions"
	case "/v1/messages", "/v1/messages/count_tokens":
		return "Messages"
	case "/v1/responses":
		return "Responses"
	}
	return "Unknown"
}

// Usage callbacks run after Gin may have recycled the request. Join on the
// SDK-generated trace ID and retain only a fixed family label.
func (h *requestHistory) captureClient(c *gin.Context) {
	id := c.GetString("__request_id__")
	if id == "" || policy[route{c.Request.Method, c.Request.URL.Path}] != clientAccess {
		return
	}
	family := clientFamily(c.Request)
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.clients == nil {
		h.clients = make(map[string]string)
	}
	delete(h.clients, h.traces[h.cursor])
	h.traces[h.cursor] = id
	h.cursor = (h.cursor + 1) % len(h.traces)
	h.clients[id] = family
}

func (h *requestHistory) HandleUsage(_ context.Context, r usage.Record) {
	index := r.AuthIndex
	if h.resolve != nil {
		index = h.resolve(r.AuthIndex, r.AuthID)
	}
	if index == "" {
		return
	}
	at := time.Now()
	tokens := max(r.Detail.TotalTokens, 0)
	h.mu.Lock()
	defer h.mu.Unlock()
	if len(h.samples) >= historyLimit {
		copy(h.samples, h.samples[1:])
		h.samples = h.samples[:historyLimit-1]
	}
	client := h.clients[r.TraceID]
	if client == "" {
		client = "Unknown"
	}
	h.samples = append(h.samples, requestSample{Client: client, Index: index, At: at, Failed: r.Failed, Tokens: tokens, Model: safeModel(r.Model)})
}

func (h *requestHistory) serve(c *gin.Context) {
	now := time.Now()
	h.mu.Lock()
	samples := make([]requestSample, 0, len(h.samples))
	for _, s := range h.samples {
		if !s.At.Before(now.Add(-historyAge)) && !s.At.After(now) {
			samples = append(samples, s)
		}
	}
	h.mu.Unlock()
	sort.SliceStable(samples, func(i, j int) bool { return samples[i].At.Before(samples[j].At) })
	c.JSON(http.StatusOK, gin.H{"since": maxTime(h.started, now.Add(-historyAge)), "until": now, "limit": historyLimit, "samples": samples, "accounts": h.bindings()})
}

func maxTime(a, b time.Time) time.Time {
	if a.After(b) {
		return a
	}
	return b
}

func sdkVersion() string {
	info, ok := debug.ReadBuildInfo()
	if !ok {
		return "unknown"
	}
	for _, dep := range info.Deps {
		if dep.Path == "github.com/router-for-me/CLIProxyAPI/v8" {
			if dep.Replace != nil {
				return dep.Version + " (replaced; update comparison unavailable)"
			}
			return dep.Version
		}
	}
	return "unknown"
}

func identity(parts ...string) string {
	h := sha256.New()
	for _, s := range parts {
		h.Write([]byte(s))
		h.Write([]byte{0})
	}
	return hex.EncodeToString(h.Sum(nil))
}

func safeModel(model string) string {
	if len(model) > 256 {
		return "unknown"
	}
	for _, c := range model {
		if c < 32 {
			return "unknown"
		}
	}
	return model
}
