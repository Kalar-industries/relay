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
	"sync"
	"time"
)

type catalogSync struct {
	dir, linked string
	api         catalogAPI
	upstream    *http.Client
	mu          sync.Mutex
	running     *catalogCheck
}

type catalogCheck struct {
	startedAt time.Time
	done      chan struct{}
}

func (s *catalogSync) start(ctx context.Context) (*catalogCheck, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.running != nil {
		return s.running, true
	}
	if ctx.Err() != nil {
		return nil, false
	}
	check := &catalogCheck{startedAt: time.Now().UTC(), done: make(chan struct{})}
	s.running = check
	go func() {
		if _, err := s.check(ctx, check.startedAt); err != nil && ctx.Err() == nil {
			fmt.Fprintln(os.Stderr, "Cannot update local catalog files:", withoutPath(err))
		}
		s.mu.Lock()
		s.running = nil
		close(check.done)
		s.mu.Unlock()
	}()
	return check, false
}

func (s *catalogSync) check(ctx context.Context, startedAt time.Time) (runRecord, error) {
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
	state.LastRun = runRecord{StartedAt: startedAt}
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
		if len(active) > 0 {
			record.Added = job.staged.difference(active)
			record.Removed = active.difference(job.staged)
		}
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
	accounts, before              map[string]bool
	tested                        map[string]smokeResult
	rejectedFiles                 []string
	swapped                       bool
}

func (j *catalogRun) apply(ctx context.Context) (runOutcome, error) {
	var skipped error
	skipOutcome := rejected
	for _, spec := range catalogSources {
		c, url, err := j.fetch(ctx, spec)
		if err != nil {
			if errors.Is(err, errFetch) {
				skipOutcome = fetchFailed
			}
			skipped = fmt.Errorf("%s: %w", spec.name, err)
			if j.active[spec.name] == nil {
				return skipOutcome, skipped
			}
			j.upstreamFiles[spec.name] = j.active[spec.name]
			continue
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
	j.before, err = j.api.served(ctx)
	if err != nil {
		return fetchFailed, err
	}
	j.accounts = accounts
	for name, prior := range j.active {
		next := j.upstreamFiles[name]
		if prior == next {
			continue
		}
		f := j.state.Files[name]
		if err = prior.guard(next, j.before); err != nil {
			sha := digest(next.raw)
			if f.RejectedSHA256 != sha {
				f.RejectedSHA256, f.RejectedAt = sha, f.FetchedAt
			}
			if f.FetchedAt.Sub(f.RejectedAt) < 24*time.Hour {
				skipped = err
				j.upstreamFiles[name] = prior
				j.state.Files[name] = f
				continue
			}
		}
		f.RejectedSHA256, f.RejectedAt = "", time.Time{}
		j.state.Files[name] = f
	}
	j.state.UnknownSections = j.upstreamFiles[generalFile].unknown
	held := maps.Clone(j.state.Held)
	for ref, h := range held {
		name := generalFile
		switch ref.Section {
		case "codex-client":
			name = codexFile
		case "devin":
			name = devinFile
		}
		if j.upstreamFiles[name] == j.active[name] {
			continue
		}
		entry := j.upstreamFiles.entry(ref)
		if entry == nil || h.CoreAtHold != j.linked || h.EntrySHA256 != digest(entry) {
			delete(held, ref)
		}
	}
	for pass := 0; ; pass++ {
		changed, err := j.stage(held)
		if err != nil {
			return rejected, err
		}
		failures, err := j.publish(ctx, changed)
		if len(failures) == 0 && err == nil {
			j.state.Held = held
			switch {
			case pass > 0 || changed && skipped != nil:
				return partial, skipped
			case changed:
				return applied, nil
			case skipped != nil:
				return skipOutcome, skipped
			default:
				return unchanged, nil
			}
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

func (j *catalogRun) publish(ctx context.Context, changed bool) (holds, error) {
	served := j.before
	if changed {
		if err := beginSwap(j.dir, j.active, j.state); err != nil {
			return nil, err
		}
		j.swapped = true
		failed, err := j.api.refresh(ctx)
		if err != nil {
			j.rejectedFiles = failed
			failures := holds{}
			for _, name := range failed {
				if j.active[name] == nil {
					continue
				}
				for _, ref := range j.staged.difference(j.active) {
					if j.staged[name].entries[ref] != nil {
						failures[ref] = j.hold(ref, coreRejected, "catalog rejected by core")
					}
				}
			}
			return failures, err
		}
		served, err = j.api.served(ctx)
		if err != nil {
			return nil, err
		}
	}
	return j.verify(ctx, served)
}

func (j *catalogRun) stage(held holds) (bool, error) {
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
	restored, err := restoreCatalogs(j.dir, false)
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
	return heldModel{modelRef: ref, Reason: reason, Detail: detail, Since: time.Now().UTC(), EntrySHA256: digest(j.upstreamFiles.entry(ref)), CoreAtHold: j.linked}
}

func (j *catalogRun) verify(ctx context.Context, served map[string]bool) (holds, error) {
	run := &j.state.LastRun
	run.ServedMissing = nil
	routes := map[string][]modelRef{}
	for _, ref := range j.staged.difference(j.active) {
		if ref.Section == "codex-client" {
			continue
		}
		id := ref.route()
		if !served[id] {
			run.ServedMissing = append(run.ServedMissing, ref)
		} else if !j.before[id] {
			routes[id] = append(routes[id], ref)
		}
	}
	for _, ref := range j.state.Pending {
		id := ref.route()
		if served[id] && j.staged.entry(ref) != nil && !slices.Contains(routes[id], ref) {
			routes[id] = append(routes[id], ref)
		}
	}
	failures := holds{}
	var pending []modelRef
	for _, id := range slices.Sorted(maps.Keys(served)) {
		refs := routes[id]
		if j.before[id] && len(refs) == 0 {
			continue
		}
		target := modelRef{ID: id}
		for _, ref := range refs {
			target.Section = ref.Section
			if ref.Section == "claude" || providerFor(ref.Section) == "codex" {
				break
			}
		}
		result, done := j.tested[id]
		if !done {
			result = j.api.smoke(ctx, target)
			run.Smoked = append(run.Smoked, result)
			j.tested[id] = result
		}
		switch result.Status {
		case smokeFailure:
			if len(refs) == 0 {
				return nil, errors.New("failed smoke for a route with no catalog entry")
			}
			for _, ref := range refs {
				failures[ref] = j.hold(ref, smokeFailed, result.detail)
			}
		case smokeDeferred:
			pending = append(pending, refs...)
		}
	}
	if len(failures) == 0 {
		j.state.Pending = pending
	}
	return failures, nil
}
