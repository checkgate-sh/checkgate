import { useCallback, useEffect, useMemo, useState } from 'react'
import { Link } from 'react-router-dom'
import { History, Plus, Minus, ArrowUpRight, Archive, ArchiveRestore, Pencil } from 'lucide-react'
import { auditApi } from '../api'
import type { AuditEntry } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import { PatchSummary } from '../components/PatchSummary'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  Loading,
  PageHeader,
  Pagination,
  formatDateTime,
  inputClass,
  labelClass,
  type Tone,
} from '../components/ui'

const ACTIONS: Record<AuditEntry['action'], { label: string; tone: Tone; icon: typeof Plus }> = {
  CREATE: { label: 'Created', tone: 'success', icon: Plus },
  UPDATE: { label: 'Changed', tone: 'info', icon: Pencil },
  DELETE: { label: 'Deleted', tone: 'danger', icon: Minus },
  PROMOTE: { label: 'Copied to another environment', tone: 'brand', icon: ArrowUpRight },
  ARCHIVE: { label: 'Archived', tone: 'neutral', icon: Archive },
  UNARCHIVE: { label: 'Restored', tone: 'warning', icon: ArchiveRestore },
}

/** Bookkeeping fields that change on every save and mean nothing to a reader. */
const IGNORED_FIELDS = new Set(['id', 'environment_id', 'created_at', 'updated_at', 'version', 'key'])

/** The fields an update changed, with their new values (for {@link PatchSummary}). */
function changedFields(entry: AuditEntry): Record<string, unknown> | null {
  if (entry.action !== 'UPDATE' || !entry.before_data || !entry.after_data) return null
  const before = entry.before_data
  const after = entry.after_data
  const out: Record<string, unknown> = {}
  for (const k of new Set([...Object.keys(before), ...Object.keys(after)])) {
    if (IGNORED_FIELDS.has(k)) continue
    if (JSON.stringify(before[k]) !== JSON.stringify(after[k])) out[k] = after[k] ?? null
  }
  return Object.keys(out).length > 0 ? out : null
}

function PromoteSummary({ entry, envMap }: { readonly entry: AuditEntry; readonly envMap: Map<string, string> }) {
  if (entry.action !== 'PROMOTE' || !entry.metadata) return null
  const meta = entry.metadata as Record<string, string>
  const name = (id: string) => envMap.get(id) ?? 'an environment in another project'
  if (!meta.to_env_id) return null
  return (
    <p className="mt-1 text-xs text-gray-600">
      {meta.from_env_id && (
        <>
          From <span className="font-medium text-gray-800">{name(meta.from_env_id)}</span>{' '}
        </>
      )}
      to <span className="font-medium text-gray-800">{name(meta.to_env_id)}</span>
    </p>
  )
}

const PAGE_SIZE = 50

export default function AuditLog() {
  const { activeEnv, environments } = useEnvironment()
  const envId = activeEnv?.id
  const [entries, setEntries] = useState<AuditEntry[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [flagKey, setFlagKey] = useState('')
  /** The filter the list was loaded with (the input may have changed since). */
  const [applied, setApplied] = useState('')
  const [offset, setOffset] = useState(0)
  const [hasMore, setHasMore] = useState(false)

  const envMap = useMemo(() => new Map(environments.map(e => [e.id, e.name])), [environments])

  const load = useCallback(
    async (nextOffset: number, filterKey: string) => {
      if (!envId) return
      setLoading(true)
      setError(null)
      try {
        const data = await auditApi.list(envId, {
          flagKey: filterKey || undefined,
          limit: PAGE_SIZE + 1,
          offset: nextOffset,
        })
        setHasMore(data.length > PAGE_SIZE)
        setEntries(data.slice(0, PAGE_SIZE))
        setOffset(nextOffset)
        setApplied(filterKey)
      } catch (e) {
        setError(e instanceof Error ? e.message : 'The flag history could not be loaded.')
      } finally {
        setLoading(false)
      }
    },
    [envId],
  )

  useEffect(() => {
    void load(0, '')
  }, [load])

  function handleSearch(e: React.FormEvent) {
    e.preventDefault()
    void load(0, flagKey.trim())
  }

  return (
    <div className="space-y-4">
      <PageHeader
        title="Flag history"
        icon={History}
        description={`Every change to flags in ${activeEnv?.name ?? 'this environment'}: who made it, when, and what changed.`}
      />

      <form onSubmit={handleSearch} role="search" className="flex flex-col gap-2 sm:flex-row sm:items-end">
        <div className="w-full sm:max-w-sm">
          <label htmlFor="flag-history-filter" className={labelClass}>Flag key</label>
          <input
            id="flag-history-filter"
            type="search"
            placeholder="e.g. new-checkout"
            value={flagKey}
            onChange={e => setFlagKey(e.target.value)}
            className={`${inputClass} mt-1.5`}
          />
        </div>
        <Button type="submit" variant="secondary">Filter</Button>
        {applied && (
          <Button
            variant="ghost"
            onClick={() => {
              setFlagKey('')
              void load(0, '')
            }}
          >
            Show all flags
          </Button>
        )}
      </form>

      <Card>
        {loading ? (
          <Loading label="Loading flag history…" />
        ) : error ? (
          <div className="p-4">
            <ErrorBanner message={error} onRetry={() => void load(offset, applied)} />
          </div>
        ) : entries.length === 0 ? (
          <EmptyState
            icon={History}
            title={applied ? `No changes recorded for ${applied}` : 'No flag changes yet'}
            description={
              applied ? (
                'Check the key, or show all flags.'
              ) : (
                <>
                  Each time someone creates, changes, archives or copies a flag, it is recorded here.{' '}
                  <Link to="/flags" className="font-medium text-brand-700 underline underline-offset-2">Go to flags</Link>
                </>
              )
            }
          />
        ) : (
          <>
            <ul className="divide-y divide-gray-100">
              {entries.map(entry => {
                const a = ACTIONS[entry.action]
                const Icon = a.icon
                const changes = changedFields(entry)
                return (
                  <li key={entry.id} className="flex flex-col gap-2 px-5 py-4 sm:flex-row sm:items-start sm:gap-4">
                    <span className="mt-0.5 hidden h-7 w-7 shrink-0 items-center justify-center rounded-full border border-gray-200 bg-gray-50 text-gray-700 sm:flex" aria-hidden="true">
                      <Icon className="h-3.5 w-3.5" />
                    </span>
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <Link to={`/flags?edit=${encodeURIComponent(entry.flag_key)}`} className="font-mono text-sm font-semibold text-brand-700 hover:underline">
                          {entry.flag_key}
                        </Link>
                        <Badge tone={a.tone}>{a.label}</Badge>
                      </div>
                      {changes && <PatchSummary patch={changes} className="mt-1.5" />}
                      <PromoteSummary entry={entry} envMap={envMap} />
                    </div>
                    <div className="shrink-0 text-xs text-gray-600 sm:text-right">
                      <p className="font-medium text-gray-800">{entry.actor_email ?? 'An SDK key or automation'}</p>
                      <p className="mt-0.5 tabular-nums">{formatDateTime(entry.created_at)}</p>
                    </div>
                  </li>
                )
              })}
            </ul>
          </>
        )}
        {!loading && !error && (entries.length > 0 || offset > 0) && (
          <Pagination
            offset={offset}
            pageSize={PAGE_SIZE}
            count={entries.length}
            total={hasMore ? undefined : offset + entries.length}
            onChange={next => void load(next, applied)}
            noun="changes"
          />
        )}
      </Card>
    </div>
  )
}
