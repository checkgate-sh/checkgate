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

## Token Secrets and namespaces

The operator reads the token from `spec.server.tokenSecretRef` and sends it to
`spec.server.url`. Since both are chosen by whoever writes the `FeatureFlag`,
and the operator can read every Secret, a Secret in **another namespace** is
refused by default: the `FeatureFlag` gets `Ready=False`, reason
`SecretNotAllowed`, and the operator sends nothing. Keep the token Secret in the
`FeatureFlag`'s namespace (`tokenSecretRef.namespace` empty or equal to it).
Start the operator with `--allow-cross-namespace-secrets` only where everyone
who can create `FeatureFlag`s may also read those Secrets (0.2.0 behaviour).

Within one namespace the same holds: whoever can create a `FeatureFlag` there
can have the operator send any Secret of that namespace to a URL of their
choosing. Grant `FeatureFlag` create/update only to people who may read the
namespace's Secrets, or keep Checkgate tokens in namespaces of their own.
Before deleting a `FeatureFlag` that 0.2.0 ran with a Secret from another
namespace, move the Secret (or start with `--allow-cross-namespace-secrets`):
a refused `FeatureFlag` is deleted without touching Checkgate, so its flag and
pending requests stay there.

## Environments that require approval

There, a create or update is not applied: Checkgate stores it as a pending
change request (`202`) that someone else must approve (server 0.2.0 and later
also for creating a flag unless it is disabled with the default off value). The
operator proposes each desired state **once** and never approves, rejects or
applies anything itself:

- **One request per desired state.** The operator records the ID of each
  change request it proposes in `status.pendingChangeRequestId` and keeps
  waiting on it while it would produce the spec. If someone else's pending
  request already makes exactly the spec's change, the operator waits on that
  one instead of proposing a duplicate. Retries, resyncs and restarts add no
  duplicates.
- **Only its own requests are withdrawn.** A request is the operator's own only
  when the operator recorded its ID (`status.pendingChangeRequestOwned: true`).
  Sharing the operator's Checkgate account is not enough: requests made by hand
  or by another tool with the same user (another token, or a person signed in
  as that user) are never withdrawn, even with an admin token. When the spec
  changes, the operator withdraws its own stale request
  (`DELETE …/change-requests/:id`) and proposes the new state. If the spec goes
  back to what Checkgate already has, its own request is withdrawn and nothing
  is proposed.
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
- **Restarts, timeouts and lost status.** Before sending a proposal the
  operator writes `status.proposal` (the spec generation, and the highest
  pending request ID it saw). If the reply is lost (timeout, crash), the next
  reconcile recognises the request the proposal produced — newer than that ID,
  same requester, same flag, making the spec's change — and claims it as its
  own instead of proposing again (`Ready` reason `ProposalUnconfirmed` while it
  waits up to 45 s for the request to appear). Only a request created within
  that window of the proposal (allowing 2 minutes of clock skew) is claimed;
  while the requester is not yet known (the first proposal ever), only a single
  unambiguous match is claimed. After a restart the recorded status is used. If the status itself is lost (e.g. restored from a backup
  without status), a pending request that makes the spec's change is waited on,
  so nothing is proposed again; the operator can no longer prove it is its own,
  so it will not withdraw it. Requests the operator cannot prove are its own —
  including duplicates left by operator 0.2.0 — are left for a reviewer.
- **Deleting a `FeatureFlag`** first withdraws the operator's own pending
  request for the flag, so an approved creation cannot bring it back. (Deleting
  a flag in an environment that requires approval is refused by the server with
  `409`, so the finalizer keeps such a `FeatureFlag` until the flag is deleted
  in Checkgate or the environment's approval requirement is lifted.)

### Two `FeatureFlag` objects for one flag

If two `FeatureFlag` objects (in any namespaces) name the same server,
environment and key, exactly one manages the flag: the one created first (ties
broken by namespace, then name). The other reports `Conflict=True` (and
`Ready=False`, reason `Conflict`) naming the manager, withdraws any request of
its own, and changes nothing in Checkgate — also not when it is deleted. When
the manager is deleted or points elsewhere, the next one takes over
immediately and its `Conflict` condition turns `False`; the flag is not
deleted from Checkgate in between (only deleting the last `FeatureFlag` that
could manage the flag deletes it; one refused for its token Secret does not
count). Detection covers the
objects this operator can see, with server URLs compared after case-folding
the host and dropping trailing slashes: the same server reached through two
different URLs, or the same flag managed from two clusters, is not detected.

Arbitration is by age across all namespaces the operator watches. In a
multi-tenant cluster, a tenant who can create an older `FeatureFlag` for another
team's flag (same server, environment and key) holds it even with a token that
cannot write it; restrict who may create `FeatureFlag`s, or give each tenant its
own Checkgate environment.

### Replicas

Run **one replica**, or enable `--leader-elect` (which needs `leases` access in
the `coordination.k8s.io` API group in the operator's namespace) when running
more. Within one replica, controller-runtime never reconciles the same object
concurrently. Two replicas without leader election cannot both propose for one
object: the `status.proposal` write before proposing is a Kubernetes optimistic
concurrency check, so only the replica holding the latest object version
proposes.

A dedicated identity for the operator's token is still recommended: it makes
the operator's requests easy to tell apart for reviewers. With Checkgate 0.3.0
or later, use a **service account** (Workspace → Service accounts) with a
`read_write` token: it is not a person, never approves, and its token always
expires (rotate it before then, with a grace period so the Secret can be
updated).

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
