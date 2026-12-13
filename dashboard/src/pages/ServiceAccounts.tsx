import { useCallback, useEffect, useId, useMemo, useState } from 'react'
import { Bot, ChevronDown, ChevronRight, KeyRound, Plus, RefreshCw, ShieldOff, Trash2 } from 'lucide-react'
import {
  rolesApi,
  serviceAccountsApi,
  type NewServiceToken,
  type RoleInfo,
  type ServiceAccountDetail,
  type ServiceAccountSummary,
  type ServiceToken,
} from '../api'
import { useProject } from '../context/ProjectContext'
import { useConfirmed } from '../components/Reauth'
import { TOKEN_SCOPES, catalogOf, permissionText, scopeText, type PermissionCatalog, type ScopeValue } from '../components/accessLabels'
import {
  Badge,
  Button,
  Card,
  CredentialKinds,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  PageHeader,
  Pagination,
  SecretReveal,
  Table,
  TabPanel,
  Tabs,
  Td,
  Th,
  formatDateTime,
  inputClass,
  pageOf,
  relativeTime,
  selectClass,
  useConfirm,
  useToast,
  Timestamp,
} from '../components/ui'

const LIFETIMES = [7, 30, 90, 180, 365]
const GRACE = [
  { minutes: 0, label: 'End the old token now' },
  { minutes: 60, label: 'Keep the old token working for 1 hour' },
  { minutes: 1440, label: 'Keep the old token working for 24 hours' },
]
const MAX_ACCOUNTS = 500
const MAX_LIVE_TOKENS = 10
const PAGE = 50

/** "Read only", "Propose changes", "Read and write". */
export function scopeLabel(scope: string): string {
  return scopeText(scope)
}

function errorText(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

function lastUsed(iso: string | null): string {
  return iso ? `Last used ${relativeTime(iso)}` : 'Never used'
}

/** When a token stops working, in plain words. */
function tokenLifetime(t: ServiceToken): { text: string; tone: 'neutral' | 'warning' | 'danger' } {
  if (t.expired) return { text: 'Expired', tone: 'danger' }
  if (t.replaced_at) return { text: `Replaced: works until ${formatDateTime(t.expires_at)}`, tone: 'warning' }
  const soon = new Date(t.expires_at).getTime() - Date.now() < 14 * 24 * 3600 * 1000
  return { text: `Expires ${formatDateTime(t.expires_at)} (${relativeTime(t.expires_at)})`, tone: soon ? 'warning' : 'neutral' }
}

/** Copy-ready configuration for the places automation runs. */
export function usageExamples(url: string, project: string | null): { id: string; label: string; code: string }[] {
  const host = url || 'https://checkgate.example.com'
  return [
    {
      id: 'ci',
      label: 'CI/CD',
      code: `# GitHub Actions: store the token as the repository secret CHECKGATE_TOKEN.
env:
  CHECKGATE_URL: ${host}
  CHECKGATE_TOKEN: \${{ secrets.CHECKGATE_TOKEN }}
steps:
  - run: |
      curl -fsS -X PATCH "$CHECKGATE_URL/api/environments/<environment-id>/flags/<flag-key>" \\
        -H "Authorization: Bearer $CHECKGATE_TOKEN" -H "Content-Type: application/json" \\
        -d '{"is_enabled": true}'`,
    },
    {
      id: 'cli',
      label: 'CLI',
      code: `export CHECKGATE_URL=${host}
export CHECKGATE_TOKEN=cgs_…   # from your secret store, never typed into shell history
npx @checkgate/cli typegen --lang ts --env <environment-id> -o src/flags.ts`,
    },
    {
      id: 'terraform',
      label: 'Terraform',
      code: `# Set CHECKGATE_TOKEN in the environment; keep it out of .tf files and state.
provider "checkgate" {
  server_url = "${host}"
}`,
    },
    {
      id: 'kubernetes',
      label: 'Kubernetes',
      code: `kubectl create secret generic checkgate-token \\
  --namespace <flag-namespace> --from-literal=token="$CHECKGATE_TOKEN"

# In each FeatureFlag:
spec:
  server:
    url: ${host}
    tokenSecretRef: { name: checkgate-token }${project ? `\n# Project: ${project}` : ''}`,
    },
  ]
}

/** The value of a new token: shown once, with how to use it. */
function OneTimeToken({ token, onDone }: { readonly token: NewServiceToken; readonly onDone: () => void }) {
  const examples = usageExamples(window.location.origin, null)
  const [tab, setTab] = useState(examples[0].id)
  const idPrefix = useId().replace(/:/g, '')
  const shown = examples.find(e => e.id === tab) ?? examples[0]
  return (
    <SecretReveal
      hashedOnServer
      title={token.rotated_from ? `New token "${token.name}" (replaces the old one)` : `New token "${token.name}"`}
      value={token.token}
      kind="token"
      onDismiss={onDone}
    >
      <p className="text-sm text-amber-950">
        It acts as this service account, with {scopeText(token.scope).toLowerCase()} access, and stops working{' '}
        <Timestamp value={token.expires_at} />. Store it in your CI or secret manager.
      </p>
      <div className="mt-3 rounded-lg border border-amber-200 bg-white px-3 pb-3">
        <Tabs label="How to use it" value={tab} onChange={setTab} tabs={examples.map(e => ({ id: e.id, label: e.label }))} idPrefix={idPrefix} />
        <TabPanel idPrefix={idPrefix} value={tab}>
          <pre className="overflow-x-auto rounded-lg bg-gray-900 p-3 text-xs leading-relaxed text-gray-100">{shown.code}</pre>
        </TabPanel>
      </div>
    </SecretReveal>
  )
}

function RotateDialog({ token, onClose, onRotate }: {
  readonly token: ServiceToken
  readonly onClose: () => void
  readonly onRotate: (graceMinutes: number) => Promise<void>
}) {
  const [grace, setGrace] = useState(0)
  const [busy, setBusy] = useState(false)
  return (
    <Dialog
      open
      size="sm"
      onClose={onClose}
      title={`Rotate "${token.name}"?`}
      description="Checkgate creates a new token with the same name, access and lifetime, shown once. Update every place that uses the old one."
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button
            variant="primary"
            loading={busy}
            onClick={() => {
              setBusy(true)
              void onRotate(grace).finally(() => setBusy(false))
            }}
          >
            Rotate
          </Button>
        </>
      }
    >
      <Field label="When the old token ends" hint="A grace period lets running jobs finish with the old token.">
        {p => (
          <select {...p} value={grace} onChange={e => setGrace(Number(e.target.value))} className={selectClass}>
            {GRACE.map(g => <option key={g.minutes} value={g.minutes}>{g.label}</option>)}
          </select>
        )}
      </Field>
    </Dialog>
  )
}

