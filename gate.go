package main

import (
	"bytes"
	"crypto/subtle"
	"encoding/json"
	"io"
	"net/http"
	"slices"
	"strings"

	"github.com/gin-gonic/gin"
)

type route struct {
	method, path string
}

type access uint8

const (
	clientAccess access = iota + 1
	managementAccess
	loginAccess
)

const hubCall = "/v0/management/api-call"

var policy = map[route]access{
	{http.MethodPost, hubCall}:                              managementAccess,
	{http.MethodGet, "/v0/management/auth-files/models"}:    managementAccess,
	{http.MethodPost, "/v8/management/models/refresh"}:      managementAccess,
	{http.MethodGet, "/v0/management/config"}:               managementAccess,
	{http.MethodGet, "/v0/management/auth-files"}:           managementAccess,
	{http.MethodPatch, "/v0/management/auth-files/fields"}:  managementAccess,
	{http.MethodGet, "/relay/requests"}:                     managementAccess,
	{http.MethodGet, "/relay/version"}:                      managementAccess,
	{http.MethodGet, "/relay/update"}:                       managementAccess,
	{http.MethodPost, "/relay/catalog-sync"}:                managementAccess,
	{http.MethodPost, "/relay/probe"}:                       managementAccess,
	{http.MethodPost, "/relay/account"}:                     managementAccess,
	{http.MethodPost, "/relay/credits"}:                     managementAccess,
	{http.MethodPost, "/relay/redeem"}:                      managementAccess,
	{http.MethodGet, "/v0/management/get-auth-status"}:      managementAccess,
	{http.MethodGet, "/v0/management/anthropic-auth-url"}:   loginAccess,
	{http.MethodGet, "/v0/management/codex-auth-url"}:       loginAccess,
	{http.MethodGet, "/v0/management/antigravity-auth-url"}: loginAccess,
	{http.MethodGet, "/v1/models"}:                          clientAccess,
	{http.MethodPost, "/v1/chat/completions"}:               clientAccess,
	{http.MethodPost, "/v1/messages"}:                       clientAccess,
	{http.MethodPost, "/v1/messages/count_tokens"}:          clientAccess,
	{http.MethodPost, "/v1/responses"}:                      clientAccess,
	{http.MethodGet, "/v1/responses"}:                       clientAccess,
}

var allowedOrigins = map[string]bool{
	"http://127.0.0.1:1420":   true,
	"http://localhost:1420":   true,
	"tauri://localhost":       true,
	"https://tauri.localhost": true,
}

const allowedHeaders = "Authorization, Content-Type, X-Api-Key, X-Management-Key, X-Client-Request-Id, Anthropic-Version, Anthropic-Beta"

func methodsFor(path string) []string {
	var methods []string
	for r := range policy {
		if r.path == path {
			methods = append(methods, r.method)
		}
	}
	slices.Sort(methods)
	return methods
}

func install(engine *gin.Engine, snap *snapshot, logins *loginManager) {
	engine.RedirectTrailingSlash = false
	engine.RedirectFixedPath = false
	engine.Use((&gate{snap: snap, logins: logins}).handle)
}

type gate struct {
	snap   *snapshot
	logins *loginManager
}

func (g *gate) handle(c *gin.Context) {
	if isInternal(c.Request) {
		c.Next()
		return
	}
	origins := c.Request.Header.Values("Origin")
	if len(origins) > 1 || len(origins) == 1 && !allowedOrigins[origins[0]] {
		c.AbortWithStatus(http.StatusForbidden)
		return
	}
	if g.snap.changed() {
		c.AbortWithStatus(http.StatusUnauthorized)
		return
	}
	writer := &corsWriter{ResponseWriter: c.Writer, origin: c.GetHeader("Origin")}
	c.Writer = writer
	defer writer.apply()
	if c.Request.Method == http.MethodOptions {
		writer.preflight = true
		g.preflight(c)
		return
	}
	kind := policy[route{c.Request.Method, c.Request.URL.Path}]
	switch {
	case kind == 0:
		c.AbortWithStatus(http.StatusNotFound)
	case kind == clientAccess && !clientAuthorized(c.Request, g.snap.clientKeys):
		c.AbortWithStatus(http.StatusUnauthorized)
	case kind != clientAccess && !managementAuthorized(c.Request, g.snap.management):
		c.AbortWithStatus(http.StatusUnauthorized)
	case c.Request.Method == http.MethodPatch && c.Request.URL.Path == "/v0/management/auth-files/fields" && !priorityFields(c.Request):
		c.AbortWithStatus(http.StatusBadRequest)
	case c.Request.URL.Path == hubCall:
		c.Abort()
		if g.snap.hub == nil {
			c.Status(http.StatusNotFound)
			return
		}
		g.snap.hub(c)
	case kind == loginAccess:
		g.logins.start(c)
	default:
		c.Next()
	}
}

