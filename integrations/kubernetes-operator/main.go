// checkgate-operator reconciles FeatureFlag custom resources into a Checkgate
// server, so feature flags can be managed declaratively alongside the rest of
// your Kubernetes manifests.
package main

import (
	"flag"
	"os"

	"k8s.io/apimachinery/pkg/runtime"
	utilruntime "k8s.io/apimachinery/pkg/util/runtime"
	clientgoscheme "k8s.io/client-go/kubernetes/scheme"
	ctrl "sigs.k8s.io/controller-runtime"
	"sigs.k8s.io/controller-runtime/pkg/healthz"
	"sigs.k8s.io/controller-runtime/pkg/log/zap"
	metricsserver "sigs.k8s.io/controller-runtime/pkg/metrics/server"

	flagsv1alpha1 "github.com/checkgate-sh/checkgate-operator/api/v1alpha1"
	"github.com/checkgate-sh/checkgate-operator/internal/controller"
)

var scheme = runtime.NewScheme()

func init() {
	utilruntime.Must(clientgoscheme.AddToScheme(scheme))
	utilruntime.Must(flagsv1alpha1.AddToScheme(scheme))
}

func main() {
	var metricsAddr, probeAddr string
	var enableLeaderElection, allowCrossNamespaceSecrets, requireTokenLabel, allowAnyServerURL bool
	var allowedServerURLs string
	flag.StringVar(&metricsAddr, "metrics-bind-address", ":8080", "The address the metric endpoint binds to.")
	flag.StringVar(&probeAddr, "health-probe-bind-address", ":8081", "The address the probe endpoint binds to.")
	flag.BoolVar(&enableLeaderElection, "leader-elect", false, "Enable leader election for controller-manager.")
	flag.BoolVar(&allowCrossNamespaceSecrets, "allow-cross-namespace-secrets", false,
		"Let a FeatureFlag use a token Secret from another namespace (spec.server.tokenSecretRef.namespace). "+
			"Only for clusters where everyone who can create FeatureFlags may read those Secrets.")
	flag.BoolVar(&requireTokenLabel, "require-token-label", true,
		"Only use token Secrets labelled "+controller.TokenSecretLabel+"=true, and cache no other Secrets. "+
			"Set to false for the 0.2.x behaviour (any Secret the FeatureFlag names).")
	flag.StringVar(&allowedServerURLs, "allowed-server-urls", "",
		"Required: comma-separated Checkgate servers (scheme://host[:port]) tokens may be sent to.")
	flag.BoolVar(&allowAnyServerURL, "allow-any-server-url", false,
		"Compatibility opt-out (0.2.x behaviour): run without --allowed-server-urls and send a FeatureFlag's token to any server URL it names. "+
			"Not for shared clusters.")
	opts := zap.Options{Development: true}
	opts.BindFlags(flag.CommandLine)
	flag.Parse()

	ctrl.SetLogger(zap.New(zap.UseFlagOptions(&opts)))
	setupLog := ctrl.Log.WithName("setup")

	allowedServers, err := controller.ResolveAllowedServers(allowedServerURLs, allowAnyServerURL)
	if err != nil {
		setupLog.Error(err, "invalid server allow-list")
		os.Exit(1)
	}
	if allowAnyServerURL {
		// M8 review M4 / M9: without an allow-list, whoever may create a
		// FeatureFlag in a namespace can point it at their own server and
		// receive that namespace's labelled token Secrets.
		setupLog.Info("WARNING: --allow-any-server-url: a FeatureFlag may send its namespace's labelled token " +
			"Secrets to any server URL. Set --allowed-server-urls to your Checkgate server(s) instead.")
	}
	if !requireTokenLabel {
		setupLog.Info("--require-token-label=false: any Secret a FeatureFlag names may be sent as its token")
	}

	mgr, err := ctrl.NewManager(ctrl.GetConfigOrDie(), ctrl.Options{
		Scheme: scheme,
		// With the token label required, only labelled Secrets are cached
		// (the ClusterRole still needs list/watch on Secrets for the
		// informer, but unlabelled ones never reach the operator).
		Cache:                  controller.CacheOptions(requireTokenLabel),
		Metrics:                metricsserver.Options{BindAddress: metricsAddr},
		HealthProbeBindAddress: probeAddr,
		LeaderElection:         enableLeaderElection,
		LeaderElectionID:       "checkgate-operator.flags.checkgate.io",
	})
	if err != nil {
		setupLog.Error(err, "unable to start manager")
		os.Exit(1)
	}

	if err := (&controller.FeatureFlagReconciler{
		Client:                     mgr.GetClient(),
		Scheme:                     mgr.GetScheme(),
		AllowCrossNamespaceSecrets: allowCrossNamespaceSecrets,
		AllowUnlabelledSecrets:     !requireTokenLabel,
		AllowedServers:             allowedServers,
		APIReader:                  mgr.GetAPIReader(),
	}).SetupWithManager(mgr); err != nil {
		setupLog.Error(err, "unable to create controller", "controller", "FeatureFlag")
		os.Exit(1)
	}

	if err := mgr.AddHealthzCheck("healthz", healthz.Ping); err != nil {
		setupLog.Error(err, "unable to set up health check")
		os.Exit(1)
	}
	if err := mgr.AddReadyzCheck("readyz", healthz.Ping); err != nil {
		setupLog.Error(err, "unable to set up ready check")
		os.Exit(1)
	}

	setupLog.Info("starting checkgate-operator")
	if err := mgr.Start(ctrl.SetupSignalHandler()); err != nil {
		setupLog.Error(err, "problem running manager")
		os.Exit(1)
	}
}
