package controller

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	corev1 "k8s.io/api/core/v1"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/client"
	"sigs.k8s.io/controller-runtime/pkg/controller/controllerutil"
	"sigs.k8s.io/controller-runtime/pkg/handler"
	"sigs.k8s.io/controller-runtime/pkg/log"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
	checkgate "github.com/checkgate-sh/checkgate/integrations/checkgate-go"
)

const finalizer = "flags.checkgate.io/finalizer"

const (
	// defaultResyncInterval re-reconciles a synced flag to correct
	// out-of-band drift.
	defaultResyncInterval = 5 * time.Minute
	// defaultPendingPollInterval re-checks a pending change request: its
	// approval or rejection happens in Checkgate, not in the cluster, so no
	// watch event announces it.
	defaultPendingPollInterval = time.Minute
)

// FlagAPI is the slice of the Checkgate client the controller needs. Narrowing
// it to an interface lets the reconcile loop be unit-tested with a fake.
type FlagAPI interface {
	GetFlag(ctx context.Context, envID, key string) (*checkgate.Flag, error)
	CreateFlagOrPropose(ctx context.Context, envID string, flag *checkgate.Flag) (*checkgate.Flag, *checkgate.ChangeRequest, error)
	ReplaceFlagOrPropose(ctx context.Context, envID, key string, flag *checkgate.Flag) (*checkgate.Flag, *checkgate.ChangeRequest, error)
	DeleteFlag(ctx context.Context, envID, key string) error
	ListChangeRequests(ctx context.Context, envID, status string) ([]checkgate.ChangeRequest, error)
	CancelChangeRequest(ctx context.Context, envID string, id int64) error
}

// FeatureFlagReconciler reconciles a FeatureFlag object into a Checkgate flag.
type FeatureFlagReconciler struct {
	client.Client
	Scheme *runtime.Scheme
	// NewClient builds a Checkgate API client; overridable in tests.
	NewClient func(baseURL, token string) (FlagAPI, error)
	// ResyncInterval and PendingPollInterval override the requeue delays
	// (defaults: 5 minutes once synced, 1 minute while a change request is
	// pending). ProposalGrace overrides how long a proposal whose reply was
	// lost is waited for (default: the client timeout plus 15 seconds).
	ResyncInterval      time.Duration
	PendingPollInterval time.Duration
	ProposalGrace       time.Duration
	// AllowCrossNamespaceSecrets lets a FeatureFlag use a token Secret from
	// another namespace (spec.server.tokenSecretRef.namespace). Off by
	// default: the operator can read every Secret, and the FeatureFlag also
	// names the URL the token is sent to, so anyone allowed to create a
	// FeatureFlag could otherwise send any Secret in the cluster to a server
	// of their choosing.
	AllowCrossNamespaceSecrets bool
}

// errSecretNotAllowed refuses a token Secret in another namespace.
var errSecretNotAllowed = errors.New("cross-namespace token Secret refused")

// +kubebuilder:rbac:groups=flags.checkgate.io,resources=featureflags,verbs=get;list;watch;create;update;patch;delete
// +kubebuilder:rbac:groups=flags.checkgate.io,resources=featureflags/status,verbs=get;update;patch
// +kubebuilder:rbac:groups=flags.checkgate.io,resources=featureflags/finalizers,verbs=update
// +kubebuilder:rbac:groups="",resources=secrets,verbs=get;list;watch

