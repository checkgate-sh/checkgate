import { Fragment, useCallback, useEffect, useRef, useState, type ElementType } from 'react'
import { Activity, ChevronDown, ChevronRight, Radio, Trash2, TrendingUp, Users } from 'lucide-react'
import { api } from '../api'
import type { Impression, ImpressionStats } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  PageHeader,
  Pagination,
  SectionCard,
  TabPanel,
  Table,
  Tabs,
  Td,
  Th,
  Toggle,
  inputClass,
  labelClass,
  selectClass,
  formatDateTime,
  Timestamp,
} from '../components/ui'

const PAGE_SIZE = 50
const STREAM_PAGE_SIZE = 100
const MAX_STREAM_ITEMS = 500
const FILTER_DEBOUNCE_MS = 300
const POLL_INTERVAL_MS = 3000

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/** `value`, updated only after it has stopped changing for `ms`. */
function useDebounced<T>(value: T, ms: number): T {
  const [debounced, setDebounced] = useState(value)
  useEffect(() => {
    const t = setTimeout(() => setDebounced(value), ms)
    return () => clearTimeout(t)
  }, [value, ms])
  return debounced
}

function StatCard({ label, value, icon: Icon, sub }: { label: string; value: string | number; icon: ElementType; sub?: string }) {
  return (
    <Card className="flex items-start gap-4 p-5">
      <span className="rounded-lg bg-brand-50 p-2.5 text-brand-700" aria-hidden="true">
        <Icon className="h-5 w-5" />
      </span>
      <div className="min-w-0">
        <p className="mb-0.5 text-sm font-medium text-gray-600">{label}</p>
        <p className="truncate font-display text-2xl font-semibold leading-none text-gray-900">{value}</p>
        {sub && <p className="mt-1 text-xs text-gray-600">{sub}</p>}
      </div>
    </Card>
  )
}

function ValueBadge({ value }: { value: string }) {
  return <Badge tone={value === 'true' ? 'brand' : value === 'false' ? 'neutral' : 'info'}>{value}</Badge>
}

const formatTime = (iso: string) => formatDateTime(iso, { seconds: true })

/** The live stream's own second-level "12s ago" (the shared helper starts at minutes). */
function streamAgo(iso: string) {
  const diff = Date.now() - new Date(iso).getTime()
  if (diff < 5000) return 'just now'
  if (diff < 60000) return `${Math.floor(diff / 1000)}s ago`
  if (diff < 3600000) return `${Math.floor(diff / 60000)}m ago`
  return formatTime(iso)
}

const NO_DATA_HINT =
  'SDKs report an impression each time they evaluate a flag with impression reporting turned on. Once your application evaluates a flag in this environment, it appears here.'

// ---------------------------------------------------------------------------
// Analytics tab
// ---------------------------------------------------------------------------

function StatsTable({ stats }: { stats: ImpressionStats[] }) {
  if (stats.length === 0) {
    return <EmptyState icon={Activity} title="No evaluations recorded yet" description={NO_DATA_HINT} />
  }
  const maxTotal = Math.max(...stats.map(s => s.total), 1)
  return (
    <Table
      caption="Evaluations by flag"
      head={
        <>
          <Th>Flag</Th>
          <Th>Evaluations</Th>
          <Th>True / false</Th>
          <Th>Unique users</Th>
          <Th>Last seen</Th>
        </>
      }
    >
      {stats.map(s => {
        const trueRatio = s.total > 0 ? (s.true_count / s.total) * 100 : 0
        const barWidth = (s.total / maxTotal) * 100
        return (
          <tr key={s.flag_key}>
            <Td>
              <span className="font-mono text-sm font-semibold text-brand-700">{s.flag_key}</span>
            </Td>
            <Td>
              <div className="flex items-center gap-3">
                <span className="w-14 font-semibold tabular-nums text-gray-900">{s.total.toLocaleString()}</span>
                <div className="h-1.5 max-w-[120px] flex-1 overflow-hidden rounded-full bg-gray-100" aria-hidden="true">
                  <div className="h-full rounded-full bg-brand-500" style={{ width: `${barWidth}%` }} />
                </div>
              </div>
            </Td>
            <Td>
              <div className="flex items-center gap-1.5">
                <div className="flex h-2 max-w-[80px] flex-1 overflow-hidden rounded-full bg-gray-100" aria-hidden="true">
                  <div className="h-full bg-brand-500" style={{ width: `${trueRatio}%` }} />
                  <div className="h-full bg-gray-300" style={{ width: `${100 - trueRatio}%` }} />
                </div>
                <span className="text-xs tabular-nums text-gray-700">
                  {s.true_count.toLocaleString()} true / {s.false_count.toLocaleString()} false
                </span>
              </div>
            </Td>
            <Td className="tabular-nums">{s.unique_users.toLocaleString()}</Td>
            <Td className="whitespace-nowrap text-xs text-gray-600"><Timestamp value={s.last_seen} seconds /></Td>
          </tr>
        )
      })}
    </Table>
  )
}

