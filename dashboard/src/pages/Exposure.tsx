import { useEffect, useState, useCallback, useMemo, type ElementType } from 'react'
import { Link } from 'react-router-dom'
import { PieChart, Users, Activity, Layers } from 'lucide-react'
import { api } from '../api'
import type { ExposureResponse, ImpressionStats } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import { Card, EmptyState, ErrorBanner, Loading, PageHeader, SectionCard, buttonClass, labelClass, selectClass } from '../components/ui'

// A fixed, reasonably color-blind-safe categorical palette. Variants are
// assigned colors by their exposure rank (index into the ordered variants
// array) so the same value keeps a stable color across both charts on the page.
// Indigo is reserved for the brand and enabled state, so it is excluded from
// the categorical palette to keep variants distinct from controls.
const PALETTE = [
  '#0ea5e9', // sky
  '#8b5cf6', // violet
  '#f59e0b', // amber
  '#ec4899', // pink
  '#06b6d4', // cyan
  '#d946ef', // fuchsia
  '#ef4444', // red
  '#64748b', // slate
]

function StatCard({ label, value, icon: Icon }: { label: string; value: string | number; icon: ElementType }) {
  return (
    <Card className="flex items-start gap-4 p-5">
      <span className="rounded-lg bg-brand-50 p-2.5 text-brand-700" aria-hidden="true">
        <Icon className="h-5 w-5" />
      </span>
      <div className="min-w-0">
        <p className="mb-0.5 text-sm font-medium text-gray-600">{label}</p>
        <p className="font-display text-2xl font-semibold leading-none text-gray-900">{value}</p>
      </div>
    </Card>
  )
}

// Stacked-column timeline: one column per day, segments sized by each variant's
// share of that day's evaluations.
function Timeline({
  data, colorFor, order,
}: {
  data: ExposureResponse['timeline']
  colorFor: (v: string) => string
  order: string[]
}) {
  const byDay = useMemo(() => {
    const map = new Map<string, Map<string, number>>()
    for (const p of data) {
      if (!map.has(p.day)) map.set(p.day, new Map())
      map.get(p.day)!.set(p.value, (map.get(p.day)!.get(p.value) ?? 0) + p.count)
    }
    return map
  }, [data])

  const days = useMemo(() => [...byDay.keys()].sort(), [byDay])
  if (days.length === 0) {
    return <p className="py-10 text-center text-sm text-gray-600">No evaluations were reported in the last 14 days.</p>
  }

  const dayTotals = days.map(d => [...byDay.get(d)!.values()].reduce((a, b) => a + b, 0))
  const maxTotal = Math.max(...dayTotals, 1)

  const W = 720, H = 200, padB = 24, padL = 4
  const chartH = H - padB
  const gap = 6
  const colW = (W - padL * 2 - gap * (days.length - 1)) / days.length

  return (
    <div className="overflow-x-auto">
      <svg
        viewBox={`0 0 ${W} ${H}`}
        className="w-full min-w-[520px]"
        preserveAspectRatio="xMidYMid meet"
        role="img"
        aria-label={`Evaluations per day by variant, ${days[0]} to ${days[days.length - 1]}. Hover a column for counts.`}
      >
        {days.map((day, i) => {
          const counts = byDay.get(day)!
          const total = dayTotals[i]
          const x = padL + i * (colW + gap)
          const colHeight = (total / maxTotal) * chartH
          let yCursor = chartH - colHeight
          const segments = order
            .filter(v => counts.has(v))
            .map(v => {
              const c = counts.get(v)!
              const h = total > 0 ? (c / total) * colHeight : 0
              const seg = { v, y: yCursor, h }
              yCursor += h
              return seg
            })
          const showLabel = days.length <= 16 || i % 2 === 0
          return (
            <g key={day}>
              {segments.map((s, si) => (
                <rect
                  key={s.v}
                  x={x}
                  y={s.y}
                  width={colW}
                  height={Math.max(s.h, s.h > 0 ? 1 : 0)}
                  fill={colorFor(s.v)}
                  rx={si === 0 ? 2 : 0}
                >
                  <title>{`${day} · ${s.v}: ${counts.get(s.v)!.toLocaleString()}`}</title>
                </rect>
              ))}
              {showLabel && (
                <text
                  x={x + colW / 2}
                  y={H - 8}
                  textAnchor="middle"
                  className="fill-gray-600"
                  style={{ fontSize: 11 }}
                >
                  {day.slice(5)}
                </text>
              )}
            </g>
          )
        })}
      </svg>
    </div>
  )
}

