import { useCallback, useEffect, useMemo, useState, type ElementType } from 'react'
import { AdminAttention } from '../components/AdminAttention'
import { Link } from 'react-router-dom'
import { ToggleLeft, ToggleRight, ListFilter, CalendarClock, Plus, ArrowRight, LayoutDashboard } from 'lucide-react'
import { api, scheduledApi } from '../api'
import type { Flag, ScheduledChange } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import { P, useCan } from '../permissions'
import QuickstartSnippets from '../components/QuickstartSnippets'
import { patchSummaryText } from '../components/PatchSummary'
import {
  Badge,
  Card,
  ErrorBanner,
  Loading,
  PageHeader,
  SectionCard,
  Table,
  Td,
  Th,
  buttonClass,
  codeClass,
  formatCount,
  formatDateTime,
} from '../components/ui'

const RECENT_ROWS = 8
const UPCOMING_ROWS = 5

function StatCard({ label, value, icon: Icon, to }: { readonly label: string; readonly value: string; readonly icon: ElementType; readonly to?: string }) {
  const body = (
    <Card className={`flex items-start gap-4 p-5 ${to ? 'hover:border-brand-300' : ''}`}>
      <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-brand-50 text-brand-700" aria-hidden="true">
        <Icon className="h-5 w-5" />
      </span>
      <div>
        <p className="text-sm font-medium text-gray-600">{label}</p>
        <p className="mt-0.5 font-display text-2xl font-semibold text-gray-900">{value}</p>
      </div>
    </Card>
  )
  return to ? (
    <Link to={to} className="block rounded-xl focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600">
      {body}
    </Link>
  ) : (
    body
  )
}

