package controller

import (
	"context"
	"net/http"
	"sync"
	"testing"
	"time"

	"k8s.io/apimachinery/pkg/api/meta"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/client"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
	checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"
)

var ffName = types.NamespacedName{Namespace: "default", Name: "my-flag"}

// newApprovalReconciler is a reconciler whose Checkgate client has a short
// timeout, sharing k8s state c (nil: a fresh fake cluster seeded with objs).
func newApprovalReconciler(s *runtime.Scheme, c client.Client, objs ...client.Object) *FeatureFlagReconciler {
	r := newReconciler(s, objs...)
	if c != nil {
		r.Client = c
	}
	r.NewClient = func(baseURL, token string) (FlagAPI, error) {
		return checkgate.NewClient(baseURL, token,
			checkgate.WithHTTPClient(&http.Client{Timeout: 300 * time.Millisecond}))
	}
	return r
}

func reconcileN(t *testing.T, r *FeatureFlagReconciler, n int) ctrl.Result {
	t.Helper()
	var res ctrl.Result
	for i := 0; i < n; i++ {
		res = reconcileOnce(t, r)
	}
	return res
}

func getFF(t *testing.T, r *FeatureFlagReconciler) *flagsv1alpha1.FeatureFlag {
	t.Helper()
	var ff flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), ffName, &ff); err != nil {
		t.Fatal(err)
	}
	return &ff
}

// setSpec edits the spec as a user would (bumping the generation).
func setSpec(t *testing.T, r *FeatureFlagReconciler, edit func(*flagsv1alpha1.FeatureFlagSpec)) {
	t.Helper()
	ff := getFF(t, r)
	edit(&ff.Spec)
	ff.Generation++
	if err := r.Update(context.Background(), ff); err != nil {
		t.Fatal(err)
	}
}

func readyReason(ff *flagsv1alpha1.FeatureFlag) string {
	if c := meta.FindStatusCondition(ff.Status.Conditions, "Ready"); c != nil {
		return c.Reason
	}
	return ""
}

// onePending asserts exactly one pending change request exists and returns it.
func onePending(t *testing.T, cg *stubCheckgate) stubCR {
	t.Helper()
	p := cg.pending()
	if len(p) != 1 {
		t.Fatalf("want exactly 1 pending change request, got %d: %+v", len(p), p)
	}
	return p[0]
}

// approvalFixture: an approval-gated environment holding a disabled
// "my-flag"; the FeatureFlag spec wants it enabled (with the finalizer set).
func approvalFixture(t *testing.T) (*stubCheckgate, *FeatureFlagReconciler) {
	t.Helper()
	cg := newStubCheckgate(t, true)
	cg.seedFlag("my-flag", map[string]any{
		"is_enabled": false, "rollout_percentage": nil, "description": nil,
		"rules": []any{}, "flag_type": "boolean", "tags": []any{},
	})
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), tokenSecret())
	return cg, r
}

func TestApprovalTenReconcilesLeaveOnePendingRequest(t *testing.T) {
	cg, r := approvalFixture(t)

	res := reconcileN(t, r, 10)

	cr := onePending(t, cg)
	if cg.patches != 1 {
		t.Errorf("want 1 PATCH (one proposal), got %d", cg.patches)
	}
	if cr.RequestedBy != operatorEmail || cr.Action != "update" {
		t.Errorf("unexpected request %+v", cr)
	}
	ff := getFF(t, r)
	if ff.Status.PendingChangeRequestID != cr.ID {
		t.Errorf("status.pendingChangeRequestId = %d, want %d", ff.Status.PendingChangeRequestID, cr.ID)
	}
	if ff.Status.RequestedBy != operatorEmail {
		t.Errorf("status.requestedBy = %q", ff.Status.RequestedBy)
	}
	if ff.Status.Synced || readyReason(ff) != "ApprovalPending" {
		t.Errorf("want Synced=false, Ready reason ApprovalPending; got %v %q", ff.Status.Synced, readyReason(ff))
	}
	if res.RequeueAfter != defaultPendingPollInterval {
		t.Errorf("RequeueAfter = %v, want the pending poll interval", res.RequeueAfter)
	}
}

