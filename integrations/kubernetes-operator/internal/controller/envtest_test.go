package controller

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"

	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/client-go/rest"
	"k8s.io/utils/ptr"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/client"
	"sigs.k8s.io/controller-runtime/pkg/config"
	"sigs.k8s.io/controller-runtime/pkg/envtest"
	metricsserver "sigs.k8s.io/controller-runtime/pkg/metrics/server"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// startManager runs the FeatureFlag controller in a manager against cfg
// until the returned stop function is called, configured as main.go does:
// a label-filtered Secret cache unless r allows unlabelled Secrets.
func startManager(t *testing.T, cfg *rest.Config, s *runtime.Scheme, r *FeatureFlagReconciler) func() {
	t.Helper()
	mgr, err := ctrl.NewManager(cfg, ctrl.Options{
		Scheme:                 s,
		Cache:                  CacheOptions(!r.AllowUnlabelledSecrets),
		Metrics:                metricsserver.Options{BindAddress: "0"},
		HealthProbeBindAddress: "0",
		Controller:             config.Controller{SkipNameValidation: ptr.To(true)},
	})
	if err != nil {
		t.Fatal(err)
	}
	r.Client, r.Scheme, r.APIReader = mgr.GetClient(), mgr.GetScheme(), mgr.GetAPIReader()
	if err := r.SetupWithManager(mgr); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	go func() {
		defer close(done)
		if err := mgr.Start(ctx); err != nil {
			t.Errorf("manager: %v", err)
		}
	}()
	return func() { cancel(); <-done }
}

func eventually(t *testing.T, what string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for: %s", what)
}

// TestEnvtestApprovalLifecycle runs the controller in a manager against a
// real API server (envtest) and the stub Checkgate server: the CRD's status
// schema must keep the new fields, and the controller's own requeues (here
// every 20ms while a request is pending) must not pile up requests. Skipped
// unless KUBEBUILDER_ASSETS points at envtest binaries:
//
//	export KUBEBUILDER_ASSETS="$(go run sigs.k8s.io/controller-runtime/tools/setup-envtest@release-0.19 use 1.31.x -p path)"
func TestEnvtestApprovalLifecycle(t *testing.T) {
	if os.Getenv("KUBEBUILDER_ASSETS") == "" {
		t.Skip("KUBEBUILDER_ASSETS not set; see the test's comment")
	}
	env := &envtest.Environment{
		CRDDirectoryPaths:     []string{filepath.Join("..", "..", "config", "crd", "bases")},
		ErrorIfCRDPathMissing: true,
	}
	cfg, err := env.Start()
	if err != nil {
		t.Fatalf("starting envtest: %v", err)
	}
	t.Cleanup(func() { _ = env.Stop() })
	s := testScheme(t)
	ctx := context.Background()

	cg, _ := approvalFixture(t)
	newR := func() *FeatureFlagReconciler {
		r := newApprovalReconciler(s, nil)
		r.PendingPollInterval = 20 * time.Millisecond
		r.ResyncInterval = 20 * time.Millisecond
		return r
	}
	// The test reads and writes through an uncached client.
	k8s, err := client.New(cfg, client.Options{Scheme: s})
	if err != nil {
		t.Fatal(err)
	}
	stop := startManager(t, cfg, s, newR())
	if err := k8s.Create(ctx, tokenSecret()); err != nil {
		t.Fatal(err)
	}
	if err := k8s.Create(ctx, newFF(cg.URL(), false)); err != nil {
		t.Fatal(err)
	}
	get := func() *flagsv1alpha1.FeatureFlag {
		var ff flagsv1alpha1.FeatureFlag
		if err := k8s.Get(ctx, ffName, &ff); err != nil {
			t.Fatal(err)
		}
		return &ff
	}

	// Pending, then at least ten more reconciles: still one request.
	eventually(t, "a pending change request in status", func() bool { return get().Status.PendingChangeRequestID != 0 })
	lists := cg.listCount()
	eventually(t, "ten more reconciles", func() bool { return cg.listCount() >= lists+10 })
	first := onePending(t, cg)
	if ff := get(); ff.Status.PendingChangeRequestID != first.ID || !ff.Status.PendingChangeRequestOwned ||
		ff.Status.RequestedBy != operatorEmail || ff.Status.Proposal != nil {
		t.Fatalf("status = %+v, pending %+v", ff.Status, first)
	}

	// Spec change: the stale request is withdrawn, the new one recorded.
	ff := get()
	ff.Spec.RolloutPercentage = ptrInt(40)
	if err := k8s.Update(ctx, ff); err != nil {
		t.Fatal(err)
	}
	eventually(t, "the new request in status", func() bool {
		id := get().Status.PendingChangeRequestID
		return id != 0 && id != first.ID
	})
	second := onePending(t, cg)
	if cg.exists(first.ID) || get().Status.PendingChangeRequestID != second.ID {
		t.Fatalf("stale request kept or status wrong: %+v", get().Status)
	}

	// Restart with the status lost: the request is found and waited on (not
	// re-proposed); it can no longer be proven the operator's own.
	stop()
	ff = get()
	ff.Status = flagsv1alpha1.FeatureFlagStatus{}
	if err := k8s.Status().Update(ctx, ff); err != nil {
		t.Fatal(err)
	}
	stop = startManager(t, cfg, s, newR())
	defer func() { stop() }()
	eventually(t, "the request rediscovered", func() bool { return get().Status.PendingChangeRequestID == second.ID })
	lists = cg.listCount()
	eventually(t, "ten more reconciles", func() bool { return cg.listCount() >= lists+10 })
	if p := onePending(t, cg); p.ID != second.ID || get().Status.PendingChangeRequestOwned {
		t.Fatalf("after restart: pending %+v, status %+v", p, get().Status)
	}

	// Approved: status cleared, synced, nothing proposed again.
	cg.approve(second.ID)
	eventually(t, "status cleared", func() bool {
		ff := get()
		return ff.Status.Synced && ff.Status.PendingChangeRequestID == 0
	})
	patchCount := func() int { cg.mu.Lock(); defer cg.mu.Unlock(); return cg.patches }
	patches := patchCount()
	// In sync with nothing of its own pending, a reconcile lists nothing:
	// count flag reads instead.
	gets := cg.getCount()
	eventually(t, "ten more reconciles", func() bool { return cg.getCount() >= gets+10 })
	if len(cg.pending()) != 0 || patchCount() != patches {
		t.Fatalf("proposed again after approval: %+v", cg.pending())
	}
}

