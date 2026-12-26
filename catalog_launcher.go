package main

import (
	"context"
	"fmt"
	"math/rand/v2"
	"os"
	"path/filepath"
	"time"

	"golang.org/x/crypto/bcrypt"
	"gopkg.in/yaml.v3"
)

func prepareCatalogSync(snap *snapshot) (*catalogSync, error) {
	root := filepath.Dir(snap.path)
	dir := filepath.Join(root, "catalog-sync")
	if err := privateCatalogDir(dir); err != nil {
		return nil, err
	}
	if _, err := recoverCatalogs(dir); err != nil {
		return nil, err
	}
	models, err := localCatalogs(root)
	if err != nil {
		return nil, err
	}
	snap.cfg.Models = models
	if os.Getenv("RELAY_CATALOG_SYNC") == "off" {
		return nil, nil
	}
	// ParseConfigBytes replaces the management secret with its bcrypt hash.
	raw, err := readPrivate(snap.path)
	if err != nil {
		return nil, err
	}
	type management struct {
		Key string `yaml:"secret-key"`
	}
	var cfg struct {
		Management management `yaml:"management"`
		Legacy     management `yaml:"remote-management"`
	}
	if err = yaml.Unmarshal(raw, &cfg); err != nil {
		return nil, err
	}
	key := cfg.Management.Key
	if key == "" {
		key = cfg.Legacy.Key
	}
	if len(snap.clientKeys) == 0 || bcrypt.CompareHashAndPassword(snap.management.hash, []byte(key)) != nil {
		return nil, nil
	}
	upstream := safeClient(false)
	upstream.Timeout = 30 * time.Second
	return &catalogSync{
		dir: dir, linked: sdkVersion(), upstream: upstream,
		api: catalogAPI{base: fmt.Sprintf("http://127.0.0.1:%d", snap.cfg.Port), management: key, client: string(snap.clientKeys[0]), http: safeClient(true)},
	}, nil
}

func (s *catalogSync) schedule(ctx context.Context) {
	for ctx.Err() == nil {
		if _, err := s.run(ctx); err != nil && ctx.Err() == nil {
			fmt.Fprintln(os.Stderr, "Cannot update local catalog files:", withoutPath(err))
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(time.Hour + rand.N(2*time.Minute) - time.Minute):
		}
	}
}