export default function Dashboard() {
  const { activeEnv } = useEnvironment()
  const can = useCan()
  // Layout remounts this page per environment, so state never carries over.
  const envId = activeEnv?.id
  const [flags, setFlags] = useState<Flag[]>([])
  const [pendingChanges, setPendingChanges] = useState<ScheduledChange[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  const canCreate = can(P.flagWrite) && (!activeEnv?.protected || can(P.flagWriteProtected))

  const load = useCallback(async () => {
    if (!envId) return
    setLoading(true)
    setError(null)
    try {
      const [flagData, schedData] = await Promise.all([
        api.listFlags(envId),
        scheduledApi.list(envId).catch(() => [] as ScheduledChange[]),
      ])
      setFlags(flagData)
      setPendingChanges(schedData.filter(c => !c.executed_at))
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The flags could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId])

  useEffect(() => { void load() }, [load])

  // One pass over the list for all counts.
  const counts = useMemo(() => {
    let enabled = 0
    let withRules = 0
    for (const f of flags) {
      if (f.is_enabled) enabled++
      if (f.rules.length > 0) withRules++
    }
    return { total: flags.length, enabled, withRules }
  }, [flags])

  const show = (n: number) => (loading || error ? '—' : formatCount(n))
  const envName = activeEnv?.name ?? 'this environment'

  const newFlag = canCreate ? (
    <Link to="/flags?new=1" className={buttonClass('primary')}>
      <Plus className="h-4 w-4" aria-hidden="true" /> New flag
    </Link>
  ) : undefined

  return (
    <div className="space-y-6">
      <PageHeader
        title="Overview"
        icon={LayoutDashboard}
        description={`Flags, rollouts and upcoming changes in ${envName}.`}
        actions={newFlag}
      />

      <AdminAttention />

      <div className="grid grid-cols-2 gap-3 sm:gap-4 xl:grid-cols-4">
        <StatCard label="Flags" value={show(counts.total)} icon={ToggleLeft} to="/flags" />
        <StatCard label="Turned on" value={show(counts.enabled)} icon={ToggleRight} />
        <StatCard label="With targeting rules" value={show(counts.withRules)} icon={ListFilter} />
        <StatCard label="Scheduled changes" value={show(pendingChanges.length)} icon={CalendarClock} to="/schedule" />
      </div>

      {loading ? (
        <Card>
          <Loading label="Loading flags…" />
        </Card>
      ) : error ? (
        <ErrorBanner message={error} onRetry={() => void load()} />
      ) : flags.length === 0 ? (
        <SectionCard title={`Get started in ${envName}`} description="Three steps from an empty project to a flag your app reads.">
          <div data-testid="get-started">
            <ol className="list-inside list-decimal space-y-4 text-sm text-gray-700">
              <li>
                {canCreate ? (
                  <Link to="/flags?new=1" className="inline-flex items-center gap-1 font-medium text-brand-700 hover:underline">
                    <Plus className="h-3.5 w-3.5" aria-hidden="true" /> Create your first flag
                  </Link>
                ) : (
                  <span>Ask someone who can change flags to create the first one</span>
                )}
                {' '}— call it <code className={codeClass}>new-checkout</code> to match the snippet below.
              </li>
              <li>
                Install an SDK and evaluate the flag. Set <code className={codeClass}>CHECKGATE_SDK_KEY</code> to an SDK
                key for this environment (create one on the{' '}
                <Link to="/sdk-keys" className="font-medium text-brand-700 hover:underline">SDK keys</Link> page).
                <div className="mt-3">
                  <QuickstartSnippets />
                </div>
              </li>
              <li>
                Turn the flag on here: connected SDKs pick up the change within a second. Check who gets which value in
                the <Link to="/playground" className="font-medium text-brand-700 hover:underline">Playground</Link>.
              </li>
            </ol>
          </div>
        </SectionCard>
      ) : (
        <SectionCard
          title="Recent flags"
          bodyClassName=""
          actions={
            <Link to="/flags" className={buttonClass('link')}>
              View all flags <ArrowRight className="h-4 w-4" aria-hidden="true" />
            </Link>
          }
        >
          <Table
            caption={`First ${Math.min(RECENT_ROWS, flags.length)} flags in ${envName}`}
            head={
              <>
                <Th>Key</Th>
                <Th className="hidden md:table-cell">Description</Th>
                <Th>Rollout</Th>
                <Th>Status</Th>
              </>
            }
          >
            {flags.slice(0, RECENT_ROWS).map(flag => (
              <tr key={flag.key}>
                <Td>
                  <Link to={`/flags?edit=${encodeURIComponent(flag.key)}`} className="font-mono font-semibold text-brand-700 hover:underline">
                    {flag.key}
                  </Link>
                </Td>
                <Td className="hidden max-w-xs truncate text-gray-600 md:table-cell">{flag.description || 'No description'}</Td>
                <Td className="tabular-nums">{flag.rollout_percentage != null ? `${flag.rollout_percentage}%` : 'Everyone'}</Td>
                <Td>
                  <Badge tone={flag.is_enabled ? 'success' : 'neutral'}>{flag.is_enabled ? 'On' : 'Off'}</Badge>
                </Td>
              </tr>
            ))}
          </Table>
        </SectionCard>
      )}

      {!loading && !error && pendingChanges.length > 0 && (
        <SectionCard
          title="Upcoming scheduled changes"
          bodyClassName=""
          actions={
            <Link to="/schedule" className={buttonClass('link')}>
              View all scheduled changes <ArrowRight className="h-4 w-4" aria-hidden="true" />
            </Link>
          }
        >
          <ul className="divide-y divide-gray-100">
            {pendingChanges.slice(0, UPCOMING_ROWS).map(sc => (
              <li key={sc.id} className="flex flex-col gap-1 px-5 py-3 sm:flex-row sm:items-center sm:gap-4">
                <CalendarClock className="hidden h-4 w-4 shrink-0 text-brand-700 sm:block" aria-hidden="true" />
                <div className="min-w-0 flex-1">
                  <Link to={`/flags?edit=${encodeURIComponent(sc.flag_key)}`} className="font-mono text-sm font-semibold text-brand-700 hover:underline">
                    {sc.flag_key}
                  </Link>
                  <span className="ml-2 text-sm text-gray-600">{patchSummaryText(sc.patch)}</span>
                </div>
                <span className="shrink-0 text-xs tabular-nums text-gray-600">{formatDateTime(sc.scheduled_at)}</span>
              </li>
            ))}
          </ul>
        </SectionCard>
      )}

    </div>
  )
}
