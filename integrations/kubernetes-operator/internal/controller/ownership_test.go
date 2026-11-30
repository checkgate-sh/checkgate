package controller

import (
	"context"
	"testing"
	"time"

	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// Ownership: the operator withdraws only change requests it can prove it
// proposed. Sharing the operator's Checkgate account (another token of the
// same user, or a person signed in as that user) is not proof.

// setToken rotates the operator's token Secret.
func setToken(t *testing.T, r *FeatureFlagReconciler, token string) {
	t.Helper()
	var sec corev1.Secret
	if err := r.Get(context.Background(), types.NamespacedName{Namespace: "default", Name: "cg-token"}, &sec); err != nil {
		t.Fatal(err)
	}
	sec.Data["token"] = []byte(token)
	if err := r.Update(context.Background(), &sec); err != nil {
		t.Fatal(err)
	}
}

func TestOwnershipSameAccountManualRequestIsNeverWithdrawn(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	own := onePending(t, cg)

	// Someone uses the operator's Checkgate account (another token of the
	// same user) to propose a different change to the same flag.
	manual := cg.seedRequest("my-flag", "update", operatorEmail, `{"description":"by hand"}`)

	reconcileN(t, r, 3)
	if !cg.exists(manual) {
		t.Fatal("the operator withdrew a manual request made with its account")
	}

	// Spec change: the operator's own stale request goes, the manual one stays.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(20) })
	reconcileN(t, r, 3)
	if cg.exists(own.ID) {
		t.Fatal("the operator's own stale request was not withdrawn")
	}
	if !cg.exists(manual) {
		t.Fatal("spec change: the operator withdrew a manual request made with its account")
	}

	// Approved: in sync. The manual request is still not the operator's.
	cg.approve(getFF(t, r).Status.PendingChangeRequestID)
	reconcileN(t, r, 3)
	if !getFF(t, r).Status.Synced || !cg.exists(manual) {
		t.Fatalf("in sync: synced=%v, manual request kept=%v", getFF(t, r).Status.Synced, cg.exists(manual))
	}

	// Deleting the FeatureFlag does not withdraw it either.
	if err := r.Delete(context.Background(), getFF(t, r)); err != nil {
		t.Fatal(err)
	}
	_, _ = r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName})
	if !cg.exists(manual) {
		t.Fatal("deletion: the operator withdrew a manual request made with its account")
	}
}

func TestOwnershipEquivalentRequestIsWaitedOnNotDuplicatedOrWithdrawn(t *testing.T) {
	cg, r := approvalFixture(t)
	// Before the operator first runs, someone with its account proposes
	// exactly the spec's change.
	manual := cg.seedRequest("my-flag", "update", operatorEmail,
		`{"is_enabled":true,"default_value":true,"flag_type":"boolean"}`)

	reconcileN(t, r, 3)
	if cg.patches != 0 || onePending(t, cg).ID != manual {
		t.Fatalf("want no proposal while an equivalent request is pending; %d PATCHes, pending %+v", cg.patches, cg.pending())
	}
	ff := getFF(t, r)
	if ff.Status.PendingChangeRequestID != manual || readyReason(ff) != "ApprovalPending" {
		t.Fatalf("status = %+v", ff.Status)
	}

	// The spec moves on: the operator proposes its own and leaves the manual
	// request (no longer matching) for its author or a reviewer.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(60) })
	reconcileN(t, r, 3)
	if !cg.exists(manual) || cg.cancels != 0 || len(cg.pending()) != 2 {
		t.Fatalf("manual kept=%v, %d withdrawals, pending %+v", cg.exists(manual), cg.cancels, cg.pending())
	}
}