func TestApprovalCreateTenReconcilesLeaveOnePendingRequest(t *testing.T) {
	cg := newStubCheckgate(t, true) // flag does not exist yet
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), tokenSecret())

	reconcileN(t, r, 10)

	cr := onePending(t, cg)
	if cr.Action != "create" || cg.posts != 1 {
		t.Fatalf("want one create request from one POST; got %+v after %d POSTs", cr, cg.posts)
	}
	if got := getFF(t, r).Status.PendingChangeRequestID; got != cr.ID {
		t.Fatalf("status.pendingChangeRequestId = %d, want %d", got, cr.ID)
	}

	cg.approve(cr.ID)
	reconcileN(t, r, 3)
	ff := getFF(t, r)
	if !ff.Status.Synced || ff.Status.PendingChangeRequestID != 0 {
		t.Fatalf("after approval: synced=%v pending=%d", ff.Status.Synced, ff.Status.PendingChangeRequestID)
	}
	if len(cg.pending()) != 0 || cg.patches != 0 {
		t.Fatalf("after approval: %d pending, %d PATCHes", len(cg.pending()), cg.patches)
	}
}

func TestApprovalSpecChangeWithdrawsStaleRequest(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileN(t, r, 2)
	old := onePending(t, cg)

	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(50) })
	reconcileN(t, r, 5)

	if cg.exists(old.ID) {
		t.Fatalf("stale change request %d was not withdrawn", old.ID)
	}
	cur := onePending(t, cg)
	if cur.ID == old.ID {
		t.Fatal("expected a new change request for the new spec")
	}
	if got := getFF(t, r).Status.PendingChangeRequestID; got != cur.ID {
		t.Fatalf("status.pendingChangeRequestId = %d, want %d", got, cur.ID)
	}
	if cg.patches != 2 || cg.cancels != 1 {
		t.Fatalf("want 2 proposals and 1 withdrawal, got %d and %d", cg.patches, cg.cancels)
	}

	// Reverting the spec to what Checkgate already has withdraws the request
	// and proposes nothing.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) {
		s.RolloutPercentage = nil
		s.Enabled = false
		s.DefaultValue = nil
	})
	reconcileN(t, r, 2)
	if p := cg.pending(); len(p) != 0 {
		t.Fatalf("want no pending request once the spec matches Checkgate, got %+v", p)
	}
	ff := getFF(t, r)
	if !ff.Status.Synced || ff.Status.PendingChangeRequestID != 0 {
		t.Fatalf("synced=%v pending=%d", ff.Status.Synced, ff.Status.PendingChangeRequestID)
	}
}

func TestApprovalAppliedClearsStatusAndStopsProposing(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	cg.approve(onePending(t, cg).ID)

	res := reconcileN(t, r, 5)

	ff := getFF(t, r)
	if !ff.Status.Synced || ff.Status.PendingChangeRequestID != 0 || readyReason(ff) != "Synced" {
		t.Fatalf("after approval: synced=%v pending=%d reason=%q", ff.Status.Synced, ff.Status.PendingChangeRequestID, readyReason(ff))
	}
	// A flag already in sync is not written again: no no-op change requests.
	if len(cg.pending()) != 0 || cg.patches != 1 {
		t.Fatalf("want no new proposals once in sync; %d pending, %d PATCHes", len(cg.pending()), cg.patches)
	}
	if res.RequeueAfter != defaultResyncInterval {
		t.Errorf("RequeueAfter = %v, want the resync interval", res.RequeueAfter)
	}
}

func TestApprovalRejectedClearsStatusAndIsNotReproposed(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	id := onePending(t, cg).ID
	cg.reject(id, "not this week")

	reconcileN(t, r, 5)

	ff := getFF(t, r)
	if ff.Status.PendingChangeRequestID != 0 || ff.Status.RejectedChangeRequestID != id {
		t.Fatalf("pending=%d rejected=%d, want 0 and %d", ff.Status.PendingChangeRequestID, ff.Status.RejectedChangeRequestID, id)
	}
	if readyReason(ff) != "ChangeRequestRejected" {
		t.Fatalf("Ready reason = %q", readyReason(ff))
	}
	if len(cg.pending()) != 0 || cg.patches != 1 {
		t.Fatalf("a rejected spec was proposed again: %d pending, %d PATCHes", len(cg.pending()), cg.patches)
	}

	// A new spec is proposed.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(10) })
	reconcileN(t, r, 3)
	cur := onePending(t, cg)
	ff = getFF(t, r)
	if ff.Status.PendingChangeRequestID != cur.ID || ff.Status.RejectedChangeRequestID != 0 {
		t.Fatalf("pending=%d rejected=%d", ff.Status.PendingChangeRequestID, ff.Status.RejectedChangeRequestID)
	}
}

