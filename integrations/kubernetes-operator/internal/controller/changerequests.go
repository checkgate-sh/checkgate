package controller

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"time"

	apierrors "k8s.io/apimachinery/pkg/api/errors"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/log"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
	checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"
)

// Change requests in environments that require approval
//
// There, a create or update the operator sends is not applied: the server
// stores it as a pending change request (202) that a person must approve.
// The operator therefore never submits blindly, and it never approves,
// rejects or applies anything itself.
//
// Ownership. A change request is the operator's own only when the operator
// recorded its ID in the FeatureFlag's status: from the server's reply to the
// operator's proposal, or — when that reply was lost — by matching the request
// to the proposal record written to status before the proposal was sent (see
// resolveProposal). The requester identity is NOT ownership: a person or
// another tool may use the same Checkgate account (another token of the same
// user), and their requests are never withdrawn. Only own requests are
// withdrawn: when the spec changes, when the flag is already in sync, when the
// FeatureFlag is deleted, or when it loses a conflict (conflicts.go).
//
// Each reconcile of a flag that is out of sync:
//
//  1. resolves an earlier proposal whose reply was never recorded;
//  2. keeps waiting on the operator's own pending request if it still
//     produces the spec, and withdraws it otherwise;
//  3. waits on any other pending request that would produce exactly the spec
//     (someone else's, or one the operator cannot prove it made) instead of
//     proposing a duplicate; that request is never withdrawn;
//  4. otherwise writes a proposal record to status and proposes. The status
//     write is an optimistic-concurrency check: of two reconcilers holding
//     the same object version (two replicas without leader election), only
//     one can write it, so only one proposes.

// proposalClockSkew is the tolerated difference between the operator's clock
// (status.proposal.startedAt) and the server's (a request's created_at).
const proposalClockSkew = 2 * time.Minute

// defaultProposalGrace is how long an unconfirmed proposal is waited for
// before it is presumed lost: the client timeout plus a margin, since the
// server can store a request just before the client gives up.
const defaultProposalGrace = checkgate.DefaultTimeout + 15*time.Second

func (r *FeatureFlagReconciler) proposalGrace() time.Duration {
	if r.ProposalGrace > 0 {
		return r.ProposalGrace
	}
	return defaultProposalGrace
}

// findPending returns the pending request with the given ID, or nil.
func findPending(pending []checkgate.ChangeRequest, id int64) *checkgate.ChangeRequest {
	if id == 0 {
		return nil
	}
	for i := range pending {
		if pending[i].ID == id && pending[i].Status == checkgate.ChangeRequestPending {
			return &pending[i]
		}
	}
	return nil
}

// ownPending returns the operator's own pending request recorded in status,
// or nil when there is none or it is no longer pending.
func ownPending(ff *flagsv1alpha1.FeatureFlag, pending []checkgate.ChangeRequest) *checkgate.ChangeRequest {
	if !ff.Status.PendingChangeRequestOwned {
		return nil
	}
	return findPending(pending, ff.Status.PendingChangeRequestID)
}

func maxID(pending []checkgate.ChangeRequest) int64 {
	var m int64
	for i := range pending {
		if pending[i].ID > m {
			m = pending[i].ID
		}
	}
	return m
}

