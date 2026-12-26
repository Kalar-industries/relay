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
	"strings"
	"sync"
	"time"

	"github.com/router-for-me/CLIProxyAPI/v8/sdk/cliproxy"
)

type catalogSync struct {
	dir, linked string
	api         catalogAPI
	upstream    *http.Client
	mu          sync.Mutex
	running     *catalogCheck
	// Keep the staged catalogs and disk backup across a failed refresh request.
	unverified *catalogRun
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

func (s *catalogSync) check(ctx context.Context, startedAt time.Time) (record runRecord, err error) {
	if err := privateCatalogDir(s.dir); err != nil {
		return runRecord{}, err
	}
	defer os.RemoveAll(filepath.Join(s.dir, ".staging"))
	defer func() {
		if err == nil {
			return
		}
		state, readErr := readSyncState(s.dir, s.linked)
		if readErr != nil {
			return
		}
		record = runRecord{StartedAt: startedAt, FinishedAt: time.Now().UTC(), Outcome: rejected, Message: withoutPath(err).Error()}
		state.LastRun = record
		err = errors.Join(err, state.save(s.dir))
	}()
	if job := s.unverified; job != nil {
		job.state.LastRun = runRecord{StartedAt: startedAt}
		return job.execute(ctx)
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
	s.checkRelease(ctx, &state)
	job := catalogRun{catalogSync: s, state: &state, active: active, upstreamFiles: catalogSet{}}
	return job.execute(ctx)
}

func (j *catalogRun) execute(ctx context.Context) (runRecord, error) {
	state := j.state
	j.tested = make(map[string]smokeResult)
	outcome, err := j.apply(ctx)
	record := &state.LastRun
	record.Outcome = outcome
	if err != nil {
		record.Message = err.Error()
	}
	record.FinishedAt = time.Now().UTC()
	if j.unverified == nil {
		state.signal(j.accounts, j.rejectedFiles)
	}
	if j.swapped || outcome == partial || outcome == unchanged {
		for name, c := range j.staged {
			f := state.Files[name]
			f.SHA256 = digest(c.raw)
			if j.unverified == nil && f.ConfirmedSHA256 != f.SHA256 {
				if err = writePrivateAtomic(filepath.Join(j.dir, name+".confirmed"), c.raw); err != nil {
					return runRecord{}, err
				}
				f.ConfirmedSHA256 = f.SHA256
			}
			state.Files[name] = f
		}
	}
	if err = state.save(j.dir); err != nil {
		return runRecord{}, err
	}
	if j.swapped && j.unverified == nil {
		if err = finishSwap(j.dir); err != nil {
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
	held                          holds
	skipped                       error
	skipOutcome                   runOutcome
}

func (j *catalogRun) prepare(ctx context.Context) (runOutcome, error) {
	j.skipOutcome = rejected
	for _, spec := range catalogSources {
		c, url, err := j.fetch(ctx, spec)
		if err != nil {
			if errors.Is(err, errFetch) {
				j.skipOutcome = fetchFailed
			}
			j.skipped = fmt.Errorf("%s: %w", spec.name, err)
			if j.active[spec.name] == nil {
				return j.skipOutcome, j.skipped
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
	published := servedRoutes(j.active.difference(nil), j.before, accounts)
	for name, prior := range j.active {
		next := j.upstreamFiles[name]
		if prior == next {
			continue
		}
		f := j.state.Files[name]
		if sha, err := prior.guard(next, published); err != nil {
			if f.RejectedSHA256 != sha {
				f.RejectedSHA256, f.RejectedAt = sha, f.FetchedAt
			}
			if f.FetchedAt.Sub(f.RejectedAt) < 24*time.Hour {
				j.skipped = err
				j.upstreamFiles[name] = prior
				j.state.Files[name] = f
				continue
			}
		}
		f.RejectedSHA256, f.RejectedAt = "", time.Time{}
		j.state.Files[name] = f
	}
	j.state.UnknownSections = j.upstreamFiles[generalFile].unknown
	j.held = maps.Clone(j.state.Held)
	for ref, h := range j.held {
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
			delete(j.held, ref)
		}
	}
	return "", nil
}

func (j *catalogRun) apply(ctx context.Context) (runOutcome, error) {
	if j.swapped {
		before, err := j.api.served(ctx)
		if err != nil {
			return fetchFailed, err
		}
		j.before = before
	} else if outcome, err := j.prepare(ctx); err != nil {
		return outcome, err
	}
	j.unverified = nil
	for pass := 0; ; pass++ {
		changed := j.swapped
		if !changed {
			var err error
			changed, err = j.stage()
			if err != nil {
				return rejected, err
			}
		}
		failures, err := j.publish(ctx, changed)
		if j.unverified != nil {
			return fetchFailed, err
		}
		if len(failures) == 0 && err == nil {
			j.state.Held = j.held
			switch {
			case pass > 0 || changed && j.skipped != nil:
				return partial, j.skipped
			case changed:
				return applied, nil
			case j.skipped != nil:
				return j.skipOutcome, j.skipped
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
		maps.Copy(j.held, failures)
	}
}

func (j *catalogRun) publish(ctx context.Context, changed bool) (holds, error) {
	served := j.before
	if changed {
		if !j.swapped {
			if err := beginSwap(j.dir, j.active, j.state); err != nil {
				return nil, err
			}
			j.swapped = true
		}
		failed, err := j.api.refresh(ctx)
		if err != nil {
			if len(failed) == 0 {
				j.unverified = j
				return nil, err
			}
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
			j.unverified = j
			return nil, err
		}
	}
	return j.verify(ctx, served), nil
}

func (j *catalogRun) stage() (bool, error) {
	dir := filepath.Join(j.dir, ".staging")
	if err := privateCatalogDir(dir); err != nil {
		return false, err
	}
	j.staged = catalogSet{}
	changed := false
	for _, spec := range catalogSources {
		c, err := j.upstreamFiles[spec.name].without(spec.name, j.held)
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
	j.state.LastRun.Added = nil
	j.state.LastRun.Removed = nil
	restored, err := restoreCatalogs(j.dir, false)
	if err != nil {
		return err
	}
	if restored {
		if len(j.active) == 0 {
			clear(j.state.Files)
		}
		for name, c := range j.active {
			f := j.state.Files[name]
			f.SHA256 = digest(c.raw)
			f.ConfirmedSHA256 = f.SHA256
			j.state.Files[name] = f
		}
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

// Keep the published ID for requests and the source ID for catalog holds.
func servedRoutes(refs []modelRef, served, accounts map[string]bool) map[string][]string {
	known := map[string]bool{}
	for _, ref := range refs {
		if ref.Section != "codex-client" {
			known[ref.route()] = true
		}
	}
	routes := map[string][]string{}
	mapped := map[string]bool{}
	for provider := range accounts {
		for _, model := range cliproxy.GlobalModelRegistry().GetAvailableModelsByProvider(provider) {
			if !served[model.ID] {
				continue
			}
			source := model.OAuthAliasSource
			if source == "" && !known[model.ID] {
				source = model.MetadataModelID
			}
			if source != "" && !slices.Contains(routes[source], model.ID) {
				routes[source] = append(routes[source], model.ID)
				mapped[model.ID] = true
			}
		}
	}
	for id := range served {
		if mapped[id] {
			continue
		}
		source := id
		if prefix, base, ok := strings.Cut(id, "/"); ok && !known[id] && prefix != "copilot" && prefix != "devin" {
			source = base
		}
		routes[source] = append(routes[source], id)
	}
	return routes
}

func (j *catalogRun) verify(ctx context.Context, served map[string]bool) holds {
	run := &j.state.LastRun
	run.ServedMissing = nil
	run.Added = nil
	run.Removed = nil
	entries := j.staged.difference(nil)
	published := servedRoutes(entries, served, j.accounts)
	routes := map[string][]modelRef{}
	var pending []modelRef
	for _, ref := range entries {
		if ref.Section == "codex-client" {
			continue
		}
		prior := j.active.entry(ref)
		retry := slices.Contains(j.state.Pending, ref)
		ids := published[ref.route()]
		if len(ids) == 0 {
			if retry {
				pending = append(pending, ref)
			}
			if prior == nil {
				run.ServedMissing = append(run.ServedMissing, ref)
			}
			continue
		}
		if !retry && bytes.Equal(prior, j.staged.entry(ref)) {
			continue
		}
		for _, id := range ids {
			if retry || !j.before[id] {
				routes[id] = append(routes[id], ref)
			}
		}
	}
	failures := holds{}
	for _, id := range slices.Sorted(maps.Keys(served)) {
		refs := routes[id]
		if len(refs) == 0 {
			if !j.before[id] {
				run.Added = append(run.Added, modelRef{ID: id})
			}
			continue
		}
		target := modelRef{ID: id}
		for _, ref := range refs {
			target.Section = ref.Section
			if ref.Section == "claude" || providerFor(ref.Section) == "codex" {
				break
			}
		}
		if !j.before[id] {
			run.Added = append(run.Added, target)
		}
		result, done := j.tested[id]
		if !done {
			result = j.api.smoke(ctx, target)
			run.Smoked = append(run.Smoked, result)
			j.tested[id] = result
		}
		switch result.Status {
		case smokeFailure:
			for _, ref := range refs {
				failures[ref] = j.hold(ref, smokeFailed, result.detail)
			}
		case smokeDeferred:
			for _, ref := range refs {
				if !slices.Contains(pending, ref) {
					pending = append(pending, ref)
				}
			}
		}
	}
	if len(failures) == 0 {
		j.state.Pending = pending
		for _, ref := range j.active.difference(j.staged) {
			id := ref.route()
			if ref.Section != "codex-client" && j.before[id] && !served[id] {
				run.Removed = append(run.Removed, modelRef{ref.Section, id})
			}
		}
	}
	return failures
}
