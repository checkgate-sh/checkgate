package controller

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

// stubCheckgate is an in-memory Checkgate server with the approval workflow
// of server 0.2.0: in an environment that requires approval, PATCH and
// non-inert POST /flags are stored as pending change requests (202) with the
// caller's email as requested_by; one pending creation per key (409);
// DELETE /change-requests/:id withdraws the caller's own pending request
// (admins: anyone's) and deletes it; approve/reject are test hooks.
type stubCheckgate struct {
	t   *testing.T
	srv *httptest.Server

	mu              sync.Mutex
	requireApproval bool
	// identities maps bearer tokens to the user email the server records.
	identities map[string]string
	admins     map[string]bool
	flags      map[string]map[string]any // key → flag JSON object
	crs        map[int64]*stubCR
	nextID     int64

	// Counters of mutating calls, and of list calls.
	posts, patches, cancels, lists, gets, deletes int
	// reviews counts approve/reject calls; the operator must never make one
	// (checked when the test ends).
	reviews int
	// stallNext makes the next proposal stall after it is stored, past the
	// client's timeout: the request exists, the reply never arrives.
	stallNext time.Duration
	// listGate, when set, is called (without the lock) before every pending
	// list, letting a test line up concurrent reconcilers.
	listGate func()
}

type stubCR struct {
	ID          int64           `json:"id"`
	Environment string          `json:"environment_id"`
	FlagKey     string          `json:"flag_key"`
	Action      string          `json:"action"`
	Patch       json.RawMessage `json:"patch"`
	RequestedBy string          `json:"requested_by"`
	Status      string          `json:"status"`
	ReviewedBy  *string         `json:"reviewed_by"`
	Reason      *string         `json:"reason"`
	CreatedAt   string          `json:"created_at"`
	ReviewedAt  *string         `json:"reviewed_at"`
}

const (
	operatorToken = "tok_rw"
	operatorEmail = "operator@example.com"
	humanToken    = "tok_human"
	humanEmail    = "human@example.com"
	// sameAccountToken is a second token of the operator's user: a person or
	// another tool acting with the same Checkgate account.
	sameAccountToken = "tok_rw_2"
	// otherToken belongs to a different user (a rotation to another account).
	otherToken = "tok_other"
	otherEmail = "other@example.com"
)

func newStubCheckgate(t *testing.T, requireApproval bool) *stubCheckgate {
	t.Helper()
	s := &stubCheckgate{
		t:               t,
		requireApproval: requireApproval,
		identities: map[string]string{
			operatorToken: operatorEmail, humanToken: humanEmail,
			sameAccountToken: operatorEmail, otherToken: otherEmail,
		},
		admins: map[string]bool{},
		flags:  map[string]map[string]any{},
		crs:    map[int64]*stubCR{},
		nextID: 100,
	}
	s.srv = httptest.NewServer(http.HandlerFunc(s.serve))
	t.Cleanup(s.srv.Close)
	t.Cleanup(func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.reviews != 0 {
			t.Errorf("the operator approved or rejected %d change request(s)", s.reviews)
		}
	})
	return s
}

func (s *stubCheckgate) URL() string { return s.srv.URL }

// seedFlag stores a flag directly (as if created earlier).
func (s *stubCheckgate) seedFlag(key string, obj map[string]any) {
	s.mu.Lock()
	defer s.mu.Unlock()
	obj["key"] = key
	s.flags[key] = obj
}

// seedRequest stores a pending change request directly.
func (s *stubCheckgate) seedRequest(key, action, requestedBy, patch string) int64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.storeCR(key, action, requestedBy, json.RawMessage(patch)).ID
}

// seedRequestAt stores a pending change request with the given created_at.
func (s *stubCheckgate) seedRequestAt(key, action, requestedBy, patch, createdAt string) int64 {
	s.mu.Lock()
	defer s.mu.Unlock()
	cr := s.storeCR(key, action, requestedBy, json.RawMessage(patch))
	cr.CreatedAt = createdAt
	return cr.ID
}

func (s *stubCheckgate) storeCR(key, action, requestedBy string, patch json.RawMessage) *stubCR {
	s.nextID++
	cr := &stubCR{
		ID: s.nextID, Environment: "env1", FlagKey: key, Action: action,
		Patch: patch, RequestedBy: requestedBy, Status: "pending",
		CreatedAt: time.Now().UTC().Format(time.RFC3339Nano),
	}
	s.crs[cr.ID] = cr
	return cr
}

// pending returns the pending requests, oldest first.
func (s *stubCheckgate) pending() []stubCR {
	s.mu.Lock()
	defer s.mu.Unlock()
	var out []stubCR
	for _, cr := range s.crs {
		if cr.Status == "pending" {
			out = append(out, *cr)
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out
}

func (s *stubCheckgate) exists(id int64) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	_, ok := s.crs[id]
	return ok
}

func (s *stubCheckgate) listCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.lists
}

// getCount counts flag reads: one per reconcile that gets past the
// finalizer and token checks.
func (s *stubCheckgate) getCount() int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.gets
}

func (s *stubCheckgate) flag(key string) map[string]any {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.flags[key]
}

// approve applies a pending request, as a reviewer would.
func (s *stubCheckgate) approve(id int64) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cr := s.crs[id]
	if cr == nil || cr.Status != "pending" {
		s.t.Fatalf("approve: change request %d is not pending", id)
	}
	var patch map[string]any
	if err := json.Unmarshal(cr.Patch, &patch); err != nil {
		s.t.Fatal(err)
	}
	if cr.Action == "create" {
		s.flags[cr.FlagKey] = patch
	} else {
		for k, v := range patch {
			if k != "key" {
				s.flags[cr.FlagKey][k] = v
			}
		}
	}
	reviewer := "reviewer@example.com"
	cr.Status, cr.ReviewedBy = "approved", &reviewer
}