// resolveProposal settles status.proposal, a proposal whose reply the
// operator never recorded (it timed out, or the process stopped). The request
// it produced is claimed as the operator's own if it can be told apart from
// everyone else's: pending, for the proposal's flag, newer than every request
// that was pending when the proposal was sent, by the expected requester when
// that is known, and — the spec unchanged since — producing the spec. Of
// several such requests the oldest is claimed; the others are left alone.
//
// ds is nil when the desired state cannot be computed (then nothing is
// claimed). When wait is true and nothing is found yet, it returns how long
// to wait for the request to appear before presuming the proposal lost.
func (r *FeatureFlagReconciler) resolveProposal(ctx context.Context, ff *flagsv1alpha1.FeatureFlag,
	pending []checkgate.ChangeRequest, ds *desiredState, current *checkgate.Flag, wait bool) time.Duration {
	p := ff.Status.Proposal
	if p == nil {
		return 0
	}
	sameTarget := p.EnvironmentID == ff.Spec.EnvironmentID && p.Key == ff.Spec.Key && p.Generation == ff.Generation
	// Only a recent record is resolved by claiming: the proposal's request is
	// created within the client timeout of startedAt. An old record (the
	// operator was down) is forgotten rather than matched against whatever
	// was proposed since.
	window := r.proposalGrace() + proposalClockSkew
	recent := time.Since(p.StartedAt.Time) <= window
	if sameTarget && ds != nil && recent {
		var claim *checkgate.ChangeRequest
		candidates := 0
		for i := range pending {
			cr := &pending[i]
			if cr.FlagKey != p.Key || cr.Status != checkgate.ChangeRequestPending || cr.ID <= p.AfterChangeRequestID {
				continue
			}
			if p.RequestedBy != "" && cr.RequestedBy != p.RequestedBy {
				continue
			}
			if !createdNear(cr, p.StartedAt.Time, window) || !requestMatches(*ds, cr, current) {
				continue
			}
			candidates++
			if claim == nil || cr.ID < claim.ID {
				claim = cr
			}
		}
		// With the requester unknown (the first proposal ever), claim only an
		// unambiguous match.
		if p.RequestedBy == "" && candidates > 1 {
			claim = nil
		}
		if claim != nil {
			log.FromContext(ctx).Info("recognised the change request of an unconfirmed proposal",
				"key", ff.Spec.Key, "changeRequest", claim.ID)
			ff.Status.Proposal = nil
			ff.Status.PendingChangeRequestID = claim.ID
			ff.Status.PendingChangeRequestOwned = true
			return 0
		}
		if wait {
			if age := time.Since(p.StartedAt.Time); age >= 0 && age < r.proposalGrace() {
				return r.proposalGrace() - age
			}
		}
	}
	// The proposal produced no recognisable request: it failed, or the spec,
	// flag or environment changed before its outcome was known. Any request
	// it did produce is left for a reviewer (it is never withdrawn unproven).
	ff.Status.Proposal = nil
	return 0
}

// createdNear reports whether cr was created within window after start
// (allowing for clock skew between the operator and the server). A request
// whose creation time cannot be read is not claimed.
func createdNear(cr *checkgate.ChangeRequest, start time.Time, window time.Duration) bool {
	created, err := time.Parse(time.RFC3339Nano, cr.CreatedAt)
	if err != nil {
		return false
	}
	return !created.Before(start.Add(-proposalClockSkew)) && !created.After(start.Add(window))
}

// withdraw cancels one of the operator's own pending requests. One that is
// already gone (approved, rejected or withdrawn meanwhile) is fine; so is one
// the current token may not withdraw (rotated to another user's token: the
// server then also answers not found) — it is left for a reviewer.
func (r *FeatureFlagReconciler) withdraw(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag, cr *checkgate.ChangeRequest) error {
	err := api.CancelChangeRequest(ctx, ff.Spec.EnvironmentID, cr.ID)
	if err != nil && !checkgate.NotFound(err) {
		return fmt.Errorf("withdrawing change request %d: %w", cr.ID, err)
	}
	if err == nil {
		log.FromContext(ctx).Info("withdrew own change request", "key", ff.Spec.Key, "changeRequest", cr.ID)
	}
	ff.Status.PendingChangeRequestID = 0
	ff.Status.PendingChangeRequestOwned = false
	return nil
}

// withdrawOwn withdraws the operator's own pending request for the flag, if
// it has one (including the request of an unconfirmed proposal it can
// recognise). Requests it merely waited on are left alone. ds may be nil.
func (r *FeatureFlagReconciler) withdrawOwn(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag,
	ds *desiredState, current *checkgate.Flag) error {
	if ff.Status.Proposal == nil && !(ff.Status.PendingChangeRequestOwned && ff.Status.PendingChangeRequestID != 0) {
		return nil
	}
	pending, err := api.ListChangeRequests(ctx, ff.Spec.EnvironmentID, checkgate.ChangeRequestPending)
	if err != nil {
		return fmt.Errorf("listing change requests: %w", err)
	}
	r.resolveProposal(ctx, ff, pending, ds, current, false)
	if own := ownPending(ff, pending); own != nil {
		return r.withdraw(ctx, api, ff, own)
	}
	return nil
}

