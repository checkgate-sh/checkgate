import { useCallback, useEffect, useMemo, useState } from 'react'
import { Bot, KeyRound, Plus, RefreshCw, ShieldOff, Trash2, X } from 'lucide-react'
import {
  projectsApi,
  rolesApi,
  serviceAccountsApi,
  type NewServiceToken,
  type PermissionInfo,
  type RoleInfo,
  type ServiceAccountDetail,
  type ServiceAccountSummary,
} from '../api'
import { CopyButton, inputClass, useConfirmed } from './SsoAdmin'
import { formatWhen } from './Groups'

const SCOPES: { value: 'read_only' | 'propose' | 'read_write'; label: string; hint: string }[] = [
  { value: 'read_only', label: 'Read only', hint: 'Reads flags and settings. Changes nothing.' },
  { value: 'propose', label: 'Propose', hint: 'Reads, and proposes flag changes that a person approves.' },
  { value: 'read_write', label: 'Read and write', hint: 'Everything its project roles allow.' },
]
const LIFETIMES = [7, 30, 90, 180, 365]
const GRACE = [
  { minutes: 0, label: 'End the old token now' },
  { minutes: 60, label: 'Keep the old token for 1 hour' },
  { minutes: 1440, label: 'Keep the old token for 24 hours' },
]

export function scopeLabel(scope: string): string {
  return SCOPES.find(s => s.value === scope)?.label ?? scope
}

