package main

import (
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func TestCatalogLiveCore(t *testing.T) {
	f := newSyncFixture(t)
	root := filepath.Dir(f.dir)
	t.Setenv("HOME", root)
	t.Setenv("TMPDIR", root)
	t.Setenv("MANAGEMENT_PASSWORD", "")
	t.Setenv("RELAY_CATALOG_SYNC", "")
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	listener.Close()
	config := filepath.Join(root, "config.yaml")
	writePrivate(t, config, fmt.Appendf(nil, `{"config-version":8,"server":{"host":"127.0.0.1","port":%d},"oauth":{"auth-dir":%q},"management":{"secret-key":%q},"access":{"api-keys":[%q]}}`, port, filepath.Join(root, "auth"), adminKey, clientKey))
	snap, err := load(config)
	if err != nil {
		t.Fatal(err)
	}
	syncer, err := prepareCatalogSync(snap)
	if err != nil || syncer == nil {
		t.Fatal("prepare", err)
	}
	syncer.upstream = f.upstream
	var refreshes atomic.Int32
	var corrupt atomic.Bool
	transport := syncer.api.http.Transport
	syncer.api.http.Transport = roundTrip(func(r *http.Request) (*http.Response, error) {
		if r.URL.Path == "/v8/management/models/refresh" {
			refreshes.Add(1)
			if corrupt.Swap(false) {
				path := filepath.Join(f.dir, generalFile)
				swapped, err := readPrivate(path)
				if err != nil || !strings.Contains(string(swapped), "bad") {
					t.Error("expected swap before refresh")
				}
				if err = writePrivateAtomic(path, []byte("{")); err != nil {
					return nil, err
				}
			}
		}
		return transport.RoundTrip(r)
	})
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"}]`})
	lifetime, stop := io.Pipe()
	done := make(chan error, 1)
	go func() { done <- serve(snap, lifetime, syncer) }()
	defer func() {
		stop.Close()
		select {
		case err := <-done:
			if err != nil {
				t.Error(err)
			}
		case <-time.After(10 * time.Second):
			t.Error("core did not stop")
		}
	}()
	var state syncState
	for deadline := time.Now().Add(15 * time.Second); ; time.Sleep(50 * time.Millisecond) {
		raw, err := os.ReadFile(filepath.Join(f.dir, "state.json"))
		if err == nil && json.Unmarshal(raw, &state) == nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("startup sync timed out")
		}
	}
	if state.LastRun.Outcome != applied || len(state.LastRun.Smoked) != 0 || refreshes.Load() != 1 {
		t.Fatalf("first refresh %+v", state.LastRun)
	}
	api := syncer.api
	if code, _, _ := api.request(t.Context(), "POST", "/relay/catalog-sync", clientKey, nil); code != 401 {
		t.Fatalf("client trigger returned %d", code)
	}
	f.mu.Lock()
	good := f.files[generalFile]
	f.files[generalFile] = testModels(map[string]string{"claude": `[{"id":"old"},{"id":"new"},{"id":"bad"}]`})
	corrupt.Store(true)
	var first time.Time
	func() {
		defer f.mu.Unlock() // Stall the upstream until both requests return.
		client := *api.http
		client.Timeout = 2 * time.Second
		api.http = &client
		for _, running := range []bool{false, true} {
			code, data, err := api.request(t.Context(), "POST", "/relay/catalog-sync", adminKey, nil)
			var result struct {
				StartedAt      time.Time `json:"started_at"`
				AlreadyRunning bool      `json:"already_running"`
			}
			if err != nil || code != http.StatusAccepted || json.Unmarshal(data, &result) != nil || result.StartedAt.IsZero() || result.AlreadyRunning != running {
				t.Fatalf("trigger %d %s %v", code, data, err)
			}
			if running && first != result.StartedAt {
				t.Fatal("duplicate catalog run")
			}
			first = result.StartedAt
		}
	}()
	for deadline := time.Now().Add(10 * time.Second); ; time.Sleep(20 * time.Millisecond) {
		raw, err := readPrivate(filepath.Join(f.dir, "state.json"))
		var updated syncState
		if err == nil && json.Unmarshal(raw, &updated) == nil && updated.LastRun.StartedAt.Equal(first) {
			if updated.LastRun.Outcome != partial {
				t.Fatal(updated.LastRun)
			}
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("manual sync timed out")
		}
	}
	raw, err := readPrivate(filepath.Join(f.dir, generalFile))
	if err != nil || string(raw) != good || refreshes.Load() != 3 {
		t.Fatalf("restore %s, refresh count %d", raw, refreshes.Load())
	}
	if _, err = api.refresh(t.Context()); err != nil {
		t.Fatal("core rejected restored catalogs", err)
	}
}