export default function Exposure() {
  const { activeEnv } = useEnvironment()
  const [flagKeys, setFlagKeys] = useState<string[] | null>(null)
  const [keysError, setKeysError] = useState<string | null>(null)
  const [keysReload, setKeysReload] = useState(0)
  const [selected, setSelected] = useState<string>('')
  const [data, setData] = useState<ExposureResponse | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  // Load the set of flags that actually have impression data to pick from.
  useEffect(() => {
    if (!activeEnv) return
    let cancelled = false
    setKeysError(null)
    api.impressionStats(activeEnv.id)
      .then((stats: ImpressionStats[]) => {
        if (cancelled) return
        const keys = stats.map(s => s.flag_key)
        setFlagKeys(keys)
        setSelected(prev => (prev && keys.includes(prev) ? prev : keys[0] ?? ''))
      })
      .catch(e => {
        if (cancelled) return
        setFlagKeys([])
        setKeysError(e instanceof Error ? e.message : 'Could not load the flags with exposure data.')
      })
    return () => { cancelled = true }
  }, [activeEnv, keysReload])

  useEffect(() => {
    if (!activeEnv || !selected) {
      setData(null)
      setLoading(false)
      return
    }
    let cancelled = false
    setLoading(true)
    setError(null)
    api.exposure(activeEnv.id, selected)
      .then(d => { if (!cancelled) setData(d) })
      .catch(e => { if (!cancelled) setError(e instanceof Error ? e.message : 'Could not load exposure for this flag.') })
      .finally(() => { if (!cancelled) setLoading(false) })
    return () => { cancelled = true }
  }, [activeEnv, selected, keysReload])

  const order = useMemo(() => data?.variants.map(v => v.value) ?? [], [data])
  const colorFor = useCallback(
    (v: string) => {
      const idx = order.indexOf(v)
      return PALETTE[(idx < 0 ? 0 : idx) % PALETTE.length]
    },
    [order],
  )

  const retry = () => setKeysReload(k => k + 1)

  return (
    <div className="space-y-6">
      <PageHeader
        icon={PieChart}
        title="Exposure"
        description="Which users see which variant of a flag, from the evaluations your SDKs report."
        actions={
          flagKeys && flagKeys.length > 0 && (
            <div className="flex items-center gap-2">
              <label htmlFor="exposure-flag" className={labelClass}>
                Flag
              </label>
              <select
                id="exposure-flag"
                value={selected}
                onChange={e => setSelected(e.target.value)}
                className={`${selectClass} w-auto font-mono`}
              >
                {flagKeys.map(k => <option key={k} value={k}>{k}</option>)}
              </select>
            </div>
          )
        }
      />

      {flagKeys === null ? (
        <Loading label="Loading flags with exposure data…" />
      ) : keysError ? (
        <ErrorBanner message={keysError} onRetry={retry} />
      ) : flagKeys.length === 0 ? (
        <Card>
          <EmptyState
            icon={PieChart}
            title="No exposure data yet"
            description="Exposure appears once your SDKs report flag evaluations (impressions) for this environment. Turn on impression reporting in the SDK, then evaluate a flag."
            action={
              <Link to="/impressions" className={buttonClass('secondary')}>
                Open Impressions
              </Link>
            }
          />
        </Card>
      ) : loading ? (
        <Loading label="Loading exposure…" />
      ) : error ? (
        <ErrorBanner message={error} onRetry={retry} />
      ) : data ? (
        <>
          {/* Stats */}
          <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
            <StatCard label="Total evaluations" value={data.total_impressions.toLocaleString()} icon={Activity} />
            <StatCard label="Unique users" value={data.total_users.toLocaleString()} icon={Users} />
            <StatCard label="Distinct variants" value={data.variants.length} icon={Layers} />
          </div>

          {/* Variant breakdown */}
          <SectionCard title="Variant distribution" description="Share of evaluations that returned each value.">
            <ul className="space-y-4">
              {data.variants.map(v => {
                const pct = data.total_impressions > 0 ? (v.impressions / data.total_impressions) * 100 : 0
                return (
                  <li key={v.value}>
                    <div className="mb-1.5 flex items-center justify-between text-sm">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="h-3 w-3 shrink-0 rounded-sm" style={{ backgroundColor: colorFor(v.value) }} aria-hidden="true" />
                        <span className="truncate font-mono font-semibold text-gray-800">{v.value}</span>
                      </div>
                      <div className="flex shrink-0 items-center gap-4 text-xs tabular-nums text-gray-600">
                        <span className="font-semibold text-gray-900">{pct.toFixed(1)}%</span>
                        <span>{v.impressions.toLocaleString()} evaluations</span>
                        <span className="hidden sm:inline">{v.unique_users.toLocaleString()} users</span>
                      </div>
                    </div>
                    <div className="h-2.5 overflow-hidden rounded-full bg-gray-100" aria-hidden="true">
                      <div className="h-full rounded-full" style={{ width: `${pct}%`, backgroundColor: colorFor(v.value) }} />
                    </div>
                  </li>
                )
              })}
            </ul>
          </SectionCard>

          {/* Timeline */}
          <SectionCard title="Exposure over time" description="Evaluations per day, last 14 days.">
            <Timeline data={data.timeline} colorFor={colorFor} order={order} />
            <ul className="mt-4 flex flex-wrap gap-x-4 gap-y-1.5" aria-label="Legend">
              {data.variants.map(v => (
                <li key={v.value} className="flex items-center gap-1.5 text-xs text-gray-700">
                  <span className="h-2.5 w-2.5 rounded-sm" style={{ backgroundColor: colorFor(v.value) }} aria-hidden="true" />
                  <span className="font-mono">{v.value}</span>
                </li>
              ))}
            </ul>
          </SectionCard>
        </>
      ) : null}
    </div>
  )
}
