package main

import (
	"encoding/json"
	"github.com/gin-gonic/gin"
	"io"
	"net/http"
)

func (f *featureAPI) hubLookup(c *gin.Context) {
	var in struct {
		Index  string            `json:"auth_index"`
		Method string            `json:"method"`
		URL    string            `json:"url"`
		Header map[string]string `json:"header"`
	}
	d := json.NewDecoder(http.MaxBytesReader(c.Writer, c.Request.Body, 8192))
	d.DisallowUnknownFields()
	if d.Decode(&in) != nil || d.Decode(&struct{}{}) != io.EOF || in.Index == "" || in.Method != http.MethodGet {
		c.AbortWithStatus(http.StatusNotFound)
		return
	}
	for _, a := range f.manager.List() {
		if a.Index != in.Index || a.Disabled || a.FileName == "" || a.Attributes["api_key"] != "" {
			continue
		}
		target := usageURL(a)
		switch {
		case a.Provider == "codex" && in.URL == codexCreditsURL:
			target = codexCreditsURL
		case a.Provider == "codex" && in.URL == target:
		case a.Provider == "claude" && in.URL == "https://api.anthropic.com/api/oauth/usage":
			target = "https://api.anthropic.com/api/oauth/usage"
		default:
			c.AbortWithStatus(http.StatusNotFound)
			return
		}
		headers, err := oauthHeaders(a)
		if err != nil {
			c.AbortWithStatus(http.StatusConflict)
			return
		}
		status, raw, err := f.request(c.Request.Context(), f.http, http.MethodGet, target, headers, nil)
		if err != nil {
			c.AbortWithStatus(http.StatusBadGateway)
			return
		}
		c.JSON(http.StatusOK, gin.H{"status_code": status, "body": string(raw)})
		return
	}
	c.AbortWithStatus(http.StatusNotFound)
}