func TestApprovalWithdrawnByOthersIsProposedAgain(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	id := onePending(t, cg).ID
	cg.admins[humanEmail] = true
	cg.mu.Lock()
	delete(cg.crs, id) // an admin withdrew it
	cg.mu.Unlock()

	reconcileN(t, r, 3)

	cur := onePending(t, cg)
	if got := getFF(t, r).Status.PendingChangeRequestID; got != cur.ID || cur.ID == id {
		t.Fatalf("status.pendingChangeRequestId = %d, pending %d (old %d)", got, cur.ID, id)
	}
}

func TestApprovalRestartWithStatusIntactRediscovers(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileN(t, r, 2)
	cr := onePending(t, cg)

	// A new process: empty identity cache, same cluster state.
	fresh := newApprovalReconciler(r.Scheme, r.Client)
	reconcileN(t, fresh, 5)

	if p := onePending(t, cg); p.ID != cr.ID || cg.patches != 1 {
		t.Fatalf("restart re-proposed: pending %+v after %d PATCHes", p, cg.patches)
	}
}

func TestApprovalRestartWithStatusLostRediscovers(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileN(t, r, 2)
	cr := onePending(t, cg)

	// A new process and a FeatureFlag whose status was lost (e.g. restored
	// from a backup without status). The pending request already makes the
	// spec's change, so the operator waits on it and proposes nothing. It can
	// no longer prove the request is its own, so it would not withdraw it.
	ff := getFF(t, r)
	ff.Status = flagsv1alpha1.FeatureFlagStatus{}
	if err := r.Status().Update(context.Background(), ff); err != nil {
		t.Fatal(err)
	}
	fresh := newApprovalReconciler(r.Scheme, r.Client)
	reconcileN(t, fresh, 5)

	if p := onePending(t, cg); p.ID != cr.ID {
		t.Fatalf("want the original request %d kept, got %d", cr.ID, p.ID)
	}
	if got := getFF(t, fresh); got.Status.PendingChangeRequestID != cr.ID || got.Status.PendingChangeRequestOwned {
		t.Fatalf("status = %+v", got.Status)
	}
	if cg.patches != 1 || cg.cancels != 0 {
		t.Fatalf("want no extra proposal: %d PATCHes, %d withdrawals", cg.patches, cg.cancels)
	}
}

func TestApprovalTimeoutAfterCreateDoesNotDuplicate(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r) // learns the identity
	first := onePending(t, cg)

	// Spec change; the server stores the new request but the reply is lost.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(30) })
	cg.mu.Lock()
	cg.stallNext = time.Second
	cg.mu.Unlock()
	if _, err := r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName}); err == nil {
		t.Fatal("expected the timed-out proposal to fail the reconcile")
	}
	if cg.exists(first.ID) {
		t.Fatal("stale request not withdrawn")
	}
	stored := onePending(t, cg) // the server did store it

	reconcileN(t, r, 5)

	if p := onePending(t, cg); p.ID != stored.ID || cg.patches != 2 {
		t.Fatalf("re-proposed after a timeout: pending %+v, %d PATCHes", p, cg.patches)
	}
	if got := getFF(t, r).Status.PendingChangeRequestID; got != stored.ID {
		t.Fatalf("status.pendingChangeRequestId = %d, want %d", got, stored.ID)
	}
}

