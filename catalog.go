package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"

	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
)

const (
	generalFile     = "models.json"
	codexFile       = "codex_client_models.json"
	devinFile       = "devin_models.json"
	maxCatalogBytes = 8 << 20
)

type catalogSpec struct {
	name, refreshKey string
	urls             []string
}

func catalogSource(name, key string) catalogSpec {
	return catalogSpec{name, key, []string{
		"https://raw.githubusercontent.com/router-for-me/models/refs/heads/main/" + name,
		"https://models.router-for.me/" + name,
	}}
}

var catalogSources = []catalogSpec{
	catalogSource(generalFile, "catalog"),
	catalogSource(codexFile, "codex-catalog"),
	catalogSource(devinFile, "devin-catalog"),
}

// The core also reads an optional legacy devin section. gemini-cli is
// upstream metadata that v8.1.23 ignores.
var requiredSections = []string{"claude", "gemini", "vertex", "aistudio", "codex-free", "codex-team", "codex-plus", "codex-pro", "copilot", "kimi", "antigravity", "xai", "meta", "google-ultra"}

func providerFor(section string) string {
	switch section {
	case "gemini-interactions", "interactions":
		return "gemini"
	case "muse":
		return "meta"
	case "grok", "x-ai":
		return "xai"
	case "kimi-ai", "kimi.ai", "kimi.com":
		return "kimi"
	case "codex-free", "codex-team", "codex-plus", "codex-pro":
		return "codex"
	default:
		return section
	}
}

type modelRef struct {
	Section string `json:"section"`
	ID      string `json:"id"`
}

type catalog struct {
	raw      []byte
	fields   map[string]json.RawMessage
	sections map[string][]string
	entries  map[modelRef]json.RawMessage
	listKey  string
	unknown  []string
}

func digest(raw []byte) string { return fmt.Sprintf("%x", sha256.Sum256(raw)) }

func parseCatalog(name string, raw []byte) (*catalog, error) {
	c := &catalog{raw: raw, sections: make(map[string][]string), entries: make(map[modelRef]json.RawMessage)}
	if name == devinFile && bytes.HasPrefix(bytes.TrimSpace(raw), []byte("[")) {
		return c, c.addSection("devin", raw, name)
	}
	if err := json.Unmarshal(raw, &c.fields); err != nil {
		return nil, errors.New("invalid catalog object")
	}
	switch name {
	case codexFile:
		c.listKey = "models"
		return c, c.addSection("codex-client", c.fields["models"], name)
	case devinFile:
		var listed []json.RawMessage
		if json.Unmarshal(c.fields["devin"], &listed) == nil && len(listed) > 0 {
			return c, c.addSection("devin", c.fields["devin"], name)
		}
		c.listKey = "models"
		return c, c.addSection("devin", c.fields["models"], name)
	}
	for _, section := range requiredSections {
		if err := c.addSection(section, c.fields[section], name); err != nil {
			return nil, err
		}
	}
	for section, data := range c.fields {
		if slices.Contains(requiredSections, section) {
			continue
		}
		if section == "devin" {
			if err := c.addSection(section, data, name); err != nil {
				return nil, err
			}
		} else {
			c.unknown = append(c.unknown, section)
		}
	}
	slices.Sort(c.unknown)
	return c, nil
}

func (c *catalog) addSection(section string, data []byte, name string) error {
	var models []json.RawMessage
	if json.Unmarshal(data, &models) != nil || models == nil || (name != generalFile && len(models) == 0) {
		return fmt.Errorf("invalid model list in %s", section)
	}
	for _, raw := range models {
		var id string
		if name == codexFile {
			id = codexSlug(raw)
		} else {
			var model cliproxy.ModelInfo
			if json.Unmarshal(raw, &model) != nil {
				return fmt.Errorf("invalid model in %s", section)
			}
			id = strings.TrimSpace(model.ID)
			if name == devinFile {
				id = strings.TrimPrefix(strings.ToLower(id), "devin/")
			}
		}
		ref := modelRef{section, id}
		if id == "" || c.entries[ref] != nil {
			return fmt.Errorf("invalid or duplicate model in %s", section)
		}
		c.sections[section] = append(c.sections[section], id)
		c.entries[ref] = raw
	}
	return nil
}

