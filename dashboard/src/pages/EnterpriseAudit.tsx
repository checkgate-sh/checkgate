import { useCallback, useEffect, useMemo, useState } from 'react'
import { Download, Filter, RotateCcw, ShieldCheck } from 'lucide-react'
import {
  auditLogApi,
  errorCode,
  type AuditEvent,
  type AuditFilters,
  type AuditSettings,
} from '../api'
import Drawer from '../components/Drawer'
import { useAuth } from '../context/AuthContext'
import { useProject } from '../context/ProjectContext'
import { can, P } from '../permissions'
import { inputClass, useConfirmed } from './SsoAdmin'

// ---------------------------------------------------------------------------
// Plain-language labels
// ---------------------------------------------------------------------------

export const CATEGORY_LABELS: Record<string, string> = {
  authentication: 'Sign-in and sessions',
  administrators: 'Accounts and administrators',
  identity: 'Single sign-on and groups',
  access: 'Roles and access',
  credentials: 'Tokens and keys',
  projects: 'Projects and environments',
  flags: 'Flags and changes',
  integrations: 'Webhooks and chat alerts',
  audit: 'Audit log',
  other: 'Other',
}

const SPECIAL: Record<string, string> = {
  'auth.login': 'Signed in',
  'auth.logout': 'Signed out',
  'auth.setup': 'Completed first-run setup',
  'auth.reauthenticate': 'Confirmed their identity again',
  'auth.sso.login': 'Signed in with single sign-on',
  'auth.sso.link': 'Linked a sign-in provider',
  'auth.sso.unlink': 'Unlinked a sign-in provider',
  'auth.sso.provision': 'Account created at first sign-in',
  'auth.sso.group_sync': 'Groups updated at sign-in',
  'auth.sso.invite.redeem': 'Used a sign-in invite',
  'auth.sso.recovery_override': 'Recovery sign-in allowed by the operator',
  'auth.session.revoke': 'Ended one of their sessions',
  'auth.sessions.revoke_all': 'Signed out everywhere',
  'auth.password.change': 'Changed their password',
  'admin.user.emergency_access': 'Emergency access changed',
  'admin.user.role.update': 'Workspace role changed',
  'admin.user.sessions.revoke': "Ended someone's sessions",
  'admin.user.token.revoke': "Revoked someone's tokens",
  'admin.user.external_groups.clear': 'Removed provider group memberships',
  'admin.admin_grant.bootstrap': 'Administrator added by the single administrator (operator allowed)',
  'admin.idp.test': 'Tested a sign-in provider connection',
  'admin.idp.test_sign_in': 'Tried a test sign-in',
  'env.policy.update': 'Approval or protection setting changed',
  'env.default': 'Default environment changed',
  'audit.export': 'Exported the audit log',
  'audit.retention.update': 'Changed how long audit events are kept',
  'audit.retention.purge': 'Old audit events deleted',
  'integration.test': 'Sent a test chat message',
}

const VERBS: Record<string, string> = {
  create: 'created', update: 'changed', delete: 'deleted', revoke: 'revoked', rotate: 'rotated',
  add: 'added', remove: 'removed', set: 'given', disable: 'disabled', enable: 'reactivated',
  approve: 'approved', reject: 'rejected', cancel: 'cancelled', request: 'requested',
  promote: 'promoted', archive: 'archived', unarchive: 'restored', rename: 'renamed',
}

const NOUNS: Record<string, string> = {
  user: 'Account', idp: 'Sign-in provider', sso: 'Single sign-on', role: 'Role', group: 'Group',
  member: 'member', grant: 'access', group_mapping: 'Group mapping', provisioning: 'Provisioning settings',
  service_account: 'Service account', token: 'token', admin_grant: 'Administrator grant',
  sso_recovery: 'Sign-in recovery', invite: 'Sign-in invite', policy: 'Sign-in policy',
  project: 'Project', group_grant: 'Group access', env: 'Environment', sdk_key: 'SDK key',
  flag: 'Flag', segment: 'Segment', experiment: 'Experiment', schedule: 'Scheduled change',
  change_request: 'Change request', webhook: 'Webhook', integration: 'Chat alert',
}