func TestApprovalTimeoutOnFirstProposalConverges(t *testing.T) {
	cg, r := approvalFixture(t)
	cg.stallNext = time.Second
	if _, err := r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName}); err == nil {
		t.Fatal("expected the timed-out proposal to fail the reconcile")
	}
	stored := onePending(t, cg)

	// The proposal record written before sending identifies the stored
	// request: it is claimed as the operator's own, nothing is re-proposed.
	reconcileN(t, r, 5)

	if p := onePending(t, cg); p.ID != stored.ID {
		t.Fatalf("want request %d kept, got %d", stored.ID, p.ID)
	}
	if cg.patches != 1 || cg.cancels != 0 {
		t.Fatalf("%d PATCHes, %d withdrawals", cg.patches, cg.cancels)
	}
	if st := getFF(t, r).Status; st.PendingChangeRequestID != stored.ID || !st.PendingChangeRequestOwned || st.Proposal != nil {
		t.Fatalf("status = %+v", st)
	}
	// Claimed as its own, it is withdrawn when the spec moves on.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(35) })
	reconcileN(t, r, 2)
	if cg.exists(stored.ID) || len(cg.pending()) != 1 {
		t.Fatalf("claimed request not withdrawn on spec change: %+v", cg.pending())
	}
}

func TestApprovalLeavesOthersRequestsAlone(t *testing.T) {
	cg, r := approvalFixture(t)
	cg.admins[operatorEmail] = true // an admin token could withdraw anyone's
	humanID := cg.seedRequest("my-flag", "update", humanEmail, `{"description":"by hand"}`)
	// Identical in effect to the spec, but not the operator's: waited on
	// (no duplicate is proposed), never withdrawn.
	humanSame := cg.seedRequest("my-flag", "update", humanEmail,
		`{"is_enabled":true,"default_value":true,"flag_type":"boolean"}`)

	reconcileN(t, r, 3)
	if cg.patches != 0 || getFF(t, r).Status.PendingChangeRequestID != humanSame {
		t.Fatalf("want the equivalent request waited on: %d PATCHes, status %+v", cg.patches, getFF(t, r).Status)
	}
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(5) })
	reconcileN(t, r, 3)

	if !cg.exists(humanID) || !cg.exists(humanSame) {
		t.Fatal("the operator withdrew someone else's change request")
	}
	var own int
	for _, cr := range cg.pending() {
		if cr.RequestedBy == operatorEmail {
			own++
		}
	}
	if own != 1 {
		t.Fatalf("want 1 pending request of the operator's, got %d", own)
	}
}

// Duplicates under the operator's account, as 0.2.0 operators left behind,
// cannot be told apart from requests a person made with that account: they
// are left for a reviewer, and the operator neither withdraws them nor adds
// another.
func TestApprovalLegacyDuplicatesAreLeftAlone(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	first := onePending(t, cg)
	// Same effect, different key order and explicit defaults.
	dup1 := cg.seedRequest("my-flag", "update", operatorEmail, string(first.Patch))
	dup2 := cg.seedRequest("my-flag", "update", operatorEmail,
		`{"tags":[],"variants":null,"rules":[],"prerequisites":[],"owner_email":null,"disabled_value":null,
		  "default_value":true,"description":"","rollout_percentage":null,"flag_type":"boolean","is_enabled":true}`)

	reconcileN(t, r, 3)

	if !cg.exists(first.ID) || !cg.exists(dup1) || !cg.exists(dup2) || cg.cancels != 0 || cg.patches != 1 {
		t.Fatalf("pending %+v, %d withdrawals, %d PATCHes", cg.pending(), cg.cancels, cg.patches)
	}
	if st := getFF(t, r).Status; st.PendingChangeRequestID != first.ID || !st.PendingChangeRequestOwned {
		t.Fatalf("status = %+v", st)
	}
}

