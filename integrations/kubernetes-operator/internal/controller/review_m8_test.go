package controller

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"

	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/labels"
	"sigs.k8s.io/controller-runtime/pkg/client"
	"sigs.k8s.io/controller-runtime/pkg/client/fake"
	"sigs.k8s.io/controller-runtime/pkg/client/interceptor"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// 0.3.0 hardening of the operator: who may hold a flag (#112) and which
// Secrets are sent where (#111).

func stubCalls(cg *stubCheckgate) int {
	cg.mu.Lock()
	defer cg.mu.Unlock()
	return cg.gets + cg.posts + cg.patches + cg.lists + cg.deletes + cg.cancels
}

// labelledSecret is a token Secret the operator may use.
func labelledSecret(ns, name, token string) *corev1.Secret {
	s := tokenSecret()
	s.Namespace, s.Name = ns, name
	s.Data["token"] = []byte(token)
	return s
}

func readyCondition(ff *flagsv1alpha1.FeatureFlag) *metav1.Condition {
	return meta.FindStatusCondition(ff.Status.Conditions, "Ready")
}

// ---------------------------------------------------------------------------
// #112: an object that cannot write the flag never holds it.
// ---------------------------------------------------------------------------

// olderPeer is a FeatureFlag in team-b, created before the victim (default/
// flag-a), for the same flag.
func olderPeer(url string, t0 time.Time) *flagsv1alpha1.FeatureFlag {
	p := conflictingFF(url, "evil", t0, 90)
	p.Namespace = "team-b"
	return p
}

func victim(url string, t0 time.Time) *flagsv1alpha1.FeatureFlag {
	return conflictingFF(url, "flag-a", t0.Add(time.Minute), 10)
}

func reconcilePeer(r *FeatureFlagReconciler) error {
	_, err := r.Reconcile(context.Background(), ctrlRequestNS("team-b", "evil"))
	return err
}

func assertManages(t *testing.T, r *FeatureFlagReconciler, cg *stubCheckgate, rollout int) {
	t.Helper()
	v := getNamed(t, r, "flag-a")
	if readyReason(v) != "Synced" {
		t.Fatalf("victim should manage the flag: Ready reason %q (%+v)", readyReason(v), v.Status.Conditions)
	}
	f := cg.flag("my-flag")
	if f == nil {
		t.Fatal("the flag was never created")
	}
	if got, _ := f["rollout_percentage"].(float64); int(got) != rollout {
		t.Fatalf("flag rollout = %v, want %d", f["rollout_percentage"], rollout)
	}
}

func TestOlderRefusedNamespacePeerDoesNotHoldTheFlag(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	p := olderPeer(cg.URL(), t0)
	p.Spec.Server.TokenSecretRef.Namespace = "default" // refused
	r := newApprovalReconciler(testScheme(t), nil, p, victim(cg.URL(), t0), tokenSecret())

	for i := 0; i < 3; i++ {
		_ = reconcilePeer(r)
		_ = reconcileNamed(t, r, "flag-a")
	}
	assertManages(t, r, cg, 10)
	if got := getNamed(t, r, "flag-a"); meta.IsStatusConditionTrue(got.Status.Conditions, conditionConflict) {
		t.Fatal("victim still reports a Conflict")
	}
}

func TestOlderMissingSecretPeerDoesNotHoldTheFlag(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	p := olderPeer(cg.URL(), t0) // its Secret team-b/cg-token does not exist
	r := newApprovalReconciler(testScheme(t), nil, p, victim(cg.URL(), t0), tokenSecret())

	for i := 0; i < 3; i++ {
		_ = reconcilePeer(r)
		_ = reconcileNamed(t, r, "flag-a")
	}
	assertManages(t, r, cg, 10)
}

func TestOlderUnlabelledSecretPeerDoesNotHoldTheFlag(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	sec := labelledSecret("team-b", "cg-token", operatorToken)
	sec.Labels = nil
	r := newApprovalReconciler(testScheme(t), nil, olderPeer(cg.URL(), t0), victim(cg.URL(), t0), tokenSecret(), sec)

	for i := 0; i < 3; i++ {
		_ = reconcilePeer(r)
		_ = reconcileNamed(t, r, "flag-a")
	}
	assertManages(t, r, cg, 10)
}

