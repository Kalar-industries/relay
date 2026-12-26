package main

import (
	"encoding/json"
	"strings"
	"testing"
)

const testCodex = `{"models":[{"slug":"code","display_name":"Code","description":"Sample","base_instructions":"Reply","minimal_client_version":"1","visibility":"list","default_reasoning_level":"low","supported_reasoning_levels":[{"effort":"low"}],"context_window":100,"max_context_window":200,"priority":0}]}`
const testDevin = `{"devin":[{"id":"worker"}]}`

func testModels(overrides map[string]string) string {
	fields := map[string]json.RawMessage{}
	for _, section := range []string{"claude", "gemini", "vertex", "aistudio", "codex-free", "codex-team", "codex-plus", "codex-pro", "copilot", "kimi", "antigravity", "xai", "meta", "google-ultra"} {
		fields[section] = json.RawMessage("[]")
	}
	for name, list := range overrides {
		fields[name] = json.RawMessage(list)
	}
	raw, err := json.Marshal(fields)
	if err != nil {
		panic(err)
	}
	return string(raw)
}

func TestCatalogFormats(t *testing.T) {
	for _, tc := range []struct {
		name, raw string
		valid     bool
	}{
		{codexFile, testCodex, true},
		{codexFile, strings.Replace(testCodex, "200", "50", 1), false},
		{codexFile, strings.Replace(testCodex, "low", "high", 1), false},
		{codexFile, strings.Replace(testCodex, "list", " ", 1), false},
		{devinFile, testDevin, true},
		{devinFile, `{"models":[{"id":"model"}]}`, true},
		{devinFile, `[{"id":"devin/model"}]`, true},
		{devinFile, `[{"id":"Devin/model"},{"id":"MODEL"}]`, false},
		{devinFile, `{"devin":[]}`, false},
		{generalFile, `{"claude":[]}`, false},
		{generalFile, testModels(map[string]string{"claude": `[{"id":"a"},{"id":" a"}]`}), false},
		{generalFile, testModels(map[string]string{"claude": `null`}), false},
		{generalFile, testModels(map[string]string{"future": `{"v":2}`}), true},
	} {
		if _, err := parseCatalog(tc.name, []byte(tc.raw)); (err == nil) != tc.valid {
			t.Errorf("%s %s: %v", tc.name, tc.raw, err)
		}
	}
}

func TestReleaseTarget(t *testing.T) {
	for _, tc := range []struct {
		latest, linked string
		newer          bool
	}{
		{"v8.1.38", "v8.1.9", true}, {"v8.1.23", "v8.1.23", false}, {"v8.1.9", "v8.1.38", false}, {"", "v8.1.23", false}, {"v8.1.24", "unknown", false},
	} {
		if newerRelease(tc.latest, tc.linked) != tc.newer {
			t.Errorf("compare %s with %s", tc.latest, tc.linked)
		}
	}
}