// TestEnvtestConflictingFeatureFlags runs two FeatureFlags for one Checkgate
// flag through a manager (field index, peer watch, real creation times): the
// second reports Conflict and writes nothing; when the first is deleted, the
// second takes over without waiting for a resync.
func TestEnvtestConflictingFeatureFlags(t *testing.T) {
	if os.Getenv("KUBEBUILDER_ASSETS") == "" {
		t.Skip("KUBEBUILDER_ASSETS not set; see TestEnvtestApprovalLifecycle")
	}
	env := &envtest.Environment{
		CRDDirectoryPaths:     []string{filepath.Join("..", "..", "config", "crd", "bases")},
		ErrorIfCRDPathMissing: true,
	}
	cfg, err := env.Start()
	if err != nil {
		t.Fatalf("starting envtest: %v", err)
	}
	t.Cleanup(func() { _ = env.Stop() })
	s := testScheme(t)
	ctx := context.Background()
	cg := newStubCheckgate(t, false) // changes apply at once

	r := newApprovalReconciler(s, nil)
	r.PendingPollInterval = 20 * time.Millisecond
	r.ResyncInterval = time.Hour // only watches may re-queue
	k8s, err := client.New(cfg, client.Options{Scheme: s})
	if err != nil {
		t.Fatal(err)
	}
	stop := startManager(t, cfg, s, r)
	defer stop()
	if err := k8s.Create(ctx, tokenSecret()); err != nil {
		t.Fatal(err)
	}
	get := func(name string) *flagsv1alpha1.FeatureFlag {
		var ff flagsv1alpha1.FeatureFlag
		if err := k8s.Get(ctx, ffKey(name), &ff); err != nil {
			t.Fatal(err)
		}
		return &ff
	}
	a := newFF(cg.URL(), false)
	a.Name = "flag-a"
	a.Spec.RolloutPercentage = ptrInt(10)
	if err := k8s.Create(ctx, a); err != nil {
		t.Fatal(err)
	}
	eventually(t, "flag-a synced", func() bool { return get("flag-a").Status.Synced })
	time.Sleep(1100 * time.Millisecond) // a strictly later creation time

	b := newFF(cg.URL()+"/", false) // same server, written differently
	b.Name = "flag-b"
	b.Spec.RolloutPercentage = ptrInt(90)
	if err := k8s.Create(ctx, b); err != nil {
		t.Fatal(err)
	}
	eventually(t, "flag-b in conflict", func() bool {
		c := meta.FindStatusCondition(get("flag-b").Status.Conditions, "Conflict")
		return c != nil && c.Status == metav1.ConditionTrue
	})
	if got := cg.flag("my-flag")["rollout_percentage"]; got != float64(10) {
		t.Fatalf("flag-b overwrote flag-a's flag: rollout = %v", got)
	}

	if err := k8s.Delete(ctx, get("flag-a")); err != nil {
		t.Fatal(err)
	}
	eventually(t, "flag-b takes over", func() bool {
		f := cg.flag("my-flag")
		return get("flag-b").Status.Synced && f != nil && f["rollout_percentage"] == float64(90)
	})
	if c := meta.FindStatusCondition(get("flag-b").Status.Conditions, "Conflict"); c == nil || c.Status != metav1.ConditionFalse {
		t.Fatalf("Conflict not resolved: %+v", get("flag-b").Status.Conditions)
	}
}