func (g *gate) preflight(c *gin.Context) {
	methods := methodsFor(c.Request.URL.Path)
	requested := c.GetHeader("Access-Control-Request-Method")
	if len(methods) == 0 || requested != "" && !slices.Contains(methods, requested) {
		c.AbortWithStatus(http.StatusNotFound)
		return
	}
	c.Header("Access-Control-Allow-Methods", strings.Join(append(methods, http.MethodOptions), ", "))
	c.Header("Access-Control-Allow-Headers", allowedHeaders)
	c.Header("Access-Control-Max-Age", "600")
	c.AbortWithStatus(http.StatusNoContent)
}

func single(h http.Header, name string) (string, bool) {
	values := h.Values(name)
	return strings.Join(values, ""), len(values) == 1
}

func bearer(h http.Header) (string, bool) {
	value, ok := single(h, "Authorization")
	if !ok {
		return "", false
	}
	return strings.CutPrefix(value, "Bearer ")
}

func credential(r *http.Request, alternate string, forbidden ...string) (string, bool) {
	for _, name := range forbidden {
		if len(r.Header.Values(name)) > 0 {
			return "", false
		}
	}
	query := r.URL.Query()
	if query.Has("key") || query.Has("auth_token") {
		return "", false
	}
	_, hasBearer := r.Header["Authorization"]
	_, hasAlternate := r.Header[http.CanonicalHeaderKey(alternate)]
	var value string
	var ok bool
	switch {
	case hasBearer && !hasAlternate:
		value, ok = bearer(r.Header)
	case hasAlternate && !hasBearer:
		value, ok = single(r.Header, alternate)
	}
	return value, ok && value != "" && strings.TrimSpace(value) == value
}

func clientAuthorized(r *http.Request, keys [][]byte) bool {
	value, ok := credential(r, "X-Api-Key", "X-Management-Key", "X-Goog-Api-Key")
	if !ok {
		return false
	}
	matched := 0
	for _, key := range keys {
		matched |= subtle.ConstantTimeCompare([]byte(value), key)
	}
	return matched == 1
}

func managementAuthorized(r *http.Request, key *managementKey) bool {
	value, ok := credential(r, "X-Management-Key", "X-Api-Key", "X-Goog-Api-Key")
	return ok && key.verify(value)
}

type corsWriter struct {
	gin.ResponseWriter
	origin    string
	preflight bool
	applied   bool
}

func (w *corsWriter) apply() {
	if w.applied || w.ResponseWriter.Written() {
		return
	}
	w.applied = true
	h := w.Header()
	h.Del("Access-Control-Allow-Origin")
	h.Del("Access-Control-Allow-Credentials")
	if !w.preflight {
		h.Del("Access-Control-Allow-Methods")
		h.Del("Access-Control-Allow-Headers")
	}
	if w.origin != "" {
		h.Set("Access-Control-Allow-Origin", w.origin)
		h.Add("Vary", "Origin")
	}
}

func (w *corsWriter) WriteHeaderNow() { w.apply(); w.ResponseWriter.WriteHeaderNow() }

func (w *corsWriter) Write(p []byte) (int, error) {
	w.apply()
	return w.ResponseWriter.Write(p)
}

func (w *corsWriter) WriteString(s string) (int, error) {
	w.apply()
	return w.ResponseWriter.WriteString(s)
}

func (w *corsWriter) Flush() {
	w.apply()
	w.ResponseWriter.Flush()
}

func priorityFields(r *http.Request) bool {
	raw, err := io.ReadAll(io.LimitReader(r.Body, 8193))
	if err != nil || len(raw) > 8192 {
		return false
	}
	var fields struct {
		Name     string `json:"name"`
		Index    string `json:"auth_index"`
		Priority *int32 `json:"priority"`
	}
	d := json.NewDecoder(bytes.NewReader(raw))
	d.DisallowUnknownFields()
	if d.Decode(&fields) != nil || d.Decode(&struct{}{}) != io.EOF || fields.Name == "" || fields.Priority == nil {
		return false
	}
	r.Body = io.NopCloser(bytes.NewReader(raw))
	return true
}