function SubHeading({ children }: { readonly children: string }) {
  return <h3 className="mb-2 text-sm font-semibold text-gray-900">{children}</h3>
}

function AccountPanel({ id, roles, catalog, projects, onChanged }: {
  readonly id: number
  readonly roles: RoleInfo[]
  readonly catalog: PermissionCatalog
  readonly projects: { id: string; name: string }[]
  readonly onChanged: () => Promise<void>
}) {
  const [account, setAccount] = useState<ServiceAccountDetail | null>(null)
  const [error, setError] = useState('')
  const [fresh, setFresh] = useState<NewServiceToken | null>(null)
  const [grantProject, setGrantProject] = useState('')
  const [grantRole, setGrantRole] = useState<number | ''>('')
  const [tokenName, setTokenName] = useState('')
  const [tokenScope, setTokenScope] = useState<ScopeValue>('read_only')
  const [tokenDays, setTokenDays] = useState(90)
  const [rotating, setRotating] = useState<ServiceToken | null>(null)
  const [tokenOffset, setTokenOffset] = useState(0)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing a service account', err => toast.error(errorText(err)))

  const load = useCallback(async () => {
    try {
      setAccount(await serviceAccountsApi.get(id))
      setError('')
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load the service account.')
    }
  }, [id])

  useEffect(() => {
    void load()
  }, [load])

  async function act(action: () => Promise<unknown>, done?: string) {
    try {
      await run(async () => {
        await action()
        if (done) toast.success(done)
        await load()
        await onChanged()
      })
    } catch (err) {
      toast.error(errorText(err))
    }
  }

  if (!account) return error ? <ErrorBanner message={error} onRetry={() => void load()} className="m-5" /> : <Loading label="Loading the service account…" />
  const disabled = account.status === 'disabled'
  const live = account.token_list.filter(t => !t.expired)
  const describe = (p: string) => permissionText(p, catalog)
  const tokens = pageOf(account.token_list, tokenOffset, PAGE)
  const scopeHint = TOKEN_SCOPES.find(s => s.value === tokenScope)?.hint

  return (
    <div className="space-y-6 border-t border-gray-200 px-5 py-5">
      {prompt}
      {rotating && (
        <RotateDialog
          token={rotating}
          onClose={() => setRotating(null)}
          onRotate={grace =>
            act(async () => {
              setFresh(await serviceAccountsApi.rotateToken(account.id, rotating.id, grace))
              setRotating(null)
            })
          }
        />
      )}
      {fresh && <OneTimeToken token={fresh} onDone={() => setFresh(null)} />}

      <section aria-label="Project access">
        <SubHeading>Project access</SubHeading>
        {account.grants.length === 0 ? (
          <p className="text-sm text-gray-600">No project yet: its tokens can read and change nothing. Give it a role in a project below.</p>
        ) : (
          <ul className="divide-y divide-gray-100 rounded-lg border border-gray-200">
            {account.grants.map(g => (
              <li key={g.project_id} className="px-4 py-3 text-sm">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 flex-1">
                    <span className="font-medium text-gray-900">{g.project_name}</span>: <span className="text-gray-700">{g.role_name}</span>
                  </span>
                  <IconButton
                    label={`Remove access to ${g.project_name}`}
                    icon={<Trash2 />}
                    tone="danger"
                    onClick={async () => {
                      const ok = await confirm({
                        title: `Remove ${account.name}'s access to ${g.project_name}?`,
                        message: 'Its tokens can no longer read or change anything in this project.',
                        confirmLabel: 'Remove access',
                        tone: 'danger',
                      })
                      if (ok) await act(() => serviceAccountsApi.removeGrant(account.id, g.project_id), `Access to ${g.project_name} removed.`)
                    }}
                  />
                </div>
                <p className="mt-1 text-gray-700"><span className="font-medium">May:</span> {g.permissions.map(describe).join(' · ')}</p>
                {g.withheld.length > 0 && (
                  <p className="mt-0.5 text-amber-900">
                    <span className="font-medium">Never, whatever the role:</span> {g.withheld.map(describe).join(' · ')}
                  </p>
                )}
              </li>
            ))}
          </ul>
        )}
        <form
          className="mt-3 flex flex-col gap-3 sm:flex-row sm:items-end"
          onSubmit={e => {
            e.preventDefault()
            if (!grantProject || grantRole === '') return
            void act(() => serviceAccountsApi.setGrant(account.id, grantProject, grantRole), 'Access saved.')
          }}
        >
          <Field label="Project" className="sm:w-56">
            {p => (
              <select {...p} value={grantProject} onChange={e => setGrantProject(e.target.value)} className={selectClass}>
                <option value="">Choose a project…</option>
                {projects.map(pr => <option key={pr.id} value={pr.id}>{pr.name}</option>)}
              </select>
            )}
          </Field>
          <Field label="Role" className="sm:w-48">
            {p => (
              <select {...p} value={grantRole} onChange={e => setGrantRole(e.target.value === '' ? '' : Number(e.target.value))} className={selectClass}>
                <option value="">Choose a role…</option>
                {roles.map(r => <option key={r.id} value={r.id}>{r.name}</option>)}
              </select>
            )}
          </Field>
          <Button type="submit" variant="primary" disabled={!grantProject || grantRole === ''}>Give access</Button>
        </form>
        <p className="mt-2 text-xs text-gray-600">
          Service accounts never approve or reject changes, manage members, SDK keys or environments, or change a project.
          Approval and protected environments apply to them like to anyone.
        </p>
      </section>

      <section aria-label="Tokens">
        <SubHeading>Tokens</SubHeading>
        <p className="mb-2 text-sm text-gray-600">
          Service account tokens start with <code className="font-mono">cgs_</code>. Every one expires (at most after a
          year) and is shown once. Rotate a token to replace it without downtime. At most {MAX_LIVE_TOKENS} at a time.
        </p>
        {account.token_list.length === 0 ? (
          <p className="text-sm text-gray-600">No tokens yet.{!disabled && ' Create one below for your pipeline or tool.'}</p>
        ) : (
          <div className="rounded-lg border border-gray-200">
            <Table
              caption={`Tokens of ${account.name}`}
              head={
                <>
                  <Th>Name</Th>
                  <Th>Access</Th>
                  <Th>Lifetime</Th>
                  <Th>Last used</Th>
                  <Th srOnly>Actions</Th>
                </>
              }
            >
              {tokens.map(t => {
                const life = tokenLifetime(t)
                return (
                  <tr key={t.id}>
                    <Td>
                      <span className="font-medium text-gray-900">{t.name}</span>
                      <span className="block font-mono text-xs text-gray-600">{t.prefix}</span>
                      {t.created_by && <span className="block text-xs text-gray-600">Created by {t.created_by}</span>}
                    </Td>
                    <Td><Badge tone={t.scope === 'read_write' ? 'warning' : 'neutral'}>{scopeText(t.scope)}</Badge></Td>
                    <Td><Badge tone={life.tone}>{life.text}</Badge></Td>
                    <Td className="whitespace-nowrap">{lastUsed(t.last_used_at)}</Td>
                    <Td>
                      <div className="flex justify-end gap-0.5">
                        {!t.expired && !t.replaced_at && !disabled && (
                          <IconButton label={`Rotate ${t.name}`} icon={<RefreshCw />} onClick={() => setRotating(t)} />
                        )}
                        {!t.expired && (
                          <IconButton
                            label={`Revoke ${t.name}`}
                            icon={<Trash2 />}
                            tone="danger"
                            onClick={async () => {
                              const ok = await confirm({
                                title: `Revoke the token "${t.name}"?`,
                                message: 'Anything using it stops working at once. This cannot be undone.',
                                confirmLabel: 'Revoke token',
                                tone: 'danger',
                              })
                              if (ok) await act(() => serviceAccountsApi.revokeToken(account.id, t.id), 'Token revoked.')
                            }}
                          />
                        )}
                      </div>
                    </Td>
                  </tr>
                )
              })}
            </Table>
            {account.token_list.length > PAGE && (
              <Pagination offset={tokenOffset} pageSize={PAGE} count={tokens.length} total={account.token_list.length} onChange={setTokenOffset} noun="tokens" />
            )}
          </div>
        )}
        {!disabled && (
          <form
            className="mt-4 grid gap-3 sm:grid-cols-[minmax(12rem,1fr)_auto_auto_auto] sm:items-end"
            onSubmit={e => {
              e.preventDefault()
              void act(async () => {
                setFresh(await serviceAccountsApi.createToken(account.id, {
                  name: tokenName.trim(),
                  scope: tokenScope,
                  expires_in_days: tokenDays,
                }))
                setTokenName('')
              })
            }}
          >
            <Field label="Token name">
              {p => <input {...p} placeholder="e.g. github-actions" maxLength={100} value={tokenName} onChange={e => setTokenName(e.target.value)} className={inputClass} />}
            </Field>
            <Field label="Access">
              {p => (
                <select {...p} value={tokenScope} onChange={e => setTokenScope(e.target.value as ScopeValue)} className={selectClass}>
                  {TOKEN_SCOPES.map(s => <option key={s.value} value={s.value}>{s.label}</option>)}
                </select>
              )}
            </Field>
            <Field label="Expires after">
              {p => (
                <select {...p} value={tokenDays} onChange={e => setTokenDays(Number(e.target.value))} className={selectClass}>
                  {LIFETIMES.map(d => <option key={d} value={d}>{d} days</option>)}
                </select>
              )}
            </Field>
            <Button type="submit" variant="primary" icon={<KeyRound className="h-4 w-4" />} disabled={!tokenName.trim() || live.length >= MAX_LIVE_TOKENS}>
              New token
            </Button>
            {scopeHint && <p className="text-xs text-gray-600 sm:col-span-4">{scopeText(tokenScope)}: {scopeHint}</p>}
            {live.length >= MAX_LIVE_TOKENS && (
              <p className="text-xs text-gray-700 sm:col-span-4">This account has {MAX_LIVE_TOKENS} live tokens. Revoke one before creating another.</p>
            )}
          </form>
        )}
        {live.length > 0 && (
          <Button
            variant="secondary"
            size="sm"
            className="mt-3"
            onClick={async () => {
              const ok = await confirm({
                title: `Revoke all ${live.length} tokens of ${account.name}?`,
                message: 'Everything using them stops working at once. This cannot be undone.',
                confirmLabel: 'Revoke all tokens',
                tone: 'danger',
              })
              if (ok) await act(() => serviceAccountsApi.revokeTokens(account.id), 'All tokens revoked.')
            }}
          >
            Revoke all tokens
          </Button>
        )}
      </section>

      <section aria-label="Status" className="flex flex-wrap items-center gap-3 border-t border-gray-200 pt-4">
        {disabled ? (
          <>
            <p className="text-sm text-gray-700">Disabled: its tokens were revoked. Enabling it brings none back.</p>
            <Button
              onClick={async () => {
                const ok = await confirm({
                  title: `Enable ${account.name}?`,
                  message: 'It can be used again once you create a new token: its old tokens stay revoked.',
                  confirmLabel: 'Enable',
                })
                if (ok) await act(() => serviceAccountsApi.enable(account.id), 'Enabled. Create a new token: its old ones were revoked.')
              }}
            >
              Enable
            </Button>
          </>
        ) : (
          <Button
            variant="secondary"
            icon={<ShieldOff className="h-4 w-4" />}
            onClick={async () => {
              const ok = await confirm({
                title: `Disable ${account.name}?`,
                message: 'Every token it has is revoked now. Enabling it again brings none back.',
                confirmLabel: 'Disable and revoke tokens',
                tone: 'danger',
              })
              if (ok) await act(() => serviceAccountsApi.disable(account.id), 'Disabled. Its tokens were revoked.')
            }}
          >
            Disable
          </Button>
        )}
      </section>
    </div>
  )
}

