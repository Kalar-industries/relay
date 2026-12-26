package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"os"
	"path/filepath"
	"slices"
	"time"

	"golang.org/x/sync/singleflight"
)

type catalogSync struct {
	dir, linked string
	api         catalogAPI
	upstream    *http.Client
	flight      singleflight.Group
}

func (s *catalogSync) run(ctx context.Context) (runRecord, error) {
	v, err, _ := s.flight.Do("sync", func() (any, error) { return s.check(ctx) })
	if err != nil {
		return runRecord{}, err
	}
	return v.(runRecord), nil
}

func (s *catalogSync) check(ctx context.Context) (runRecord, error) {
	if err := privateCatalogDir(s.dir); err != nil {
		return runRecord{}, err
	}
	restored, err := recoverCatalogs(s.dir)
	if err != nil {
		return runRecord{}, err
	}
	state, err := readSyncState(s.dir, s.linked)
	if err != nil {
		return runRecord{}, err
	}
	active, err := readActive(s.dir, &state)
	if err != nil {
		return runRecord{}, err
	}
	state.LastRun = runRecord{StartedAt: time.Now().UTC()}
	if restored {
		if _, err = s.api.refresh(ctx); err != nil {
			return runRecord{}, err
		}
	}
	defer os.RemoveAll(filepath.Join(s.dir, ".staging"))
	s.checkRelease(ctx, &state)
	job := catalogRun{catalogSync: s, state: &state, active: active, upstreamFiles: catalogSet{}, tested: map[string]smokeResult{}}
	outcome, err := job.apply(ctx)
	record := &state.LastRun
	record.Outcome = outcome
	if err != nil {
		record.Message = err.Error()
	}
	record.FinishedAt = time.Now().UTC()
	state.signal(job.accounts, job.rejectedFiles)
	if outcome == applied || outcome == partial || outcome == unchanged {
		record.Added = job.staged.difference(active)
		record.Removed = active.difference(job.staged)
		for name, c := range job.staged {
			f := state.Files[name]
			f.SHA256 = digest(c.raw)
			if f.ConfirmedSHA256 != f.SHA256 {
				if err = writePrivateAtomic(filepath.Join(s.dir, name+".confirmed"), c.raw); err != nil {
					return runRecord{}, err
				}
				f.ConfirmedSHA256 = f.SHA256
			}
			state.Files[name] = f
		}
	}
	if err = state.save(s.dir); err != nil {
		return runRecord{}, err
	}
	if job.swapped {
		if err = finishSwap(s.dir); err != nil {
			return runRecord{}, err
		}
	}
	return *record, nil
}

type catalogRun struct {
	*catalogSync
	state                         *syncState
	active, upstreamFiles, staged catalogSet
	accounts                      map[string]bool
	tested                        map[string]smokeResult
	rejectedFiles                 []string
	swapped                       bool
}

func (j *catalogRun) apply(ctx context.Context) (runOutcome, error) {
	for _, spec := range catalogSources {
		c, url, err := j.fetch(ctx, spec)
		if err != nil {
			if errors.Is(err, errFetch) {
				return fetchFailed, fmt.Errorf("%s: %w", spec.name, err)
			}
			return rejected, fmt.Errorf("%s: %w", spec.name, err)
		}
		if prior := j.active[spec.name]; prior != nil {
			if err = prior.guard(c); err != nil {
				return rejected, err
			}
		}
		j.upstreamFiles[spec.name] = c
		f := j.state.Files[spec.name]
		f.Source = url
		f.FetchedAt = time.Now().UTC()
		j.state.Files[spec.name] = f
	}
	accounts, err := j.api.accounts(ctx)
	if err != nil {
		return fetchFailed, err
	}
	j.accounts = accounts
	j.state.UnknownSections = j.upstreamFiles[generalFile].unknown
	held := maps.Clone(j.state.Held)
	for id, h := range held {
		entry := j.upstreamFiles.entry(modelRef{h.Section, id})
		if entry == nil {
			delete(j.state.Held, id)
			delete(held, id)
			continue
		}
		if h.Reason != coreRejected && !accounts[providerFor(h.Section)] {
			continue
		}
		if h.CoreAtHold != j.linked || h.EntrySHA256 != digest(entry) {
			delete(held, id)
		}
	}
	for pass := 0; ; pass++ {
		changed, err := j.stage(held)
		if err != nil {
			return rejected, err
		}
		failures, err := j.publish(ctx, changed)
		if len(failures) == 0 && err == nil {
			if pass > 0 {
				return partial, nil
			}
			if !changed {
				return unchanged, nil
			}
			return applied, nil
		}
		maps.Copy(j.state.Held, failures)
		if changed {
			if rollbackErr := j.rollback(ctx); rollbackErr != nil {
				return rolledBack, rollbackErr
			}
		}
		if len(failures) == 0 || pass == 1 {
			return rolledBack, err
		}
		maps.Copy(held, failures)
	}
}