// Reconcile drives a FeatureFlag toward its desired state in Checkgate.
func (r *FeatureFlagReconciler) Reconcile(ctx context.Context, req ctrl.Request) (ctrl.Result, error) {
	logger := log.FromContext(ctx)

	var ff flagsv1alpha1.FeatureFlag
	if err := r.Get(ctx, req.NamespacedName, &ff); err != nil {
		return ctrl.Result{}, client.IgnoreNotFound(err)
	}

	api, err := r.buildClient(ctx, &ff)

	// Another FeatureFlag may manage the same Checkgate flag (conflicts.go).
	manager, livePeers, merr := r.managerOf(ctx, &ff)
	if merr != nil {
		return ctrl.Result{}, merr
	}

	// Handle deletion: withdraw the operator's own pending change request
	// for the flag (an approved creation would bring it back), remove the
	// flag from Checkgate, then drop the finalizer. A FeatureFlag that does
	// not manage the flag only withdraws its own request.
	if !ff.DeletionTimestamp.IsZero() {
		if controllerutil.ContainsFinalizer(&ff, finalizer) {
			if err == nil {
				ds, current := r.bestEffortDesired(ctx, api, &ff)
				if werr := r.withdrawOwn(ctx, api, &ff, ds, current); werr != nil {
					logger.Error(werr, "withdrawing pending change requests")
					return ctrl.Result{}, werr
				}
				// Delete the flag only when no other FeatureFlag will take it
				// over: deleting it first would make SDKs drop the flag until
				// the next manager recreates it.
				if manager == nil && livePeers == 0 {
					if derr := api.DeleteFlag(ctx, ff.Spec.EnvironmentID, ff.Spec.Key); derr != nil && !checkgate.NotFound(derr) {
						logger.Error(derr, "deleting flag in Checkgate")
						return ctrl.Result{}, derr
					}
				}
			}
			controllerutil.RemoveFinalizer(&ff, finalizer)
			if uerr := r.Update(ctx, &ff); uerr != nil {
				return ctrl.Result{}, uerr
			}
		}
		return ctrl.Result{}, nil
	}

	// Ensure our finalizer is present before we create anything remote.
	if controllerutil.AddFinalizer(&ff, finalizer) {
		if uerr := r.Update(ctx, &ff); uerr != nil {
			return ctrl.Result{}, uerr
		}
		return ctrl.Result{Requeue: true}, nil
	}

	if errors.Is(err, errSecretNotAllowed) {
		// A configuration problem only a person can fix: no backoff loop.
		return r.markWaitingFor(ctx, &ff, "SecretNotAllowed", err.Error(), r.resyncInterval())
	}
	if err != nil {
		return r.markFailed(ctx, &ff, "ClientError", err)
	}

	if manager != nil {
		// Not this object's flag: give back any request of its own, change
		// nothing else.
		if werr := r.withdrawOwn(ctx, api, &ff, nil, nil); werr != nil {
			return r.markFailed(ctx, &ff, "WithdrawFailed", werr)
		}
		return r.markConflict(ctx, &ff, manager)
	}
	if meta.IsStatusConditionTrue(ff.Status.Conditions, conditionConflict) {
		clearConflict(&ff)
		if uerr := r.Status().Update(ctx, &ff); uerr != nil {
			return ctrl.Result{}, uerr
		}
	}

	desired, err := specToFlag(&ff.Spec)
	if err != nil {
		return r.markFailed(ctx, &ff, "InvalidSpec", err)
	}

	current, getErr := api.GetFlag(ctx, ff.Spec.EnvironmentID, ff.Spec.Key)
	switch {
	case checkgate.NotFound(getErr):
		current = nil
	case getErr != nil:
		return r.markFailed(ctx, &ff, "ReadFailed", getErr)
	}
	ds, err := newDesiredState(desired, current)
	if err != nil {
		return r.markFailed(ctx, &ff, "InvalidSpec", err)
	}

	// Already in sync: write nothing. A PATCH would be a no-op where changes
	// apply at once, but in an environment that requires approval it would
	// open yet another change request on every resync.
	if current != nil {
		synced, err := inSync(ds, current)
		if err != nil {
			return r.markFailed(ctx, &ff, "ReadFailed", err)
		}
		if synced {
			// A request of ours still pending for this flag is now a no-op or
			// would move it away from the spec. Requests of others are theirs.
			if werr := r.withdrawOwn(ctx, api, &ff, &ds, current); werr != nil {
				return r.markFailed(ctx, &ff, "WithdrawFailed", werr)
			}
			return r.markSynced(ctx, &ff)
		}
	}

	return r.proposeOrApply(ctx, api, &ff, desired, current, ds)
}

// bestEffortDesired computes the desired state and the flag's current state
// for recognising the request of an unconfirmed proposal during deletion; nil
// when either cannot be determined (then no such request is claimed).
func (r *FeatureFlagReconciler) bestEffortDesired(ctx context.Context, api FlagAPI, ff *flagsv1alpha1.FeatureFlag) (*desiredState, *checkgate.Flag) {
	if ff.Status.Proposal == nil {
		return nil, nil
	}
	desired, err := specToFlag(&ff.Spec)
	if err != nil {
		return nil, nil
	}
	current, err := api.GetFlag(ctx, ff.Spec.EnvironmentID, ff.Spec.Key)
	if checkgate.NotFound(err) {
		current, err = nil, nil
	}
	if err != nil {
		return nil, nil
	}
	ds, err := newDesiredState(desired, current)
	if err != nil {
		return nil, nil
	}
	return &ds, current
}

// secretNamespace is the namespace of ff's token Secret.
func secretNamespace(ff *flagsv1alpha1.FeatureFlag) string {
	if ns := ff.Spec.Server.TokenSecretRef.Namespace; ns != "" {
		return ns
	}
	return ff.Namespace
}

// secretAllowed reports whether ff may use its token Secret (see
// AllowCrossNamespaceSecrets).
func (r *FeatureFlagReconciler) secretAllowed(ff *flagsv1alpha1.FeatureFlag) bool {
	return r.AllowCrossNamespaceSecrets || secretNamespace(ff) == ff.Namespace
}