function RecentTable({ items, total, offset, onPage, filtered }: { items: Impression[]; total: number; offset: number; onPage: (n: number) => void; filtered: boolean }) {
  if (items.length === 0 && total === 0) {
    return filtered ? (
      <EmptyState title="No evaluations match this filter" description="Check the flag key, or clear the filter to see every evaluation." />
    ) : (
      <EmptyState icon={Activity} title="No evaluations recorded yet" description={NO_DATA_HINT} />
    )
  }
  return (
    <>
      <Table
        caption="Recent evaluations"
        head={
          <>
            <Th>Time</Th>
            <Th>Flag</Th>
            <Th>Value</Th>
            <Th>User</Th>
            <Th>Context</Th>
          </>
        }
      >
        {items.map(imp => (
          <tr key={imp.id}>
            <Td className="whitespace-nowrap text-xs tabular-nums text-gray-600"><Timestamp value={imp.evaluated_at} seconds /></Td>
            <Td>
              <span className="font-mono text-xs font-semibold text-brand-700">{imp.flag_key}</span>
            </Td>
            <Td>
              <ValueBadge value={imp.value} />
            </Td>
            <Td className="font-mono text-xs">{imp.user_id ?? <span className="font-sans text-gray-600">Anonymous</span>}</Td>
            <Td>
              {imp.context ? (
                <code className="block max-w-[220px] truncate rounded bg-gray-50 px-1.5 py-0.5 text-xs text-gray-700" title={JSON.stringify(imp.context)}>
                  {JSON.stringify(imp.context)}
                </code>
              ) : (
                <span className="text-gray-600">—</span>
              )}
            </Td>
          </tr>
        ))}
      </Table>
      <Pagination offset={offset} pageSize={PAGE_SIZE} count={items.length} total={total} onChange={onPage} noun="evaluations" />
    </>
  )
}

// ---------------------------------------------------------------------------
// Live stream tab
// ---------------------------------------------------------------------------

