package controller

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"strings"
	"testing"
	"time"

	corev1 "k8s.io/api/core/v1"
	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
	checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"
)

// TestRealServerApproval runs the reconciler against a real Checkgate server
// in an environment that requires approval. It is skipped unless the
// environment is prepared, which test/e2e/run-real-server.sh does:
//
//	CHECKGATE_E2E_URL            server base URL
//	CHECKGATE_E2E_ENV            environment ID (require_approval on)
//	CHECKGATE_E2E_OPERATOR_TOKEN   read_write token of the operator's user
//	CHECKGATE_E2E_OPERATOR_TOKEN_2 a second read_write token of the same user
//	CHECKGATE_E2E_REVIEWER_TOKEN   read_write token of a different editor/admin
func TestRealServerApproval(t *testing.T) {
	url, env := os.Getenv("CHECKGATE_E2E_URL"), os.Getenv("CHECKGATE_E2E_ENV")
	opTok, revTok := os.Getenv("CHECKGATE_E2E_OPERATOR_TOKEN"), os.Getenv("CHECKGATE_E2E_REVIEWER_TOKEN")
	opTok2 := os.Getenv("CHECKGATE_E2E_OPERATOR_TOKEN_2")
	if url == "" || env == "" || opTok == "" || revTok == "" || opTok2 == "" {
		t.Skip("CHECKGATE_E2E_* not set; run test/e2e/run-real-server.sh")
	}
	ctx := context.Background()
	reviewer, err := checkgate.NewClient(url, revTok)
	if err != nil {
		t.Fatal(err)
	}
	key := fmt.Sprintf("op-e2e-%d", time.Now().UnixNano())

	// pendingFor lists the pending requests for key, as the reviewer sees them.
	pendingFor := func(key string) []checkgate.ChangeRequest {
		t.Helper()
		all, err := reviewer.ListChangeRequests(ctx, env, checkgate.ChangeRequestPending)
		if err != nil {
			t.Fatal(err)
		}
		var out []checkgate.ChangeRequest
		for _, cr := range all {
			if cr.FlagKey == key {
				out = append(out, cr)
			}
		}
		return out
	}
	onlyPending := func(key string) checkgate.ChangeRequest {
		t.Helper()
		p := pendingFor(key)
		if len(p) != 1 {
			t.Fatalf("want exactly 1 pending change request for %s, got %d: %+v", key, len(p), p)
		}
		return p[0]
	}
	review := func(id int64, verb string) {
		t.Helper()
		req, _ := http.NewRequest(http.MethodPost,
			fmt.Sprintf("%s/api/environments/%s/change-requests/%d/%s", url, env, id, verb),
			strings.NewReader(`{"reason":"e2e"}`))
		req.Header.Set("Authorization", "Bearer "+revTok)
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("X-Checkgate-Request", "true")
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		resp.Body.Close()
		if resp.StatusCode/100 != 2 {
			t.Fatalf("%s change request %d: HTTP %d", verb, id, resp.StatusCode)
		}
	}
	t.Cleanup(func() {
		for _, k := range []string{key, key + "-new", key + "-dup"} {
			for _, cr := range pendingFor(k) {
				_ = reviewer.CancelChangeRequest(ctx, env, cr.ID)
			}
		}
	})

	// An existing, inert flag (applied at once even under approval).
	if _, err := reviewer.CreateFlag(ctx, env, &checkgate.Flag{Key: key, IsEnabled: false}); err != nil {
		t.Fatalf("seeding flag: %v", err)
	}

	s := testScheme(t)
	secret := &corev1.Secret{
		ObjectMeta: metav1.ObjectMeta{Name: "cg-token", Namespace: "default"},
		Data:       map[string][]byte{"token": []byte(opTok)},
	}
	ff := newFF(url, true)
	ff.Spec.EnvironmentID = env
	ff.Spec.Key = key
	ff.Spec.Description = "managed by the operator e2e"
	ff.Spec.Tags = []string{"e2e", "operator"}
	ff.Spec.Rules = &apiextensionsv1.JSON{Raw: []byte(`[{"attribute":"plan","operator":"equals","values":["pro"]}]`)}
	r := newReconciler(s, ff, secret)

	// The operator's user, signed in with a second token (as a person or
	// another tool sharing the account would be).
	sameAccount, err := checkgate.NewClient(url, opTok2)
	if err != nil {
		t.Fatal(err)
	}
	ownedBy := func(key, requester string) []checkgate.ChangeRequest {
		var out []checkgate.ChangeRequest
		for _, cr := range pendingFor(key) {
			if cr.RequestedBy == requester {
				out = append(out, cr)
			}
		}
		return out
	}

	// 1. Ten reconciles of one approval-gated update: one request.
	reconcileN(t, r, 10)
	first := onlyPending(key)
	got := getFF(t, r)
	if got.Status.PendingChangeRequestID != first.ID || !got.Status.PendingChangeRequestOwned || got.Status.RequestedBy != first.RequestedBy {
		t.Fatalf("status %+v, request %+v", got.Status, first)
	}
	t.Logf("1 pending request %d by %s after 10 reconciles", first.ID, first.RequestedBy)

	// 1b. A manual change proposed with the operator's own account (second
	// token) is not the operator's: never withdrawn, here or below.
	desc := "changed by hand with the operator's account"
	_, manual, err := sameAccount.ReplaceFlagOrPropose(ctx, env, key, &checkgate.Flag{
		Key: key, IsEnabled: false, Description: &desc,
	})
	if err != nil || manual == nil || manual.RequestedBy != first.RequestedBy {
		t.Fatalf("manual proposal with the second token: %+v, %v", manual, err)
	}
	reconcileN(t, r, 3)
	if len(pendingFor(key)) != 2 {
		t.Fatalf("after a same-account manual request: pending %+v", pendingFor(key))
	}
	manualPending := func() bool {
		for _, cr := range pendingFor(key) {
			if cr.ID == manual.ID {
				return true
			}
		}
		return false
	}

	// 2. Spec change: the stale request is withdrawn, a new one proposed;
	// the manual request stays.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(50) })
	reconcileN(t, r, 3)
	if !manualPending() {
		t.Fatal("spec change: the operator withdrew the manual same-account request")
	}
	var second checkgate.ChangeRequest
	for _, cr := range ownedBy(key, first.RequestedBy) {
		if cr.ID != manual.ID {
			second = cr
		}
	}
	if second.ID == 0 || second.ID == first.ID || getFF(t, r).Status.PendingChangeRequestID != second.ID || len(pendingFor(key)) != 2 {
		t.Fatalf("spec change: pending %+v, status %+v", pendingFor(key), getFF(t, r).Status)
	}
	// The manual request leaves the scene through its author.
	if err := sameAccount.CancelChangeRequest(ctx, env, manual.ID); err != nil {
		t.Fatal(err)
	}

	// 3. Approved: status cleared, flag matches, nothing proposed again.
	review(second.ID, "approve")
	reconcileN(t, r, 3)
	got = getFF(t, r)
	if !got.Status.Synced || got.Status.PendingChangeRequestID != 0 || len(pendingFor(key)) != 0 {
		t.Fatalf("after approval: status %+v, pending %+v", got.Status, pendingFor(key))
	}
	live, err := reviewer.GetFlag(ctx, env, key)
	if err != nil || !live.IsEnabled || live.RolloutPercentage == nil || *live.RolloutPercentage != 50 {
		t.Fatalf("approved flag = %+v (%v)", live, err)
	}

	// 4. Rejected: status cleared, the same spec is not proposed again.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(75) })
	reconcileOnce(t, r)
	third := onlyPending(key)
	review(third.ID, "reject")
	reconcileN(t, r, 3)
	got = getFF(t, r)
	if got.Status.PendingChangeRequestID != 0 || got.Status.RejectedChangeRequestID != third.ID || len(pendingFor(key)) != 0 {
		t.Fatalf("after rejection: status %+v, pending %+v", got.Status, pendingFor(key))
	}

	// 5. Restart with the status lost: the pending request is found and
	// waited on; nothing is proposed again.
	setSpec(t, r, func(s *flagsv1alpha1.FeatureFlagSpec) { s.RolloutPercentage = ptrInt(90) })
	reconcileOnce(t, r)
	fourth := onlyPending(key)
	got = getFF(t, r)
	got.Status = flagsv1alpha1.FeatureFlagStatus{}
	if err := r.Status().Update(ctx, got); err != nil {
		t.Fatal(err)
	}
	fresh := newReconciler(s)
	fresh.Client = r.Client
	reconcileN(t, fresh, 5)
	if p := onlyPending(key); p.ID != fourth.ID || getFF(t, fresh).Status.PendingChangeRequestID != fourth.ID {
		t.Fatalf("after restart: pending %+v, status %+v", p, getFF(t, fresh).Status)
	}

	// 5b. A second FeatureFlag for the same flag (created later) reports a
	// Conflict and changes nothing: no withdraw/re-propose churn.
	dup := newFF(url, true)
	dup.Name = "my-flag-dup"
	dup.Spec = getFF(t, fresh).Spec
	dup.Spec.RolloutPercentage = ptrInt(5)
	dup.CreationTimestamp = metav1.NewTime(getFF(t, fresh).CreationTimestamp.Add(time.Minute))
	if err := r.Create(ctx, dup); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 5; i++ {
		if _, err := fresh.Reconcile(ctx, ctrlRequest("my-flag-dup")); err != nil {
			t.Fatal(err)
		}
		reconcileOnce(t, fresh)
	}
	if p := onlyPending(key); p.ID != fourth.ID {
		t.Fatalf("conflicting FeatureFlags: pending %+v", p)
	}
	var gotDup flagsv1alpha1.FeatureFlag
	if err := r.Get(ctx, ffKey("my-flag-dup"), &gotDup); err != nil {
		t.Fatal(err)
	}
	if c := meta.FindStatusCondition(gotDup.Status.Conditions, "Conflict"); c == nil || c.Status != metav1.ConditionTrue {
		t.Fatalf("my-flag-dup: %+v", gotDup.Status.Conditions)
	}

	// 6. Creating a flag: ten reconciles, one pending creation; approved, synced.
	ff2 := newFF(url, true)
	ff2.Name = "my-flag-new"
	ff2.Spec.EnvironmentID = env
	ff2.Spec.Key = key + "-new"
	ff2.Spec.DefaultValue = &apiextensionsv1.JSON{Raw: []byte("true")}
	if err := r.Create(ctx, ff2); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 10; i++ {
		if _, err := fresh.Reconcile(ctx, ctrlRequest("my-flag-new")); err != nil {
			t.Fatalf("reconcile %d: %v", i, err)
		}
	}
	created := onlyPending(key + "-new")
	if created.Action != checkgate.ChangeRequestCreate {
		t.Fatalf("want a create request, got %+v", created)
	}
	review(created.ID, "approve")
	if _, err := fresh.Reconcile(ctx, ctrlRequest("my-flag-new")); err != nil {
		t.Fatal(err)
	}
	var got2 flagsv1alpha1.FeatureFlag
	if err := r.Get(ctx, ffKey("my-flag-new"), &got2); err != nil {
		t.Fatal(err)
	}
	if !got2.Status.Synced || got2.Status.PendingChangeRequestID != 0 || len(pendingFor(key+"-new")) != 0 {
		raw, _ := json.Marshal(got2.Status)
		t.Fatalf("after approving the creation: %s", raw)
	}
}

func ffKey(name string) types.NamespacedName {
	return types.NamespacedName{Namespace: "default", Name: name}
}

func ctrlRequest(name string) ctrl.Request {
	return ctrl.Request{NamespacedName: ffKey(name)}
}