/** "Never", "3 h ago", "12 Dec, 14:05". */
function lastUsed(iso: string | null): string {
  if (!iso) return 'Never used'
  return `Last used ${formatWhen(iso)}`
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
function OneTimeToken({ token, onDone }: { token: NewServiceToken; onDone: () => void }) {
  const [tab, setTab] = useState('ci')
  const examples = usageExamples(window.location.origin, null)
  const shown = examples.find(e => e.id === tab) ?? examples[0]
  return (
    <div role="status" className="p-4 rounded-xl border border-emerald-100 bg-emerald-50/40 space-y-3">
      <div className="flex items-start justify-between gap-3">
        <p className="text-sm font-semibold text-gray-900">
          {token.rotated_from ? 'New token (replaces the old one)' : 'New token'}: {token.name}
        </p>
        <button onClick={onDone} className="text-xs font-semibold text-gray-500 hover:text-gray-800">I have stored it</button>
      </div>
      <p className="text-xs text-gray-600">
        Copy it now and keep it in your secret store. Checkgate keeps only a fingerprint: it cannot show it again.
        It expires {formatWhen(token.expires_at)}.
      </p>
      <p className="flex flex-wrap items-center gap-2">
        <code data-testid="new-token" className="text-xs text-gray-800 break-all bg-white border border-gray-100 rounded px-2 py-1">{token.token}</code>
        <CopyButton text={token.token} label="Copy the token" />
      </p>
      <div>
        <div role="tablist" aria-label="How to use it" className="flex flex-wrap gap-1">
          {examples.map(e => (
            <button
              key={e.id}
              role="tab"
              aria-selected={tab === e.id}
              onClick={() => setTab(e.id)}
              className={`px-3 py-1.5 rounded-lg text-xs font-semibold ${tab === e.id ? 'bg-white border border-gray-200 text-gray-900' : 'text-gray-600 hover:bg-white/60'}`}
            >
              {e.label}
            </button>
          ))}
        </div>
        <pre role="tabpanel" aria-label={shown.label} className="mt-2 text-[11px] leading-relaxed bg-gray-900 text-gray-100 rounded-lg p-3 overflow-x-auto">{shown.code}</pre>
      </div>
    </div>
  )
}

function AccountPanel({ id, roles, permissions, projects, onChanged }: {
  id: number
  roles: RoleInfo[]
  permissions: Map<string, string>
  projects: { id: string; name: string }[]
  onChanged: () => Promise<void>
}) {
  const [account, setAccount] = useState<ServiceAccountDetail | null>(null)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const [fresh, setFresh] = useState<NewServiceToken | null>(null)
  const [grantProject, setGrantProject] = useState('')
  const [grantRole, setGrantRole] = useState<number | ''>('')
  const [tokenName, setTokenName] = useState('')
  const [tokenScope, setTokenScope] = useState<'read_only' | 'propose' | 'read_write'>('read_only')
  const [tokenDays, setTokenDays] = useState(90)
  const [rotating, setRotating] = useState<number | null>(null)
  const [grace, setGrace] = useState(0)
  const { run, prompt } = useConfirmed('/service-accounts', 'Service-account changes')

  const load = useCallback(async () => {
    try {
      setAccount(await serviceAccountsApi.get(id))
    } catch {
      setError('Could not load the service account.')
    }
  }, [id])
  useEffect(() => { void load() }, [load])

  async function act(action: () => Promise<unknown>, done?: string) {
    setError('')
    setNotice('')
    try {
      await run(async () => {
        await action()
        await load()
        await onChanged()
        if (done) setNotice(done)
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  if (!account) return <div className="p-5 text-sm text-gray-500">{error || 'Loading…'}</div>
  const disabled = account.status === 'disabled'
  const live = account.token_list.filter(t => !t.expired)
  const describe = (p: string) => permissions.get(p) ?? p

  return (
    <div className="mt-3 border-t border-gray-100 pt-4 space-y-6">
      {prompt}
      <div aria-live="polite">
        {error && <p role="alert" className="text-sm text-red-700">{error}</p>}
        {notice && <p role="status" className="text-sm text-emerald-700">{notice}</p>}
      </div>
      {fresh && <OneTimeToken token={fresh} onDone={() => setFresh(null)} />}

      <section aria-label="Project access">
        <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Project access</h3>
        {account.grants.length === 0 ? (
          <p className="text-sm text-gray-500">No project yet: its tokens can read and change nothing.</p>
        ) : (
          <ul className="space-y-3">
            {account.grants.map(g => (
              <li key={g.project_id} className="text-sm">
                <div className="flex items-center gap-2">
                  <span className="flex-1 min-w-0"><span className="font-medium text-gray-900">{g.project_name}</span>: <span className="text-gray-600">{g.role_name}</span></span>
                  <button
                    aria-label={`Remove access to ${g.project_name}`}
                    title="Remove its access to this project"
                    onClick={() => void act(() => serviceAccountsApi.removeGrant(account.id, g.project_id))}
                    className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                </div>
                <p className="text-xs text-gray-500 mt-1">Can: {g.permissions.map(describe).join(' · ')}</p>
                {g.withheld.length > 0 && (
                  <p className="text-xs text-amber-700 mt-0.5">
                    Never, whatever the role: {g.withheld.map(describe).join(' · ')}
                  </p>
                )}
              </li>
            ))}
          </ul>
        )}
        <form
          className="flex flex-wrap gap-2 mt-3"
          onSubmit={e => {
            e.preventDefault()
            if (!grantProject || grantRole === '') return
            void act(() => serviceAccountsApi.setGrant(account.id, grantProject, grantRole), 'Access saved.')
          }}
        >
          <select aria-label="Project" value={grantProject} onChange={e => setGrantProject(e.target.value)} className={`${inputClass} max-w-[14rem]`}>
            <option value="">Project…</option>
            {projects.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
          <select aria-label="Role" value={grantRole} onChange={e => setGrantRole(e.target.value === '' ? '' : Number(e.target.value))} className={`${inputClass} max-w-[14rem]`}>
            <option value="">Role…</option>
            {roles.map(r => <option key={r.id} value={r.id}>{r.name}</option>)}
          </select>
          <button type="submit" disabled={!grantProject || grantRole === ''} className="px-4 py-2 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">Give access</button>
        </form>
        <p className="text-xs text-gray-500 mt-1">
          Service accounts never approve or reject changes, manage members, SDK keys or environments, or change a project.
          Approval and protected environments apply to them like to anyone.
        </p>
      </section>

      <section aria-label="Tokens">
        <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Tokens</h3>
        {account.token_list.length === 0 ? (
          <p className="text-sm text-gray-500">No tokens.</p>
        ) : (
          <ul className="space-y-2">
            {account.token_list.map(t => (
              <li key={t.id} className="flex flex-wrap items-center gap-2 text-sm">
                <span className="flex-1 min-w-0">
                  <span className="font-medium text-gray-900">{t.name}</span>{' '}
                  <code className="text-xs text-gray-500">{t.prefix}</code>{' '}
                  <span className="text-xs text-gray-600">{scopeLabel(t.scope)}</span>
                  <span className="block text-xs text-gray-500">
                    {t.expired ? 'Expired' : t.replaced_at ? `Replaced; works until ${formatWhen(t.expires_at)}` : `Expires ${formatWhen(t.expires_at)}`}
                    {' · '}{lastUsed(t.last_used_at)}
                    {t.created_by && ` · created by ${t.created_by}`}
                  </span>
                </span>
                {!t.expired && !t.replaced_at && !disabled && (
                  rotating === t.id ? (
                    <span className="flex items-center gap-1">
                      <select aria-label="When the old token ends" value={grace} onChange={e => setGrace(Number(e.target.value))} className={`${inputClass} py-1 text-xs`}>
                        {GRACE.map(g => <option key={g.minutes} value={g.minutes}>{g.label}</option>)}
                      </select>
                      <button
                        onClick={() => void act(async () => {
                          setFresh(await serviceAccountsApi.rotateToken(account.id, t.id, grace))
                          setRotating(null)
                        })}
                        className="px-3 py-1.5 rounded-lg text-xs font-bold text-white bg-brand-600 hover:bg-brand-700"
                      >
                        Rotate
                      </button>
                      <button onClick={() => setRotating(null)} className="px-2 py-1.5 text-xs text-gray-500 hover:underline">Cancel</button>
                    </span>
                  ) : (
                    <button
                      aria-label={`Rotate ${t.name}`}
                      title="Replace it with a new token"
                      onClick={() => { setGrace(0); setRotating(t.id) }}
                      className="p-1.5 rounded-lg text-gray-500 hover:bg-gray-100"
                    >
                      <RefreshCw className="w-3.5 h-3.5" />
                    </button>
                  )
                )}
                <button
                  aria-label={`Revoke ${t.name}`}
                  title="Revoke it now, for good"
                  onClick={() => {
                    if (confirm(`Revoke the token "${t.name}"? Anything using it stops working at once.`)) {
                      void act(() => serviceAccountsApi.revokeToken(account.id, t.id), 'Token revoked.')
                    }
                  }}
                  className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </li>
            ))}
          </ul>
        )}
        {!disabled && (
          <form
            className="grid gap-2 sm:grid-cols-[1fr_auto_auto_auto] mt-3"
            onSubmit={e => {
              e.preventDefault()
              void act(async () => {
                setFresh(await serviceAccountsApi.createToken(account.id, {
                  name: tokenName.trim(), scope: tokenScope, expires_in_days: tokenDays,
                }))
                setTokenName('')
              })
            }}
          >
            <input aria-label="Token name" placeholder="Token name, e.g. github-actions" maxLength={100} value={tokenName} onChange={e => setTokenName(e.target.value)} className={inputClass} />
            <select aria-label="Scope" value={tokenScope} onChange={e => setTokenScope(e.target.value as typeof tokenScope)} className={inputClass} title={SCOPES.find(s => s.value === tokenScope)?.hint}>
              {SCOPES.map(s => <option key={s.value} value={s.value}>{s.label}</option>)}
            </select>
            <select aria-label="Expires after" value={tokenDays} onChange={e => setTokenDays(Number(e.target.value))} className={inputClass}>
              {LIFETIMES.map(d => <option key={d} value={d}>{d} days</option>)}
            </select>
            <button type="submit" disabled={!tokenName.trim() || live.length >= 10} className="flex items-center justify-center gap-1.5 px-4 py-2 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">
              <KeyRound className="w-4 h-4" /> New token
            </button>
          </form>
        )}
        <p className="text-xs text-gray-500 mt-1">
          Every token expires (at most a year) and is shown once. At most 10 at a time.
          {live.length > 0 && ' '}
          {live.length > 0 && (
            <button
              className="text-rose-700 hover:underline"
              onClick={() => {
                if (confirm(`Revoke all ${live.length} tokens of ${account.name}? Everything using them stops working at once.`)) {
                  void act(() => serviceAccountsApi.revokeTokens(account.id), 'All tokens revoked.')
                }
              }}
            >
              Revoke all
            </button>
          )}
        </p>
      </section>

      <section aria-label="Status" className="flex flex-wrap gap-2">
        {disabled ? (
          <button
            onClick={() => void act(() => serviceAccountsApi.enable(account.id), 'Enabled. Create a new token: its old ones were revoked.')}
            className="px-4 py-2 rounded-xl text-sm font-semibold bg-gray-100 hover:bg-gray-200 text-gray-700"
          >
            Enable
          </button>
        ) : (
          <button
            onClick={() => {
              if (confirm(`Disable ${account.name}? Every token it has is revoked now; enabling it again brings none back.`)) {
                void act(() => serviceAccountsApi.disable(account.id), 'Disabled. Its tokens were revoked.')
              }
            }}
            className="flex items-center gap-1.5 px-4 py-2 rounded-xl text-sm font-semibold bg-amber-50 hover:bg-amber-100 text-amber-800"
          >
            <ShieldOff className="w-4 h-4" /> Disable
          </button>
        )}
      </section>
    </div>
  )
}

/** Workspace → Service accounts (workspace administrators). */
export default function ServiceAccounts() {
  const [accounts, setAccounts] = useState<ServiceAccountSummary[]>([])
  const [roles, setRoles] = useState<RoleInfo[]>([])
  const [permissionList, setPermissionList] = useState<PermissionInfo[]>([])
  const [projects, setProjects] = useState<{ id: string; name: string }[]>([])
  const [error, setError] = useState('')
  const [creating, setCreating] = useState(false)
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [open, setOpen] = useState<number | null>(null)
  const { run, prompt } = useConfirmed('/service-accounts', 'Service-account changes')

  const load = useCallback(async () => {
    try {
      setAccounts(await serviceAccountsApi.list())
      setError('')
    } catch {
      setError('Could not load service accounts.')
    }
  }, [])

  useEffect(() => {
    void load()
    rolesApi.list().then(setRoles).catch(() => setRoles([]))
    rolesApi.permissions().then(setPermissionList).catch(() => setPermissionList([]))
    projectsApi.list().then(ps => setProjects(ps.map(p => ({ id: p.id, name: p.name })))).catch(() => setProjects([]))
  }, [load])

  const permissions = useMemo(() => new Map(permissionList.map(p => [p.id, p.description])), [permissionList])

  async function act(action: () => Promise<unknown>) {
    setError('')
    try {
      await run(async () => {
        await action()
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  return (
    <div className="max-w-5xl mx-auto px-6 py-8 space-y-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-gray-900 flex items-center gap-2"><Bot className="w-6 h-6 text-brand-600" /> Service accounts</h1>
          <p className="text-sm text-gray-500 mt-1">
            Identities for CI/CD, Terraform, the Kubernetes operator and other automation, instead of a person's token.
            They cannot sign in, never approve changes, and keep working when people leave.
          </p>
        </div>
        {!creating && (
          <button onClick={() => setCreating(true)} disabled={accounts.length >= 500} className="flex items-center gap-2 px-4 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl shrink-0">
            <Plus className="w-4 h-4" /> New service account
          </button>
        )}
      </div>

      {prompt}
      <div aria-live="polite">{error && <p role="alert" className="text-sm text-red-700">{error}</p>}</div>

      {creating && (
        <form
          className="space-y-3 p-5 rounded-2xl border border-gray-100 bg-white shadow-premium"
          onSubmit={e => {
            e.preventDefault()
            void act(async () => {
              const made = await serviceAccountsApi.create({ name: name.trim(), description })
              setCreating(false)
              setName('')
              setDescription('')
              setOpen(made.id)
            })
          }}
        >
          <div className="grid gap-3 md:grid-cols-2">
            <div>
              <label htmlFor="sa-name" className="block text-xs font-medium text-gray-700 mb-1">Name</label>
              <input id="sa-name" maxLength={64} value={name} onChange={e => setName(e.target.value)} placeholder="e.g. deploy-pipeline" className={inputClass} />
            </div>
            <div>
              <label htmlFor="sa-description" className="block text-xs font-medium text-gray-700 mb-1">Description</label>
              <input id="sa-description" maxLength={500} value={description} onChange={e => setDescription(e.target.value)} placeholder="What it is for and who owns it" className={inputClass} />
            </div>
          </div>
          <div className="flex gap-2">
            <button type="submit" disabled={!name.trim()} className="px-5 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">Create</button>
            <button type="button" onClick={() => setCreating(false)} className="px-4 py-2.5 text-sm font-semibold text-gray-600 hover:bg-gray-100 rounded-xl">Cancel</button>
          </div>
        </form>
      )}

      {accounts.length === 0 && !error && !creating && (
        <p className="text-sm text-gray-500">No service accounts yet.</p>
      )}

      <ul className="space-y-3">
        {accounts.map(a => (
          <li key={a.id} className="p-5 rounded-2xl border border-gray-100 bg-white shadow-premium">
            <div className="flex items-start gap-3">
              <button className="flex-1 min-w-0 text-left" onClick={() => setOpen(open === a.id ? null : a.id)} aria-expanded={open === a.id}>
                <p className="font-semibold text-gray-900 flex flex-wrap items-center gap-2">
                  {a.name}
                  <span className={`text-[11px] font-semibold rounded-full px-2 py-0.5 ${a.status === 'active' ? 'bg-emerald-50 text-emerald-700' : 'bg-gray-100 text-gray-600'}`}>
                    {a.status === 'active' ? 'Active' : 'Disabled'}
                  </span>
                </p>
                {a.description && <p className="text-sm text-gray-500">{a.description}</p>}
                <p className="text-xs text-gray-500 mt-1">
                  {a.projects} project{a.projects === 1 ? '' : 's'} · {a.tokens} token{a.tokens === 1 ? '' : 's'}
                  {' · '}{lastUsed(a.last_used_at)}
                  {a.next_expiry && ` · next expiry ${formatWhen(a.next_expiry)}`}
                </p>
              </button>
              <div className="flex items-center gap-1 shrink-0">
                {open === a.id && (
                  <button aria-label="Close" onClick={() => setOpen(null)} className="p-1.5 rounded-lg text-gray-500 hover:bg-gray-100"><X className="w-3.5 h-3.5" /></button>
                )}
                <button
                  aria-label={`Delete ${a.name}`}
                  title="Delete it with its tokens and access"
                  onClick={() => {
                    if (confirm(`Delete the service account "${a.name}"? Its tokens stop working at once.`)) {
                      void act(() => serviceAccountsApi.remove(a.id))
                    }
                  }}
                  className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </div>
            </div>
            {open === a.id && (
              <AccountPanel id={a.id} roles={roles} permissions={permissions} projects={projects} onChanged={load} />
            )}
          </li>
        ))}
      </ul>
    </div>
  )
}
