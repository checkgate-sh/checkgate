package controller

import (
	"context"
	"errors"
	"fmt"
	"net/http"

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
// The operator therefore never submits blindly. Each reconcile:
//
//  1. lists the environment's pending change requests and picks out the
//     operator's own for this flag: those whose requester is the identity
//     the server recorded for the operator's token (see requesterFor);
//  2. reuses the oldest own request that would produce the spec (compared
//     semantically, see semantic.go), and withdraws every other own request
//     for the flag: stale ones (the spec changed) and duplicates;
//  3. only when no own request matches, proposes the spec, then lists again
//     and repeats step 2, so concurrent proposals of the same spec converge
//     on the oldest one.
//
// It never approves, rejects or withdraws anyone else's request.

// requesterFor returns the identity the server records as requester of
// change requests made with this FeatureFlag's token, or "" if the operator
// has not learned it yet. The server reports it only in its reply to a
// proposal (there is no "who am I" endpoint for tokens), so it is cached per
// server URL and token for this process, and kept in status to survive a
// restart. The cache wins over status: status may predate a token rotation.
func (r *FeatureFlagReconciler) requesterFor(ff *flagsv1alpha1.FeatureFlag, tokenID string) string {
	if v, ok := r.identities.Load(tokenID); ok {
		return v.(string)
	}
	return ff.Status.RequestedBy
}

func (r *FeatureFlagReconciler) rememberRequester(ff *flagsv1alpha1.FeatureFlag, tokenID, requester string) {
	if requester == "" {
		return
	}
	r.identities.Store(tokenID, requester)
	ff.Status.RequestedBy = requester
}

// ownRequests filters pending to me's requests for ff's flag.
func ownRequests(ff *flagsv1alpha1.FeatureFlag, me string, pending []checkgate.ChangeRequest) []checkgate.ChangeRequest {
	if me == "" {
		return nil
	}
	var own []checkgate.ChangeRequest
	for _, cr := range pending {
		if cr.FlagKey == ff.Spec.Key && cr.RequestedBy == me && cr.Status == checkgate.ChangeRequestPending {
			own = append(own, cr)
		}
	}
	return own
}

// settleOwn keeps the oldest of me's pending requests for the flag that
// would produce the desired state and withdraws all the others. It returns
// the kept request, or nil when none matches (all own requests withdrawn).
// Keeping the lowest ID makes concurrent reconcilers agree on which one
// survives.
//
// trusted (0 for none) is a request the operator itself proposed for the
// current spec: it counts as matching even if the comparison says otherwise,
// so a comparison blind spot can never make the operator withdraw and
// re-propose its own request in a loop.
func (r *FeatureFlagReconciler) settleOwn(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag, me string,
	pending []checkgate.ChangeRequest, ds desiredState, current *checkgate.Flag, trusted int64) (*checkgate.ChangeRequest, error) {
	own := ownRequests(ff, me, pending)
	var keep *checkgate.ChangeRequest
	for i := range own {
		matches := requestMatches(ds, &own[i], current)
		if !matches && own[i].ID == trusted {
			log.FromContext(ctx).Info("keeping own change request that does not compare equal to the spec",
				"key", ff.Spec.Key, "changeRequest", own[i].ID)
			matches = true
		}
		if matches && (keep == nil || own[i].ID < keep.ID) {
			keep = &own[i]
		}
	}
	for i := range own {
		if keep != nil && own[i].ID == keep.ID {
			continue
		}
		if err := r.withdraw(ctx, api, ff, &own[i]); err != nil {
			return nil, err
		}
	}
	if keep == nil {
		return nil, nil
	}
	kept := *keep
	return &kept, nil
}

// withdraw cancels one of the operator's own pending requests. One that is
// already gone (approved, rejected or withdrawn meanwhile) is fine.
func (r *FeatureFlagReconciler) withdraw(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag, cr *checkgate.ChangeRequest) error {
	err := api.CancelChangeRequest(ctx, ff.Spec.EnvironmentID, cr.ID)
	if err != nil && !checkgate.NotFound(err) {
		return fmt.Errorf("withdrawing change request %d: %w", cr.ID, err)
	}
	if err == nil {
		log.FromContext(ctx).Info("withdrew stale change request", "key", ff.Spec.Key, "changeRequest", cr.ID)
	}
	return nil
}

// withdrawAllOwn withdraws every pending request of the operator's for the
// flag. Nothing to do while the operator's identity is unknown: it has then
// never proposed anything with this token in this process or for this
// object.
func (r *FeatureFlagReconciler) withdrawAllOwn(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag, tokenID string) error {
	me := r.requesterFor(ff, tokenID)
	if me == "" {
		return nil
	}
	pending, err := api.ListChangeRequests(ctx, ff.Spec.EnvironmentID, checkgate.ChangeRequestPending)
	if err != nil {
		return fmt.Errorf("listing change requests: %w", err)
	}
	own := ownRequests(ff, me, pending)
	for i := range own {
		if err := r.withdraw(ctx, api, ff, &own[i]); err != nil {
			return err
		}
	}
	return nil
}

// proposeOrApply moves a flag that is missing or out of sync toward the
// spec: directly where changes apply at once, through exactly one pending
// change request of the operator's where they need approval.
func (r *FeatureFlagReconciler) proposeOrApply(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag, tokenID string,
	desired, current *checkgate.Flag, ds desiredState) (ctrl.Result, error) {
	logger := log.FromContext(ctx)
	env := ff.Spec.EnvironmentID

	// 1–2. Reuse a pending request of ours for this spec; withdraw the rest.
	// Also covers a restart (status lost or stale) and a proposal whose
	// response never arrived (timeout): the request is found here instead of
	// being proposed again.
	pending, err := api.ListChangeRequests(ctx, env, checkgate.ChangeRequestPending)
	if err != nil {
		return r.markFailed(ctx, ff, "ListChangeRequestsFailed", err)
	}
	// The request recorded in status was proposed for this spec if nothing
	// has been reconciled since the spec last changed.
	var trusted int64
	if ff.Status.ObservedGeneration == ff.Generation {
		trusted = ff.Status.PendingChangeRequestID
	}
	keep, err := r.settleOwn(ctx, api, ff, r.requesterFor(ff, tokenID), pending, ds, current, trusted)
	if err != nil {
		return r.markFailed(ctx, ff, "WithdrawFailed", err)
	}
	if keep != nil {
		return r.markPending(ctx, ff, keep)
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

	// 3. Propose (or, where no approval is needed, apply).
	var cr *checkgate.ChangeRequest
	reason := "UpdateFailed"
	if current == nil {
		reason = "CreateFailed"
		_, cr, err = api.CreateFlagOrPropose(ctx, env, desired)
	} else {
		_, cr, err = api.ReplaceFlagOrPropose(ctx, env, ff.Spec.Key, desired)
	}
	if err != nil {
		if current == nil && isConflict(err) {
			// The server allows one pending creation per key, and it is not one
			// of ours for this spec (step 2 would have reused or withdrawn it).
			return r.markWaiting(ctx, ff, "CreationPending", creationPendingMessage(ff, pending))
		}
		// The outcome is uncertain (e.g. a timeout after the server queued the
		// request): the next attempt lists before proposing again.
		return r.markFailed(ctx, ff, reason, err)
	}
	if cr == nil {
		if current == nil {
			logger.Info("created flag in Checkgate", "key", ff.Spec.Key)
		}
		return r.markSynced(ctx, ff)
	}

	// Queued for approval. The reply names the requester the server recorded:
	// that is the operator's identity from now on.
	r.rememberRequester(ff, tokenID, cr.RequestedBy)
	logger.Info("proposed change request in Checkgate", "key", ff.Spec.Key, "changeRequest", cr.ID, "action", cr.Action)

	// List again: another reconciler that proposed the same spec between our
	// list and our proposal (a second replica without leader election), or an
	// earlier proposal of ours whose reply was lost before the identity was
	// known, shows up now. Every reconciler keeps the lowest ID and withdraws
	// the rest, so they converge on one request.
	keep = cr
	if again, lerr := api.ListChangeRequests(ctx, env, checkgate.ChangeRequestPending); lerr != nil {
		logger.Error(lerr, "re-listing change requests after proposing; duplicates are settled on the next reconcile")
	} else if k, werr := r.settleOwn(ctx, api, ff, cr.RequestedBy, again, ds, current, cr.ID); werr != nil {
		logger.Error(werr, "settling duplicate change requests; retried on the next reconcile")
	} else if k != nil {
		keep = k
	}
	return r.markPending(ctx, ff, keep)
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

func (r *FeatureFlagReconciler) markPending(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, cr *checkgate.ChangeRequest) (ctrl.Result, error) {
	ff.Status.PendingChangeRequestID = cr.ID
	ff.Status.RejectedChangeRequestID = 0
	ff.Status.RejectedGeneration = 0
	if cr.RequestedBy != "" {
		ff.Status.RequestedBy = cr.RequestedBy // cr is one of the operator's own
	}
	msg := fmt.Sprintf("Waiting for a reviewer to approve Checkgate change request %d (%s)", cr.ID, cr.Action)
	return r.markWaiting(ctx, ff, "ApprovalPending", msg)
}

func (r *FeatureFlagReconciler) markRejected(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, cr *checkgate.ChangeRequest) (ctrl.Result, error) {
	ff.Status.Synced = false
	ff.Status.ObservedGeneration = ff.Generation
	ff.Status.PendingChangeRequestID = 0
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
	return ctrl.Result{RequeueAfter: r.pendingPollInterval()}, nil
}