// buildClient resolves the token Secret and constructs a Checkgate client.
func (r *FeatureFlagReconciler) buildClient(ctx context.Context, ff *flagsv1alpha1.FeatureFlag) (FlagAPI, error) {
	ref := ff.Spec.Server.TokenSecretRef
	ns := secretNamespace(ff)
	if !r.secretAllowed(ff) {
		return nil, fmt.Errorf("%w: spec.server.tokenSecretRef.namespace is %q, not the FeatureFlag's namespace %q; "+
			"put the token Secret in %q, or run the operator with --allow-cross-namespace-secrets",
			errSecretNotAllowed, ns, ff.Namespace, ff.Namespace)
	}
	secretKey := ref.Key
	if secretKey == "" {
		secretKey = "token"
	}

	var secret corev1.Secret
	if err := r.Get(ctx, types.NamespacedName{Namespace: ns, Name: ref.Name}, &secret); err != nil {
		return nil, fmt.Errorf("reading token secret %s/%s: %w", ns, ref.Name, err)
	}
	raw, ok := secret.Data[secretKey]
	if !ok || len(raw) == 0 {
		return nil, fmt.Errorf("secret %s/%s has no non-empty key %q", ns, ref.Name, secretKey)
	}

	factory := r.NewClient
	if factory == nil {
		factory = func(baseURL, token string) (FlagAPI, error) {
			return checkgate.NewClient(baseURL, token, checkgate.WithUserAgent("checkgate-operator"))
		}
	}
	return factory(ff.Spec.Server.URL, string(raw))
}

func (r *FeatureFlagReconciler) markSynced(ctx context.Context, ff *flagsv1alpha1.FeatureFlag) (ctrl.Result, error) {
	ff.Status.Synced = true
	ff.Status.ObservedGeneration = ff.Generation
	ff.Status.PendingChangeRequestID = 0
	ff.Status.PendingChangeRequestOwned = false
	ff.Status.Proposal = nil
	ff.Status.RejectedChangeRequestID = 0
	ff.Status.RejectedGeneration = 0
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type:    "Ready",
		Status:  metav1.ConditionTrue,
		Reason:  "Synced",
		Message: "Flag reconciled into Checkgate",
	})
	if err := r.Status().Update(ctx, ff); err != nil {
		return ctrl.Result{}, err
	}
	// Periodically re-reconcile to correct out-of-band drift.
	return ctrl.Result{RequeueAfter: r.resyncInterval()}, nil
}

func (r *FeatureFlagReconciler) resyncInterval() time.Duration {
	if r.ResyncInterval > 0 {
		return r.ResyncInterval
	}
	return defaultResyncInterval
}

func (r *FeatureFlagReconciler) pendingPollInterval() time.Duration {
	if r.PendingPollInterval > 0 {
		return r.PendingPollInterval
	}
	return defaultPendingPollInterval
}

func (r *FeatureFlagReconciler) markFailed(ctx context.Context, ff *flagsv1alpha1.FeatureFlag, reason string, cause error) (ctrl.Result, error) {
	ff.Status.Synced = false
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type:    "Ready",
		Status:  metav1.ConditionFalse,
		Reason:  reason,
		Message: cause.Error(),
	})
	if err := r.Status().Update(ctx, ff); err != nil {
		return ctrl.Result{}, err
	}
	// Surface the error to controller-runtime so it backs off and retries.
	return ctrl.Result{}, cause
}

// specToFlag maps a FeatureFlagSpec to a Checkgate API flag.
func specToFlag(spec *flagsv1alpha1.FeatureFlagSpec) (*checkgate.Flag, error) {
	flag := &checkgate.Flag{
		Key:       spec.Key,
		IsEnabled: spec.Enabled,
		FlagType:  spec.FlagType,
		Tags:      spec.Tags,
	}
	if spec.RolloutPercentage != nil {
		p := *spec.RolloutPercentage
		flag.RolloutPercentage = &p
	}
	if spec.Description != "" {
		d := spec.Description
		flag.Description = &d
	}
	if spec.DefaultValue != nil {
		flag.DefaultValue = json.RawMessage(spec.DefaultValue.Raw)
	}
	if spec.Rules != nil {
		if err := json.Unmarshal(spec.Rules.Raw, &flag.Rules); err != nil {
			return nil, fmt.Errorf("spec.rules is not valid JSON: %w", err)
		}
	}
	if spec.Variants != nil {
		if err := json.Unmarshal(spec.Variants.Raw, &flag.Variants); err != nil {
			return nil, fmt.Errorf("spec.variants is not valid JSON: %w", err)
		}
	}
	return flag, nil
}

// SetupWithManager wires the reconciler into the manager: an index of
// FeatureFlags by the Checkgate flag they manage, and a watch that re-queues
// the other FeatureFlags of a flag whenever one of them changes or goes away
// (conflicts.go).
func (r *FeatureFlagReconciler) SetupWithManager(mgr ctrl.Manager) error {
	if err := mgr.GetFieldIndexer().IndexField(context.Background(), &flagsv1alpha1.FeatureFlag{}, targetIndex, indexTarget); err != nil {
		return err
	}
	return ctrl.NewControllerManagedBy(mgr).
		For(&flagsv1alpha1.FeatureFlag{}).
		Watches(&flagsv1alpha1.FeatureFlag{}, handler.EnqueueRequestsFromMapFunc(r.peersOf)).
		Complete(r)
}
