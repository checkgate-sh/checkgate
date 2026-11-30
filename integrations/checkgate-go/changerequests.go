package checkgate

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
)

// Change request statuses, as the server reports them. A withdrawn
// (cancelled) request is deleted, so it is never listed.
const (
	ChangeRequestPending  = "pending"
	ChangeRequestApproved = "approved"
	ChangeRequestRejected = "rejected"
)

// Change request actions.
const (
	// ChangeRequestUpdate is a queued PATCH: Patch is merged onto the flag.
	ChangeRequestUpdate = "update"
	// ChangeRequestCreate is a queued creation: Patch is the whole new flag.
	ChangeRequestCreate = "create"
)

// ChangeRequest is a flag mutation captured for review in an environment that
// requires approval (or proposed by a propose-scoped token).
type ChangeRequest struct {
	ID            int64  `json:"id"`
	EnvironmentID string `json:"environment_id"`
	FlagKey       string `json:"flag_key"`
	// Action is ChangeRequestUpdate or ChangeRequestCreate.
	Action string `json:"action"`
	// Patch is the request body the server stored: for an update, the PATCH
	// body exactly as sent; for a create, the server's serialization of the
	// new flag (defaults filled in). Key order is not preserved.
	Patch json.RawMessage `json:"patch"`
	// RequestedBy is the identity the server recorded for the requester: the
	// email of the user behind the session or personal access token.
	RequestedBy string  `json:"requested_by"`
	Status      string  `json:"status"`
	ReviewedBy  *string `json:"reviewed_by,omitempty"`
	Reason      *string `json:"reason,omitempty"`
	CreatedAt   string  `json:"created_at"`
	ReviewedAt  *string `json:"reviewed_at,omitempty"`
}

func changeRequestsPath(envID string) string {
	return fmt.Sprintf("/api/environments/%s/change-requests", url.PathEscape(envID))
}

// ListChangeRequests lists an environment's change requests, newest first.
// status filters by ChangeRequestPending, ChangeRequestApproved or
// ChangeRequestRejected; "" lists every status.
func (c *Client) ListChangeRequests(ctx context.Context, envID, status string) ([]ChangeRequest, error) {
	path := changeRequestsPath(envID)
	if status != "" {
		path += "?status=" + url.QueryEscape(status)
	}
	var out []ChangeRequest
	if _, err := c.do(ctx, http.MethodGet, path, nil, &out); err != nil {
		return nil, err
	}
	return out, nil
}

// CancelChangeRequest withdraws a pending change request. The server deletes
// it. Only the requester's own pending request can be withdrawn — except that
// a workspace admin's read_write token may withdraw anyone's, so callers that
// mean to withdraw only their own must check RequestedBy first. A request
// that is no longer pending (approved, rejected, already withdrawn) or is not
// the caller's is a NotFound error.
func (c *Client) CancelChangeRequest(ctx context.Context, envID string, id int64) error {
	path := fmt.Sprintf("%s/%d", changeRequestsPath(envID), id)
	_, err := c.do(ctx, http.MethodDelete, path, nil, nil)
	return err
}

// CreateFlagOrPropose is CreateFlag that also returns the change request when
// the server queues the creation for approval (HTTP 202), instead of
// ErrApprovalRequired. Exactly one of the returned flag and change request is
// non-nil when err is nil.
func (c *Client) CreateFlagOrPropose(ctx context.Context, envID string, flag *Flag) (*Flag, *ChangeRequest, error) {
	return c.writeFlag(ctx, http.MethodPost, flagsPath(envID), flag)
}

// ReplaceFlagOrPropose is ReplaceFlag that also returns the change request
// when the server queues the change for approval (HTTP 202), instead of
// ErrApprovalRequired. Exactly one of the returned flag and change request is
// non-nil when err is nil.
func (c *Client) ReplaceFlagOrPropose(ctx context.Context, envID, key string, flag *Flag) (*Flag, *ChangeRequest, error) {
	return c.writeFlag(ctx, http.MethodPatch, flagPath(envID, key), newFlagReplacement(flag))
}

// writeFlag sends a flag write and decodes the response as the written flag
// or, on 202 Accepted, as the change request that captured it.
func (c *Client) writeFlag(ctx context.Context, method, path string, body any) (*Flag, *ChangeRequest, error) {
	var raw json.RawMessage
	status, err := c.do(ctx, method, path, body, &raw)
	if err != nil {
		return nil, nil, err
	}
	if status == http.StatusAccepted {
		var cr ChangeRequest
		if err := json.Unmarshal(raw, &cr); err != nil {
			return nil, nil, fmt.Errorf("checkgate: decoding change request: %w", err)
		}
		return nil, &cr, nil
	}
	var f Flag
	if len(raw) > 0 {
		if err := json.Unmarshal(raw, &f); err != nil {
			return nil, nil, fmt.Errorf("checkgate: decoding response: %w", err)
		}
	}
	return &f, nil, nil
}
