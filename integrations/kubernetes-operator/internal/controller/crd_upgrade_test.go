package controller

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"

	apiextensionsv1 "k8s.io/apiextensions-apiserver/pkg/apis/apiextensions/v1"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/types"
	"sigs.k8s.io/controller-runtime/pkg/client"
	"sigs.k8s.io/controller-runtime/pkg/envtest"
	"sigs.k8s.io/yaml"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
)

// TestEnvtestCRDUpgradeFrom020 checks the documented upgrade step "re-apply
// the CRD before upgrading the operator": with the 0.2.0 CRD still installed
// the API server prunes the new status fields (so a 0.2.1 operator could not
// record its requests); after re-applying the 0.2.1 CRD over it, an existing
// FeatureFlag keeps its spec and the operator's status fields persist.
func TestEnvtestCRDUpgradeFrom020(t *testing.T) {
	if os.Getenv("KUBEBUILDER_ASSETS") == "" {
		t.Skip("KUBEBUILDER_ASSETS not set; see TestEnvtestApprovalLifecycle")
	}
	readCRD := func(path string) *apiextensionsv1.CustomResourceDefinition {
		raw, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		var crd apiextensionsv1.CustomResourceDefinition
		if err := yaml.Unmarshal(raw, &crd); err != nil {
			t.Fatal(err)
		}
		return &crd
	}
	old := readCRD(filepath.Join("testdata", "crd-v0.2.0.yaml"))
	env := &envtest.Environment{CRDs: []*apiextensionsv1.CustomResourceDefinition{old}}
	cfg, err := env.Start()
	if err != nil {
		t.Fatalf("starting envtest: %v", err)
	}
	t.Cleanup(func() { _ = env.Stop() })
	s := testScheme(t)
	if err := apiextensionsv1.AddToScheme(s); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	k8s, err := client.New(cfg, client.Options{Scheme: s})
	if err != nil {
		t.Fatal(err)
	}

	ff := newFF("http://checkgate.invalid", true)
	if err := k8s.Create(ctx, ff); err != nil {
		t.Fatal(err)
	}
	writeStatus := func() *flagsv1alpha1.FeatureFlag {
		t.Helper()
		var cur flagsv1alpha1.FeatureFlag
		if err := k8s.Get(ctx, ffName, &cur); err != nil {
			t.Fatal(err)
		}
		cur.Status.PendingChangeRequestID = 42
		cur.Status.PendingChangeRequestOwned = true
		cur.Status.RequestedBy = "operator@example.com"
		cur.Status.Proposal = &flagsv1alpha1.ProposalRecord{Generation: cur.Generation, EnvironmentID: "env1", Key: "my-flag", StartedAt: metav1.Now()}
		if err := k8s.Status().Update(ctx, &cur); err != nil {
			t.Fatal(err)
		}
		var back flagsv1alpha1.FeatureFlag
		if err := k8s.Get(ctx, ffName, &back); err != nil {
			t.Fatal(err)
		}
		return &back
	}

	// 0.2.0 CRD: the new status fields are pruned.
	if got := writeStatus(); got.Status.PendingChangeRequestID != 0 || got.Status.Proposal != nil {
		t.Fatalf("0.2.0 CRD kept new status fields: %+v", got.Status)
	}

	// Re-apply the 0.2.1 CRD over it (as `kubectl apply -f config/crd/bases` does).
	newCRD := readCRD(filepath.Join("..", "..", "config", "crd", "bases", "flags.checkgate.io_featureflags.yaml"))
	var live apiextensionsv1.CustomResourceDefinition
	if err := k8s.Get(ctx, types.NamespacedName{Name: newCRD.Name}, &live); err != nil {
		t.Fatal(err)
	}
	live.Spec = newCRD.Spec
	if err := k8s.Update(ctx, &live); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(20 * time.Second)
	for {
		got := writeStatus()
		if got.Status.PendingChangeRequestID == 42 && got.Status.PendingChangeRequestOwned &&
			got.Status.Proposal != nil && got.Status.Proposal.Key == "my-flag" {
			if got.Spec.Key != "my-flag" || !got.Spec.Enabled {
				t.Fatalf("spec changed by the CRD upgrade: %+v", got.Spec)
			}
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("0.2.1 CRD did not keep the new status fields: %+v", got.Status)
		}
		time.Sleep(100 * time.Millisecond)
	}

	// The 0.2.1 operator reconciles the pre-existing object.
	cg := newStubCheckgate(t, false)
	r := newApprovalReconciler(s, nil)
	r.ResyncInterval = time.Hour
	var cur flagsv1alpha1.FeatureFlag
	if err := k8s.Get(ctx, ffName, &cur); err != nil {
		t.Fatal(err)
	}
	cur.Spec.Server.URL = cg.URL()
	if err := k8s.Update(ctx, &cur); err != nil {
		t.Fatal(err)
	}
	if err := k8s.Create(ctx, tokenSecret()); err != nil {
		t.Fatal(err)
	}
	stop := startManager(t, cfg, s, r)
	defer stop()
	eventually(t, "the existing FeatureFlag synced by the 0.2.1 operator", func() bool {
		var got flagsv1alpha1.FeatureFlag
		return k8s.Get(ctx, ffName, &got) == nil && got.Status.Synced && cg.flag("my-flag") != nil
	})
}