// An older peer whose token Checkgate rejects holds the flag only until its
// first call fails; then the victim takes over.
func TestOlderRejectedTokenPeerLosesAfterItsFirstFailedCall(t *testing.T) {
	cg := newStubCheckgate(t, false)
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	r := newApprovalReconciler(testScheme(t), nil, olderPeer(cg.URL(), t0), victim(cg.URL(), t0),
		tokenSecret(), labelledSecret("team-b", "cg-token", "tok_unknown"))

	// Before the peer has called Checkgate it looks able to manage.
	_ = reconcileNamed(t, r, "flag-a")
	if readyReason(getNamed(t, r, "flag-a")) != "Conflict" {
		t.Fatalf("before the peer's first call the victim should defer: %q", readyReason(getNamed(t, r, "flag-a")))
	}
	if err := reconcilePeer(r); err == nil {
		t.Fatal("the peer's reconcile should fail with the rejected token")
	}
	var p flagsv1alpha1.FeatureFlag
	if err := r.Get(context.Background(), nsKey("team-b", "evil"), &p); err != nil {
		t.Fatal(err)
	}
	if c := readyCondition(&p); c == nil || c.Reason != reasonCredentialRejected || c.ObservedGeneration != p.Generation {
		t.Fatalf("peer Ready = %+v, want reason %s for generation %d", c, reasonCredentialRejected, p.Generation)
	}
	_ = reconcileNamed(t, r, "flag-a")
	_ = reconcileNamed(t, r, "flag-a")
	assertManages(t, r, cg, 10)
}

// When the older peer's Secret is fixed, it manages the flag again and the
// victim defers (ordinary age arbitration among objects that can manage).
func TestHandoverBackWhenTheOlderPeersSecretIsFixed(t *testing.T) {
	for _, tc := range []struct {
		name   string
		secret *corev1.Secret // the peer's Secret before the fix, nil = missing
	}{
		{"missing Secret", nil},
		{"rejected token", labelledSecret("team-b", "cg-token", "tok_unknown")},
	} {
		t.Run(tc.name, func(t *testing.T) {
			cg := newStubCheckgate(t, false)
			t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
			objs := []client.Object{olderPeer(cg.URL(), t0), victim(cg.URL(), t0), tokenSecret()}
			if tc.secret != nil {
				objs = append(objs, tc.secret)
			}
			r := newApprovalReconciler(testScheme(t), nil, objs...)
			for i := 0; i < 3; i++ {
				_ = reconcilePeer(r)
				_ = reconcileNamed(t, r, "flag-a")
			}
			assertManages(t, r, cg, 10)

			// Fix the peer's Secret.
			fixed := labelledSecret("team-b", "cg-token", operatorToken)
			if tc.secret == nil {
				if err := r.Create(context.Background(), fixed); err != nil {
					t.Fatal(err)
				}
			} else {
				var cur corev1.Secret
				if err := r.Get(context.Background(), nsKey("team-b", "cg-token"), &cur); err != nil {
					t.Fatal(err)
				}
				cur.Data = fixed.Data
				if err := r.Update(context.Background(), &cur); err != nil {
					t.Fatal(err)
				}
			}
			for i := 0; i < 2; i++ {
				if err := reconcilePeer(r); err != nil {
					t.Fatalf("peer reconcile after the fix: %v", err)
				}
				_ = reconcileNamed(t, r, "flag-a")
			}
			var p flagsv1alpha1.FeatureFlag
			if err := r.Get(context.Background(), nsKey("team-b", "evil"), &p); err != nil {
				t.Fatal(err)
			}
			if readyReason(&p) != "Synced" {
				t.Fatalf("fixed peer should manage the flag: %q", readyReason(&p))
			}
			if v := getNamed(t, r, "flag-a"); readyReason(v) != "Conflict" {
				t.Fatalf("victim should defer to the fixed, older peer: %q", readyReason(v))
			}
			if got, _ := cg.flag("my-flag")["rollout_percentage"].(float64); int(got) != 90 {
				t.Fatalf("flag rollout = %v, want the peer's 90", got)
			}
		})
	}
}

// ---------------------------------------------------------------------------
// #111: only labelled Secrets, only to allowed servers.
// ---------------------------------------------------------------------------

// secretReads wraps the fake client and counts Secret reads.
type secretReads struct {
	mu sync.Mutex
	n  int
}

func (c *secretReads) count() int {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.n
}