func TestOwnershipTokenRotation(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	first := onePending(t, cg)

	// Rotated to another token of the same user: the recorded request is
	// still the operator's; nothing is proposed again.
	setToken(t, r, sameAccountToken)
	reconcileN(t, r, 3)
	if p := onePending(t, cg); p.ID != first.ID || cg.patches != 1 {
		t.Fatalf("rotation re-proposed: pending %+v, %d PATCHes", p, cg.patches)
	}
	// ... and it is withdrawn (with the new token) when the spec changes.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(15) })
	reconcileN(t, r, 3)
	second := onePending(t, cg)
	if cg.exists(first.ID) || second.ID == first.ID || cg.cancels != 1 {
		t.Fatalf("after spec change: pending %+v, %d withdrawals", cg.pending(), cg.cancels)
	}

	// Rotated to a different user's token: that user may not withdraw the
	// old request (the server says not found). The operator proposes the new
	// spec once and does not loop.
	setToken(t, r, otherToken)
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(25) })
	for i := 0; i < 5; i++ {
		_, _ = r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName})
	}
	var byOther int
	for _, cr := range cg.pending() {
		if cr.RequestedBy == otherEmail {
			byOther++
		}
	}
	if byOther != 1 || cg.patches != 3 {
		t.Fatalf("after rotation to another account: %d requests by it, %d PATCHes; pending %+v", byOther, cg.patches, cg.pending())
	}
}

// Two FeatureFlag objects for one environment and key.

func conflictingFF(url, name string, created time.Time, rollout int) *flagsv1alpha1.FeatureFlag {
	ff := newFF(url, true)
	ff.Name = name
	ff.CreationTimestamp = metav1.NewTime(created)
	ff.Spec.RolloutPercentage = ptrInt(rollout)
	return ff
}

func reconcileNamed(t *testing.T, r *FeatureFlagReconciler, name string) error {
	t.Helper()
	_, err := r.Reconcile(context.Background(), ctrlRequest(name))
	return err
}

func getNamed(t *testing.T, r *FeatureFlagReconciler, name string) *flagsv1alpha1.FeatureFlag {
	t.Helper()
	var ff flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), ffKey(name), &ff); err != nil {
		t.Fatal(err)
	}
	return &ff
}

func TestConflictTwoFeatureFlagsDoNotFight(t *testing.T) {
	cg := newStubCheckgate(t, true)
	cg.seedFlag("my-flag", map[string]any{
		"is_enabled": false, "rollout_percentage": nil, "description": nil,
		"rules": []any{}, "flag_type": "boolean", "tags": []any{},
	})
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	older := conflictingFF(cg.URL(), "flag-a", t0, 10)
	newer := conflictingFF(cg.URL(), "flag-b", t0.Add(time.Minute), 90)
	r := newApprovalReconciler(testScheme(t), nil, older, newer, tokenSecret())

	for i := 0; i < 5; i++ {
		_ = reconcileNamed(t, r, "flag-a")
		_ = reconcileNamed(t, r, "flag-b")
	}

	cr := onePending(t, cg)
	if cg.patches != 1 || cg.cancels != 0 {
		t.Fatalf("the two FeatureFlags fought: %d PATCHes, %d withdrawals", cg.patches, cg.cancels)
	}
	if a := getNamed(t, r, "flag-a"); a.Status.PendingChangeRequestID != cr.ID {
		t.Fatalf("flag-a (older) should own request %d: %+v", cr.ID, a.Status)
	}
	b := getNamed(t, r, "flag-b")
	c := meta.FindStatusCondition(b.Status.Conditions, "Conflict")
	if c == nil || c.Status != metav1.ConditionTrue || readyReason(b) != "Conflict" {
		t.Fatalf("flag-b should report a Conflict condition: %+v", b.Status.Conditions)
	}
}

