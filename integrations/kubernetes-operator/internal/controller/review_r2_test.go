package controller

import (
	"context"
	"testing"
	"time"

	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// Regression tests for the final 0.2.1 independent review (R2).

// F1: a FeatureFlag must not make the operator read a token Secret from
// another namespace (and send it to a URL the FeatureFlag names).
func TestCrossNamespaceSecretIsRefusedByDefault(t *testing.T) {
	cg := newStubCheckgate(t, false)
	ff := newFF(cg.URL(), true)
	ff.Namespace = "team-a"
	ff.Spec.Server.TokenSecretRef.Namespace = "default" // the Secret lives elsewhere
	r := newApprovalReconciler(testScheme(t), nil, ff, tokenSecret())

	for i := 0; i < 3; i++ {
		_, _ = r.Reconcile(context.Background(), ctrlRequestNS("team-a", "my-flag"))
	}

	cg.mu.Lock()
	calls := cg.gets + cg.posts + cg.patches + cg.lists + cg.deletes
	cg.mu.Unlock()
	if calls != 0 {
		t.Fatalf("the operator called Checkgate with another namespace's Secret (%d calls)", calls)
	}
	var got flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), nsKey("team-a", "my-flag"), &got); err != nil {
		t.Fatal(err)
	}
	if got.Status.Synced || readyReason(&got) != "SecretNotAllowed" {
		t.Fatalf("want Ready=False reason SecretNotAllowed, got synced=%v reason %q", got.Status.Synced, readyReason(&got))
	}
}

// A same-namespace Secret named explicitly is fine.
func TestSameNamespaceExplicitSecretIsAllowed(t *testing.T) {
	cg := newStubCheckgate(t, false)
	ff := newFF(cg.URL(), true)
	ff.Spec.Server.TokenSecretRef.Namespace = "default"
	r := newApprovalReconciler(testScheme(t), nil, ff, tokenSecret())
	reconcileOnce(t, r)
	if !getFF(t, r).Status.Synced {
		t.Fatalf("status %+v", getFF(t, r).Status)
	}
}

// F2: a stale proposal record (the operator was down for an hour) with an
// unknown requester must not claim someone else's matching request, which an
// admin token could then withdraw.
func TestStaleProposalRecordDoesNotClaimAnotherUsersRequest(t *testing.T) {
	cg, r := approvalFixture(t)
	cg.admins[operatorEmail] = true
	ff := getFF(t, r)
	ff.Status.Proposal = &flagsv1alpha1.ProposalRecord{
		Generation: ff.Generation, EnvironmentID: "env1", Key: "my-flag",
		AfterChangeRequestID: 0, RequestedBy: "",
		StartedAt: metav1.NewTime(time.Now().Add(-time.Hour)),
	}
	if err := r.Status().Update(context.Background(), ff); err != nil {
		t.Fatal(err)
	}
	manual := cg.seedRequest("my-flag", "update", humanEmail,
		`{"is_enabled":true,"default_value":true,"flag_type":"boolean"}`)
	r.ProposalGrace = time.Nanosecond

	reconcileN(t, r, 3)
	if st := getFF(t, r).Status; st.PendingChangeRequestOwned {
		t.Fatalf("a stale proposal record claimed another user's request: %+v", st)
	}
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(5) })
	reconcileN(t, r, 3)
	if !cg.exists(manual) {
		t.Fatal("the operator withdrew another user's request it had claimed")
	}
}

// F3: deleting the FeatureFlag that manages a flag must not delete the flag
// in Checkgate while another FeatureFlag is about to take it over.
func TestManagerDeletionKeepsTheFlagForTheNextManager(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	a := conflictingFF(cg.URL(), "flag-a", t0, 10)
	c := conflictingFF(cg.URL(), "flag-c", t0.Add(time.Minute), 70)
	r := newApprovalReconciler(testScheme(t), nil, a, c, tokenSecret())
	_ = reconcileNamed(t, r, "flag-a")
	_ = reconcileNamed(t, r, "flag-c")

	if err := r.Delete(context.Background(), getNamed(t, r, "flag-a")); err != nil {
		t.Fatal(err)
	}
	if err := reconcileNamed(t, r, "flag-a"); err != nil {
		t.Fatal(err)
	}
	cg.mu.Lock()
	deletes := cg.deletes
	cg.mu.Unlock()
	if deletes != 0 || cg.flag("my-flag") == nil {
		t.Fatalf("the flag was deleted from Checkgate during the handover (%d DELETEs)", deletes)
	}
	_ = reconcileNamed(t, r, "flag-c")
	if cg.flag("my-flag")["rollout_percentage"] != float64(70) || !getNamed(t, r, "flag-c").Status.Synced {
		t.Fatalf("flag-c did not take over: %v", cg.flag("my-flag"))
	}

	// The last FeatureFlag for the flag still deletes it.
	if err := r.Delete(context.Background(), getNamed(t, r, "flag-c")); err != nil {
		t.Fatal(err)
	}
	if err := reconcileNamed(t, r, "flag-c"); err != nil {
		t.Fatal(err)
	}
	if cg.flag("my-flag") != nil {
		t.Fatal("deleting the last FeatureFlag left the flag in Checkgate")
	}
}

func nsKey(ns, name string) types.NamespacedName {
	return types.NamespacedName{Namespace: ns, Name: name}
}

func ctrlRequestNS(ns, name string) ctrl.Request {
	return ctrl.Request{NamespacedName: nsKey(ns, name)}
}

// With --allow-cross-namespace-secrets the 0.2.0 behaviour is available.
func TestCrossNamespaceSecretAllowedWhenEnabled(t *testing.T) {
	cg := newStubCheckgate(t, false)
	ff := newFF(cg.URL(), true)
	ff.Namespace = "team-a"
	ff.Spec.Server.TokenSecretRef.Namespace = "default"
	r := newApprovalReconciler(testScheme(t), nil, ff, tokenSecret())
	r.AllowCrossNamespaceSecrets = true
	if _, err := r.Reconcile(context.Background(), ctrlRequestNS("team-a", "my-flag")); err != nil {
		t.Fatal(err)
	}
	var got flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), nsKey("team-a", "my-flag"), &got); err != nil {
		t.Fatal(err)
	}
	if !got.Status.Synced || cg.flag("my-flag") == nil {
		t.Fatalf("status %+v", got.Status)
	}
}