func countingClient(t *testing.T, reads *secretReads, objs ...client.Object) client.Client {
	return fake.NewClientBuilder().
		WithScheme(testScheme(t)).
		WithObjects(objs...).
		WithStatusSubresource(&flagsv1alpha1.FeatureFlag{}).
		WithIndex(&flagsv1alpha1.FeatureFlag{}, targetIndex, indexTarget).
		WithInterceptorFuncs(interceptor.Funcs{
			Get: func(ctx context.Context, c client.WithWatch, key client.ObjectKey, obj client.Object, opts ...client.GetOption) error {
				if _, ok := obj.(*corev1.Secret); ok {
					reads.mu.Lock()
					reads.n++
					reads.mu.Unlock()
				}
				return c.Get(ctx, key, obj, opts...)
			},
		}).
		Build()
}

func assertRefused(t *testing.T, r *FeatureFlagReconciler, cg *stubCheckgate, reason string) {
	t.Helper()
	for i := 0; i < 3; i++ {
		res, err := r.Reconcile(context.Background(), ctrlRequest("my-flag"))
		if err != nil {
			t.Fatalf("a refusal must not back off with an error: %v", err)
		}
		if res.RequeueAfter != r.resyncInterval() {
			t.Fatalf("RequeueAfter = %v, want the resync interval", res.RequeueAfter)
		}
	}
	if n := stubCalls(cg); n != 0 {
		t.Fatalf("%d calls to Checkgate for a refused FeatureFlag", n)
	}
	got := getNamed(t, r, "my-flag")
	if got.Status.Synced || readyReason(got) != reason {
		t.Fatalf("want Ready=False reason %s, got synced=%v reason %q", reason, got.Status.Synced, readyReason(got))
	}
}

func TestUnlabelledSecretIsRefused(t *testing.T) {
	cg := newStubCheckgate(t, false)
	sec := tokenSecret()
	sec.Labels = nil
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), sec)
	assertRefused(t, r, cg, reasonSecretNotLabelled)
}

func TestLabelWithAnotherValueIsRefused(t *testing.T) {
	cg := newStubCheckgate(t, false)
	sec := tokenSecret()
	sec.Labels[TokenSecretLabel] = "yes"
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), sec)
	assertRefused(t, r, cg, reasonSecretNotLabelled)
}

// In the manager the label-filtered cache cannot see an unlabelled Secret;
// a metadata read tells it apart from a missing one.
func TestUnlabelledSecretOutsideTheCacheIsReportedAsUnlabelled(t *testing.T) {
	cg := newStubCheckgate(t, false)
	unlabelled := tokenSecret()
	unlabelled.Labels = nil
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true)) // the cache: no Secret
	r.APIReader = fake.NewClientBuilder().WithScheme(testScheme(t)).WithObjects(unlabelled).Build()
	assertRefused(t, r, cg, reasonSecretNotLabelled)

	// Missing everywhere: an ordinary error, as before.
	r2 := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true))
	r2.APIReader = fake.NewClientBuilder().WithScheme(testScheme(t)).Build()
	if _, err := r2.Reconcile(context.Background(), ctrlRequest("my-flag")); err == nil {
		t.Fatal("a missing Secret should fail and back off")
	}
	if got := getNamed(t, r2, "my-flag"); readyReason(got) != "ClientError" {
		t.Fatalf("missing Secret: reason %q, want ClientError", readyReason(got))
	}
}

// --require-token-label=false: the 0.2.x behaviour.
func TestEscapeHatchUsesUnlabelledSecret(t *testing.T) {
	cg := newStubCheckgate(t, false)
	sec := tokenSecret()
	sec.Labels = nil
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), sec)
	r.AllowUnlabelledSecrets = true
	reconcileN(t, r, 2)
	if got := getNamed(t, r, "my-flag"); !got.Status.Synced || readyReason(got) != "Synced" {
		t.Fatalf("with the escape hatch an unlabelled Secret is used: reason %q", readyReason(got))
	}
	if cg.flag("my-flag") == nil {
		t.Fatal("flag not created")
	}
}

func TestDisallowedServerIsRefusedBeforeTheSecretIsRead(t *testing.T) {
	cg := newStubCheckgate(t, false)
	reads := &secretReads{}
	r := newApprovalReconciler(testScheme(t), countingClient(t, reads, newFF(cg.URL(), true), tokenSecret()))
	allowed, err := ParseAllowedServers("https://flags.example.com, https://flags.internal:8443")
	if err != nil {
		t.Fatal(err)
	}
	r.AllowedServers = allowed
	assertRefused(t, r, cg, reasonServerNotAllowed)
	if n := reads.count(); n != 0 {
		t.Fatalf("the token Secret was read %d times for a server that is not allowed", n)
	}
}