// Two reconcilers that do not coordinate (two replicas without leader
// election) list at the same moment and both see nothing pending. Each writes
// its proposal record to status before proposing; holding the same object
// version, only one write succeeds, so only one proposes.
func TestApprovalConcurrentReconcilersConverge(t *testing.T) {
	cg, r1 := approvalFixture(t)
	r1.PendingPollInterval = time.Millisecond
	// Learn the identity first (as a long-running replica has), then make
	// the spec need a new proposal.
	reconcileOnce(t, r1)
	r2 := newApprovalReconciler(r1.Scheme, r1.Client)
	setSpec(t, r1, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(70) })
	reconcileOnce(t, r2) // r2 learns the identity too (withdraws, proposes)
	setSpec(t, r1, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(80) })

	// The first two pending lists (one per reconciler) wait for each other.
	var gateMu sync.Mutex
	lists := 0
	release := make(chan struct{})
	cg.listGate = func() {
		gateMu.Lock()
		lists++
		mine := lists
		if lists == 2 {
			close(release)
		}
		gateMu.Unlock()
		if mine <= 2 {
			<-release
		}
	}
	before := cg.patches
	var wg sync.WaitGroup
	for _, r := range []*FeatureFlagReconciler{r1, r2} {
		wg.Add(1)
		go func(r *FeatureFlagReconciler) {
			defer wg.Done()
			// Errors (status update conflicts) are expected here.
			_, _ = r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName})
		}(r)
	}
	wg.Wait()
	if lists < 2 {
		t.Fatalf("the race did not happen: %d concurrent lists", lists)
	}
	if got := cg.patches - before; got != 1 {
		t.Fatalf("%d proposals from two racing reconcilers, want 1", got)
	}

	for _, r := range []*FeatureFlagReconciler{r1, r2, r1} {
		reconcileOnce(t, r)
	}
	cr := onePending(t, cg)
	if got := getFF(t, r1).Status.PendingChangeRequestID; got != cr.ID {
		t.Fatalf("status.pendingChangeRequestId = %d, want %d", got, cr.ID)
	}
}

func TestApprovalDeletionWithdrawsOwnRequests(t *testing.T) {
	cg := newStubCheckgate(t, true)
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), tokenSecret())
	reconcileOnce(t, r) // a pending creation
	id := onePending(t, cg).ID

	if err := r.Delete(context.Background(), getFF(t, r)); err != nil {
		t.Fatal(err)
	}
	// The flag delete itself is refused (409) in an environment that
	// requires approval, as on a real 0.2.0 server: the reconcile fails, but
	// only after the pending request was withdrawn.
	_, _ = r.Reconcile(context.Background(), ctrl.Request{NamespacedName: ffName})

	if cg.exists(id) {
		t.Fatal("pending creation survived the FeatureFlag's deletion")
	}
}

func TestNoApprovalInSyncWritesNothing(t *testing.T) {
	cg := newStubCheckgate(t, false)
	cg.seedFlag("my-flag", map[string]any{
		"is_enabled": true, "rollout_percentage": nil, "description": nil,
		"rules": []any{}, "flag_type": "boolean", "default_value": true, "tags": []any{},
	})
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), tokenSecret())

	reconcileN(t, r, 3)

	if cg.patches != 0 || cg.posts != 0 || !getFF(t, r).Status.Synced {
		t.Fatalf("in-sync flag was written: %d PATCHes, %d POSTs", cg.patches, cg.posts)
	}

	// Drift is still corrected, directly.
	cg.mu.Lock()
	cg.flags["my-flag"]["is_enabled"] = false
	cg.mu.Unlock()
	reconcileOnce(t, r)
	if cg.patches != 1 || cg.flag("my-flag")["is_enabled"] != true {
		t.Fatalf("drift not corrected: %d PATCHes, flag %v", cg.patches, cg.flag("my-flag"))
	}
}

func ptrInt(v int) *int { return &v }

// A request the operator recorded for the current spec is kept even if the
// comparison does not recognise it (a server that normalizes a value in a way
// the comparison misses): withdrawing and re-proposing it would loop.
func TestApprovalOwnRecordedRequestIsNotChurned(t *testing.T) {
	cg, r := approvalFixture(t)
	reconcileOnce(t, r)
	cr := onePending(t, cg)
	cg.mu.Lock()
	cg.crs[cr.ID].Patch = []byte(`{"is_enabled":true,"default_value":"normalized differently"}`)
	cg.mu.Unlock()

	reconcileN(t, r, 5)

	if p := onePending(t, cg); p.ID != cr.ID || cg.patches != 1 || cg.cancels != 0 {
		t.Fatalf("own request churned: pending %+v, %d PATCHes, %d withdrawals", p, cg.patches, cg.cancels)
	}
}
