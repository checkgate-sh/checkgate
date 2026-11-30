package checkgate

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"testing"
)

const pendingCR = `{"id":7,"environment_id":"env1","flag_key":"f","action":"update",
	"patch":{"is_enabled":true},"requested_by":"ops@example.com","status":"pending",
	"reviewed_by":null,"reason":null,"created_at":"2026-11-30T00:00:00Z","reviewed_at":null}`

func TestListChangeRequests(t *testing.T) {
	var gotPath, gotQuery string
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		gotPath, gotQuery = r.URL.Path, r.URL.RawQuery
		w.Write([]byte("[" + pendingCR + "]"))
	})
	crs, err := c.ListChangeRequests(context.Background(), "env1", ChangeRequestPending)
	if err != nil {
		t.Fatalf("ListChangeRequests: %v", err)
	}
	if gotPath != "/api/environments/env1/change-requests" || gotQuery != "status=pending" {
		t.Errorf("request = %s?%s", gotPath, gotQuery)
	}
	if len(crs) != 1 || crs[0].ID != 7 || crs[0].RequestedBy != "ops@example.com" ||
		crs[0].Action != ChangeRequestUpdate || crs[0].Status != ChangeRequestPending {
		t.Fatalf("decoded %+v", crs)
	}
	if string(crs[0].Patch) != `{"is_enabled":true}` {
		t.Errorf("patch = %s", crs[0].Patch)
	}

	if _, err := c.ListChangeRequests(context.Background(), "env1", ""); err != nil {
		t.Fatal(err)
	}
	if gotQuery != "" {
		t.Errorf("unfiltered list sent query %q", gotQuery)
	}
}

func TestCancelChangeRequest(t *testing.T) {
	var gotMethod, gotPath string
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		gotMethod, gotPath = r.Method, r.URL.Path
		if r.URL.Path == "/api/environments/env1/change-requests/8" {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		w.WriteHeader(http.StatusNoContent)
	})
	if err := c.CancelChangeRequest(context.Background(), "env1", 7); err != nil {
		t.Fatalf("CancelChangeRequest: %v", err)
	}
	if gotMethod != http.MethodDelete || gotPath != "/api/environments/env1/change-requests/7" {
		t.Errorf("request = %s %s", gotMethod, gotPath)
	}
	if err := c.CancelChangeRequest(context.Background(), "env1", 8); !NotFound(err) {
		t.Errorf("cancelling a resolved request: want NotFound, got %v", err)
	}
}

func TestReplaceFlagOrProposeQueued(t *testing.T) {
	var body map[string]json.RawMessage
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		json.NewDecoder(r.Body).Decode(&body)
		w.WriteHeader(http.StatusAccepted)
		w.Write([]byte(pendingCR))
	})
	f, cr, err := c.ReplaceFlagOrPropose(context.Background(), "env1", "f", &Flag{Key: "f", IsEnabled: true})
	if err != nil {
		t.Fatalf("ReplaceFlagOrPropose: %v", err)
	}
	if f != nil || cr == nil || cr.ID != 7 || cr.RequestedBy != "ops@example.com" {
		t.Fatalf("flag=%v cr=%+v", f, cr)
	}
	// Same replacement body as ReplaceFlag: cleared fields are sent explicitly.
	if string(body["rules"]) != "[]" || string(body["description"]) != "null" {
		t.Errorf("body = %v", body)
	}
}

func TestReplaceFlagOrProposeApplied(t *testing.T) {
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		json.NewEncoder(w).Encode(Flag{Key: "f", IsEnabled: true})
	})
	f, cr, err := c.ReplaceFlagOrPropose(context.Background(), "env1", "f", &Flag{Key: "f", IsEnabled: true})
	if err != nil || cr != nil || f == nil || !f.IsEnabled {
		t.Fatalf("flag=%v cr=%v err=%v", f, cr, err)
	}
}

func TestCreateFlagOrProposeQueued(t *testing.T) {
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/api/environments/env1/flags" {
			t.Errorf("request = %s %s", r.Method, r.URL.Path)
		}
		w.WriteHeader(http.StatusAccepted)
		w.Write([]byte(pendingCR))
	})
	f, cr, err := c.CreateFlagOrPropose(context.Background(), "env1", &Flag{Key: "f", IsEnabled: true})
	if err != nil || f != nil || cr == nil || cr.ID != 7 {
		t.Fatalf("flag=%v cr=%v err=%v", f, cr, err)
	}
	// The sentinel-returning variant still reports the same response as
	// ErrApprovalRequired, comparable with ==.
	if _, err := c.CreateFlag(context.Background(), "env1", &Flag{Key: "f"}); err != ErrApprovalRequired {
		t.Fatalf("CreateFlag: want ErrApprovalRequired, got %v", err)
	}
}

func TestCreateFlagOrProposeConflict(t *testing.T) {
	c, _ := newTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(http.StatusConflict)
	})
	_, _, err := c.CreateFlagOrPropose(context.Background(), "env1", &Flag{Key: "f"})
	var apiErr *APIError
	if !errors.As(err, &apiErr) || apiErr.StatusCode != http.StatusConflict {
		t.Fatalf("want 409 APIError, got %v", err)
	}
}
