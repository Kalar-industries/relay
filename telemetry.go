package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"net/http"
	"runtime/debug"
	"sort"
	"sync"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/usage"
)

const historyLimit = 4096
const historyAge = time.Hour

type requestSample struct {
	Index  string    `json:"auth_index"`
	At     time.Time `json:"at"`
	Failed bool      `json:"failed"`
	Tokens int64     `json:"tokens"`
	Model  string    `json:"model"`
}

type requestHistory struct {
	mu       sync.Mutex
	started  time.Time
	samples  []requestSample
	resolve  func(string, string) string
	bindings func() []safeAccount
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
	h.samples = append(h.samples, requestSample{index, at, r.Failed, tokens, safeModel(r.Model)})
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