// proposeOrApply moves a flag that is missing or out of sync toward the
// spec: directly where changes apply at once, through exactly one pending
// change request where they need approval.
func (r *FeatureFlagReconciler) proposeOrApply(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag,
	desired, current *checkgate.Flag, ds desiredState) (ctrl.Result, error) {
	logger := log.FromContext(ctx)
	env := ff.Spec.EnvironmentID

	pending, err := api.ListChangeRequests(ctx, env, checkgate.ChangeRequestPending)
	if err != nil {
		return r.markFailed(ctx, ff, "ListChangeRequestsFailed", err)
	}

	// 1. An earlier proposal whose reply never arrived.
	if wait := r.resolveProposal(ctx, ff, pending, &ds, current, true); wait > 0 {
		return r.markWaitingFor(ctx, ff, "ProposalUnconfirmed",
			"Waiting for Checkgate to show the change request of a proposal whose reply was lost", wait)
	}

	// 2. The operator's own request: keep it while it produces the spec. One
	// proposed for this very spec counts as producing it even if the
	// comparison says otherwise, so a comparison blind spot can never make
	// the operator withdraw and re-propose its own request in a loop.
	if own := ownPending(ff, pending); own != nil {
		proposedForSpec := ff.Status.ObservedGeneration == ff.Generation && own.FlagKey == ff.Spec.Key
		if requestMatches(ds, own, current) || proposedForSpec {
			return r.markPending(ctx, ff, own, true)
		}
		if err := r.withdraw(ctx, api, ff, own); err != nil {
			return r.markFailed(ctx, ff, "WithdrawFailed", err)
		}
	}

	// 3. Someone else's pending request already makes exactly this change:
	// wait on it rather than propose a duplicate.
	var other *checkgate.ChangeRequest
	for i := range pending {
		cr := &pending[i]
		if cr.FlagKey != ff.Spec.Key || cr.Status != checkgate.ChangeRequestPending ||
			(ff.Status.PendingChangeRequestOwned && cr.ID == ff.Status.PendingChangeRequestID) {
			continue
		}
		if requestMatches(ds, cr, current) && (other == nil || cr.ID < other.ID) {
			other = cr
		}
	}
	if other != nil {
		return r.markPending(ctx, ff, other, false)
	}

	// A reviewer rejected this very spec: do not propose it again.
	if ff.Status.RejectedChangeRequestID != 0 && ff.Status.RejectedGeneration == ff.Generation {
		return ctrl.Result{RequeueAfter: r.resyncInterval()}, nil
	}

	// The request we were waiting on is no longer pending: approved (and the
	// flag changed again since), withdrawn, or rejected. Only a rejection of
	// this spec stops the operator from proposing it again.
	if id := ff.Status.PendingChangeRequestID; id != 0 {
		ff.Status.PendingChangeRequestID = 0
		ff.Status.PendingChangeRequestOwned = false
		rejected, err := api.ListChangeRequests(ctx, env, checkgate.ChangeRequestRejected)
		if err != nil {
			return r.markFailed(ctx, ff, "ListChangeRequestsFailed", err)
		}
		for i := range rejected {
			if rejected[i].ID == id && requestMatches(ds, &rejected[i], current) {
				return r.markRejected(ctx, ff, &rejected[i])
			}
		}
	}

	// 4. Record the proposal, then send it. If another reconciler changed the
	// object since it was read, the write fails and nothing is sent.
	ff.Status.Proposal = &flagsv1alpha1.ProposalRecord{
		Generation:           ff.Generation,
		EnvironmentID:        env,
		Key:                  ff.Spec.Key,
		AfterChangeRequestID: maxID(pending),
		RequestedBy:          ff.Status.RequestedBy,
		StartedAt:            metav1.Now(),
	}
	if err := r.Status().Update(ctx, ff); err != nil {
		if apierrors.IsConflict(err) {
			logger.Info("FeatureFlag changed while reconciling; retrying before proposing", "key", ff.Spec.Key)
			return ctrl.Result{Requeue: true}, nil
		}
		return ctrl.Result{}, err
	}

	var cr *checkgate.ChangeRequest
	reason := "UpdateFailed"
	if current == nil {
		reason = "CreateFailed"
		_, cr, err = api.CreateFlagOrPropose(ctx, env, desired)
	} else {
		_, cr, err = api.ReplaceFlagOrPropose(ctx, env, ff.Spec.Key, desired)
	}
	if err != nil {
		if refused(err) {
			// The server answered: nothing was stored.
			ff.Status.Proposal = nil
		}
		if current == nil && isConflict(err) {
			// The server allows one pending creation per key, and step 3 found
			// no pending creation that produces this spec.
			return r.markWaiting(ctx, ff, "CreationPending", creationPendingMessage(ff, pending))
		}
		// Otherwise the outcome may be unknown (e.g. a timeout after the server
		// stored the request): the proposal record resolves it next time.
		return r.markFailed(ctx, ff, reason, err)
	}
	ff.Status.Proposal = nil
	if cr == nil {
		if current == nil {
			logger.Info("created flag in Checkgate", "key", ff.Spec.Key)
		}
		return r.markSynced(ctx, ff)
	}
	ff.Status.RequestedBy = cr.RequestedBy
	logger.Info("proposed change request in Checkgate", "key", ff.Spec.Key, "changeRequest", cr.ID, "action", cr.Action)
	return r.markPending(ctx, ff, cr, true)
}

