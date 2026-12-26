package main

import (
	"encoding/json"
	"errors"
	"go/version"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"time"
)

type runOutcome string

const (
	unchanged   runOutcome = "unchanged"
	applied     runOutcome = "applied"
	partial     runOutcome = "partially_applied"
	rolledBack  runOutcome = "rolled_back"
	fetchFailed runOutcome = "fetch_failed"
	rejected    runOutcome = "rejected"
)

type holdReason string

const (
	smokeFailed    holdReason = "smoke_failed"
	servedMissing  holdReason = "served_missing"
	unknownSection holdReason = "unknown_section"
	coreRejected   holdReason = "core_rejected"
)

type smokeStatus string

const (
	smokeOK       smokeStatus = "ok"
	smokeDeferred smokeStatus = "deferred"
	smokeFailure  smokeStatus = "failed"
)

type smokeResult struct {
	modelRef
	Status smokeStatus `json:"status"`
	Code   int         `json:"code,omitempty"`
}

type runRecord struct {
	StartedAt  time.Time     `json:"started_at"`
	FinishedAt time.Time     `json:"finished_at"`
	Outcome    runOutcome    `json:"outcome"`
	Message    string        `json:"message"`
	Added      []modelRef    `json:"added"`
	Removed    []modelRef    `json:"removed"`
	Smoked     []smokeResult `json:"smoked"`
}

const unsupportedModel = "unsupported model or provider"

type heldModel struct {
	Section     string     `json:"section"`
	Reason      holdReason `json:"reason"`
	Detail      string     `json:"detail"`
	Since       time.Time  `json:"since"`
	EntrySHA256 string     `json:"entry_sha256"`
	CoreAtHold  string     `json:"core_at_hold"`
}

type coreUpgrade struct {
	Reason   holdReason `json:"reason"`
	ModelIDs []string   `json:"model_ids"`
	Sections []string   `json:"sections"`
	Current  string     `json:"current"`
	Target   string     `json:"target"`
	Since    time.Time  `json:"since"`
}

type fileState struct {
	SHA256          string    `json:"sha256"`
	ConfirmedSHA256 string    `json:"confirmed_sha256"`
	Source          string    `json:"source"`
	FetchedAt       time.Time `json:"fetched_at"`
}

type coreState struct {
	Linked          string    `json:"linked"`
	Latest          string    `json:"latest"`
	LatestCheckedAt time.Time `json:"latest_checked_at"`
}

type syncState struct {
	Version         int                  `json:"version"`
	Core            coreState            `json:"core"`
	Files           map[string]fileState `json:"files"`
	LastRun         runRecord            `json:"last_run"`
	Held            map[string]heldModel `json:"held"`
	Pending         []modelRef           `json:"pending,omitempty"`
	UnknownSections []string             `json:"unknown_sections,omitempty"`
	CoreUpgrade     *coreUpgrade         `json:"core_upgrade"`
}

func readSyncState(dir, linked string) (syncState, error) {
	var s syncState
	raw, err := readPrivate(filepath.Join(dir, "state.json"))
	if err != nil && !errors.Is(err, os.ErrNotExist) {
		return s, err
	}
	if err == nil && json.Unmarshal(raw, &s) != nil {
		return s, errors.New("invalid catalog state")
	}
	if s.Version != 2 {
		s = syncState{Version: 2}
	}
	if s.Files == nil {
		s.Files = make(map[string]fileState)
	}
	if s.Held == nil {
		s.Held = make(map[string]heldModel)
	}
	s.Core.Linked = linked
	return s, nil
}

func (s *syncState) save(dir string) error {
	raw, err := json.MarshalIndent(s, "", "  ")
	if err != nil {
		return err
	}
	return writePrivateAtomic(filepath.Join(dir, "state.json"), raw)
}

func newerRelease(latest, linked string) bool {
	return stableTag.MatchString(latest) && stableTag.MatchString(linked) && version.Compare("go"+latest[1:], "go"+linked[1:]) > 0
}

func (s *syncState) signal(accounts map[string]bool, rejectedFiles []string) {
	if accounts == nil {
		if u := s.CoreUpgrade; u != nil {
			u.Current = s.Core.Linked
			u.Target = s.target()
		}
		return
	}
	u := &coreUpgrade{Current: s.Core.Linked, Target: s.target(), Since: s.LastRun.StartedAt}
	if s.CoreUpgrade != nil {
		u.Since = s.CoreUpgrade.Since
	}
	sections := make(map[string]bool)
	for _, section := range s.UnknownSections {
		if accounts[providerFor(section)] {
			sections[section] = true
			u.Reason = unknownSection
		}
	}
	for _, id := range slices.Sorted(maps.Keys(s.Held)) {
		h := s.Held[id]
		if h.Reason != coreRejected && !accounts[providerFor(h.Section)] {
			continue
		}
		if h.Reason == smokeFailed && h.Detail != unsupportedModel {
			continue
		}
		if u.Reason == "" {
			u.Reason = h.Reason
		}
		u.ModelIDs = append(u.ModelIDs, id)
		sections[h.Section] = true
	}
	if len(rejectedFiles) > 0 {
		u.Reason = coreRejected
	}
	if u.Reason == "" {
		s.CoreUpgrade = nil
		return
	}
	u.Sections = slices.Sorted(maps.Keys(sections))
	s.CoreUpgrade = u
}

func (s *syncState) target() string {
	if newerRelease(s.Core.Latest, s.Core.Linked) {
		return s.Core.Latest
	}
	return ""
}
