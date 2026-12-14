package controller

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"time"

	corev1 "k8s.io/api/core/v1"
	apierrors "k8s.io/apimachinery/pkg/api/errors"
	"k8s.io/apimachinery/pkg/api/meta"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/labels"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/types"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/cache"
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
	// AllowUnlabelledSecrets lets a FeatureFlag use a token Secret that does
	// not carry the TokenSecretLabel label (the 0.2.x behaviour). Off by
	// default: only Secrets labelled as Checkgate tokens are ever sent, so a
	// FeatureFlag cannot send an unrelated Secret of its namespace anywhere.
	AllowUnlabelledSecrets bool
	// AllowedServers, when not empty, lists the only Checkgate servers
	// (scheme://host[:port], see ParseAllowedServers) a token is sent to.
	// Empty means any server: main only allows that with the explicit
	// --allow-any-server-url opt-out (see ResolveAllowedServers).
	AllowedServers []string
	// APIReader, when set, tells a token Secret the label-filtered cache
	// cannot see apart from a missing one, by reading only its metadata (so
	// the value of an unlabelled Secret is never read).
	APIReader client.Reader
}

// TokenSecretLabel marks a Secret as a Checkgate token the operator may use
// (value "true"). Only such Secrets are cached and sent, unless the operator
// runs with --require-token-label=false.
const TokenSecretLabel = "checkgate.sh/operator-token"

// Ready reasons of a FeatureFlag the operator refuses to act for. These are
// configuration problems only a person can fix: no backoff loop, nothing is
// sent to Checkgate.
const (
	reasonSecretNotAllowed  = "SecretNotAllowed"
	reasonSecretNotLabelled = "SecretNotLabelled"
	reasonServerNotAllowed  = "ServerNotAllowed"
	// reasonCredentialRejected: Checkgate answered 401 or 403. Such a
	// FeatureFlag cannot manage its flag, so it never outranks another one
	// for it (conflicts.go).
	reasonCredentialRejected = "CredentialRejected"
)

// refusal is a configuration problem that stops the operator from using a
// FeatureFlag's token at all.
type refusal struct {
	reason, msg string
}

func (e *refusal) Error() string { return e.msg }

// CacheOptions returns the manager's cache options. With requireTokenLabel,
// the Secret informer only holds Secrets labelled TokenSecretLabel=true:
// other Secrets never enter the operator's memory, and a FeatureFlag naming
// one sees it as missing.
func CacheOptions(requireTokenLabel bool) cache.Options {
	if !requireTokenLabel {
		return cache.Options{}
	}
	return cache.Options{
		ByObject: map[client.Object]cache.ByObject{
			&corev1.Secret{}: {Label: tokenSecretSelector()},
		},
	}
}

func tokenSecretSelector() labels.Selector {
	return labels.SelectorFromSet(labels.Set{TokenSecretLabel: "true"})
}

// ParseAllowedServers parses a comma-separated allow-list of Checkgate
// servers (scheme://host[:port]; no path, query or credentials). Empty
// entries are ignored; an empty list allows any server.
func ParseAllowedServers(list string) ([]string, error) {
	var out []string
	for _, entry := range strings.Split(list, ",") {
		entry = strings.TrimSpace(entry)
		if entry == "" {
			continue
		}
		u, err := url.Parse(entry)
		if err != nil || u.Host == "" || (u.Scheme != "http" && u.Scheme != "https") {
			return nil, fmt.Errorf("allowed server %q is not scheme://host[:port] with scheme http or https", entry)
		}
		if u.User != nil || strings.TrimRight(u.Path, "/") != "" || u.RawQuery != "" || u.Fragment != "" {
			return nil, fmt.Errorf("allowed server %q must be scheme://host[:port] only (no credentials, path, query or fragment)", entry)
		}
		out = append(out, serverOrigin(u))
	}
	return out, nil
}