func TestConflictManagerDeletionHandsOver(t *testing.T) {
	cg := newStubCheckgate(t, false) // changes apply at once
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	older := conflictingFF(cg.URL(), "flag-a", t0, 10)
	newer := conflictingFF(cg.URL(), "flag-b", t0, 90) // same second: name decides
	r := newApprovalReconciler(testScheme(t), nil, older, newer, tokenSecret())

	for i := 0; i < 3; i++ {
		_ = reconcileNamed(t, r, "flag-b")
		_ = reconcileNamed(t, r, "flag-a")
	}
	if got := cg.flag("my-flag")["rollout_percentage"]; got != float64(10) {
		t.Fatalf("flag-a should manage the flag, rollout = %v", got)
	}
	if cg.posts+cg.patches != 1 {
		t.Fatalf("want one write, got %d POSTs + %d PATCHes", cg.posts, cg.patches)
	}

	// Deleting the loser changes nothing in Checkgate.
	loser := getNamed(t, r, "flag-b")
	if err := r.Delete(context.Background(), loser); err != nil {
		t.Fatal(err)
	}
	if err := reconcileNamed(t, r, "flag-b"); err != nil {
		t.Fatal(err)
	}
	if cg.flag("my-flag") == nil {
		t.Fatal("deleting the conflicting FeatureFlag deleted the managed flag")
	}

	// A new conflicting object, then the manager goes: the other takes over.
	again := conflictingFF(cg.URL(), "flag-c", t0.Add(time.Minute), 70)
	again.ResourceVersion = ""
	if err := r.Create(context.Background(), again); err != nil {
		t.Fatal(err)
	}
	_ = reconcileNamed(t, r, "flag-c")
	if readyReason(getNamed(t, r, "flag-c")) != "Conflict" {
		t.Fatalf("flag-c: %+v", getNamed(t, r, "flag-c").Status.Conditions)
	}
	if err := r.Delete(context.Background(), getNamed(t, r, "flag-a")); err != nil {
		t.Fatal(err)
	}
	if err := reconcileNamed(t, r, "flag-a"); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 2; i++ {
		if err := reconcileNamed(t, r, "flag-c"); err != nil {
			t.Fatal(err)
		}
	}
	c := getNamed(t, r, "flag-c")
	if !c.Status.Synced || cg.flag("my-flag")["rollout_percentage"] != float64(70) {
		t.Fatalf("flag-c did not take over: %+v, flag %v", c.Status, cg.flag("my-flag"))
	}
	if cond := meta.FindStatusCondition(c.Status.Conditions, "Conflict"); cond == nil || cond.Status != metav1.ConditionFalse {
		t.Fatalf("Conflict condition not resolved: %+v", c.Status.Conditions)
	}
}

func TestConflictLoserWithdrawsItsOwnRequest(t *testing.T) {
	cg := newStubCheckgate(t, true)
	cg.seedFlag("my-flag", map[string]any{
		"is_enabled": false, "rollout_percentage": nil, "description": nil,
		"rules": []any{}, "flag_type": "boolean", "tags": []any{},
	})
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	b := conflictingFF(cg.URL(), "flag-b", t0.Add(time.Minute), 90)
	r := newApprovalReconciler(testScheme(t), nil, b, tokenSecret())
	_ = reconcileNamed(t, r, "flag-b")
	bReq := onePending(t, cg)

	// An older FeatureFlag for the same flag appears (e.g. restored from a
	// backup with its original creation time).
	a := conflictingFF(cg.URL(), "flag-a", t0, 10)
	if err := r.Create(context.Background(), a); err != nil {
		t.Fatal(err)
	}
	_ = reconcileNamed(t, r, "flag-b")
	_ = reconcileNamed(t, r, "flag-a")

	if cg.exists(bReq.ID) {
		t.Fatal("the losing FeatureFlag kept its own request")
	}
	if p := onePending(t, cg); getNamed(t, r, "flag-a").Status.PendingChangeRequestID != p.ID {
		t.Fatalf("flag-a should own the pending request %+v", p)
	}
	if st := getNamed(t, r, "flag-b").Status; st.PendingChangeRequestID != 0 || readyReason(getNamed(t, r, "flag-b")) != "Conflict" {
		t.Fatalf("flag-b status %+v", st)
	}
}

// A proposal whose reply was lost, then a spec change before the operator
// learned the outcome: the stored request cannot be proven to be the
// operator's (it no longer matches the spec), so it is left for a reviewer.
func TestOwnershipLostReplyThenSpecChangeLeavesUnprovenRequest(t *testing.T) {
	cg, r := approvalFixture(t)
	cg.stallNext = time.Second
	if _, err := r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName}); err == nil {
		t.Fatal("expected the timed-out proposal to fail the reconcile")
	}
	orphan := onePending(t, cg)
	if getFF(t, r).Status.Proposal == nil {
		t.Fatal("the proposal record should survive the failed reconcile")
	}

	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(45) })
	reconcileN(t, r, 3)

	if !cg.exists(orphan.ID) || cg.cancels != 0 || len(cg.pending()) != 2 {
		t.Fatalf("pending %+v, %d withdrawals", cg.pending(), cg.cancels)
	}
	if st := getFF(t, r).Status; st.Proposal != nil || !st.PendingChangeRequestOwned {
		t.Fatalf("status %+v", st)
	}
}

