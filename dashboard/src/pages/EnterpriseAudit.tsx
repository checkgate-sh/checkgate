import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { Archive, Download, Filter, RotateCcw, ScrollText, X } from 'lucide-react'
import {
  auditLogApi,
  errorCode,
  type AuditEvent,
  type AuditFilters,
  type AuditSettings,
} from '../api'
import Drawer from '../components/Drawer'
import { useConfirmed } from '../components/Reauth'
import { invalidatePendingApprovals } from '../hooks/usePendingApprovals'
import {
  Badge,
  Button,
  DescriptionList,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  Notice,
  PageHeader,
  SectionCard,
  Table,
  Tabs,
  TabPanel,
  Td,
  Th,
  Timestamp,
  inputClass,
  labelClass,
  selectClass,
  useConfirm,
  useToast,
  type Tone,
} from '../components/ui'
import { useAuth } from '../context/AuthContext'
import { useProject } from '../context/ProjectContext'
import { can, P } from '../permissions'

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
  'audit.search': 'Tried to read the audit log',
  'audit.retention.update': 'Changed how long audit events are kept',
  'audit.retention.purge': 'Old audit events deleted',
  'integration.test': 'Sent a test chat message',
  'project.group_grant.set': 'Group given access to a project',
  'project.group_grant.remove': "Group's project access removed",
  'admin.admin_grant.request': 'Second-administrator approval requested',
  'admin.admin_grant.approve': 'Second-administrator request approved',
  'admin.admin_grant.reject': 'Second-administrator request rejected or withdrawn',
}