// ResolveAllowedServers turns the operator's --allowed-server-urls and
// --allow-any-server-url flags into the reconciler's AllowedServers.
//
// The allow-list is required (v0.3.0): without it, whoever may create a
// FeatureFlag in a namespace can point it at a server of their choosing and
// receive that namespace's labelled token Secrets. allowAny is the explicit
// compatibility opt-out (the 0.2.x behaviour, any server); it returns an
// empty list, which the reconciler reads as "any server". Giving both is
// refused, so a forgotten opt-out cannot silently widen a configured list.
func ResolveAllowedServers(list string, allowAny bool) ([]string, error) {
	servers, err := ParseAllowedServers(list)
	if err != nil {
		return nil, err
	}
	switch {
	case allowAny && len(servers) > 0:
		return nil, errors.New("--allowed-server-urls and --allow-any-server-url are mutually exclusive: keep the allow-list and drop --allow-any-server-url")
	case allowAny:
		return nil, nil
	case len(servers) == 0:
		return nil, errors.New("--allowed-server-urls is required: list the Checkgate server(s) this operator may send tokens to " +
			"(scheme://host[:port], comma-separated), or start with --allow-any-server-url to keep the 0.2.x behaviour (any server)")
	}
	return servers, nil
}

// serverOrigin is u's scheme://host[:port], case-folded, without the
// scheme's default port.
func serverOrigin(u *url.URL) string {
	scheme := strings.ToLower(u.Scheme)
	host := strings.ToLower(u.Hostname())
	port := u.Port()
	if (scheme == "https" && port == "443") || (scheme == "http" && port == "80") {
		port = ""
	}
	if strings.Contains(host, ":") {
		host = "[" + host + "]"
	}
	if port != "" {
		host += ":" + port
	}
	return scheme + "://" + host
}

