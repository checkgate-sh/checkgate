---
title: "Kubernetes Operator — Declarative feature flags with a FeatureFlag CRD"
description: "Reconcile FeatureFlag custom resources into a Checkgate server with the checkgate-operator — manage flags declaratively with GitOps and kubectl."
---

# Kubernetes Operator

`checkgate-operator` is a Kubernetes operator that reconciles **`FeatureFlag`** custom resources into a Checkgate server. Manage feature flags declaratively alongside the rest of your cluster manifests — with GitOps and `kubectl` instead of a separate dashboard step.

```yaml
apiVersion: flags.checkgate.io/v1alpha1
kind: FeatureFlag
metadata:
  name: new-homepage
spec:
  server:
    url: https://flags.example.com
    tokenSecretRef: { name: checkgate-token }   # a read_write token in a Secret
  environmentId: "…"
  key: new-homepage
  enabled: true
  rolloutPercentage: 25
  defaultValue: true
```

## What it does

- **Create / update**: on any change to a `FeatureFlag`, the controller upserts the matching flag in Checkgate — creating it if missing, PATCHing it otherwise.
- **Delete**: a finalizer ensures the flag is removed from Checkgate when the CR is deleted, so there are no orphaned flags.
- **Drift correction**: each object re-reconciles periodically, so an out-of-band change in the dashboard is pulled back to the declared spec.
- **Status**: a `Ready` condition and `synced` field report the last outcome; failures set `Ready=False` with the reason and back off for retry.

## Spec reference

| Field | Description |
|---|---|
| `server.url` | Checkgate server base URL |
| `server.tokenSecretRef` | Secret + key holding a `read_write` token (key defaults to `token`) |
| `environmentId` | Environment the flag lives in |
| `key` | Flag key (immutable) |
| `enabled` | On/off (default `true`) |
| `rolloutPercentage` | Sticky rollout 0–100 |
| `description`, `flagType`, `tags` | Metadata / type (`boolean`\|`string`\|`integer`\|`json`) |
| `defaultValue` | Raw-JSON default value (`true`, `"blue"`, `{...}`) |
| `rules`, `variants` | Raw-JSON arrays for targeting / A-B splits |

## Install

```bash
# 1. Install the CRD.
kubectl apply -f config/crd/bases/flags.checkgate.io_featureflags.yaml

# 2. Create the token Secret (never commit it) and label it for the operator.
#    Use a service-account token (cgs_…) read from the environment, so it stays
#    out of your shell history and the process list.
printf %s "$CHECKGATE_TOKEN" | kubectl create secret generic checkgate-token --from-file=token=/dev/stdin
kubectl label secret checkgate-token checkgate.sh/operator-token=true

# 3. Run the controller with the server(s) it may send tokens to (required).
#    No prebuilt image or Deployment manifest is published yet; run it against
#    your kubeconfig (from integrations/kubernetes-operator):
go run . --allowed-server-urls=https://flags.example.com

# 4. Declare flags (see the example manifest below).
kubectl apply -f config/samples/featureflag.yaml
```

To run it in-cluster, build an image from `main.go` (a standard controller-runtime manager),
deploy it with a ServiceAccount, and bind the generated RBAC role in `config/rbac/role.yaml`.

## Example manifest

Reference a `read_write` token stored in a Secret, then declare one or more flags. Create the Secret out of band — never commit a real token:

```bash
printf %s "$CHECKGATE_TOKEN" | kubectl create secret generic checkgate-token --from-file=token=/dev/stdin
kubectl label secret checkgate-token checkgate.sh/operator-token=true
```

```yaml
apiVersion: flags.checkgate.io/v1alpha1
kind: FeatureFlag
metadata:
  name: new-homepage
  namespace: default
spec:
  server:
    url: https://flags.example.com
    tokenSecretRef:
      name: checkgate-token
      key: token
  environmentId: "00000000-0000-0000-0000-000000000000" # your environment id
  key: new-homepage
  enabled: true
  rolloutPercentage: 25
  description: Redesigned marketing homepage
  flagType: boolean
  defaultValue: true
  tags: ["web", "growth"]
---
apiVersion: flags.checkgate.io/v1alpha1
kind: FeatureFlag
metadata:
  name: checkout-button-color
  namespace: default
spec:
  server:
    url: https://flags.example.com
    tokenSecretRef:
      name: checkgate-token
  environmentId: "00000000-0000-0000-0000-000000000000"
  key: checkout-button-color
  flagType: string
  defaultValue: "blue"
  variants:
    - { weight: 50, value: "blue" }
    - { weight: 50, value: "green" }
```

