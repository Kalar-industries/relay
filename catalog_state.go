package main

import (
	"encoding/json"
	"errors"
	"fmt"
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
	unknownSection holdReason = "unknown_section"
	coreRejected   holdReason = "core_rejected"
)

type smokeStatus string

const (
	accountError  smokeStatus = "account_error"
	smokeOK       smokeStatus = "ok"
	smokeDeferred smokeStatus = "deferred"
	smokeFailure  smokeStatus = "failed"
)

type smokeResult struct {
	detail string
	modelRef
	Status smokeStatus `json:"status"`
	Code   int         `json:"code,omitempty"`
}

type runRecord struct {
	StartedAt     time.Time     `json:"started_at"`
	FinishedAt    time.Time     `json:"finished_at"`
	Outcome       runOutcome    `json:"outcome"`
	Message       string        `json:"message"`
	Added         []modelRef    `json:"added"`
	Removed       []modelRef    `json:"removed"`
	ServedMissing []modelRef    `json:"served_missing,omitempty"`
	Smoked        []smokeResult `json:"smoked"`
}

const unsupportedModel = "unsupported model or provider"

type heldModel struct {
	modelRef
	Reason      holdReason `json:"reason"`
	Detail      string     `json:"detail"`
	Since       time.Time  `json:"since"`
	EntrySHA256 string     `json:"entry_sha256"`
	CoreAtHold  string     `json:"core_at_hold"`
}

type holds map[modelRef]heldModel

func (h holds) MarshalJSON() ([]byte, error) {
	rows := make(map[string]heldModel, len(h))
	for ref, model := range h {
		rows[ref.Section+"/"+ref.ID] = model
	}
	return json.Marshal(rows)
}

func (h *holds) UnmarshalJSON(data []byte) error {
	var rows map[string]heldModel
	if err := json.Unmarshal(data, &rows); err != nil {
		return err
	}
	*h = make(holds, len(rows))
	for key, model := range rows {
		if model.Reason != smokeFailed && model.Reason != coreRejected {
			continue
		}
		// Earlier v2 files used the bare ID as the key.
		if model.ID == "" {
			model.ID = key
		}
		(*h)[model.modelRef] = model
	}
	return nil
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
	RejectedSHA256  string    `json:"rejected_sha256,omitempty"`
	RejectedAt      time.Time `json:"rejected_at,omitzero"`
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
	Held            holds                `json:"held"`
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
		s.Held = make(holds)
	}
	if s.Core.Linked != "" && s.Core.Linked != linked {
		fmt.Fprintf(os.Stderr, "Catalog core changed from %s to %s. Retrying %d holds.\n", s.Core.Linked, linked, len(s.Held))
		for ref, h := range s.Held {
			h.CoreAtHold = ""
			s.Held[ref] = h
		}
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
	ids := make(map[string]bool)
	for ref, h := range s.Held {
		if h.Reason != coreRejected && !accounts[providerFor(h.Section)] {
			continue
		}
		if h.Reason == smokeFailed && h.Detail != unsupportedModel {
			continue
		}
		if u.Reason == "" || h.Reason == coreRejected {
			u.Reason = h.Reason
		}
		ids[ref.ID] = true
		sections[h.Section] = true
	}
	if len(rejectedFiles) > 0 {
		u.Reason = coreRejected
	}
	if u.Reason == "" {
		s.CoreUpgrade = nil
		return
	}
	u.ModelIDs = slices.Sorted(maps.Keys(ids))
	u.Sections = slices.Sorted(maps.Keys(sections))
	s.CoreUpgrade = u
}

func (s *syncState) target() string {
	if newerRelease(s.Core.Latest, s.Core.Linked) {
		return s.Core.Latest
	}
	return ""
}