const VERBS: Record<string, string> = {
  create: 'created', update: 'changed', delete: 'deleted', revoke: 'revoked', rotate: 'rotated',
  add: 'added', remove: 'removed', set: 'given', disable: 'disabled', enable: 'reactivated',
  approve: 'approved', reject: 'rejected', cancel: 'canceled', request: 'requested',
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

const TARGET: Record<string, string> = {
  user: 'Account', group: 'Group', service_account: 'Service account', flag: 'Flag', segment: 'Segment',
  experiment: 'Experiment', environment: 'Environment', env: 'Environment', project: 'Project', sdk_key: 'SDK key',
  token: 'Token', role: 'Role', idp: 'Sign-in provider', identity_provider: 'Sign-in provider', webhook: 'Webhook',
  integration: 'Chat alert', workspace: 'Workspace', change_request: 'Change request', schedule: 'Scheduled change',
  scheduled_change: 'Scheduled change', page: 'Audit log',
}

/** What an event affected, in words: "Flag checkout_v2", "Account #12", "Workspace". */
export function targetText(target: { type: string | null; id: string | null }): string {
  if (!target.type) return target.id ?? '—'
  const noun = TARGET[target.type] ?? target.type.replace(/_/g, ' ').replace(/^(\w)/, c => c.toUpperCase())
  if (!target.id) return noun
  return /^\d+$/.test(target.id) ? `${noun} #${target.id}` : `${noun} ${target.id}`
}

/** What happened, in words an administrator reads (never the raw code). */
export function actionLabel(action: string): string {
  if (SPECIAL[action]) return SPECIAL[action]
  const parts = action.split('.').filter(p => p !== 'admin' && p !== 'auth')
  const verb = parts.pop() ?? ''
  // Sentence case: only the first word capitalised (acronyms such as SDK kept).
  const nouns = parts.map((p, i) => {
    const n = NOUNS[p] ?? p.replace(/_/g, ' ')
    return i === 0 || /^[A-Z]{2,}/.test(n) ? n : n.charAt(0).toLowerCase() + n.slice(1)
  })
  const subject = nouns.join(' ').replace(/^(\w)/, c => c.toUpperCase())
  return `${subject || 'Action'} ${VERBS[verb] ?? verb.replace(/_/g, ' ')}`.trim()
}

const OUTCOME: Record<string, { label: string; tone: Tone }> = {
  success: { label: 'Done', tone: 'success' },
  failure: { label: 'Failed', tone: 'warning' },
  denied: { label: 'Refused', tone: 'danger' },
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
    case 'approver_required':
      return 'Another workspace administrator must approve a shorter period, and there is none. With a single administrator, the server operator sets it (CHECKGATE_AUDIT_RETENTION_DAYS).'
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

/** "90 days", "1 year", "10 years", "forever". */
export function periodText(days: number | null): string {
  if (days === null) return 'forever'
  if (days % 365 === 0) return days === 365 ? '1 year' : `${days / 365} years`
  return `${days} days`
}

function retentionSummary(s: AuditSettings): string {
  const kept = s.retention_days === null ? 'kept forever' : `kept for ${periodText(s.retention_days)}`
  if (s.source === 'operator') return `Events are ${kept}. The server operator sets this (CHECKGATE_AUDIT_RETENTION_DAYS), so it cannot be changed here.`
  return `Events are ${kept}.`
}

/**
 * The periods offered, within the server's bounds (`min_days`–`max_days`,
 * 30–3650 since M6), plus the current one if it is not a preset.
 */
export function retentionChoices(s: Pick<AuditSettings, 'min_days' | 'max_days' | 'retention_days'>): number[] {
  const presets = [30, 90, 180, 365, 730, 1095, 1825, 3650]
  const set = new Set(presets.filter(d => d >= s.min_days && d <= s.max_days))
  if (s.retention_days !== null) set.add(s.retention_days)
  return [...set].sort((a, b) => a - b)
}

// ---------------------------------------------------------------------------
// Event details
// ---------------------------------------------------------------------------

function Json({ value }: { value: unknown }) {
  return (
    <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded-lg border border-gray-200 bg-white p-3 font-mono text-xs leading-relaxed text-gray-800">
      {JSON.stringify(value, null, 2)}
    </pre>
  )
}

export function EventDetails({ event }: { event: AuditEvent }) {
  const d = (event.details ?? {}) as Record<string, unknown>
  const hasDiff = 'before' in d || 'after' in d
  const changed = changedFields(d.before, d.after)
  const rest = Object.fromEntries(Object.entries(d).filter(([k]) => k !== 'before' && k !== 'after'))
  const outcome = OUTCOME[event.outcome]
  return (
    <div className="min-h-0 flex-1 space-y-5 overflow-y-auto p-5 text-sm sm:p-6">
      <DescriptionList
        items={[
          { term: 'When', detail: <Timestamp value={event.occurred_at} seconds /> },
          { term: 'Result', detail: outcome ? <Badge tone={outcome.tone}>{outcome.label}</Badge> : event.outcome },
          {
            term: 'Who',
            detail: (
              <>
                {actorText(event)}
                <span className="text-gray-600"> · {ACTOR_KIND[event.actor.type] ?? event.actor.type}</span>
                {event.actor.auth_method && <span className="text-gray-600"> · {METHOD[event.actor.auth_method] ?? event.actor.auth_method}</span>}
              </>
            ),
          },
          {
            term: 'From',
            detail: event.client ? (
              <span className="break-all">{[event.client.ip, event.client.user_agent].filter(Boolean).join(' · ') || 'Not recorded'}</span>
            ) : (
              <span className="text-gray-600">Only workspace administrators see where other people acted from.</span>
            ),
          },
          { term: 'What', detail: targetText(event.target) },
          ...(event.project
            ? [{ term: 'Project', detail: `${event.project.name ?? 'Deleted project'}${event.environment ? ` · ${event.environment.name ?? 'deleted environment'}` : ''}` }]
            : []),
          { term: 'Event', detail: <span className="text-gray-600">#{event.id}</span> },
        ]}
      />
      {d.truncated === true && (
        <Notice tone="warning">This change was too large to keep in full here. The flag's history still has it.</Notice>
      )}
      {hasDiff && (
        <section aria-labelledby="audit-diff-title">
          <h3 id="audit-diff-title" className="mb-2 text-sm font-semibold text-gray-900">Before and after</h3>
          {changed.length > 0 && (
            <p className="mb-2 flex flex-wrap items-center gap-1 text-sm text-gray-700">
              <span>Changed:</span>
              {changed.map(k => <code key={k} className="rounded bg-brand-50 px-1.5 py-0.5 font-mono text-xs text-brand-900">{k}</code>)}
            </p>
          )}
          <div className="grid gap-3 md:grid-cols-2">
            <div><p className="mb-1 text-xs font-medium text-gray-700">Before</p><Json value={d.before ?? null} /></div>
            <div><p className="mb-1 text-xs font-medium text-gray-700">After</p><Json value={d.after ?? null} /></div>
          </div>
        </section>
      )}
      {Object.keys(rest).length > 0 && (
        <section aria-labelledby="audit-details-title">
          <h3 id="audit-details-title" className="mb-2 text-sm font-semibold text-gray-900">Details</h3>
          <Json value={rest} />
        </section>
      )}
    </div>
  )
}

// ---------------------------------------------------------------------------
// Retention
// ---------------------------------------------------------------------------

function Retention({ settings, onSaved }: { settings: AuditSettings; onSaved: (s: AuditSettings) => void }) {
  const current = settings.retention_days
  const [value, setValue] = useState<string>(current === null ? 'forever' : String(current))
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed('/audit-log', 'Changing how long audit events are kept', err => setError(auditErrorText(err)))
  const choices = useMemo(() => retentionChoices(settings), [settings])
  const pending = settings.pending_reduction ?? null
  const chosen = value === 'forever' ? null : Number(value)
  const shorter = chosen !== null && (current === null || chosen < current)
  const unchanged = chosen === current

  async function save() {
    setError('')
    if (shorter) {
      const ok = await confirm({
        title: `Ask to keep events for ${periodText(chosen)}?`,
        message:
          'A shorter period needs another workspace administrator to approve it under Approvals. Once approved, older events are deleted for good at the next hourly pass. Keep an export or backups if you need them longer.',
        confirmLabel: 'Ask for approval',
        tone: 'danger',
      })
      if (!ok) return
    }
    setSaving(true)
    try {
      await run(async () => {
        const next = await auditLogApi.setRetention(chosen)
        onSaved(next)
        if (next.retention_request) {
          invalidatePendingApprovals()
          toast.info('Requested. Another workspace administrator must approve it under Approvals.')
        } else {
          toast.success(`Saved. Events are now kept ${chosen === null ? 'forever' : `for ${periodText(chosen)}`}.`)
        }
      })
    } catch (err) {
      setError(auditErrorText(err))
    } finally {
      setSaving(false)
    }
  }

  return (
    <SectionCard
      icon={Archive}
      title="How long events are kept"
      description={
        <>
          {retentionSummary(settings)}
          {settings.last_purge_at ? <> Old events were last deleted <Timestamp value={settings.last_purge_at} />.</> : ''}
        </>
      }
    >
      {prompt}
      {pending && (
        <Notice
          tone="warning"
          className="mb-4"
          title={`Waiting for approval: keep events for ${periodText(pending.retention_days)}`}
          action={<Link to="/approvals" className="text-sm font-semibold underline underline-offset-2">Open Approvals</Link>}
        >
          Asked by {pending.requested_by_name ?? 'a former administrator'}; expires <Timestamp value={pending.expires_at} />. Nothing changes until another administrator approves it. Choosing another period replaces this request.
        </Notice>
      )}
      {settings.editable ? (
        <div className="flex flex-col gap-3 sm:flex-row sm:items-end">
          <div className="sm:w-56">
            <label htmlFor="retention" className={labelClass}>Keep events for</label>
            <select id="retention" value={value} onChange={e => setValue(e.target.value)} className={`${selectClass} mt-1.5`}>
              {choices.map(d => <option key={d} value={d}>{periodText(d)}</option>)}
              <option value="forever">Forever</option>
            </select>
          </div>
          <Button variant="primary" onClick={() => void save()} disabled={unchanged} loading={saving}>
            {shorter ? 'Ask for approval' : 'Save'}
          </Button>
        </div>
      ) : (
        settings.source !== 'operator' && <p className="text-sm text-gray-600">Only workspace administrators can change this.</p>
      )}
      {settings.editable && (
        <p className="mt-3 text-sm text-gray-600">
          From {periodText(settings.min_days)} to {periodText(settings.max_days)}, or forever. A longer period applies at once; a shorter one needs a second administrator.
        </p>
      )}
      <div aria-live="polite">{error && <p role="alert" className="mt-3 text-sm font-medium text-red-700">{error}</p>}</div>
    </SectionCard>
  )
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(0)} KB`
  return `${(n / (1024 * 1024)).toFixed(1)} MB`
}

/**
 * The export, shown next to Apply: it exports what the applied filters show.
 * The File System Access API streams the file to disk where available; other
 * browsers download it natively (see `auditLogApi.exportToFile`). Cancel
 * aborts the stream. The Export button stays mounted while it runs (busy, not
 * removed), and focus that was on Cancel returns to it when the export ends,
 * so focus is never dropped; a failure is announced (`role="alert"`).
 */
function useAuditExport(filters: AuditFilters, from: string) {
  const [format, setFormat] = useState<'csv' | 'ndjson'>('csv')
  const [bytes, setBytes] = useState<number | null>(null)
  const [error, setError] = useState('')
  const [note, setNote] = useState('')
  const abortRef = useRef<AbortController | null>(null)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const running = bytes !== null

  useEffect(() => () => abortRef.current?.abort(), [])

  // Cancel disappears when the export ends: if it had focus, the Export
  // button (still in place) takes it back.
  const wasRunning = useRef(false)
  useEffect(() => {
    const ended = wasRunning.current && !running
    wasRunning.current = running
    if (!ended) return
    const active = document.activeElement
    if (!active || active === document.body) buttonRef.current?.focus({ preventScroll: true })
  }, [running])

  async function start() {
    setError('')
    setNote('')
    const controller = new AbortController()
    abortRef.current = controller
    setBytes(0)
    try {
      const day = (iso?: string) => (iso ?? new Date().toISOString()).slice(0, 10)
      const result = await auditLogApi.exportToFile({ ...filters, from }, format, {
        signal: controller.signal,
        onProgress: setBytes,
        suggestedName: `checkgate-audit-${day(from)}-${day(filters.to)}.${format === 'csv' ? 'csv' : 'ndjson'}`,
      })
      if (result.mode === 'stream') setNote(`Export saved (${formatBytes(result.bytes)}).`)
      if (result.mode === 'native') setNote('Your browser is downloading the export. If the download fails, narrow the date range or filters.')
      if (result.mode === 'cancelled' && result.bytes > 0) setNote('Export canceled; the partial file was discarded.')
    } catch (err) {
      setError(auditErrorText(err))
    } finally {
      setBytes(null)
      abortRef.current = null
    }
  }

  const controls = (
    <div role="group" aria-label="Export" className="flex flex-wrap items-end gap-2">
      <div>
        <label htmlFor="export-format" className={labelClass}>Export format</label>
        <select id="export-format" value={format} onChange={e => setFormat(e.target.value as 'csv' | 'ndjson')} className={`${selectClass} mt-1.5 w-52`} disabled={running}>
          <option value="csv">CSV (spreadsheet)</option>
          <option value="ndjson">JSON Lines (SIEM)</option>
        </select>
      </div>
      <Button
        ref={buttonRef}
        loading={running}
        icon={<Download className="h-4 w-4" aria-hidden="true" />}
        onClick={() => void start()}
      >
        {running ? `Exporting… ${bytes ? formatBytes(bytes) : ''}`.trim() : 'Export'}
      </Button>
      {running && (
        <Button variant="ghost" icon={<X className="h-4 w-4" aria-hidden="true" />} onClick={() => abortRef.current?.abort()}>
          Cancel export
        </Button>
      )}
    </div>
  )

  const status = (
    <div aria-live="polite" className="space-y-1">
      {note && <p role="status" className="text-sm text-gray-800">{note}</p>}
      {error && <ErrorBanner message={`The export did not finish. ${error}`} />}
    </div>
  )

  return { controls, status }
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
  const { activeProject, projects } = useProject()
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
  // Only the latest search may write the table.
  const seq = useRef(0)

  // Administrators pick any project here (workspace pages have no project
  // selector in the top bar); members see their active project.
  const [pickedProjectId, setPickedProjectId] = useState<string | undefined>(activeProject?.id)
  const viewedProjectId = isAdmin ? (pickedProjectId ?? activeProject?.id) : activeProject?.id
  const viewedProject = projects.find(p => p.id === viewedProjectId) ?? activeProject
  const projectId = scope === 'project' ? viewedProjectId : undefined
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
    if (scope === 'project' && !viewedProjectId) return
    if (!isAdmin && !canProject) return
    const mine = ++seq.current
    setLoading(true)
    setError('')
    try {
      const page = await auditLogApi.search(filters, cursor)
      if (mine !== seq.current) return
      setEvents(page.events)
      setNext(page.next_cursor)
    } catch (err) {
      if (mine !== seq.current) return
      setEvents([])
      setNext(null)
      setError(auditErrorText(err))
    } finally {
      if (mine === seq.current) setLoading(false)
    }
  }, [filters, scope, viewedProjectId, isAdmin, canProject])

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

  const page = cursors.length
  const categories = settings?.categories ?? []
  const exportFrom = toIso(applied.from) ?? new Date(Date.now() - 7 * 86_400_000).toISOString()
  const exporter = useAuditExport(filters, exportFrom)

  const header = (
    <PageHeader
      icon={ScrollText}
      title="Audit log"
      description="Who changed what, and when: sign-ins, accounts, access, tokens, single sign-on, flags and their approvals. Each flag's own history stays under Flag history."
    />
  )

  if (!isAdmin && !canProject) {
    return (
      <>
        {header}
        <EmptyState
          title="You cannot read this project's audit log"
          description={`Your role in ${activeProject?.name ?? 'this project'} does not include “View the flag audit log”. Ask a project administrator.`}
        />
      </>
    )
  }

  const body = (
    <div className="space-y-5">
      {isAdmin && scope === 'project' && projects.length > 0 && (
        <div className="sm:w-72">
          <label htmlFor="audit-project" className={labelClass}>Project</label>
          <select id="audit-project" className={`${selectClass} mt-1.5`} value={viewedProjectId ?? ''} onChange={e => setPickedProjectId(e.target.value)}>
            {projects.map(p => <option key={p.id} value={p.id}>{p.name}</option>)}
          </select>
        </div>
      )}
      <form
        aria-label="Filters"
        className="grid items-end gap-3 sm:grid-cols-2 lg:grid-cols-5"
        onSubmit={e => { e.preventDefault(); setApplied(draft) }}
      >
        <div className="lg:col-span-2">
          <label htmlFor="audit-q" className={labelClass}>Search</label>
          <input id="audit-q" className={`${inputClass} mt-1.5`} value={draft.q} maxLength={100} placeholder="Action, flag key, person…" onChange={e => setDraft({ ...draft, q: e.target.value })} />
        </div>
        <div>
          <label htmlFor="audit-category" className={labelClass}>Category</label>
          <select id="audit-category" className={`${selectClass} mt-1.5`} value={draft.category} onChange={e => setDraft({ ...draft, category: e.target.value })}>
            <option value="">All</option>
            {categories.map(c => <option key={c.id} value={c.id}>{CATEGORY_LABELS[c.id] ?? c.id}</option>)}
          </select>
        </div>
        <div>
          <label htmlFor="audit-outcome" className={labelClass}>Result</label>
          <select id="audit-outcome" className={`${selectClass} mt-1.5`} value={draft.outcome} onChange={e => setDraft({ ...draft, outcome: e.target.value })}>
            <option value="">All</option>
            <option value="success">Done</option>
            <option value="failure">Failed</option>
            <option value="denied">Refused</option>
          </select>
        </div>
        <div>
          <label htmlFor="audit-actor" className={labelClass}>Who</label>
          <select id="audit-actor" className={`${selectClass} mt-1.5`} value={draft.actorType} onChange={e => setDraft({ ...draft, actorType: e.target.value })}>
            <option value="">Anyone</option>
            {Object.entries(ACTOR_KIND).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
          </select>
        </div>
        <div>
          <label htmlFor="audit-from" className={labelClass}>From</label>
          <input id="audit-from" type="datetime-local" className={`${inputClass} mt-1.5`} value={draft.from} onChange={e => setDraft({ ...draft, from: e.target.value })} />
        </div>
        <div>
          <label htmlFor="audit-to" className={labelClass}>To</label>
          <input id="audit-to" type="datetime-local" className={`${inputClass} mt-1.5`} value={draft.to} onChange={e => setDraft({ ...draft, to: e.target.value })} />
        </div>
        <div className="flex flex-wrap items-center gap-3 sm:col-span-2 lg:col-span-3">
          <Button variant="link" onClick={() => setDraft({ ...draft, from: localInput(new Date(Date.now() - 86_400_000)), to: '' })}>Last 24 hours</Button>
          <Button variant="link" onClick={() => setDraft({ ...draft, from: localInput(new Date(Date.now() - 7 * 86_400_000)), to: '' })}>Last 7 days</Button>
        </div>
        <div className="flex flex-wrap items-end justify-between gap-x-6 gap-y-3 border-t border-gray-200 pt-3 sm:col-span-2 lg:col-span-5">
          <div className="flex gap-2">
            <Button type="submit" variant="primary" icon={<Filter className="h-4 w-4" aria-hidden="true" />}>Apply</Button>
            <IconButton label="Clear filters" icon={<RotateCcw />} onClick={() => { setDraft(EMPTY); setApplied(EMPTY) }} className="h-9 w-9 border border-gray-300" />
          </div>
          {exporter.controls}
        </div>
        <div className="space-y-2 sm:col-span-2 lg:col-span-5">
          <p className="text-sm text-gray-600">
            Export saves the events that match the applied filters, for a spreadsheet or a SIEM: at most {settings?.export_max_days ?? 31} days (the
            last 7 days if no start is chosen). The file is written to disk as it arrives, so large exports do not fill the browser&apos;s memory.
          </p>
          {exporter.status}
        </div>
      </form>
      {draft.q.trim() && !draft.from && (
        <Notice tone="warning">Text search reads every event in the range: on a large log, choose a start date (for example the last 24 hours) to keep it fast.</Notice>
      )}

      <ErrorBanner message={error} onRetry={() => void load(cursors[cursors.length - 1])} />

      <div className="overflow-hidden rounded-xl border border-gray-200 bg-white shadow-sm">
        {loading && events.length === 0 ? (
          <Loading label="Loading events…" />
        ) : events.length === 0 && !error ? (
          <EmptyState title="No events match these filters" description="Clear the filters or widen the date range." />
        ) : (
          <Table
            caption="Audit events, newest first"
            head={
              <>
                <Th>When</Th>
                <Th>What happened</Th>
                <Th>Who</Th>
                <Th className="hidden md:table-cell">Affected</Th>
                <Th>Result</Th>
              </>
            }
          >
            {events.map(e => (
              <tr key={e.id} className="hover:bg-gray-50" aria-busy={loading || undefined}>
                <Td className="whitespace-nowrap text-gray-700"><Timestamp value={e.occurred_at} seconds /></Td>
                <Td>
                  <button type="button" className="text-left font-medium text-gray-900 underline-offset-2 hover:underline" onClick={() => void openEvent(e)}>
                    {actionLabel(e.action)}
                  </button>
                  <p className="text-xs text-gray-600">{CATEGORY_LABELS[e.category] ?? e.category}</p>
                </Td>
                <Td className="break-words">
                  {actorText(e)}
                  <p className="text-xs text-gray-600">{ACTOR_KIND[e.actor.type] ?? e.actor.type}</p>
                </Td>
                <Td className="hidden break-all md:table-cell">
                  {targetText(e.target)}
                  {e.project && <p className="text-xs text-gray-600">{e.project.name ?? 'Deleted project'}{e.environment ? ` · ${e.environment.name ?? 'deleted environment'}` : ''}</p>}
                </Td>
                <Td>{OUTCOME[e.outcome] ? <Badge tone={OUTCOME[e.outcome].tone}>{OUTCOME[e.outcome].label}</Badge> : e.outcome}</Td>
              </tr>
            ))}
          </Table>
        )}
        <nav aria-label="Audit log pages" className="flex items-center justify-between border-t border-gray-200 px-4 py-3">
          <Button size="sm" disabled={page <= 1 || loading} onClick={() => { const prev = cursors.slice(0, -1); setCursors(prev); void load(prev[prev.length - 1]) }}>
            Newer
          </Button>
          <span className="text-sm text-gray-700" aria-live="polite">Page {page}</span>
          <Button size="sm" disabled={!next || loading} onClick={() => { if (next) { setCursors([...cursors, next]); void load(next) } }}>
            Older
          </Button>
        </nav>
      </div>
    </div>
  )

  return (
    <div className="space-y-6">
      {header}
      {settings && isAdmin && <Retention settings={settings} onSaved={setSettings} />}
      {isAdmin ? (
        <div>
          <Tabs
            label="Which events"
            idPrefix="audit-scope"
            value={scope}
            onChange={setScope}
            tabs={[
              { id: 'workspace', label: 'Whole workspace' },
              { id: 'project', label: `Project: ${viewedProject?.name ?? 'none'}` },
            ]}
          />
          <TabPanel idPrefix="audit-scope" value={scope}>{body}</TabPanel>
        </div>
      ) : (
        <>
          <p className="text-sm text-gray-700">Events of {activeProject?.name}. Workspace administrators also see sign-ins and account changes.</p>
          {body}
        </>
      )}

      <Drawer open={open !== null} title={open ? actionLabel(open.action) : ''} subtitle={open ? <Timestamp value={open.occurred_at} seconds /> : undefined} onClose={() => setOpen(null)}>
        {open && <EventDetails event={open} />}
      </Drawer>
    </div>
  )
}
