package controller

import (
	"context"
	"testing"
	"time"

	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// Follow-ups of the review of PR #109.

const specPatch = `{"is_enabled":true,"default_value":true,"flag_type":"boolean"}`

// setProposal writes a proposal record as a previous operator process would have.
func setProposal(t *testing.T, r *FeatureFlagReconciler, requestedBy string, started time.Time) {
	t.Helper()
	ff := getFF(t, r)
	ff.Status.Proposal = &flagsv1alpha1.ProposalRecord{
		Generation: ff.Generation, EnvironmentID: "env1", Key: "my-flag",
		RequestedBy: requestedBy, StartedAt: metav1.NewTime(started),
	}
	if err := r.Status().Update(context.Background(), ff); err != nil {
		t.Fatal(err)
	}
}

// A peer that can never take over (its own token Secret is refused) must
// not keep the flag alive when the manager is deleted.
func TestHandoverIgnoresPeersThatCannotTakeOver(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	a := conflictingFF(cg.URL(), "flag-a", t0, 10)
	b := conflictingFF(cg.URL(), "flag-b", t0.Add(time.Minute), 90)
	b.Namespace = "team-b"
	b.Spec.Server.TokenSecretRef.Namespace = "default" // refused
	r := newApprovalReconciler(testScheme(t), nil, a, b, tokenSecret())
	_ = reconcileNamed(t, r, "flag-a")

	if err := r.Delete(context.Background(), getNamed(t, r, "flag-a")); err != nil {
		t.Fatal(err)
	}
	if err := reconcileNamed(t, r, "flag-a"); err != nil {
		t.Fatal(err)
	}
	if cg.flag("my-flag") != nil {
		t.Fatal("a peer that cannot take over kept the flag alive after the manager was deleted")
	}
}

// Deleting a FeatureFlag whose token Secret is refused calls nothing and
// still removes the finalizer.
func TestDeletingARefusedFeatureFlagCallsNothing(t *testing.T) {
	cg := newStubCheckgate(t, false)
	ff := newFF(cg.URL(), true)
	ff.Namespace = "team-a"
	ff.Spec.Server.TokenSecretRef.Namespace = "default"
	r := newApprovalReconciler(testScheme(t), nil, ff, tokenSecret())
	var cur flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), nsKey("team-a", "my-flag"), &cur); err != nil {
		t.Fatal(err)
	}
	if err := r.Delete(context.Background(), &cur); err != nil {
		t.Fatal(err)
	}
	if _, err := r.Reconcile(context.Background(), ctrlRequestNS("team-a", "my-flag")); err != nil {
		t.Fatal(err)
	}
	cg.mu.Lock()
	calls := cg.gets + cg.posts + cg.patches + cg.lists + cg.deletes + cg.cancels
	cg.mu.Unlock()
	if calls != 0 {
		t.Fatalf("%d calls for a refused FeatureFlag", calls)
	}
	if err := r.Get(context.Background(), nsKey("team-a", "my-flag"), &cur); err == nil {
		t.Fatal("finalizer not removed")
	}
}

// A refused FeatureFlag that is also a conflict loser reports the refusal and
// calls nothing.
func TestRefusedConflictLoserCallsNothing(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	a := conflictingFF(cg.URL(), "flag-a", t0, 10)
	b := conflictingFF(cg.URL(), "flag-b", t0.Add(time.Minute), 90)
	b.Namespace = "team-b"
	b.Spec.Server.TokenSecretRef.Namespace = "default"
	r := newApprovalReconciler(testScheme(t), nil, a, b, tokenSecret())
	for i := 0; i < 3; i++ {
		if _, err := r.Reconcile(context.Background(), ctrlRequestNS("team-b", "flag-b")); err != nil {
			t.Fatal(err)
		}
	}
	cg.mu.Lock()
	calls := cg.gets + cg.posts + cg.patches + cg.lists
	cg.mu.Unlock()
	var got flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), nsKey("team-b", "flag-b"), &got); err != nil {
		t.Fatal(err)
	}
	if calls != 0 || readyReason(&got) != "SecretNotAllowed" {
		t.Fatalf("%d calls, reason %q", calls, readyReason(&got))
	}
}

// The operator was down for ten minutes after a proposal whose reply was
// lost: the request created right after the proposal is still its own.
func TestProposalRecordSurvivesOperatorDowntime(t *testing.T) {
	cg, r := approvalFixture(t)
	started := time.Now().Add(-10 * time.Minute)
	setProposal(t, r, operatorEmail, started)
	stored := cg.seedRequestAt("my-flag", "update", operatorEmail, specPatch,
		started.Add(time.Second).UTC().Format(time.RFC3339Nano))

	reconcileN(t, r, 2)
	if st := getFF(t, r).Status; st.PendingChangeRequestID != stored || !st.PendingChangeRequestOwned {
		t.Fatalf("own request not recognised after downtime: %+v", st)
	}
}

// Only requests created near the proposal are claimed.
func TestUnconfirmedProposalDoesNotClaimAnOlderRequest(t *testing.T) {
	cg, r := approvalFixture(t)
	setProposal(t, r, operatorEmail, time.Now())
	old := cg.seedRequestAt("my-flag", "update", operatorEmail, specPatch,
		time.Now().Add(-time.Hour).UTC().Format(time.RFC3339Nano))
	r.ProposalGrace = time.Nanosecond
	reconcileN(t, r, 2)
	if st := getFF(t, r).Status; st.PendingChangeRequestOwned && st.PendingChangeRequestID == old {
		t.Fatalf("claimed a request created an hour before the proposal: %+v", st)
	}
}

// A request whose creation time cannot be read is not claimed.
func TestUnconfirmedProposalDoesNotClaimUnreadableCreatedAt(t *testing.T) {
	cg, r := approvalFixture(t)
	setProposal(t, r, operatorEmail, time.Now())
	odd := cg.seedRequestAt("my-flag", "update", operatorEmail, specPatch, "yesterday")
	r.ProposalGrace = time.Nanosecond
	reconcileN(t, r, 2)
	if st := getFF(t, r).Status; st.PendingChangeRequestOwned && st.PendingChangeRequestID == odd {
		t.Fatalf("claimed a request with an unreadable created_at: %+v", st)
	}
}

// With the requester unknown, two matching requests are ambiguous: neither
// is claimed, so neither is ever withdrawn.
func TestUnconfirmedProposalAmbiguousMatchIsNotClaimed(t *testing.T) {
	cg, r := approvalFixture(t)
	cg.admins[operatorEmail] = true
	setProposal(t, r, "", time.Now())
	first := cg.seedRequest("my-flag", "update", operatorEmail, specPatch)
	second := cg.seedRequest("my-flag", "update", humanEmail, specPatch)
	r.ProposalGrace = time.Nanosecond
	reconcileN(t, r, 3)
	if st := getFF(t, r).Status; st.PendingChangeRequestOwned {
		t.Fatalf("an ambiguous match was claimed: %+v", st)
	}
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(5) })
	reconcileN(t, r, 3)
	if !cg.exists(first) || !cg.exists(second) {
		t.Fatal("an ambiguous request was withdrawn")
	}
}