// Deleting a FeatureFlag whose last proposal is unconfirmed withdraws the
// request that proposal produced.
func TestOwnershipDeletionWithdrawsUnconfirmedProposal(t *testing.T) {
	cg := newStubCheckgate(t, true)
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), tokenSecret())
	cg.stallNext = time.Second
	if _, err := r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName}); err == nil {
		t.Fatal("expected the timed-out proposal to fail the reconcile")
	}
	created := onePending(t, cg) // a pending creation

	if err := r.Delete(context.Background(), getFF(t, r)); err != nil {
		t.Fatal(err)
	}
	_, _ = r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName})

	if cg.exists(created.ID) {
		t.Fatal("the unconfirmed creation survived the FeatureFlag's deletion")
	}
}

// While a lost proposal's request is not visible yet, the operator waits
// (up to the grace period) instead of proposing again.
func TestOwnershipUnconfirmedProposalIsWaitedFor(t *testing.T) {
	cg, r := approvalFixture(t)
	r.ProposalGrace = time.Hour
	ff := getFF(t, r)
	ff.Status.Proposal = &flagsv1alpha1.ProposalRecord{
		Generation: ff.Generation, EnvironmentID: "env1", Key: "my-flag",
		AfterChangeRequestID: 1000, StartedAt: metav1.Now(),
	}
	if err := r.Status().Update(context.Background(), ff); err != nil {
		t.Fatal(err)
	}

	res := reconcileOnce(t, r)
	if cg.patches != 0 || readyReason(getFF(t, r)) != "ProposalUnconfirmed" || res.RequeueAfter <= 0 {
		t.Fatalf("%d PATCHes, reason %q, requeue %v", cg.patches, readyReason(getFF(t, r)), res.RequeueAfter)
	}

	// Past the grace period the proposal is presumed lost and made again.
	r.ProposalGrace = time.Nanosecond
	reconcileOnce(t, r)
	if cg.patches != 1 || getFF(t, r).Status.Proposal != nil {
		t.Fatalf("%d PATCHes, status %+v", cg.patches, getFF(t, r).Status)
	}
}

// A proposal whose reply was lost and that the server never stored, while a
// person using the operator's account proposed a different change to the
// same flag: that request is newer than the proposal record and has the
// expected requester, but it does not make the spec's change, so it is not
// claimed (and therefore never withdrawn).
func TestOwnershipUnconfirmedProposalDoesNotClaimSameAccountManualRequest(t *testing.T) {
	cg, r := approvalFixture(t)
	ff := getFF(t, r)
	ff.Status.RequestedBy = operatorEmail
	ff.Status.Proposal = &flagsv1alpha1.ProposalRecord{
		Generation: ff.Generation, EnvironmentID: "env1", Key: "my-flag",
		AfterChangeRequestID: 0, RequestedBy: operatorEmail, StartedAt: metav1.Now(),
	}
	if err := r.Status().Update(context.Background(), ff); err != nil {
		t.Fatal(err)
	}
	manual := cg.seedRequest("my-flag", "update", operatorEmail, `{"description":"by hand"}`)
	r.ProposalGrace = time.Nanosecond

	reconcileN(t, r, 3)

	if !cg.exists(manual) || cg.cancels != 0 {
		t.Fatalf("a same-account manual request was claimed and withdrawn: pending %+v", cg.pending())
	}
	if st := getFF(t, r).Status; st.PendingChangeRequestOwned && st.PendingChangeRequestID == manual {
		t.Fatalf("a same-account manual request was claimed as the operator's: %+v", st)
	}
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(55) })
	reconcileN(t, r, 3)
	if !cg.exists(manual) {
		t.Fatal("spec change: the operator withdrew a same-account manual request")
	}
}
