package main

import (
	"encoding/json"
	"errors"
	"os"
	"path/filepath"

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

func checkModelOverrides(raw []byte, authDir string) error {
	switches := modelSwitchProviders(raw)
	if len(switches) == 0 {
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
		var account map[string]json.RawMessage
		if json.Unmarshal(data, &account) != nil {
			return errors.New("invalid account file")
		}
		var provider string
		_ = json.Unmarshal(account["type"], &provider)
		var disabled bool
		_ = json.Unmarshal(account["disabled"], &disabled)
		if disabled || !switches[provider] {
			continue
		}
		for _, field := range []string{"excluded_models", "excluded-models"} {
			var overrides []any
			if json.Unmarshal(account[field], &overrides) == nil && len(overrides) > 0 {
				return errors.New("account model exclusions conflict with provider model switches; remove account overrides before starting")
			}
		}
	}
	return nil
}