// TestEnvtestTokenSecretLabel runs the manager with the label-filtered
// Secret cache: an unlabelled token Secret is reported as SecretNotLabelled
// (found through a metadata read, not the cache) and nothing is sent; once
// labelled, the next resync uses it.
func TestEnvtestTokenSecretLabel(t *testing.T) {
	if os.Getenv("KUBEBUILDER_ASSETS") == "" {
		t.Skip("KUBEBUILDER_ASSETS not set; see TestEnvtestApprovalLifecycle")
	}
	env := &envtest.Environment{
		CRDDirectoryPaths:     []string{filepath.Join("..", "..", "config", "crd", "bases")},
		ErrorIfCRDPathMissing: true,
	}
	cfg, err := env.Start()
	if err != nil {
		t.Fatalf("starting envtest: %v", err)
	}
	t.Cleanup(func() { _ = env.Stop() })
	s := testScheme(t)
	ctx := context.Background()
	cg := newStubCheckgate(t, false)

	r := newApprovalReconciler(s, nil)
	r.ResyncInterval = 50 * time.Millisecond
	k8s, err := client.New(cfg, client.Options{Scheme: s})
	if err != nil {
		t.Fatal(err)
	}
	stop := startManager(t, cfg, s, r)
	defer stop()
	sec := tokenSecret()
	sec.Labels = nil
	if err := k8s.Create(ctx, sec); err != nil {
		t.Fatal(err)
	}
	if err := k8s.Create(ctx, newFF(cg.URL(), false)); err != nil {
		t.Fatal(err)
	}
	get := func() *flagsv1alpha1.FeatureFlag {
		var ff flagsv1alpha1.FeatureFlag
		if err := k8s.Get(ctx, ffName, &ff); err != nil {
			t.Fatal(err)
		}
		return &ff
	}
	eventually(t, "Ready reason SecretNotLabelled", func() bool { return readyReason(get()) == reasonSecretNotLabelled })
	time.Sleep(300 * time.Millisecond) // several resyncs
	if n := stubCalls(cg); n != 0 || readyReason(get()) != reasonSecretNotLabelled {
		t.Fatalf("%d calls to Checkgate with an unlabelled Secret; reason %q", n, readyReason(get()))
	}

	if err := k8s.Get(ctx, client.ObjectKeyFromObject(sec), sec); err != nil {
		t.Fatal(err)
	}
	sec.Labels = map[string]string{TokenSecretLabel: "true"}
	if err := k8s.Update(ctx, sec); err != nil {
		t.Fatal(err)
	}
	eventually(t, "synced once the Secret is labelled", func() bool { return get().Status.Synced })
	if cg.flag("my-flag") == nil {
		t.Fatal("flag not created")
	}
}
