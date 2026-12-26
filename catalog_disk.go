package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"time"
)

func privateCatalogDir(dir string) error {
	if err := os.Mkdir(dir, 0700); err != nil && !errors.Is(err, os.ErrExist) {
		return err
	}
	info, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	return private(info, true)
}

func readActive(dir string, state *syncState) (catalogSet, error) {
	active := catalogSet{}
	for _, spec := range catalogSources {
		name := spec.name
		raw, err := readPrivateLimit(filepath.Join(dir, name), maxCatalogBytes)
		if errors.Is(err, os.ErrNotExist) {
			delete(state.Files, name)
			continue
		}
		if err != nil {
			return nil, err
		}
		current, err := parseCatalog(name, raw)
		if err != nil {
			return nil, fmt.Errorf("active %s: %w", name, err)
		}
		active[name] = current
		f := state.Files[name]
		f.SHA256 = digest(raw)
		confirmed, err := readPrivateLimit(filepath.Join(dir, name+".confirmed"), maxCatalogBytes)
		if err == nil {
			f.ConfirmedSHA256 = digest(confirmed)
		} else if errors.Is(err, os.ErrNotExist) {
			f.ConfirmedSHA256 = ""
		} else {
			return nil, err
		}
		state.Files[name] = f
	}
	if len(active) != 0 && len(active) != len(catalogSources) {
		return nil, errors.New("incomplete catalog set")
	}
	return active, nil
}

// Only a complete backup can become .rollback. Keep it intact until all
// restores finish so a second crash can repeat the same recovery.
func beginSwap(dir string, active catalogSet, state *syncState) error {
	backup := filepath.Join(dir, ".staging", "backup")
	if err := os.Mkdir(backup, 0700); err != nil {
		return err
	}
	if len(active) == 0 {
		if err := writePrivateAtomic(filepath.Join(backup, "empty"), nil); err != nil {
			return err
		}
	}
	for name, c := range active {
		if err := writePrivateAtomic(filepath.Join(backup, name), c.raw); err != nil {
			return err
		}
	}
	recovery := *state
	recovery.LastRun = runRecord{StartedAt: state.LastRun.StartedAt, FinishedAt: time.Now().UTC(), Outcome: rolledBack, Message: "Recovered an interrupted catalog update"}
	if err := recovery.save(backup); err != nil {
		return err
	}
	if err := os.Rename(backup, filepath.Join(dir, ".rollback")); err != nil {
		return err
	}
	for _, spec := range catalogSources {
		if err := os.Rename(filepath.Join(dir, ".staging", spec.name), filepath.Join(dir, spec.name)); err != nil {
			return err
		}
	}
	return nil
}

func finishSwap(dir string) error {
	staging := filepath.Join(dir, ".staging")
	if err := os.RemoveAll(staging); err != nil {
		return err
	}
	if err := os.Rename(filepath.Join(dir, ".rollback"), staging); err != nil {
		return err
	}
	return os.RemoveAll(staging)
}

func recoverCatalogs(dir string) (bool, error) {
	return restoreCatalogs(dir, true)
}

func restoreCatalogs(dir string, restoreState bool) (bool, error) {
	if err := os.RemoveAll(filepath.Join(dir, ".staging")); err != nil {
		return false, err
	}
	backup := filepath.Join(dir, ".rollback")
	info, err := os.Lstat(backup)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil || private(info, true) != nil {
		return false, errors.New("unsafe catalog backup")
	}
	_, emptyErr := os.Lstat(filepath.Join(backup, "empty"))
	for _, spec := range catalogSources {
		path := filepath.Join(dir, spec.name)
		if emptyErr == nil {
			for _, p := range []string{path, path + ".confirmed"} {
				if err := os.Remove(p); err != nil && !errors.Is(err, os.ErrNotExist) {
					return false, err
				}
			}
			continue
		}
		raw, err := readPrivateLimit(filepath.Join(backup, spec.name), maxCatalogBytes)
		if err != nil {
			return false, err
		}
		for _, p := range []string{path, path + ".confirmed"} {
			if err := writePrivateAtomic(p, raw); err != nil {
				return false, err
			}
		}
	}
	if restoreState {
		raw, err := readPrivate(filepath.Join(backup, "state.json"))
		if err == nil {
			err = writePrivateAtomic(filepath.Join(dir, "state.json"), raw)
		}
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			return false, err
		}
	}
	return emptyErr != nil, finishSwap(dir)
}
