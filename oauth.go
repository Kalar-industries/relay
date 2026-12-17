package main

import (
	"bytes"
	"context"
	"crypto/subtle"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"strconv"
	"sync"
	"time"

	"github.com/gin-gonic/gin"
)

const loginLifetime = 5 * time.Minute

type provider struct {
	name, port, path string
}

var providers = map[string]provider{
	"/v0/management/anthropic-auth-url":   {"anthropic", "54545", "/callback"},
	"/v0/management/codex-auth-url":       {"codex", "1455", "/auth/callback"},
	"/v0/management/antigravity-auth-url": {"antigravity", "51121", "/oauth-callback"},
}

var oauthCallback = route{http.MethodPost, "/v0/management/oauth-callback"}

type internalKey struct{}

func internal(ctx context.Context, r route) context.Context {
	return context.WithValue(ctx, internalKey{}, r)
}

func isInternal(r *http.Request) bool {
	want, ok := r.Context().Value(internalKey{}).(route)
	return ok && want == (route{r.Method, r.URL.Path})
}

type attempt struct {
	provider provider
	state    string
	addr     string
	cancel   context.CancelFunc
	done     chan struct{}
	once     sync.Once
}

type loginManager struct {
	ctx       context.Context
	engine    http.Handler
	lifetime  time.Duration
	providers map[string]provider
	mu        sync.Mutex
	stopped   bool
	active    map[string]*attempt
	running   sync.WaitGroup
}

func newLoginManager(ctx context.Context, engine http.Handler, lifetime time.Duration) *loginManager {
	return &loginManager{ctx: ctx, engine: engine, lifetime: lifetime, providers: providers, active: map[string]*attempt{}}
}

func (m *loginManager) wait() {
	m.mu.Lock()
	m.stopped = true
	m.mu.Unlock()
	m.running.Wait()
}

func (m *loginManager) start(c *gin.Context) {
	c.Abort()
	p := m.providers[c.Request.URL.Path]
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.stopped || m.ctx.Err() != nil {
		c.Status(http.StatusServiceUnavailable)
		return
	}
	if old := m.active[p.name]; old != nil {
		old.cancel()
		<-old.done
		delete(m.active, p.name)
	}
	listener, err := net.Listen("tcp4", net.JoinHostPort("127.0.0.1", p.port))
	if err != nil {
		c.Status(http.StatusServiceUnavailable)
		return
	}
	req := c.Request.Clone(internal(c.Request.Context(), route{c.Request.Method, c.Request.URL.Path}))
	req.URL.RawQuery = "is_webui=false"
	req.Header.Del("Accept-Encoding")
	req.Header.Del("Origin")
	session := httptest.NewRecorder()
	m.engine.ServeHTTP(session, req)
	var body struct{ State string }
	if session.Code != http.StatusOK || json.Unmarshal(session.Body.Bytes(), &body) != nil || body.State == "" {
		_ = listener.Close()
		if session.Code == http.StatusOK {
			session.Code = http.StatusBadGateway
		}
		c.Status(session.Code)
		return
	}
	ctx, cancel := context.WithTimeout(m.ctx, m.lifetime)
	a := &attempt{provider: p, state: body.State, addr: listener.Addr().String(), cancel: cancel, done: make(chan struct{})}
	m.active[p.name] = a
	server := &http.Server{
		Handler:           http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { m.callback(a, w, r) }),
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       5 * time.Second,
		WriteTimeout:      10 * time.Second,
		IdleTimeout:       5 * time.Second,
		MaxHeaderBytes:    16 << 10,
		BaseContext:       func(net.Listener) context.Context { return ctx },
	}
	m.running.Add(2)
	go func() { defer m.running.Done(); _ = server.Serve(listener) }()
	go func() {
		defer m.running.Done()
		<-ctx.Done()
		stop, release := context.WithTimeout(context.Background(), 2*time.Second)
		_ = server.Shutdown(stop)
		release()
		_ = server.Close()
		a.once.Do(func() { m.dispatch(context.Background(), a, "", "cancelled") })
		close(a.done)
		m.mu.Lock()
		if m.active[p.name] == a {
			delete(m.active, p.name)
		}
		m.mu.Unlock()
	}()
	c.Header("Cache-Control", "no-store")
	c.Data(http.StatusOK, "application/json", session.Body.Bytes())
}

func (m *loginManager) callback(a *attempt, w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Cache-Control", "no-store")
	q := r.URL.Query()
	_, port, _ := net.SplitHostPort(a.addr)
	host := r.Host == "localhost:"+port || r.Host == "127.0.0.1:"+port
	single := len(q["state"]) == 1 && len(q["code"]) <= 1 && len(q["error"]) <= 1
	if r.Context().Err() != nil || r.Method != http.MethodGet || r.URL.Path != a.provider.path || !host || !single ||
		subtle.ConstantTimeCompare([]byte(q.Get("state")), []byte(a.state)) != 1 ||
		(q.Get("code") == "") == (q.Get("error") == "") {
		finish(w, http.StatusBadRequest)
		return
	}
	status := http.StatusConflict
	a.once.Do(func() {
		status = m.dispatch(r.Context(), a, q.Get("code"), q.Get("error"))
		a.cancel()
	})
	finish(w, status)
}

const callbackPage = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>%[1]s</title>
<style>
body{margin:0;min-height:100vh;display:grid;place-items:center;font:15px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:Canvas;color:CanvasText}
main{max-width:28rem;padding:2rem;text-align:center}
h1{margin:0 0 .5rem;font-size:1.25rem;font-weight:600}
p{margin:0;opacity:.7}
</style>
</head>
<body><main><h1>%[1]s</h1><p>%[2]s</p></main></body>
</html>
`

func finish(w http.ResponseWriter, status int) {
	title, body := "Sign-in did not complete", "Return to Relay and try again."
	if status == http.StatusOK {
		title, body = "Signed in to Relay", "You can close this tab and return to Relay."
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'")
	w.WriteHeader(status)
	_, _ = fmt.Fprintf(w, callbackPage, title, body)
}

func (m *loginManager) dispatch(ctx context.Context, a *attempt, code, reason string) int {
	payload, _ := json.Marshal(map[string]string{"provider": a.provider.name, "state": a.state, "code": code, "error": reason})
	post := httptest.NewRequestWithContext(internal(ctx, oauthCallback), oauthCallback.method, oauthCallback.path, bytes.NewReader(payload))
	post.Header.Set("Content-Type", "application/json")
	post.Header.Set("Content-Length", strconv.Itoa(len(payload)))
	post.RemoteAddr = "127.0.0.1:0"
	reply := httptest.NewRecorder()
	m.engine.ServeHTTP(reply, post)
	return reply.Code
}