func (s *stubCheckgate) reject(id int64, reason string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	cr := s.crs[id]
	if cr == nil || cr.Status != "pending" {
		s.t.Fatalf("reject: change request %d is not pending", id)
	}
	reviewer := "reviewer@example.com"
	cr.Status, cr.ReviewedBy, cr.Reason = "rejected", &reviewer, &reason
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	json.NewEncoder(w).Encode(v)
}

func (s *stubCheckgate) serve(w http.ResponseWriter, r *http.Request) {
	caller, ok := s.identities[strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")]
	if !ok {
		w.WriteHeader(http.StatusUnauthorized)
		return
	}
	parts := strings.Split(strings.TrimPrefix(r.URL.Path, "/api/environments/"), "/")
	if len(parts) < 2 || parts[0] != "env1" {
		w.WriteHeader(http.StatusNotFound)
		return
	}

	if parts[1] == "change-requests" && r.Method == http.MethodGet && s.listGate != nil &&
		r.URL.Query().Get("status") == "pending" {
		s.listGate()
	}

	s.mu.Lock()
	// queued replies to a stored proposal; it is sent after the lock is
	// released, late if stallNext was set.
	var queued *stubCR
	var stall time.Duration
	defer func() {
		s.mu.Unlock()
		if queued == nil {
			return
		}
		if stall > 0 {
			time.Sleep(stall) // the request is stored; the reply is late
		}
		writeJSON(w, http.StatusAccepted, queued)
	}()

	switch {
	case parts[1] == "change-requests" && len(parts) == 4 && r.Method == http.MethodPost &&
		(parts[3] == "approve" || parts[3] == "reject"):
		s.reviews++
		w.WriteHeader(http.StatusForbidden)

	case parts[1] == "change-requests" && len(parts) == 2 && r.Method == http.MethodGet:
		s.lists++
		status := r.URL.Query().Get("status")
		out := []stubCR{}
		for _, cr := range s.crs {
			if status == "" || cr.Status == status {
				out = append(out, *cr)
			}
		}
		sort.Slice(out, func(i, j int) bool { return out[i].ID > out[j].ID }) // newest first
		writeJSON(w, http.StatusOK, out)

	case parts[1] == "change-requests" && len(parts) == 3 && r.Method == http.MethodDelete:
		id, _ := strconv.ParseInt(parts[2], 10, 64)
		cr := s.crs[id]
		if cr == nil || cr.Status != "pending" || (cr.RequestedBy != caller && !s.admins[caller]) {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		s.cancels++
		delete(s.crs, id)
		w.WriteHeader(http.StatusNoContent)

	case parts[1] == "flags" && len(parts) == 2 && r.Method == http.MethodPost:
		s.posts++
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			w.WriteHeader(http.StatusUnprocessableEntity)
			return
		}
		key, _ := body["key"].(string)
		if _, exists := s.flags[key]; exists {
			w.WriteHeader(http.StatusConflict)
			return
		}
		inert := body["is_enabled"] != true && body["disabled_value"] == nil
		if s.requireApproval && !inert {
			for _, cr := range s.crs {
				if cr.FlagKey == key && cr.Action == "create" && cr.Status == "pending" {
					w.WriteHeader(http.StatusConflict) // one pending creation per key
					return
				}
			}
			// The server stores its own serialization of the new flag:
			// defaults filled in, keys reordered.
			for k, def := range map[string]any{
				"rules": []any{}, "flag_type": "boolean", "rollout_percentage": nil,
				"description": nil, "tags": []any{}, "owner_email": nil,
			} {
				if _, ok := body[k]; !ok {
					body[k] = def
				}
			}
			patch, _ := json.Marshal(body)
			cr := s.storeCR(key, "create", caller, patch)
			stall, s.stallNext = s.stallNext, 0
			c := *cr
			queued = &c
			return
		}
		s.flags[key] = body
		writeJSON(w, http.StatusOK, body)

	case parts[1] == "flags" && len(parts) == 3 && r.Method == http.MethodGet:
		s.gets++
		f, ok := s.flags[parts[2]]
		if !ok {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		writeJSON(w, http.StatusOK, f)

	case parts[1] == "flags" && len(parts) == 3 && r.Method == http.MethodPatch:
		s.patches++
		key := parts[2]
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			w.WriteHeader(http.StatusUnprocessableEntity)
			return
		}
		f, ok := s.flags[key]
		if !ok {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		if s.requireApproval {
			// JSONB does not keep key order: re-encode (sorted keys).
			patch, _ := json.Marshal(body)
			cr := s.storeCR(key, "update", caller, patch)
			stall, s.stallNext = s.stallNext, 0
			c := *cr
			queued = &c
			return
		}
		for k, v := range body {
			if k != "key" {
				f[k] = v
			}
		}
		writeJSON(w, http.StatusOK, f)

	case parts[1] == "flags" && len(parts) == 3 && r.Method == http.MethodDelete:
		if s.requireApproval {
			w.WriteHeader(http.StatusConflict)
			return
		}
		s.deletes++
		delete(s.flags, parts[2])
		w.WriteHeader(http.StatusNoContent)

	default:
		w.WriteHeader(http.StatusNotFound)
	}
}