// A Codex client entry describes client capabilities. It does not publish a route.
func codexSlug(raw []byte) string {
	var entry struct {
		Slug         string
		DisplayName  string `json:"display_name"`
		Description  string
		Instructions string `json:"base_instructions"`
		Version      string `json:"minimal_client_version"`
		Visibility   string
		Default      string                    `json:"default_reasoning_level"`
		Levels       []struct{ Effort string } `json:"supported_reasoning_levels"`
		Window       int64                     `json:"context_window"`
		MaxWindow    int64                     `json:"max_context_window"`
		Priority     *int64
	}
	if json.Unmarshal(raw, &entry) != nil || entry.Window <= 0 || entry.Window > entry.MaxWindow || entry.Priority == nil || *entry.Priority < 0 {
		return ""
	}
	for _, field := range []string{entry.DisplayName, entry.Description, entry.Instructions, entry.Version, entry.Visibility} {
		if strings.TrimSpace(field) == "" {
			return ""
		}
	}
	levels := map[string]bool{}
	for _, level := range entry.Levels {
		effort := strings.TrimSpace(level.Effort)
		if effort == "" || levels[effort] {
			return ""
		}
		levels[effort] = true
	}
	if !levels[strings.TrimSpace(entry.Default)] {
		return ""
	}
	return strings.TrimSpace(entry.Slug)
}

// Match a catalog entry to a route. Requests always use the ID returned by the proxy.
func (ref modelRef) route() string {
	switch ref.Section {
	case "copilot", "devin":
		return ref.Section + "/" + ref.ID
	default:
		return ref.ID
	}
}

func (c *catalog) guard(next *catalog, served map[string][]string) (string, error) {
	var missing []modelRef
	var reason error
	for _, section := range slices.Sorted(maps.Keys(c.sections)) {
		if section == "codex-client" {
			continue
		}
		count := 0
		var removed []string
		for _, id := range c.sections[section] {
			ref := modelRef{section, id}
			if len(served[ref.route()]) == 0 {
				continue
			}
			count++
			if next.entries[ref] == nil {
				removed = append(removed, id)
			}
		}
		if count > 0 && len(next.sections[section]) == 0 || count >= 5 && len(removed)*5 > count {
			reason = fmt.Errorf("%s lost %d of %d models", section, len(removed), count)
			slices.Sort(removed)
			for _, id := range removed {
				missing = append(missing, modelRef{section, id})
			}
		}
	}
	if reason == nil {
		return "", nil
	}
	raw, _ := json.Marshal(missing)
	return digest(raw), reason
}

func (c *catalog) without(name string, held holds) (*catalog, error) {
	fields := maps.Clone(c.fields)
	changed := false
	for section, ids := range c.sections {
		list := make([]json.RawMessage, 0, len(ids))
		for _, id := range ids {
			if _, ok := held[modelRef{section, id}]; ok {
				continue
			}
			list = append(list, c.entries[modelRef{section, id}])
		}
		if len(list) == len(ids) {
			continue
		}
		changed = true
		data, err := json.Marshal(list)
		if err != nil {
			return nil, err
		}
		if fields == nil {
			return parseCatalog(name, data)
		}
		key := section
		if c.listKey != "" {
			key = c.listKey
		}
		fields[key] = data
	}
	if !changed {
		return c, nil
	}
	data, err := json.Marshal(fields)
	if err != nil {
		return nil, err
	}
	return parseCatalog(name, data)
}

type catalogSet map[string]*catalog

func (s catalogSet) difference(old catalogSet) []modelRef {
	var out []modelRef
	for _, spec := range catalogSources {
		current, previous := s[spec.name], old[spec.name]
		if current == nil {
			continue
		}
		for _, section := range slices.Sorted(maps.Keys(current.sections)) {
			for _, id := range current.sections[section] {
				ref := modelRef{section, id}
				if previous == nil || previous.entries[ref] == nil {
					out = append(out, ref)
				}
			}
		}
	}
	return out
}