function NewAccountDialog({ onClose, onCreate }: {
  readonly onClose: () => void
  readonly onCreate: (input: { name: string; description: string }) => Promise<void>
}) {
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [busy, setBusy] = useState(false)
  const formId = useId()
  return (
    <Dialog
      open
      onClose={onClose}
      title="New service account"
      description="An identity for one pipeline or tool. Give it project roles, then create a token for it."
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" type="submit" form={formId} disabled={!name.trim()} loading={busy}>Create</Button>
        </>
      }
    >
      <form
        id={formId}
        className="space-y-4"
        onSubmit={e => {
          e.preventDefault()
          if (!name.trim()) return
          setBusy(true)
          void onCreate({ name: name.trim(), description }).finally(() => setBusy(false))
        }}
      >
        <Field label="Name">
          {p => <input {...p} maxLength={64} value={name} onChange={e => setName(e.target.value)} placeholder="e.g. deploy-pipeline" className={inputClass} data-autofocus />}
        </Field>
        <Field label="Description" optional hint="What it is for and who owns it.">
          {p => <input {...p} maxLength={500} value={description} onChange={e => setDescription(e.target.value)} className={inputClass} />}
        </Field>
      </form>
    </Dialog>
  )
}

/** Workspace → Service accounts (workspace administrators). */
export default function ServiceAccounts() {
  const { projects: projectList } = useProject()
  const [accounts, setAccounts] = useState<ServiceAccountSummary[] | null>(null)
  const [roles, setRoles] = useState<RoleInfo[]>([])
  const [catalog, setCatalog] = useState<PermissionCatalog>(new Map())
  const [error, setError] = useState('')
  const [creating, setCreating] = useState(false)
  const [open, setOpen] = useState<number | null>(null)
  const [offset, setOffset] = useState(0)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing service accounts', err => toast.error(errorText(err)))

  const load = useCallback(async () => {
    try {
      setAccounts(await serviceAccountsApi.list())
      setError('')
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load service accounts.')
    }
  }, [])

  useEffect(() => {
    void load()
    rolesApi.list().then(setRoles).catch(() => setRoles([]))
    rolesApi.permissions().then(list => setCatalog(catalogOf(list))).catch(() => undefined)
  }, [load])

  // The project list is already loaded for the project switcher.
  const projects = useMemo(() => projectList.map(p => ({ id: p.id, name: p.name })), [projectList])

  async function remove(a: ServiceAccountSummary) {
    const ok = await confirm({
      title: `Delete the service account "${a.name}"?`,
      message: 'Its tokens stop working at once and its project access is removed. This cannot be undone.',
      confirmLabel: 'Delete service account',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await run(async () => {
        await serviceAccountsApi.remove(a.id)
        toast.success(`Service account "${a.name}" deleted.`)
        if (open === a.id) setOpen(null)
        await load()
      })
    } catch (err) {
      toast.error(errorText(err))
    }
  }

  const full = (accounts?.length ?? 0) >= MAX_ACCOUNTS
  const newButton = (
    <Button variant="primary" icon={<Plus className="h-4 w-4" />} onClick={() => setCreating(true)} disabled={full}>
      New service account
    </Button>
  )

  return (
    <div className="space-y-6">
      <PageHeader
        icon={Bot}
        title="Service accounts"
        description="Identities for CI/CD, Terraform, the Kubernetes operator and other automation, instead of a person's token. They cannot sign in, never approve changes, and keep working when people leave."
        actions={newButton}
      />
      {prompt}
      <CredentialKinds highlight="service" />
      {creating && (
        <NewAccountDialog
          onClose={() => setCreating(false)}
          onCreate={async input => {
            try {
              await run(async () => {
                const made = await serviceAccountsApi.create(input)
                setCreating(false)
                toast.success(`Service account "${made.name}" created. Give it a project role, then create a token.`)
                await load()
                setOpen(made.id)
              })
            } catch (err) {
              toast.error(errorText(err))
            }
          }}
        />
      )}
      {full && <p className="text-sm text-gray-600">A workspace can have up to {MAX_ACCOUNTS} service accounts.</p>}
      <ErrorBanner message={error} onRetry={() => void load()} />

      {accounts === null ? (
        !error && <Loading label="Loading service accounts…" />
      ) : accounts.length === 0 ? (
        <Card>
          <EmptyState
            icon={Bot}
            title="No service accounts yet"
            description="Create one per pipeline or tool (for example deploy-pipeline), give it a role in the projects it needs, then create a token and store it in that tool's secrets."
            action={newButton}
          />
        </Card>
      ) : (
        <>
          <ul className="space-y-3" aria-label="Service accounts">
            {pageOf(accounts, offset, PAGE).map(a => {
              const expanded = open === a.id
              return (
                <li key={a.id}>
                  <Card>
                    <div className="flex items-start gap-3 px-5 py-4">
                      <button
                        type="button"
                        className="flex min-w-0 flex-1 items-start gap-2 rounded-md text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                        onClick={() => setOpen(expanded ? null : a.id)}
                        aria-expanded={expanded}
                      >
                        {expanded
                          ? <ChevronDown className="mt-0.5 h-4 w-4 shrink-0 text-gray-600" aria-hidden="true" />
                          : <ChevronRight className="mt-0.5 h-4 w-4 shrink-0 text-gray-600" aria-hidden="true" />}
                        <span className="min-w-0">
                          <span className="flex flex-wrap items-center gap-2 font-semibold text-gray-900">
                            {a.name}
                            <Badge tone={a.status === 'active' ? 'success' : 'neutral'}>{a.status === 'active' ? 'Active' : 'Disabled'}</Badge>
                          </span>
                          {a.description && <span className="block text-sm text-gray-600">{a.description}</span>}
                          <span className="mt-1 block text-xs text-gray-600">
                            {a.projects} project{a.projects === 1 ? '' : 's'} · {a.tokens} live token{a.tokens === 1 ? '' : 's'}
                            {' · '}{lastUsed(a.last_used_at)}
                            {a.next_expiry && <> · next token expires <Timestamp value={a.next_expiry} /></>}
                          </span>
                        </span>
                      </button>
                      <IconButton label={`Delete ${a.name}`} icon={<Trash2 />} tone="danger" onClick={() => void remove(a)} />
                    </div>
                    {expanded && <AccountPanel id={a.id} roles={roles} catalog={catalog} projects={projects} onChanged={load} />}
                  </Card>
                </li>
              )
            })}
          </ul>
          {accounts.length > PAGE && (
            <Pagination offset={offset} pageSize={PAGE} count={pageOf(accounts, offset, PAGE).length} total={accounts.length} onChange={setOffset} noun="service accounts" />
          )}
        </>
      )}
    </div>
  )
}