/** What happened, in words an administrator reads (never the raw code). */
export function actionLabel(action: string): string {
  if (SPECIAL[action]) return SPECIAL[action]
  const parts = action.split('.').filter(p => p !== 'admin' && p !== 'auth')
  const verb = parts.pop() ?? ''
  const nouns = parts.map(p => NOUNS[p] ?? p.replace(/_/g, ' '))
  const subject = nouns.join(' ').replace(/^(\w)/, c => c.toUpperCase())
  return `${subject || 'Action'} ${VERBS[verb] ?? verb.replace(/_/g, ' ')}`.trim()
}

const OUTCOME: Record<string, { label: string; cls: string }> = {
  success: { label: 'Done', cls: 'bg-emerald-50 text-emerald-700 ring-emerald-100' },
  failure: { label: 'Failed', cls: 'bg-amber-50 text-amber-700 ring-amber-100' },
  denied: { label: 'Refused', cls: 'bg-rose-50 text-rose-700 ring-rose-100' },
}

const ACTOR_KIND: Record<string, string> = {
  user: 'Person',
  service: 'Service account',
  sdk_key: 'SDK key',
  system: 'Checkgate',
  anonymous: 'Not signed in',
}

const METHOD: Record<string, string> = {
  session: 'dashboard',
  pat: 'personal token',
  service_token: 'service token',
  password: 'password',
  setup: 'first-run setup',
  oidc: 'single sign-on',
  break_glass: 'emergency access',
  sdk_key: 'SDK key',
  system: 'automatic',
}

/** Who acted, with the name they had then and, if it changed, now. */
export function actorText(e: AuditEvent): string {
  const kind = ACTOR_KIND[e.actor.type] ?? e.actor.type
  if (e.actor.type === 'system') return e.actor.display ? `Checkgate (${e.actor.display})` : 'Checkgate'
  const name = e.actor.display ?? (e.actor.id !== null ? `#${e.actor.id}` : kind)
  if (e.actor.deleted) return `${name} (deleted)`
  if (e.actor.current && e.actor.current !== e.actor.display) return `${name} (now ${e.actor.current})`
  return name
}

/** The top-level fields that differ between `before` and `after`. */
export function changedFields(before: unknown, after: unknown): string[] {
  if (!before || !after || typeof before !== 'object' || typeof after !== 'object') return []
  const b = before as Record<string, unknown>
  const a = after as Record<string, unknown>
  return [...new Set([...Object.keys(b), ...Object.keys(a)])]
    .filter(k => JSON.stringify(b[k]) !== JSON.stringify(a[k]))
    .sort()
}

/** A permission or validation error, in plain words. */
export function auditErrorText(err: unknown): string {
  switch (errorCode(err)) {
    case 'project_required':
      return 'Only workspace administrators see events of the whole workspace. Choose a project to see its events.'
    case 'forbidden':
      return "You don't have permission to read this project's audit log. Ask a project administrator for a role that includes it."
    case 'query_timeout':
      return 'That search took too long. Choose a shorter date range or add a filter.'
    case 'export_too_large':
      return 'That export is too large. Choose a shorter date range or add a filter.'
    case 'range_too_long':
    case 'range_required':
    case 'invalid_date':
    case 'invalid_filter':
    case 'invalid_retention':
    case 'operator_managed':
    case 'export_busy':
      return err instanceof Error ? err.message : 'That did not work.'
    default:
      return err instanceof Error && err.message ? err.message : 'Could not load the audit log.'
  }
}

function formatTime(iso: string): string {
  const d = new Date(iso)
  return d.toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', second: '2-digit' })
}