func TestAllowedServerIsUsed(t *testing.T) {
	cg := newStubCheckgate(t, false)
	r := newApprovalReconciler(testScheme(t), nil, newFF(cg.URL(), true), tokenSecret())
	// Upper case and a trailing slash still match.
	allowed, err := ParseAllowedServers("https://flags.example.com," + "HTTP://" + cg.srv.Listener.Addr().String() + "/")
	if err != nil {
		t.Fatal(err)
	}
	r.AllowedServers = allowed
	reconcileN(t, r, 2)
	if got := getNamed(t, r, "my-flag"); readyReason(got) != "Synced" {
		t.Fatalf("an allowed server should be used: %q", readyReason(got))
	}
}

func TestParseAllowedServers(t *testing.T) {
	got, err := ParseAllowedServers(" https://Flags.Example.com:443 ,, http://10.0.0.1:8080, https://[::1]:8443/ ")
	if err != nil {
		t.Fatal(err)
	}
	want := []string{"https://flags.example.com", "http://10.0.0.1:8080", "https://[::1]:8443"}
	if len(got) != len(want) {
		t.Fatalf("got %v, want %v", got, want)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("got %v, want %v", got, want)
		}
	}
	if got, err := ParseAllowedServers(""); err != nil || got != nil {
		t.Fatalf("empty list: %v, %v", got, err)
	}
	for _, bad := range []string{
		"flags.example.com",
		"ftp://flags.example.com",
		"https://user:pw@flags.example.com",
		"https://flags.example.com/api",
		"https://flags.example.com?x=1",
	} {
		if _, err := ParseAllowedServers(bad); err == nil {
			t.Errorf("%q: want an error", bad)
		}
	}
}

// The manager's Secret informer selects only labelled Secrets; with the
// escape hatch the cache is unchanged.
func TestCacheOptionsSelectOnlyLabelledSecrets(t *testing.T) {
	opts := CacheOptions(true)
	var sel labels.Selector
	for obj, by := range opts.ByObject {
		if _, ok := obj.(*corev1.Secret); ok {
			sel = by.Label
		}
	}
	if sel == nil {
		t.Fatal("no label selector for Secrets")
	}
	if !sel.Matches(labels.Set{TokenSecretLabel: "true", "app": "x"}) {
		t.Error("a labelled Secret is not selected")
	}
	for _, set := range []labels.Set{nil, {TokenSecretLabel: "false"}, {"app": "x"}} {
		if sel.Matches(set) {
			t.Errorf("%v is selected", set)
		}
	}
	if len(opts.ByObject) != 1 {
		t.Errorf("only Secrets should be filtered: %d entries", len(opts.ByObject))
	}
	if off := CacheOptions(false); len(off.ByObject) != 0 || off.DefaultLabelSelector != nil {
		t.Errorf("--require-token-label=false must keep the default cache: %+v", off)
	}
}

// M8 review L4: only a definite answer rules a peer out. A transient read
// error (here: a cache that is not ready) is an error to retry, not "cannot
// manage", which would hand the flag to another object for a while. An empty
// token key is a definite answer.
func TestTransientSecretReadIsRetriedNotTakenAsCannotManage(t *testing.T) {
	t0 := time.Now().Add(-time.Hour).Truncate(time.Second)
	peer := olderPeer("https://checkgate.example", t0)
	failing := fake.NewClientBuilder().
		WithScheme(testScheme(t)).
		WithObjects(peer, labelledSecret("team-b", "cg-token", operatorToken)).
		WithStatusSubresource(&flagsv1alpha1.FeatureFlag{}).
		WithIndex(&flagsv1alpha1.FeatureFlag{}, targetIndex, indexTarget).
		WithInterceptorFuncs(interceptor.Funcs{
			Get: func(ctx context.Context, c client.WithWatch, key client.ObjectKey, obj client.Object, opts ...client.GetOption) error {
				if _, ok := obj.(*corev1.Secret); ok {
					return errors.New("the cache is not ready")
				}
				return c.Get(ctx, key, obj, opts...)
			},
		}).
		Build()
	r := newApprovalReconciler(testScheme(t), failing, peer)
	ok, err := r.canManage(context.Background(), peer)
	if err == nil || ok {
		t.Fatalf("a transient read error must be returned, got ok=%v err=%v", ok, err)
	}

	empty := newApprovalReconciler(testScheme(t), nil, peer, labelledSecret("team-b", "cg-token", ""))
	ok, err = empty.canManage(context.Background(), peer)
	if err != nil || ok {
		t.Fatalf("an empty token key means cannot manage, got ok=%v err=%v", ok, err)
	}
}
