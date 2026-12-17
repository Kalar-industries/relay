package main

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode"

	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy/auth"
	"gopkg.in/yaml.v3"
)

func modelSwitchProviders(raw []byte) map[string]bool {
	var document struct {
		OAuth struct {
			Disabled map[string]map[string]any `yaml:"relay-disabled-models"`
		} `yaml:"oauth"`
	}
	_ = yaml.Unmarshal(raw, &document)
	result := map[string]bool{}
	for provider, models := range document.OAuth.Disabled {
		if len(models) > 0 {
			result[provider] = true
		}
	}
	return result
}

func checkModelOverrides(switches map[string]bool, authDir string, global map[string][]string) error {
	if len(switches) == 0 && len(global) == 0 {
		return nil
	}
	entries, err := os.ReadDir(authDir)
	if err != nil {
		return errors.New("cannot inspect account model overrides")
	}
	for _, entry := range entries {
		if filepath.Ext(entry.Name()) != ".json" {
			continue
		}
		data, err := readPrivate(filepath.Join(authDir, entry.Name()))
		if err != nil {
			return errors.New("cannot inspect account model overrides")
		}
		var account map[string]any
		if json.Unmarshal(data, &account) != nil {
			return errors.New("invalid account file")
		}
		provider, _ := account["type"].(string)
		if account["disabled"] == true {
			continue
		}
		if global != nil && account["relay_model_switches"] != nil {
			if _, valid := switchesFor(account, global[provider]); !valid {
				return errors.New("account model switches conflict with current exclusions")
			}
		}
		if !switches[provider] {
			continue
		}
		for _, field := range []string{"excluded_models", "excluded-models"} {
			if overrides, _ := account[field].([]any); len(overrides) > 0 {
				return errors.New("account model exclusions conflict with provider model switches; remove account overrides before starting")
			}
		}
	}
	return nil
}

// A non-empty credential list replaces all inherited rules in the SDK. Keep
// the original list separate so the last switch can restore inheritance.
type accountSwitches struct {
	Base []string `json:"base"`
	Off  []string `json:"off"`
}

func (s accountSwitches) rules(global []string) []string {
	if len(s.Off) == 0 {
		return s.Base
	}
	base := s.Base
	if len(base) == 0 {
		base = global
	}
	return append(slices.Clone(base), s.Off...)
}

func exactModel(id string) bool {
	return id != "" && len(id) <= 256 && !strings.ContainsAny(id, "*,") && !strings.ContainsFunc(id, func(c rune) bool { return unicode.IsSpace(c) || unicode.IsControl(c) })
}

func switchesFor(metadata map[string]any, global []string) (accountSwitches, bool) {
	var s accountSwitches
	rules, ok := metadata["excluded_models"]
	if legacy, exists := metadata["excluded-models"]; exists {
		if ok {
			return s, false
		}
		rules = legacy
	}
	raw, err := json.Marshal(rules)
	var actual []string
	if err != nil || json.Unmarshal(raw, &actual) != nil {
		return s, false
	}
	if marker, ok := metadata["relay_model_switches"]; ok && marker != nil {
		raw, err = json.Marshal(marker)
		if err != nil || json.Unmarshal(raw, &s) != nil || len(s.Off) == 0 || !slices.Equal(s.rules(global), actual) {
			return s, false
		}
		for _, id := range s.Off {
			if !exactModel(id) {
				return s, false
			}
		}
	} else {
		s.Base = actual
	}
	for _, rule := range append(slices.Clone(actual), global...) {
		if strings.Contains(rule, ",") || strings.TrimSpace(rule) == "" {
			return s, false
		}
	}
	return s, true
}

type modelAccess struct {
	ID      string `json:"id"`
	Enabled bool   `json:"enabled"`
}

func sourceModels(a *auth.Auth, models []*cliproxy.ModelInfo) []string {
	sources := make([]string, 0, len(models))
	for _, m := range models {
		id := m.ID
		if m.OAuthAliasSource != "" {
			id = m.OAuthAliasSource
		} else if a.Prefix != "" {
			id = strings.TrimPrefix(id, strings.TrimSpace(a.Prefix)+"/")
		}
		if exactModel(id) {
			sources = append(sources, id)
		}
	}
	slices.Sort(sources)
	return slices.Compact(sources)
}

func (f *featureAPI) modelAccess(a *auth.Auth, sources []string) ([]modelAccess, accountSwitches) {
	if a.Disabled || a.FileName == "" || a.Attributes["api_key"] != "" || !slices.Contains([]string{"claude", "codex", "antigravity"}, a.Provider) || f.snap.switched[a.Provider] {
		return nil, accountSwitches{}
	}
	s, ok := switchesFor(a.Metadata, f.snap.cfg.OAuthExcludedModels[a.Provider])
	if !ok {
		return nil, s
	}
	access := make([]modelAccess, 0, len(sources)+len(s.Off))
	for _, id := range sources {
		if slices.Contains(s.Off, id) {
			return nil, s
		}
		access = append(access, modelAccess{id, true})
	}
	for _, id := range s.Off {
		access = append(access, modelAccess{id, false})
	}
	slices.SortFunc(access, func(a, b modelAccess) int { return strings.Compare(a.ID, b.ID) })
	return access, s
}

func (f *featureAPI) changeModels(a *auth.Auth, in accountInput, targets []string) (map[string]any, bool) {
	current, ok := f.manager.GetByID(a.ID)
	if !ok || binding(current) != in.Identity || current.Index != in.Index || current.FileName != a.FileName || current.Provider != a.Provider {
		return nil, false
	}
	models := cliproxy.GlobalModelRegistry().GetModelsForClient(current.ID)
	access, s := f.modelAccess(current, sourceModels(current, models))
	for _, id := range targets {
		if !slices.Contains(access, modelAccess{id, !*in.Enabled}) {
			return nil, false
		}
	}
	raw, err := readPrivate(filepath.Join(f.snap.cfg.AuthDir, filepath.Base(current.FileName)))
	var disk map[string]any
	if err != nil || json.Unmarshal(raw, &disk) != nil || disk["type"] != current.Provider || disk["disabled"] == true || f.snap.changed() {
		return nil, false
	}
	for _, field := range []string{"account_id", "organization_uuid", "project_id", "prefix", "access_token", "refresh_token"} {
		if value, _ := disk[field].(string); value != meta(current, field) {
			return nil, false
		}
	}
	stored, valid := switchesFor(disk, f.snap.cfg.OAuthExcludedModels[current.Provider])
	if !valid || !slices.Equal(stored.Base, s.Base) || !slices.Equal(stored.Off, s.Off) {
		return nil, false
	}
	if *in.Enabled {
		s.Off = slices.DeleteFunc(s.Off, func(id string) bool { return slices.Contains(targets, id) })
	} else {
		s.Off = append(s.Off, targets...)
	}
	// The SDK fields endpoint looks up the ID in "name". Other keys
	// become credential metadata, including an auth_index if supplied.
	patch := map[string]any{"name": current.ID, "excluded_models": s.rules(f.snap.cfg.OAuthExcludedModels[current.Provider]), "relay_model_switches": nil}
	if len(s.Off) != 0 {
		patch["relay_model_switches"] = s
	}
	return patch, true
}

func exactModels(ids []string) bool {
	if len(ids) == 0 || len(ids) > 512 || len(slices.Compact(slices.Sorted(slices.Values(ids)))) != len(ids) {
		return false
	}
	return !slices.ContainsFunc(ids, func(id string) bool { return !exactModel(id) })
}