function EvaluationStream() {
  const { activeEnv } = useEnvironment()
  const [items, setItems] = useState<Impression[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [live, setLive] = useState(true)
  const [newIds, setNewIds] = useState<Set<number>>(new Set())
  const [expanded, setExpanded] = useState<Set<number>>(new Set())

  // Filters. Text filters are debounced so typing does not restart loading and polling on every keystroke.
  const [flagFilter, setFlagFilter] = useState('')
  const [userFilter, setUserFilter] = useState('')
  const [valueFilter, setValueFilter] = useState('')
  const flagQuery = useDebounced(flagFilter.trim(), FILTER_DEBOUNCE_MS)
  const userQuery = useDebounced(userFilter.trim(), FILTER_DEBOUNCE_MS)

  // Refs so the poll always sees the latest state without re-creating the timer.
  const sinceIdRef = useRef<number | null>(null)
  const filtersRef = useRef({ flagKey: '', userId: '', value: '' })
  /** Bumped by every initial load: a poll started under older filters is discarded. */
  const generation = useRef(0)
  const busy = useRef(false)

  useEffect(() => {
    if (!activeEnv) return
    const gen = ++generation.current
    filtersRef.current = { flagKey: flagQuery, userId: userQuery, value: valueFilter }
    sinceIdRef.current = null
    setItems([])
    setExpanded(new Set())
    setNewIds(new Set())
    setLoading(true)
    setError(null)
    busy.current = true
    api
      .listImpressions(activeEnv.id, {
        flagKey: flagQuery || undefined,
        userId: userQuery || undefined,
        value: valueFilter || undefined,
        limit: STREAM_PAGE_SIZE,
      })
      .then(res => {
        if (gen !== generation.current) return
        setItems(res.items)
        if (res.items.length > 0) sinceIdRef.current = Math.max(...res.items.map(i => i.id))
      })
      .catch(e => {
        if (gen === generation.current) setError(e instanceof Error ? e.message : 'Could not load evaluations.')
      })
      .finally(() => {
        if (gen === generation.current) {
          busy.current = false
          setLoading(false)
        }
      })
  }, [activeEnv, flagQuery, userQuery, valueFilter])

  // Live polling: every 3 s while live and the tab is visible; never two requests at once.
  useEffect(() => {
    if (!live || !activeEnv) return
    let highlightTimer: ReturnType<typeof setTimeout> | undefined
    const poll = async () => {
      if (busy.current || document.visibilityState === 'hidden') return
      busy.current = true
      const gen = generation.current
      const f = filtersRef.current
      try {
        const res = await api.listImpressions(activeEnv.id, {
          flagKey: f.flagKey || undefined,
          userId: f.userId || undefined,
          value: f.value || undefined,
          sinceId: sinceIdRef.current ?? undefined,
          limit: STREAM_PAGE_SIZE,
        })
        if (gen !== generation.current || res.items.length === 0) return
        const incoming = res.items
        const ids = new Set(incoming.map(i => i.id))
        const maxId = Math.max(...incoming.map(i => i.id))
        if (maxId > (sinceIdRef.current ?? 0)) sinceIdRef.current = maxId
        setItems(prev => [...incoming, ...prev.filter(i => !ids.has(i.id))].slice(0, MAX_STREAM_ITEMS))
        setNewIds(ids)
        clearTimeout(highlightTimer)
        highlightTimer = setTimeout(() => setNewIds(new Set()), 1500)
      } catch {
        // Transient poll errors are ignored; the next poll tries again.
      } finally {
        if (gen === generation.current) busy.current = false
      }
    }
    const timer = setInterval(() => void poll(), POLL_INTERVAL_MS)
    const onVisibility = () => {
      if (document.visibilityState === 'visible') void poll()
    }
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      clearInterval(timer)
      clearTimeout(highlightTimer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [live, activeEnv])

  function toggleExpanded(id: number) {
    setExpanded(prev => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  function handleClear() {
    setItems([])
    sinceIdRef.current = null
    setNewIds(new Set())
    setExpanded(new Set())
  }

  const filtered = !!(flagQuery || userQuery || valueFilter)

  return (
    <Card>
      {/* Toolbar */}
      <div className="flex flex-wrap items-end gap-3 border-b border-gray-200 px-5 py-4">
        <div className="flex flex-col gap-1.5 pb-1.5">
          <Toggle checked={live} onChange={setLive} label="Live updates" showLabel />
          <span className="text-xs text-gray-600" aria-live="polite">
            {live ? 'Checking for new evaluations every 3 seconds' : 'Paused'}
          </span>
        </div>

        <div>
          <label htmlFor="stream-flag" className={labelClass}>
            Flag key
          </label>
          <input
            id="stream-flag"
            type="search"
            value={flagFilter}
            onChange={e => setFlagFilter(e.target.value)}
            className={`${inputClass} mt-1.5 w-40`}
          />
        </div>

        <div>
          <label htmlFor="stream-user" className={labelClass}>
            User ID
          </label>
          <input
            id="stream-user"
            type="search"
            value={userFilter}
            onChange={e => setUserFilter(e.target.value)}
            className={`${inputClass} mt-1.5 w-40`}
          />
        </div>

        <div>
          <label htmlFor="stream-value" className={labelClass}>
            Value
          </label>
          <select id="stream-value" value={valueFilter} onChange={e => setValueFilter(e.target.value)} className={`${selectClass} mt-1.5 w-32`}>
            <option value="">Any value</option>
            <option value="true">true</option>
            <option value="false">false</option>
          </select>
        </div>

        <div className="flex-1" />

        {items.length > 0 && (
          <span className="pb-2 text-xs tabular-nums text-gray-600">
            {items.length.toLocaleString()} evaluations
            {items.length >= MAX_STREAM_ITEMS ? ` (showing the newest ${MAX_STREAM_ITEMS})` : ''}
          </span>
        )}

        <Button size="sm" variant="ghost" onClick={handleClear} disabled={items.length === 0} icon={<Trash2 className="h-3.5 w-3.5" aria-hidden="true" />}>
          Clear list
        </Button>
      </div>

      {error && <ErrorBanner message={error} className="m-4" />}

      {loading ? (
        <Loading label="Loading evaluations…" />
      ) : items.length === 0 ? (
        filtered ? (
          <EmptyState icon={Radio} title="No evaluations match these filters" description="New matching evaluations appear here as they arrive. Clear a filter to widen the view." />
        ) : (
          <EmptyState
            icon={Radio}
            title="Waiting for SDK traffic"
            description={live ? NO_DATA_HINT : 'Live updates are paused. Turn them on to see new evaluations as they arrive.'}
          />
        )
      ) : (
        <Table
          caption="Live evaluations, newest first"
          head={
            <>
              <Th srOnly>Details</Th>
              <Th>Time</Th>
              <Th>Flag</Th>
              <Th>Value</Th>
              <Th>User</Th>
              <Th>Context</Th>
            </>
          }
        >
          {items.map(imp => {
            const isNew = newIds.has(imp.id)
            const isOpen = expanded.has(imp.id)
            const hasCtx = imp.context != null && Object.keys(imp.context).length > 0
            const when = formatTime(imp.evaluated_at)
            return (
              <Fragment key={imp.id}>
                <tr className={`transition-colors duration-1000 ${isNew ? 'bg-amber-50' : ''}`}>
                  <Td className="w-10 pr-0">
                    {hasCtx && (
                      <IconButton
                        size="sm"
                        label={`${isOpen ? 'Hide' : 'Show'} context for ${imp.flag_key} at ${when}`}
                        aria-expanded={isOpen}
                        icon={isOpen ? <ChevronDown /> : <ChevronRight />}
                        onClick={() => toggleExpanded(imp.id)}
                      />
                    )}
                  </Td>
                  <Td className="whitespace-nowrap text-xs tabular-nums text-gray-600">
                    <time dateTime={imp.evaluated_at} title={`${when} (${imp.evaluated_at})`}>
                      {streamAgo(imp.evaluated_at)}
                    </time>
                  </Td>
                  <Td>
                    <span className="font-mono text-xs font-semibold text-brand-700">{imp.flag_key}</span>
                    {isNew && <span className="sr-only"> (new)</span>}
                  </Td>
                  <Td>
                    <ValueBadge value={imp.value} />
                  </Td>
                  <Td className="max-w-[160px] truncate font-mono text-xs">{imp.user_id ?? <span className="font-sans text-gray-600">Anonymous</span>}</Td>
                  <Td>
                    {hasCtx ? (
                      !isOpen && (
                        <code className="block max-w-[200px] truncate rounded bg-gray-50 px-1.5 py-0.5 text-xs text-gray-700">
                          {JSON.stringify(imp.context)}
                        </code>
                      )
                    ) : (
                      <span className="text-gray-600">—</span>
                    )}
                  </Td>
                </tr>
                {isOpen && hasCtx && (
                  <tr className="bg-gray-50">
                    <Td colSpan={6} className="pl-14">
                      <pre className="overflow-x-auto rounded-lg border border-gray-200 bg-white p-3 text-xs leading-relaxed text-gray-800">
                        {JSON.stringify(imp.context, null, 2)}
                      </pre>
                    </Td>
                  </tr>
                )}
              </Fragment>
            )
          })}
        </Table>
      )}
    </Card>
  )
}

// ---------------------------------------------------------------------------
// Main page
// ---------------------------------------------------------------------------

type Tab = 'analytics' | 'stream'

const TABS: { id: Tab; label: string }[] = [
  { id: 'analytics', label: 'Analytics' },
  { id: 'stream', label: 'Live stream' },
]

export default function Impressions() {
  const { activeEnv } = useEnvironment()
  const [tab, setTab] = useState<Tab>('analytics')
  const [stats, setStats] = useState<ImpressionStats[]>([])
  const [statsLoading, setStatsLoading] = useState(true)
  const [items, setItems] = useState<Impression[]>([])
  const [total, setTotal] = useState(0)
  const [offset, setOffset] = useState(0)
  const [flagFilter, setFlagFilter] = useState('')
  const flagQuery = useDebounced(flagFilter.trim(), FILTER_DEBOUNCE_MS)
  const [listLoading, setListLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [reloadKey, setReloadKey] = useState(0)

  // Per-flag totals: once per visit (and on retry), not on every filter or page change.
  useEffect(() => {
    if (!activeEnv) return
    let cancelled = false
    setStatsLoading(true)
    api
      .impressionStats(activeEnv.id)
      .then(s => { if (!cancelled) setStats(s) })
      .catch(e => { if (!cancelled) setError(e instanceof Error ? e.message : 'Could not load impressions.') })
      .finally(() => { if (!cancelled) setStatsLoading(false) })
    return () => { cancelled = true }
  }, [activeEnv, reloadKey])

  useEffect(() => {
    setOffset(0)
  }, [flagQuery])

  const loadList = useCallback(() => {
    if (!activeEnv) return () => {}
    let cancelled = false
    setListLoading(true)
    api
      .listImpressions(activeEnv.id, { flagKey: flagQuery || undefined, limit: PAGE_SIZE, offset })
      .then(res => {
        if (cancelled) return
        setItems(res.items)
        setTotal(res.total)
      })
      .catch(e => { if (!cancelled) setError(e instanceof Error ? e.message : 'Could not load impressions.') })
      .finally(() => { if (!cancelled) setListLoading(false) })
    return () => { cancelled = true }
  }, [activeEnv, flagQuery, offset])

  useEffect(() => loadList(), [loadList, reloadKey])

  const totalEvals = stats.reduce((sum, s) => sum + s.total, 0)
  const totalUsers = stats.reduce((sum, s) => sum + s.unique_users, 0)
  const topFlag = stats[0]?.flag_key ?? '—'

  return (
    <div className="space-y-6">
      <PageHeader
        icon={Activity}
        title="Impressions"
        description="Flag evaluations reported by your SDKs: totals per flag, recent evaluations and a live stream."
      />

      <ErrorBanner
        message={error}
        onRetry={() => {
          setError(null)
          setReloadKey(k => k + 1)
        }}
      />

      <div>
        <Tabs label="Impressions views" value={tab} onChange={setTab} tabs={TABS} idPrefix="impressions" />
        <TabPanel idPrefix="impressions" value={tab}>
          {tab === 'analytics' ? (
            <div className="space-y-6">
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
                <StatCard label="Total evaluations" value={totalEvals.toLocaleString()} icon={Activity} />
                <StatCard label="Unique users" value={totalUsers.toLocaleString()} icon={Users} sub="Summed across flags" />
                <StatCard
                  label="Most evaluated"
                  value={topFlag}
                  icon={TrendingUp}
                  sub={topFlag !== '—' ? `${stats[0]?.total.toLocaleString()} evaluations` : undefined}
                />
              </div>

              <SectionCard title="By flag" description="How often each flag was evaluated, and how many returned true." bodyClassName="">
                {statsLoading ? <Loading /> : <StatsTable stats={stats} />}
              </SectionCard>

              <SectionCard
                title="Recent evaluations"
                description="Newest first, 50 per page."
                bodyClassName=""
                actions={
                  <div className="flex items-center gap-2">
                    <label htmlFor="recent-flag-filter" className={labelClass}>
                      Flag key
                    </label>
                    <input
                      id="recent-flag-filter"
                      type="search"
                      value={flagFilter}
                      onChange={e => setFlagFilter(e.target.value)}
                      className={`${inputClass} w-48`}
                    />
                  </div>
                }
              >
                {listLoading ? (
                  <Loading />
                ) : (
                  <RecentTable items={items} total={total} offset={offset} onPage={setOffset} filtered={!!flagQuery} />
                )}
              </SectionCard>
            </div>
          ) : (
            <EvaluationStream />
          )}
        </TabPanel>
      </div>
    </div>
  )
}