// refused reports whether the server answered a write with a client error,
// meaning it stored nothing. Timeouts, transport errors and 5xx leave the
// outcome unknown.
func refused(err error) bool {
	var apiErr *checkgate.APIError
	if !errors.As(err, &apiErr) {
		return false
	}
	s := apiErr.StatusCode
	return s >= 400 && s < 500 && s != http.StatusRequestTimeout && s != http.StatusTooManyRequests
}

func isConflict(err error) bool {
	var apiErr *checkgate.APIError
	return errors.As(err, &apiErr) && apiErr.StatusCode == http.StatusConflict
}

func creationPendingMessage(ff *flagsv1alpha1.FeatureFlag, pending []checkgate.ChangeRequest) string {
	for _, cr := range pending {
		if cr.FlagKey == ff.Spec.Key && cr.Action == checkgate.ChangeRequestCreate {
			return fmt.Sprintf("Creation of this flag is already pending approval in Checkgate (change request %d, requested by %s); the operator proposes nothing until it is resolved", cr.ID, cr.RequestedBy)
		}
	}
	return "Creation of this flag is already pending approval in Checkgate; the operator proposes nothing until it is resolved"
}

// markPending records the request the operator waits on: its own (owned) or
// an equivalent one someone else proposed.
func (r *FeatureFlagReconciler) markPending(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, cr *checkgate.ChangeRequest, owned bool) (ctrl.Result, error) {
	ff.Status.PendingChangeRequestID = cr.ID
	ff.Status.PendingChangeRequestOwned = owned
	ff.Status.RejectedChangeRequestID = 0
	ff.Status.RejectedGeneration = 0
	msg := fmt.Sprintf("Waiting for a reviewer to approve Checkgate change request %d (%s)", cr.ID, cr.Action)
	if !owned {
		msg = fmt.Sprintf("Waiting for a reviewer to approve Checkgate change request %d (%s), proposed by %s, which already makes this change; the operator proposes nothing while it is pending",
			cr.ID, cr.Action, cr.RequestedBy)
	}
	return r.markWaiting(ctx, ff, "ApprovalPending", msg)
}

func (r *FeatureFlagReconciler) markRejected(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, cr *checkgate.ChangeRequest) (ctrl.Result, error) {
	ff.Status.Synced = false
	ff.Status.ObservedGeneration = ff.Generation
	ff.Status.PendingChangeRequestID = 0
	ff.Status.PendingChangeRequestOwned = false
	ff.Status.RejectedChangeRequestID = cr.ID
	ff.Status.RejectedGeneration = ff.Generation
	msg := fmt.Sprintf("Checkgate change request %d for this spec was rejected", cr.ID)
	if cr.ReviewedBy != nil {
		msg += " by " + *cr.ReviewedBy
	}
	if cr.Reason != nil && *cr.Reason != "" {
		msg += ": " + *cr.Reason
	}
	msg += "; change the spec to propose again"
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type:    "Ready",
		Status:  metav1.ConditionFalse,
		Reason:  "ChangeRequestRejected",
		Message: msg,
	})
	if err := r.Status().Update(ctx, ff); err != nil {
		return ctrl.Result{}, err
	}
	return ctrl.Result{RequeueAfter: r.resyncInterval()}, nil
}

// markWaiting reports a state that only someone in Checkgate can resolve:
// not an error to back off from, but worth polling for.
func (r *FeatureFlagReconciler) markWaiting(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, reason, msg string) (ctrl.Result, error) {
	return r.markWaitingFor(ctx, ff, reason, msg, r.pendingPollInterval())
}

func (r *FeatureFlagReconciler) markWaitingFor(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, reason, msg string, after time.Duration) (ctrl.Result, error) {
	ff.Status.Synced = false
	ff.Status.ObservedGeneration = ff.Generation
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type:    "Ready",
		Status:  metav1.ConditionFalse,
		Reason:  reason,
		Message: msg,
	})
	if err := r.Status().Update(ctx, ff); err != nil {
		return ctrl.Result{}, err
	}
	return ctrl.Result{RequeueAfter: after}, nil
}
