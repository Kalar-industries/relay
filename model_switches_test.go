package main

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"maps"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/gin-gonic/gin"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/auth"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/config"
)

func TestBulkModelSwitchesPatchOnceAndRestoreInheritance(t *testing.T) {
	dir := t.TempDir()
	cfg := filepath.Join(dir, "config.yaml")
	if err := os.WriteFile(cfg, []byte("fixture"), 0600); err != nil {
		t.Fatal(err)
	}
	all := []string{"one", "three", "two"}
	manager := auth.NewManager(nil, nil, nil)
	metadata := map[string]any{"type": "claude", "prefix": "a"}
	a, err := manager.Register(context.Background(), &auth.Auth{ID: "a.json", Index: "idx", FileName: "a.json", Provider: "claude", Prefix: "a", Metadata: maps.Clone(metadata)})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { cliproxy.GlobalModelRegistry().UnregisterClient(a.ID) })
	sync := func(off []string) {
		raw, _ := json.Marshal(metadata)
		if err := os.WriteFile(filepath.Join(dir, "a.json"), raw, 0600); err != nil {
			t.Fatal(err)
		}
		current, _ := manager.GetByID(a.ID)
		current.Metadata = maps.Clone(metadata)
		if _, err := manager.Update(context.Background(), current); err != nil {
			t.Fatal(err)
		}
		var models []*cliproxy.ModelInfo
		for _, id := range all {
			if !slices.Contains(off, id) {
				models = append(models, &cliproxy.ModelInfo{ID: "a/" + id})
			}
		}
		cliproxy.GlobalModelRegistry().RegisterClient(a.ID, "claude", models)
	}
	sync(nil)

	var patches []map[string]any
	engine := gin.New()
	engine.PATCH("/v0/management/auth-files/fields", func(c *gin.Context) {
		var patch map[string]any
		if c.BindJSON(&patch) != nil {
			return
		}
		patches = append(patches, patch)
		metadata["excluded_models"] = patch["excluded_models"]
		metadata["relay_model_switches"] = patch["relay_model_switches"]
		var s accountSwitches
		raw, _ := json.Marshal(patch["relay_model_switches"])
		_ = json.Unmarshal(raw, &s)
		sync(s.Off)
		c.JSON(200, gin.H{})
	})
	f := &featureAPI{engine: engine, manager: manager, snap: &snapshot{path: cfg, digest: sha256.Sum256([]byte("fixture")), switched: map[string]bool{}, cfg: &config.Config{
		AuthDir: dir, OAuthExcludedModels: map[string][]string{"claude": {"*haiku*"}},
	}}}
	call := func(body gin.H) int {
		current, _ := manager.GetByID(a.ID)
		body["auth_index"], body["identity"] = current.Index, binding(current)
		raw, _ := json.Marshal(body)
		w := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(w)
		c.Request = httptest.NewRequest("POST", "/relay/account", strings.NewReader(string(raw)))
		f.account(c)
		return w.Code
	}

	for _, invalid := range []gin.H{
		{"action": "models", "models": []string{}, "enabled": false},
		{"action": "models", "models": []string{"one", "one"}, "enabled": false},
		{"action": "models", "models": []string{"one", "*"}, "enabled": false},
		{"action": "models", "models": []string{"one"}, "model": "two", "enabled": false},
		{"action": "models", "models": []string{"one"}},
		{"action": "model", "model": "one", "models": []string{"two"}, "enabled": false},
	} {
		if code := call(invalid); code != 400 {
			t.Fatal(invalid, code)
		}
	}
	if code := call(gin.H{"action": "models", "models": []string{"one", "unknown"}, "enabled": false}); code != 409 || len(patches) != 0 {
		t.Fatal("partial bulk change", code)
	}

	if code := call(gin.H{"action": "models", "models": all, "enabled": false}); code != 200 || len(patches) != 1 {
		t.Fatal("disable all", code)
	}
	if got := patches[0]["excluded_models"]; !slices.Equal(toStrings(got), []string{"*haiku*", "one", "three", "two"}) {
		t.Fatal(got)
	}
	if code := call(gin.H{"action": "models", "models": []string{"one"}, "enabled": false}); code != 409 || len(patches) != 1 {
		t.Fatal("stale disable accepted", code)
	}

	if code := call(gin.H{"action": "models", "models": all, "enabled": true}); code != 200 || len(patches) != 2 {
		t.Fatal("enable all", code)
	}
	if patch := patches[1]; patch["excluded_models"] != nil || patch["relay_model_switches"] != nil {
		t.Fatal("inherited exclusions not restored", patch)
	}
	if code := call(gin.H{"action": "model", "model": "two", "enabled": false}); code != 200 || !slices.Equal(toStrings(patches[2]["excluded_models"]), []string{"*haiku*", "two"}) {
		t.Fatal("single switch", code, patches)
	}
}

func toStrings(value any) []string {
	var out []string
	raw, _ := json.Marshal(value)
	_ = json.Unmarshal(raw, &out)
	return out
}
