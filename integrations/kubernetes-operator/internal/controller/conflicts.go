package controller

import (
	"context"
	"errors"
	"fmt"
	"net/url"
	"strings"

	apierrors "k8s.io/apimachinery/pkg/api/errors"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/client"
	"sigs.k8s.io/controller-runtime/pkg/reconcile"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// Conflicting FeatureFlags
//
// Two FeatureFlag objects can name the same Checkgate flag (same server,
// environment and key), in one namespace or in two. Left alone they would
// undo each other: each proposes its own spec and, in environments that apply
// changes at once, overwrites the other's on every resync. Exactly one of them
// manages the flag — the oldest by creation time, then by namespace and name,
// so every replica and every restart picks the same one — among those that can
// manage it (canManage): an object the operator refuses (its token Secret is
// in another namespace, unlabelled, missing or empty, or its server is not
// allowed) or whose token Checkgate rejected (Ready reason CredentialRejected)
// never outranks the others, so nobody can hold a flag with an older object
// that cannot write it (#112). Each object counts itself as a candidate, so
// one that cannot manage keeps failing on its own instead of deferring to a
// peer that defers back. The others report a
// Conflict condition (and Ready=False, reason Conflict) naming the manager,
// withdraw any change request of their own, and make no other change in
// Checkgate, including on deletion. When the manager is deleted or
// retargeted, the next oldest takes over (its peers are re-queued then).
//
// Only objects this operator can see are compared: the same flag reached
// through two different server URLs (an internal and an external name), or
// managed from two clusters, is not detected.

const (
	// targetIndex indexes FeatureFlags by the Checkgate flag they manage.
	targetIndex = "flags.checkgate.io/target"
	// conditionConflict is True while another FeatureFlag manages the flag.
	conditionConflict = "Conflict"
)

// targetOf identifies the Checkgate flag ff manages: server URL (scheme and
// host case-folded, trailing slashes dropped), environment and key.
func targetOf(ff *flagsv1alpha1.FeatureFlag) string {
	server := strings.TrimRight(ff.Spec.Server.URL, "/")
	if u, err := url.Parse(server); err == nil && u.Host != "" {
		u.Scheme = strings.ToLower(u.Scheme)
		u.Host = strings.ToLower(u.Host)
		server = strings.TrimRight(u.String(), "/")
	}
	return server + "\n" + ff.Spec.EnvironmentID + "\n" + ff.Spec.Key
}

// indexTarget is the field indexer function for targetIndex.
func indexTarget(obj client.Object) []string {
	ff, ok := obj.(*flagsv1alpha1.FeatureFlag)
	if !ok {
		return nil
	}
	return []string{targetOf(ff)}
}

func sameObject(a, b *flagsv1alpha1.FeatureFlag) bool {
	return a.Namespace == b.Namespace && a.Name == b.Name
}

// precedes orders FeatureFlags for ownership: older first, then by
// namespace and name (creation times have one-second resolution).
func precedes(a, b *flagsv1alpha1.FeatureFlag) bool {
	if !a.CreationTimestamp.Equal(&b.CreationTimestamp) {
		return a.CreationTimestamp.Before(&b.CreationTimestamp)
	}
	if a.Namespace != b.Namespace {
		return a.Namespace < b.Namespace
	}
	return a.Name < b.Name
}

// managerOf returns the FeatureFlag that manages ff's flag when that is not
// ff itself (nil when ff manages it), and how many other FeatureFlags for the
// flag can take it over when ff goes: not being deleted, and able to manage
// (canManage). Only peers that can manage are compared with ff. Objects
// being deleted still count as manager until their finalizer is removed: they
// may still be cleaning up.
func (r *FeatureFlagReconciler) managerOf(ctx context.Context, ff *flagsv1alpha1.FeatureFlag) (*flagsv1alpha1.FeatureFlag, int, error) {
	var peers flagsv1alpha1.FeatureFlagList
	if err := r.List(ctx, &peers, client.MatchingFields{targetIndex: targetOf(ff)}); err != nil {
		return nil, 0, fmt.Errorf("listing FeatureFlags for the same flag: %w", err)
	}
	manager, live := ff, 0
	for i := range peers.Items {
		p := &peers.Items[i]
		if sameObject(p, ff) {
			continue
		}
		ok, err := r.canManage(ctx, p)
		if err != nil {
			return nil, 0, err
		}
		if !ok {
			continue
		}
		if p.DeletionTimestamp.IsZero() {
			live++
		}
		if precedes(p, manager) {
			manager = p
		}
	}
	if sameObject(manager, ff) {
		return nil, live, nil
	}
	return manager.DeepCopy(), live, nil
}

// canManage reports whether p could manage its flag: the operator would use
// its token (preflight, and a labelled, non-empty token Secret in the cache),
// and Checkgate has not rejected that token for p's current spec. An error is
// returned only when that cannot be determined (not for a missing Secret).
func (r *FeatureFlagReconciler) canManage(ctx context.Context, p *flagsv1alpha1.FeatureFlag) (bool, error) {
	if r.preflight(p) != nil || isCredentialRejected(p) {
		return false, nil
	}
	if _, err := r.readToken(ctx, p); err != nil {
		var ref *refusal
		// Only a definite answer rules a peer out: refused, missing,
		// forbidden or empty. Anything else (a cache that has not started, a
		// cancelled context) is retried rather than taken as "cannot manage",
		// which would briefly hand the flag to another object (M8 review L4).
		if errors.As(err, &ref) || apierrors.IsNotFound(err) || apierrors.IsForbidden(err) || errors.Is(err, errNoTokenKey) {
			return false, nil
		}
		return false, fmt.Errorf("checking whether FeatureFlag %s/%s can manage the flag: %w", p.Namespace, p.Name, err)
	}
	return true, nil
}

// isCredentialRejected reports whether Checkgate rejected p's token for its
// current spec generation (Ready reason CredentialRejected).
func isCredentialRejected(p *flagsv1alpha1.FeatureFlag) bool {
	c := meta.FindStatusCondition(p.Status.Conditions, "Ready")
	return c != nil && c.Status == metav1.ConditionFalse && c.Reason == reasonCredentialRejected &&
		c.ObservedGeneration == p.Generation
}

// peersOf maps a FeatureFlag event to the other FeatureFlags managing the
// same flag, so a loser takes over promptly when the manager goes away.
func (r *FeatureFlagReconciler) peersOf(ctx context.Context, obj client.Object) []reconcile.Request {
	ff, ok := obj.(*flagsv1alpha1.FeatureFlag)
	if !ok {
		return nil
	}
	var peers flagsv1alpha1.FeatureFlagList
	if err := r.List(ctx, &peers, client.MatchingFields{targetIndex: targetOf(ff)}); err != nil {
		ctrl.LoggerFrom(ctx).Error(err, "listing FeatureFlags for the same flag")
		return nil
	}
	var out []reconcile.Request
	for i := range peers.Items {
		if p := &peers.Items[i]; !sameObject(p, ff) {
			out = append(out, reconcile.Request{NamespacedName: types.NamespacedName{Namespace: p.Namespace, Name: p.Name}})
		}
	}
	return out
}

// markConflict reports that manager manages ff's flag.
func (r *FeatureFlagReconciler) markConflict(ctx context.Context, ff, manager *flagsv1alpha1.FeatureFlag) (ctrl.Result, error) {
	msg := fmt.Sprintf("Flag %q in environment %s is managed by FeatureFlag %s/%s, which was created first; this FeatureFlag changes nothing in Checkgate until that one is deleted or points elsewhere",
		ff.Spec.Key, ff.Spec.EnvironmentID, manager.Namespace, manager.Name)
	ff.Status.Synced = false
	ff.Status.ObservedGeneration = ff.Generation
	ff.Status.PendingChangeRequestID = 0
	ff.Status.PendingChangeRequestOwned = false
	ff.Status.Proposal = nil
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type: conditionConflict, Status: metav1.ConditionTrue, Reason: "ManagedByAnotherFeatureFlag", Message: msg,
	})
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type: "Ready", Status: metav1.ConditionFalse, Reason: "Conflict", Message: msg,
	})
	if err := r.Status().Update(ctx, ff); err != nil {
		return ctrl.Result{}, err
	}
	return ctrl.Result{RequeueAfter: r.resyncInterval()}, nil
}

// clearConflict marks a former conflict resolved (in memory; the reconcile's
// status write persists it).
func clearConflict(ff *flagsv1alpha1.FeatureFlag) {
	if meta.IsStatusConditionTrue(ff.Status.Conditions, conditionConflict) {
		meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
			Type: conditionConflict, Status: metav1.ConditionFalse, Reason: "Resolved",
			Message: "This FeatureFlag manages the flag",
		})
	}
}
