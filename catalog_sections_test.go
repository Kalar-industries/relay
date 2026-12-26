package main

import (
	"encoding/json"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"slices"
	"strconv"
	"strings"
	"testing"
)

func TestCatalogCoreSections(t *testing.T) {
	dir, err := exec.Command("go", "list", "-m", "-f", "{{.Dir}}", "github.com/router-for-me/CLIProxyAPI/v8").Output()
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(strings.TrimSpace(string(dir)), "internal", "registry", "model_definitions.go")
	file, err := parser.ParseFile(token.NewFileSet(), path, nil, 0)
	if err != nil {
		t.Fatal(err)
	}
	var sections []string
	ast.Inspect(file, func(n ast.Node) bool {
		spec, ok := n.(*ast.TypeSpec)
		if !ok || spec.Name.Name != "staticModelsJSON" {
			return true
		}
		for _, field := range spec.Type.(*ast.StructType).Fields.List {
			if field.Tag == nil {
				continue
			}
			raw, err := strconv.Unquote(field.Tag.Value)
			if err != nil {
				t.Fatal(err)
			}
			key, _, _ := strings.Cut(reflect.StructTag(raw).Get("json"), ",")
			if key != "" && key != "-" {
				sections = append(sections, key)
			}
		}
		return false
	})
	if requested := os.Getenv("RELAY_REQUIRED_SECTIONS"); requested != "" {
		var required []string
		if err := json.Unmarshal([]byte(requested), &required); err != nil {
			t.Fatal(err)
		}
		missing := slices.DeleteFunc(required, func(s string) bool { return slices.Contains(sections, s) })
		if len(missing) != 0 {
			t.Fatalf("TARGET_DOES_NOT_FIX %s", strings.Join(missing, " "))
		}
	}
	known := append(slices.Clone(requiredSections), "devin")
	slices.Sort(known)
	slices.Sort(sections)
	if !slices.Equal(known, sections) {
		added := slices.DeleteFunc(slices.Clone(sections), func(s string) bool { return slices.Contains(known, s) })
		t.Errorf("LAUNCHER_UPDATE_NEEDED %s\nlinked core %v, launcher %v", strings.Join(added, " "), sections, known)
	}
}
