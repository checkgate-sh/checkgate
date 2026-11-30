# checkgate-operator

A Kubernetes operator that reconciles **`FeatureFlag`** custom resources into a
[Checkgate](https://github.com/checkgate-sh/checkgate) server — manage feature
flags declaratively alongside the rest of your cluster manifests, with GitOps and
`kubectl` instead of a separate dashboard step.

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

- **Create / update**: on any change to a `FeatureFlag`, the controller makes the
  matching flag in Checkgate match the spec (create if missing, PATCH otherwise).
  A flag that already matches is not written.
- **Delete**: a finalizer ensures the flag is removed from Checkgate when the CR is
  deleted — no orphaned flags.
- **Drift correction**: each object re-reconciles periodically, so an out-of-band
  change in the dashboard is pulled back to the declared spec.
- **Status**: a `Ready` condition and `synced` field report the last outcome;
  failures set `Ready=False` with the reason and back off for retry.

## Environments that require approval

There, a create or update is not applied: Checkgate stores it as a pending
change request (`202`) that someone else must approve (server 0.2.0 and later
also for creating a flag unless it is disabled with the default off value). The
operator proposes each desired state **once** and never approves, rejects or
applies anything itself:

- **One request per desired state.** Before proposing, the operator lists the
  environment's pending change requests and picks out its own for the flag:
  those whose requester is the identity Checkgate records for the operator's
  token (the token owner's email). If one of them would produce the spec, it is
  reused instead of proposing again. Retries, resyncs and restarts add no
  duplicates.
- **Spec changed while pending.** The operator withdraws its own stale request
  (`DELETE …/change-requests/:id`), then proposes the new state. It withdraws
  only its own requests, even with an admin token; other people's pending
  requests for the flag are left alone. If the spec goes back to what Checkgate
  already has, the pending request is withdrawn and nothing is proposed.
- **Compared by effect, not by text.** A request matches when approving it
  would leave the flag exactly as the spec says: key order, number spelling
  (`1` / `1.0`) and omitted-vs-default values (no rules = `[]`, no description =
  `""` = null, …) do not matter.
- **Status.** `status.pendingChangeRequestId` (column `Pending Request` in
  `kubectl get ff`) is the request awaiting review, with `Ready=False`,
  reason `ApprovalPending`. While a request is pending the operator checks it
  every minute. Once it is approved (or the flag otherwise matches), the field is
  cleared and `Ready=True`. If a reviewer **rejects** it, the field is cleared,
  `status.rejectedChangeRequestId` records it, `Ready=False` with reason
  `ChangeRequestRejected` — and the operator does not propose that spec again:
  change the spec to propose anew. A request someone **withdraws** is proposed
  again on the next check (reject it to stop the operator).
- **Restarts and timeouts.** The operator's identity is learned from the
  server's reply to its first proposal and kept in `status.requestedBy`, so
  after a restart its pending request is found again from the server, not from
  memory. A proposal whose reply was lost (timeout) is found by the next
  reconcile's list instead of being sent twice. If the identity is not known yet
  (first proposal ever, or status lost), one proposal is made and any older
  matching request of the operator's that it reveals is kept while the newer one
  is withdrawn at once. This also cleans up duplicates left by operator 0.2.0.
- **Deleting a `FeatureFlag`** first withdraws the operator's pending requests
  for the flag, so an approved creation cannot bring it back. (Deleting a flag
  in an environment that requires approval is refused by the server with `409`,
  so the finalizer keeps such a `FeatureFlag` until the flag is deleted in
  Checkgate or the environment's approval requirement is lifted.)

Use a **dedicated Checkgate user** for the operator's token. Checkgate records
the requesting *user*, not the token, so pending requests that person makes by
hand for an operator-managed flag would count as the operator's own (and be
withdrawn when they do not match the spec).

Run **one replica**, or enable `--leader-elect` (which needs `leases` access in
the `coordination.k8s.io` API group in the operator's namespace) when running
more. Within one replica, controller-runtime never reconciles the same object
concurrently. Two replicas without leader election can both propose at the same
moment; each lists again right after proposing and keeps the lowest-ID request,
so they converge on one request within a reconcile or two. Two `FeatureFlag`
objects must not manage the same environment and key.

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

# 2. Create the token Secret (never commit it).
kubectl create secret generic checkgate-token --from-literal=token=cg_pat_xxx

# 3. Run the controller (in-cluster it uses its ServiceAccount; the generated
#    RBAC role is in config/rbac/role.yaml).
kubectl apply -f config/samples/featureflag.yaml
```

Build the manager image from `main.go` (a standard controller-runtime manager),
or run it out-of-cluster against your kubeconfig for development:

```bash
go run .
```

## Development

```bash
go build ./...
go test ./...        # reconcile logic is unit-tested with a fake client + fake Checkgate server

# The controller in a manager against a real API server (envtest):
export KUBEBUILDER_ASSETS="$(go run sigs.k8s.io/controller-runtime/tools/setup-envtest@v0.0.0-20261123162629-61531643b2c4 use 1.31.x -p path)"
go test -run TestEnvtest -v ./internal/controller/

# Against a real Checkgate server in an approval-gated environment (an empty
# database; the script runs setup, creates an operator and a reviewer user):
SERVER_BIN=../../target/debug/server DATABASE_URL=postgres://… REDIS_URL=redis://… \
  test/e2e/run-real-server.sh

# Regenerate deepcopy + CRD/RBAC after changing api/v1alpha1 types:
go run sigs.k8s.io/controller-tools/cmd/controller-gen@v0.16.5 object paths=./api/...
go run sigs.k8s.io/controller-tools/cmd/controller-gen@v0.16.5 \
  rbac:roleName=checkgate-operator-role crd paths=./... \
  output:crd:artifacts:config=config/crd/bases output:rbac:artifacts:config=config/rbac
```

Built on the shared [`checkgate-go`](../checkgate-go) API client.