func (j *catalogRun) publish(ctx context.Context, changed bool) (map[string]heldModel, error) {
	added := j.staged.difference(j.active)
	if !changed {
		return j.verify(ctx, added, false)
	}
	if err := beginSwap(j.dir, j.active, j.state); err != nil {
		return nil, err
	}
	j.swapped = true
	failed, err := j.api.refresh(ctx)
	j.rejectedFiles = failed
	if err == nil {
		return j.verify(ctx, added, true)
	}
	failures := map[string]heldModel{}
	for _, name := range failed {
		for _, ref := range added {
			if j.staged[name].entries[ref] != nil {
				failures[ref.ID] = j.hold(ref, coreRejected, "catalog rejected by core")
			}
		}
	}
	return failures, err
}

func (j *catalogRun) stage(held map[string]heldModel) (bool, error) {
	dir := filepath.Join(j.dir, ".staging")
	if err := privateCatalogDir(dir); err != nil {
		return false, err
	}
	j.staged = catalogSet{}
	changed := false
	for _, spec := range catalogSources {
		c, err := j.upstreamFiles[spec.name].without(spec.name, held)
		if err != nil {
			return false, err
		}
		j.staged[spec.name] = c
		if active := j.active[spec.name]; active == nil || !bytes.Equal(active.raw, c.raw) {
			changed = true
		}
		if err = writePrivateAtomic(filepath.Join(dir, spec.name), c.raw); err != nil {
			return false, err
		}
	}
	return changed, nil
}

func (j *catalogRun) rollback(ctx context.Context) error {
	j.swapped = false
	restored, err := recoverCatalogs(j.dir)
	if err != nil {
		return err
	}
	if restored {
		if _, err = j.api.refresh(ctx); err != nil {
			return fmt.Errorf("rollback: %w", err)
		}
	}
	return nil
}

func (s catalogSet) entry(ref modelRef) []byte {
	for _, spec := range catalogSources {
		if c := s[spec.name]; c != nil && c.entries[ref] != nil {
			return c.entries[ref]
		}
	}
	return nil
}

func (j *catalogRun) hold(ref modelRef, reason holdReason, detail string) heldModel {
	return heldModel{Section: ref.Section, Reason: reason, Detail: detail, Since: time.Now().UTC(), EntrySHA256: digest(j.upstreamFiles.entry(ref)), CoreAtHold: j.linked}
}

func (j *catalogRun) verify(ctx context.Context, added []modelRef, changed bool) (map[string]heldModel, error) {
	candidates := append(slices.Clone(added), j.state.Pending...)
	if !changed && len(candidates) == 0 {
		return nil, nil
	}
	served, err := j.api.served(ctx)
	if err != nil {
		return nil, err
	}
	failures := map[string]heldModel{}
	var pending []modelRef
	for _, ref := range candidates {
		if j.staged.entry(ref) == nil {
			continue
		}
		if !j.accounts[providerFor(ref.Section)] {
			if h, ok := j.state.Held[ref.ID]; ok && h.Section == ref.Section && h.Reason == coreRejected {
				delete(j.state.Held, ref.ID)
			}
			continue
		}
		if !served[ref.ID] {
			failures[ref.ID] = j.hold(ref, servedMissing, "not listed by /v1/models")
			continue
		}
		result, done := j.tested[ref.ID]
		if !done {
			var detail string
			result, detail = j.api.smoke(ctx, ref)
			j.state.LastRun.Smoked = append(j.state.LastRun.Smoked, result)
			j.tested[ref.ID] = result
			if result.Status == smokeFailure {
				failures[ref.ID] = j.hold(ref, smokeFailed, detail)
			}
		}
		if result.Status == smokeDeferred && !slices.Contains(pending, ref) {
			pending = append(pending, ref)
		}
		if result.Status == smokeOK {
			delete(j.state.Held, ref.ID)
		}
	}
	if len(failures) == 0 {
		j.state.Pending = pending
	}
	return failures, nil
}