## Notes

- The token must have `read_write` scope. Create one under **Settings → Access Tokens** in the dashboard, and store it in the referenced Secret rather than in the manifest.
- The operator is built on the shared `checkgate-go` API client.
- **Environments that require approval** <Since v="0.2.1" />: the operator proposes each desired
  state once as a change request and never approves, rejects or applies anything itself.
  `status.pendingChangeRequestId` shows the request awaiting review. The operator withdraws only
  requests it proposed itself (their IDs are recorded in status) — never requests made by hand or
  by another tool, even with the same Checkgate account. A rejected spec is not proposed again
  until it changes.
- **One `FeatureFlag` per flag** <Since v="0.2.1" />: if two `FeatureFlag` objects name the same
  server, environment and key, the one created first manages the flag; the other reports a
  `Conflict` condition and changes nothing until the first is deleted.
- **Token Secret in the FeatureFlag's namespace** <Since v="0.2.1" />: a `tokenSecretRef` naming
  another namespace is refused (`Ready=False`, reason `SecretNotAllowed`) unless the operator runs
  with `--allow-cross-namespace-secrets` — otherwise anyone who may create a FeatureFlag could have
  the operator send any Secret to a server URL of their choosing.
- **Only labelled token Secrets** <Since v="0.3.0" />: the operator reads and sends only Secrets
  labelled `checkgate.sh/operator-token: "true"`; an unlabelled one is refused (`Ready=False`,
  reason `SecretNotLabelled`) and its value is never read. Unlabelled Secrets are not cached
  either. `--require-token-label=false` restores the 0.2.x behaviour for one transition.
- **Allowed servers (required)** <Since v="0.3.0" />: `--allowed-server-urls=https://flags.example.com`
  (comma-separated `scheme://host[:port]`) refuses any other `spec.server.url` (reason
  `ServerNotAllowed`) before the Secret is read. The operator does not start without it;
  `--allow-any-server-url` is the explicit compatibility opt-out (any server, a startup warning,
  not combinable with the list).
- **Conflicts only between objects that can write** <Since v="0.3.0" />: an older `FeatureFlag`
  whose Secret is refused, unlabelled, missing or empty, whose server is not allowed, or whose
  token Checkgate rejected (reason `CredentialRejected`) no longer holds the flag. Tenants must
  not be able to write `featureflags/status`.
- **Upgrading to 0.3.0 — action required:** label every Secret a `FeatureFlag` references before
  starting the 0.3.0 operator, in the Secret's own namespace (the FeatureFlag's, or
  `tokenSecretRef.namespace` with `--allow-cross-namespace-secrets`). The
  [operator README](https://github.com/checkgate-sh/checkgate/tree/main/integrations/kubernetes-operator#upgrading-to-030)
  has a one-line command. Also pass `--allowed-server-urls` (or, temporarily,
  `--allow-any-server-url`): the 0.3.0 operator refuses to start with neither.
- **Upgrading the operator:** re-apply the CRD (`kubectl apply -f config/crd/bases/`) before
  starting a newer operator; older CRDs drop the status fields newer operators record.
- Run one replica, or several with `--leader-elect`. Full behaviour is described in the
  [operator README](https://github.com/checkgate-sh/checkgate/tree/main/integrations/kubernetes-operator#environments-that-require-approval).

## See also

- [Core Concepts](/guide/concepts) — flag types, rollouts, targeting rules, and variants.
- [Self-Hosting](/self-hosting) — running the Checkgate server the operator reconciles against.
- Source: [`integrations/kubernetes-operator/`](https://github.com/checkgate-sh/checkgate/tree/main/integrations/kubernetes-operator)