// +kubebuilder:rbac:groups=flags.checkgate.io,resources=featureflags,verbs=get;list;watch;update;patch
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

	var ref *refusal
	if errors.As(err, &ref) {
		// A configuration problem only a person can fix: no backoff loop.
		return r.markWaitingFor(ctx, &ff, ref.reason, ref.msg, r.resyncInterval())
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

// preflight refuses ff before its token Secret is read: a Secret in another
// namespace (see AllowCrossNamespaceSecrets) or a server outside
// AllowedServers.
func (r *FeatureFlagReconciler) preflight(ff *flagsv1alpha1.FeatureFlag) error {
	if !r.secretAllowed(ff) {
		ns := secretNamespace(ff)
		return &refusal{reasonSecretNotAllowed, fmt.Sprintf("cross-namespace token Secret refused: spec.server.tokenSecretRef.namespace is %q, not the FeatureFlag's namespace %q; "+
			"put the token Secret in %q, or run the operator with --allow-cross-namespace-secrets",
			ns, ff.Namespace, ff.Namespace)}
	}
	if len(r.AllowedServers) > 0 {
		origin := ""
		if u, err := url.Parse(ff.Spec.Server.URL); err == nil && u.Host != "" {
			origin = serverOrigin(u)
		}
		if origin == "" || !slices.Contains(r.AllowedServers, origin) {
			return &refusal{reasonServerNotAllowed, fmt.Sprintf("server %q is not in the operator's --allowed-server-urls (%s); the token is not sent",
				redactURL(ff.Spec.Server.URL), strings.Join(r.AllowedServers, ", "))}
		}
	}
	return nil
}

// redactURL drops credentials, query and fragment from a URL before it is
// shown in status.
func redactURL(raw string) string {
	u, err := url.Parse(raw)
	if err != nil {
		return "<unparseable URL>"
	}
	u.User, u.RawQuery, u.Fragment = nil, "", ""
	return u.String()
}

// readToken reads ff's token from its Secret through the (cached) client.
// A Secret without TokenSecretLabel is refused unless AllowUnlabelledSecrets.
func (r *FeatureFlagReconciler) readToken(ctx context.Context, ff *flagsv1alpha1.FeatureFlag) (string, error) {
	ref := ff.Spec.Server.TokenSecretRef
	ns := secretNamespace(ff)
	secretKey := ref.Key
	if secretKey == "" {
		secretKey = "token"
	}
	var secret corev1.Secret
	if err := r.Get(ctx, types.NamespacedName{Namespace: ns, Name: ref.Name}, &secret); err != nil {
		return "", fmt.Errorf("reading token secret %s/%s: %w", ns, ref.Name, err)
	}
	if !r.AllowUnlabelledSecrets && !tokenSecretSelector().Matches(labels.Set(secret.Labels)) {
		return "", notLabelled(ns, ref.Name)
	}
	raw, ok := secret.Data[secretKey]
	if !ok || len(raw) == 0 {
		return "", fmt.Errorf("secret %s/%s has no non-empty key %q: %w", ns, ref.Name, secretKey, errNoTokenKey)
	}
	return string(raw), nil
}

// errNoTokenKey marks a token Secret without a non-empty value at its key:
// the object cannot manage its flag (as opposed to a transient read error).
var errNoTokenKey = errors.New("no token in the Secret")

func notLabelled(ns, name string) error {
	return &refusal{reasonSecretNotLabelled, fmt.Sprintf("token Secret %s/%s is not labelled %s=true; label it to let the operator use it "+
		"(kubectl label secret -n %s %s %s=true), or run the operator with --require-token-label=false",
		ns, name, TokenSecretLabel, ns, name, TokenSecretLabel)}
}

// buildClient resolves the token Secret and constructs a Checkgate client.
func (r *FeatureFlagReconciler) buildClient(ctx context.Context, ff *flagsv1alpha1.FeatureFlag) (FlagAPI, error) {
	if err := r.preflight(ff); err != nil {
		return nil, err
	}
	token, err := r.readToken(ctx, ff)
	if err != nil {
		// The label-filtered cache cannot see an unlabelled Secret: say so
		// rather than report it missing.
		if apierrors.IsNotFound(err) && !r.AllowUnlabelledSecrets && r.APIReader != nil {
			ns, name := secretNamespace(ff), ff.Spec.Server.TokenSecretRef.Name
			meta := &metav1.PartialObjectMetadata{}
			meta.SetGroupVersionKind(corev1.SchemeGroupVersion.WithKind("Secret"))
			if gerr := r.APIReader.Get(ctx, types.NamespacedName{Namespace: ns, Name: name}, meta); gerr == nil {
				return nil, notLabelled(ns, name)
			}
		}
		return nil, err
	}

	factory := r.NewClient
	if factory == nil {
		factory = func(baseURL, token string) (FlagAPI, error) {
			return checkgate.NewClient(baseURL, token, checkgate.WithUserAgent("checkgate-operator"))
		}
	}
	return factory(ff.Spec.Server.URL, token)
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
	if credentialRejected(cause) {
		// The token cannot manage the flag: another FeatureFlag for it may
		// (conflicts.go). Recorded for this generation of the spec.
		reason = reasonCredentialRejected
	}
	meta.SetStatusCondition(&ff.Status.Conditions, metav1.Condition{
		Type:               "Ready",
		Status:             metav1.ConditionFalse,
		Reason:             reason,
		Message:            cause.Error(),
		ObservedGeneration: ff.Generation,
	})
	if err := r.Status().Update(ctx, ff); err != nil {
		return ctrl.Result{}, err
	}
	// Surface the error to controller-runtime so it backs off and retries.
	return ctrl.Result{}, cause
}

// credentialRejected reports whether Checkgate refused the token (401 or 403).
func credentialRejected(err error) bool {
	var apiErr *checkgate.APIError
	return errors.As(err, &apiErr) &&
		(apiErr.StatusCode == http.StatusUnauthorized || apiErr.StatusCode == http.StatusForbidden)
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