/** `datetime-local` value ↔ ISO 8601. */
function toIso(local: string): string | undefined {
  if (!local) return undefined
  const d = new Date(local)
  return Number.isNaN(d.getTime()) ? undefined : d.toISOString()
}

function localInput(d: Date): string {
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`
}

function retentionText(s: AuditSettings): string {
  const kept = s.retention_days === null ? 'kept forever' : `kept for ${s.retention_days} days`
  if (s.source === 'operator') return `Events are ${kept}. The server operator sets this (it cannot be changed here).`
  return `Events are ${kept}.`
}

// ---------------------------------------------------------------------------
// Event details
// ---------------------------------------------------------------------------

function Json({ value }: { value: unknown }) {
  return (
    <pre className="text-[11px] leading-relaxed bg-gray-50 border border-gray-100 rounded-lg p-3 overflow-x-auto whitespace-pre-wrap break-all">
      {JSON.stringify(value, null, 2)}
    </pre>
  )
}

export function EventDetails({ event }: { event: AuditEvent }) {
  const d = (event.details ?? {}) as Record<string, unknown>
  const hasDiff = 'before' in d || 'after' in d
  const changed = changedFields(d.before, d.after)
  const rest = Object.fromEntries(Object.entries(d).filter(([k]) => k !== 'before' && k !== 'after'))
  return (
    <div className="flex-1 min-h-0 overflow-y-auto p-6 space-y-5 text-sm">
      <dl className="grid grid-cols-[8rem_1fr] gap-x-4 gap-y-2">
        <dt className="text-gray-500">When</dt><dd>{formatTime(event.occurred_at)}</dd>
        <dt className="text-gray-500">Result</dt><dd>{OUTCOME[event.outcome]?.label ?? event.outcome}</dd>
        <dt className="text-gray-500">Who</dt>
        <dd>
          {actorText(event)}
          <span className="text-gray-500"> · {ACTOR_KIND[event.actor.type] ?? event.actor.type}</span>
          {event.actor.auth_method && <span className="text-gray-500"> · {METHOD[event.actor.auth_method] ?? event.actor.auth_method}</span>}
        </dd>
        {event.client ? (
          <>
            <dt className="text-gray-500">From</dt>
            <dd className="break-all">{[event.client.ip, event.client.user_agent].filter(Boolean).join(' · ') || 'Not recorded'}</dd>
          </>
        ) : (
          <>
            <dt className="text-gray-500">From</dt>
            <dd className="text-gray-500">Only workspace administrators see where other people acted from.</dd>
          </>
        )}
        <dt className="text-gray-500">What</dt>
        <dd>{[event.target.type?.replace(/_/g, ' '), event.target.id].filter(Boolean).join(' ') || '—'}</dd>
        {event.project && (<><dt className="text-gray-500">Project</dt><dd>{event.project.name ?? 'Deleted project'}{event.environment ? ` · ${event.environment.name ?? 'deleted environment'}` : ''}</dd></>)}
        <dt className="text-gray-500">Event</dt><dd className="text-gray-500">#{event.id}</dd>
      </dl>
      {d.truncated === true && (
        <p className="text-xs text-amber-700 bg-amber-50 rounded-lg p-3">
          This change was too large to keep in full here. The flag's history still has it.
        </p>
      )}
      {hasDiff && (
        <section aria-label="Before and after">
          <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Before and after</h3>
          {changed.length > 0 && (
            <p className="mb-2 flex flex-wrap gap-1" aria-label="Changed fields">
              {changed.map(k => <span key={k} className="px-1.5 py-0.5 bg-blue-50 text-blue-700 rounded text-[11px] font-mono">{k}</span>)}
            </p>
          )}
          <div className="grid gap-3 md:grid-cols-2">
            <div><p className="text-xs text-gray-500 mb-1">Before</p><Json value={d.before ?? null} /></div>
            <div><p className="text-xs text-gray-500 mb-1">After</p><Json value={d.after ?? null} /></div>
          </div>
        </section>
      )}
      {Object.keys(rest).length > 0 && (
        <section aria-label="Details">
          <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Details</h3>
          <Json value={rest} />
        </section>
      )}
    </div>
  )
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

const RETENTION_CHOICES = [30, 90, 180, 365, 730, 1825]

function Retention({ settings, onSaved }: { settings: AuditSettings; onSaved: (s: AuditSettings) => void }) {
  const [value, setValue] = useState<string>(settings.retention_days === null ? 'forever' : String(settings.retention_days))
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const { run, prompt } = useConfirmed('/audit-log', 'How long audit events are kept')
  const choices = useMemo(() => {
    const set = new Set(RETENTION_CHOICES)
    if (settings.retention_days !== null) set.add(settings.retention_days)
    return [...set].sort((a, b) => a - b)
  }, [settings.retention_days])

  async function save() {
    setError('')
    setNotice('')
    try {
      await run(async () => {
        const next = await auditLogApi.setRetention(value === 'forever' ? null : Number(value))
        onSaved(next)
        setNotice('Saved.')
      })
    } catch (err) {
      setError(auditErrorText(err))
    }
  }

  return (
    <section aria-label="Retention" className="p-4 rounded-xl border border-gray-100 bg-white space-y-2">
      {prompt}
      <h2 className="text-sm font-semibold text-gray-900">How long events are kept</h2>
      <p className="text-sm text-gray-600">{retentionText(settings)}{settings.last_purge_at ? ` Old events were last deleted ${formatTime(settings.last_purge_at)}.` : ''}</p>
      {settings.editable && (
        <div className="flex flex-wrap items-center gap-2">
          <label className="text-sm text-gray-600" htmlFor="retention">Keep events</label>
          <select id="retention" value={value} onChange={e => setValue(e.target.value)} className="border border-gray-200 rounded-lg px-2 py-1.5 text-sm">
            {choices.map(d => <option key={d} value={d}>{d} days</option>)}
            <option value="forever">Forever</option>
          </select>
          <button onClick={() => void save()} className="px-3 py-1.5 bg-brand-600 hover:bg-brand-700 text-white text-sm font-semibold rounded-lg">Save</button>
          <p className="w-full text-xs text-gray-500">
            At least {settings.min_days} days. Older events are deleted for good about once an hour; keep backups or an export if you need them longer.
          </p>
        </div>
      )}
      <div aria-live="polite">
        {error && <p role="alert" className="text-sm text-red-700">{error}</p>}
        {notice && <p role="status" className="text-sm text-emerald-700">{notice}</p>}
      </div>
    </section>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

interface Draft {
  q: string
  category: string
  outcome: string
  actorType: string
  from: string
  to: string
}

const EMPTY: Draft = { q: '', category: '', outcome: '', actorType: '', from: '', to: '' }

export default function EnterpriseAudit() {
  const { session } = useAuth()
  const { activeProject } = useProject()
  const isAdmin = session?.user.role === 'admin'
  const canProject = can(session?.user.role, activeProject, P.auditRead)
  const [scope, setScope] = useState<'workspace' | 'project'>(isAdmin ? 'workspace' : 'project')
  const [settings, setSettings] = useState<AuditSettings | null>(null)
  const [draft, setDraft] = useState<Draft>(EMPTY)
  const [applied, setApplied] = useState<Draft>(EMPTY)
  const [events, setEvents] = useState<AuditEvent[]>([])
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined])
  const [next, setNext] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')
  const [open, setOpen] = useState<AuditEvent | null>(null)
  const [exportFormat, setExportFormat] = useState<'csv' | 'ndjson'>('csv')
  const [exporting, setExporting] = useState(false)
  const [exportNote, setExportNote] = useState('')

  const projectId = scope === 'project' ? activeProject?.id : undefined
  const filters: AuditFilters = useMemo(() => ({
    projectId,
    q: applied.q,
    category: applied.category,
    outcome: applied.outcome,
    actorType: applied.actorType,
    from: toIso(applied.from),
    to: toIso(applied.to),
  }), [projectId, applied])

  useEffect(() => {
    auditLogApi.settings().then(setSettings).catch(() => setSettings(null))
  }, [])

  const load = useCallback(async (cursor?: string) => {
    if (scope === 'project' && !activeProject) return
    if (!isAdmin && !canProject) return
    setLoading(true)
    setError('')
    try {
      const page = await auditLogApi.search(filters, cursor)
      setEvents(page.events)
      setNext(page.next_cursor)
    } catch (err) {
      setEvents([])
      setNext(null)
      setError(auditErrorText(err))
    } finally {
      setLoading(false)
    }
  }, [filters, scope, activeProject, isAdmin, canProject])

  useEffect(() => {
    setCursors([undefined])
    void load(undefined)
  }, [load])

  async function openEvent(e: AuditEvent) {
    setOpen(e)
    if (!e.has_details) return
    try {
      setOpen(await auditLogApi.get(e.id, projectId))
    } catch (err) {
      setError(auditErrorText(err))
    }
  }

  async function download() {
    setExportNote('')
    const from = toIso(applied.from) ?? new Date(Date.now() - 7 * 86_400_000).toISOString()
    setExporting(true)
    try {
      const { name, blob } = await auditLogApi.export({ ...filters, from }, exportFormat)
      const url = URL.createObjectURL(blob)
      const a = document.createElement('a')
      a.href = url
      a.download = name
      a.click()
      // Some browsers start the download after the click returns.
      window.setTimeout(() => URL.revokeObjectURL(url), 60_000)
      setExportNote(`Downloaded ${name}.`)
    } catch (err) {
      setExportNote(auditErrorText(err))
    } finally {
      setExporting(false)
    }
  }

  const page = cursors.length
  const categories = settings?.categories ?? []

  if (!isAdmin && !canProject) {
    return (
      <div className="max-w-5xl mx-auto px-6 py-8">
        <h1 className="text-2xl font-bold text-gray-900 flex items-center gap-2"><ShieldCheck className="w-6 h-6 text-brand-600" /> Audit log</h1>
        <p role="alert" className="mt-4 text-sm text-gray-600">
          You don't have permission to read the audit log of {activeProject?.name ?? 'this project'}. Ask a project administrator for a role that includes it.
        </p>
      </div>
    )
  }

  return (
    <div className="max-w-6xl mx-auto px-4 sm:px-6 py-8 space-y-5">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-gray-900 flex items-center gap-2"><ShieldCheck className="w-6 h-6 text-brand-600" /> Audit log</h1>
          <p className="text-sm text-gray-500 mt-1 max-w-2xl">
            Who changed what, and when: sign-ins, accounts, access, tokens, single sign-on, flags and their approvals.
            Each flag's own history stays under Flag history.
          </p>
        </div>
        {isAdmin && (
          <div role="radiogroup" aria-label="Which events" className="flex gap-1 bg-gray-100 rounded-xl p-1">
            {(['workspace', 'project'] as const).map(s => (
              <button
                key={s}
                role="radio"
                aria-checked={scope === s}
                onClick={() => setScope(s)}
                disabled={s === 'project' && !activeProject}
                className={`px-3 py-1.5 rounded-lg text-sm font-semibold ${scope === s ? 'bg-white shadow text-gray-900' : 'text-gray-600'}`}
              >
                {s === 'workspace' ? 'Whole workspace' : `Project: ${activeProject?.name ?? '—'}`}
              </button>
            ))}
          </div>
        )}
      </div>
      {!isAdmin && (
        <p className="text-sm text-gray-600">Events of {activeProject?.name}. Workspace administrators also see sign-ins and account changes.</p>
      )}

      {settings && isAdmin && <Retention settings={settings} onSaved={setSettings} />}

      <form
        aria-label="Filters"
        className="grid gap-2 sm:grid-cols-2 lg:grid-cols-6 items-end"
        onSubmit={e => { e.preventDefault(); setApplied(draft) }}
      >
        <label className="lg:col-span-2 text-xs text-gray-500">Search
          <input className={inputClass} value={draft.q} maxLength={100} placeholder="Action, flag key, person…" onChange={e => setDraft({ ...draft, q: e.target.value })} />
        </label>
        <label className="text-xs text-gray-500">Category
          <select className={inputClass} value={draft.category} onChange={e => setDraft({ ...draft, category: e.target.value })}>
            <option value="">All</option>
            {categories.map(c => <option key={c.id} value={c.id}>{CATEGORY_LABELS[c.id] ?? c.id}</option>)}
          </select>
        </label>
        <label className="text-xs text-gray-500">Result
          <select className={inputClass} value={draft.outcome} onChange={e => setDraft({ ...draft, outcome: e.target.value })}>
            <option value="">All</option>
            <option value="success">Done</option>
            <option value="failure">Failed</option>
            <option value="denied">Refused</option>
          </select>
        </label>
        <label className="text-xs text-gray-500">Who
          <select className={inputClass} value={draft.actorType} onChange={e => setDraft({ ...draft, actorType: e.target.value })}>
            <option value="">Anyone</option>
            {Object.entries(ACTOR_KIND).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
          </select>
        </label>
        <div className="flex gap-2">
          <button type="submit" className="flex-1 flex items-center justify-center gap-1.5 px-3 py-2.5 bg-brand-600 hover:bg-brand-700 text-white text-sm font-semibold rounded-xl"><Filter className="w-4 h-4" /> Apply</button>
          <button type="button" aria-label="Clear filters" title="Clear filters" onClick={() => { setDraft(EMPTY); setApplied(EMPTY) }} className="px-3 py-2.5 rounded-xl border border-gray-200 text-gray-600 hover:bg-gray-50"><RotateCcw className="w-4 h-4" /></button>
        </div>
        <label className="text-xs text-gray-500">From
          <input type="datetime-local" className={inputClass} value={draft.from} onChange={e => setDraft({ ...draft, from: e.target.value })} />
        </label>
        <label className="text-xs text-gray-500">To
          <input type="datetime-local" className={inputClass} value={draft.to} onChange={e => setDraft({ ...draft, to: e.target.value })} />
        </label>
        <div className="lg:col-span-4 flex flex-wrap items-center gap-2 justify-end">
          <button type="button" className="text-xs text-gray-600 underline" onClick={() => setDraft({ ...draft, from: localInput(new Date(Date.now() - 86_400_000)), to: '' })}>Last 24 hours</button>
          <button type="button" className="text-xs text-gray-600 underline" onClick={() => setDraft({ ...draft, from: localInput(new Date(Date.now() - 7 * 86_400_000)), to: '' })}>Last 7 days</button>
          <select aria-label="Export format" value={exportFormat} onChange={e => setExportFormat(e.target.value as 'csv' | 'ndjson')} className="border border-gray-200 rounded-lg px-2 py-2 text-sm">
            <option value="csv">CSV (spreadsheet)</option>
            <option value="ndjson">JSON Lines (SIEM)</option>
          </select>
          <button type="button" onClick={() => void download()} disabled={exporting} className="flex items-center gap-1.5 px-3 py-2 rounded-xl border border-gray-200 text-sm font-semibold text-gray-700 hover:bg-gray-50 disabled:opacity-50">
            <Download className="w-4 h-4" /> {exporting ? 'Exporting…' : 'Export'}
          </button>
        </div>
      </form>
      {draft.q.trim() && !draft.from && (
        <p className="text-xs text-amber-700">Text search reads every event in the range: on a large log, choose a start date (for example the last 24 hours) to keep it fast.</p>
      )}
      <p className="text-xs text-gray-500">
        Exports use these filters and cover at most {settings?.export_max_days ?? 31} days (the last 7 days if no start is chosen).
      </p>
      <div aria-live="polite">
        {exportNote && <p role="status" className="text-sm text-gray-700">{exportNote}</p>}
        {error && <p role="alert" className="text-sm text-red-700">{error}</p>}
      </div>

      <div className="overflow-x-auto rounded-xl border border-gray-100 bg-white">
        <table className="w-full text-sm">
          <thead className="text-left text-xs uppercase tracking-wide text-gray-400 bg-gray-50">
            <tr>
              <th className="px-4 py-2 font-semibold">When</th>
              <th className="px-4 py-2 font-semibold">What happened</th>
              <th className="px-4 py-2 font-semibold">Who</th>
              <th className="px-4 py-2 font-semibold hidden md:table-cell">Affected</th>
              <th className="px-4 py-2 font-semibold">Result</th>
            </tr>
          </thead>
          <tbody>
            {events.map(e => (
              <tr key={e.id} className="border-t border-gray-50 hover:bg-gray-50 cursor-pointer" onClick={() => void openEvent(e)}>
                <td className="px-4 py-2 whitespace-nowrap text-gray-600">{formatTime(e.occurred_at)}</td>
                <td className="px-4 py-2">
                  <button className="text-left font-medium text-gray-900 hover:underline" onClick={ev => { ev.stopPropagation(); void openEvent(e) }}>{actionLabel(e.action)}</button>
                  <p className="text-[11px] text-gray-400">{CATEGORY_LABELS[e.category] ?? e.category}</p>
                </td>
                <td className="px-4 py-2 text-gray-700 break-all">{actorText(e)}<p className="text-[11px] text-gray-400">{ACTOR_KIND[e.actor.type] ?? e.actor.type}</p></td>
                <td className="px-4 py-2 text-gray-600 hidden md:table-cell break-all">
                  {[e.target.type?.replace(/_/g, ' '), e.target.id].filter(Boolean).join(' ')}
                  {e.project && <p className="text-[11px] text-gray-400">{e.project.name ?? 'Deleted project'}{e.environment ? ` · ${e.environment.name ?? 'deleted environment'}` : ''}</p>}
                </td>
                <td className="px-4 py-2"><span className={`inline-flex px-2 py-0.5 rounded text-[11px] font-semibold ring-1 ${OUTCOME[e.outcome]?.cls ?? ''}`}>{OUTCOME[e.outcome]?.label ?? e.outcome}</span></td>
              </tr>
            ))}
            {!loading && events.length === 0 && !error && (
              <tr><td colSpan={5} className="px-4 py-8 text-center text-gray-500">No events match these filters.</td></tr>
            )}
            {loading && (
              <tr><td colSpan={5} className="px-4 py-8 text-center text-gray-500">Loading…</td></tr>
            )}
          </tbody>
        </table>
      </div>
      <nav aria-label="Pages" className="flex items-center justify-between">
        <button
          disabled={page <= 1 || loading}
          onClick={() => { const prev = cursors.slice(0, -1); setCursors(prev); void load(prev[prev.length - 1]) }}
          className="px-3 py-1.5 rounded-lg border border-gray-200 text-sm disabled:opacity-40"
        >Newer</button>
        <span className="text-xs text-gray-500">Page {page}</span>
        <button
          disabled={!next || loading}
          onClick={() => { if (next) { setCursors([...cursors, next]); void load(next) } }}
          className="px-3 py-1.5 rounded-lg border border-gray-200 text-sm disabled:opacity-40"
        >Older</button>
      </nav>

      <Drawer open={open !== null} title={open ? actionLabel(open.action) : ''} subtitle={open ? formatTime(open.occurred_at) : undefined} onClose={() => setOpen(null)}>
        {open && <EventDetails event={open} />}
      </Drawer>
    </div>
  )
}
