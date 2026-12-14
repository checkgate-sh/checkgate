import { useCallback, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { CalendarClock, Trash2 } from 'lucide-react'
import { scheduledApi } from '../api'
import { useEnvironment } from '../context/EnvironmentContext'
import { P, useCan } from '../permissions'
import type { ScheduledChange } from '../types'
import { PatchSummary } from '../components/PatchSummary'
import {
  Badge,
  Card,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  PageHeader,
  SectionCard,
  buttonClass,
  formatDateTime,
  useConfirm,
  useToast,
  Timestamp,
} from '../components/ui'

function StatusBadge({ sc }: { readonly sc: ScheduledChange }) {
  if (sc.executed_at) return <Badge>Applied</Badge>
  if (new Date(sc.scheduled_at).getTime() < Date.now()) return <Badge tone="warning">Due now</Badge>
  return <Badge tone="brand">Scheduled</Badge>
}

function flagLink(key: string) {
  return `/flags?edit=${encodeURIComponent(key)}`
}

export default function Scheduled() {
  const { activeEnv } = useEnvironment()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const [changes, setChanges] = useState<ScheduledChange[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<string | null>(null)

  const envId = activeEnv?.id
  const canWrite = can(P.flagWrite) && (!activeEnv?.protected || can(P.flagWriteProtected))

  const load = useCallback(async () => {
    if (!envId) return
    setLoading(true)
    setError(null)
    try {
      setChanges(await scheduledApi.list(envId))
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The scheduled changes could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId])

  useEffect(() => {
    void load()
  }, [load])

  async function handleDelete(sc: ScheduledChange) {
    if (!envId) return
    const ok = await confirm({
      title: `Cancel the scheduled change to ${sc.flag_key}?`,
      message: `It was due ${formatDateTime(sc.scheduled_at)}. The flag will stay as it is.`,
      confirmLabel: 'Cancel change',
      cancelLabel: 'Keep it',
      tone: 'danger',
    })
    if (!ok) return
    setDeleting(sc.id)
    try {
      await scheduledApi.delete(envId, sc.id)
      setChanges(c => c.filter(x => x.id !== sc.id))
      toast.success(`Scheduled change to ${sc.flag_key} canceled.`)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'The scheduled change could not be canceled.')
    } finally {
      setDeleting(null)
    }
  }

  const pending = changes.filter(c => !c.executed_at)
  const done = changes.filter(c => c.executed_at)

  return (
    <div className="space-y-6">
      <PageHeader
        title="Scheduled changes"
        icon={CalendarClock}
        description={`Flag changes queued to apply automatically in ${activeEnv?.name ?? 'this environment'}. To schedule one, open a flag and use its Scheduled changes section.`}
        actions={
          <Link to="/flags" className={buttonClass('secondary')}>
            Go to flags
          </Link>
        }
      />

      {loading ? (
        <Loading label="Loading scheduled changes…" />
      ) : error ? (
        <ErrorBanner message={error} onRetry={() => void load()} />
      ) : changes.length === 0 ? (
        <Card>
          <EmptyState
            icon={CalendarClock}
            title="No scheduled changes in this environment"
            description={
              <>
                Turn a flag on, change its rollout or update its rules at a set time. Open a flag from{' '}
                <Link to="/flags" className="font-medium text-brand-700 underline underline-offset-2">Flags</Link>{' '}
                and add a change in its <strong>Scheduled changes</strong> section.
              </>
            }
          />
        </Card>
      ) : (
        <>
          {pending.length > 0 && (
            <SectionCard title={`Upcoming (${pending.length})`} bodyClassName="">
              <ul className="divide-y divide-gray-100">
                {pending.map(sc => (
                  <li key={sc.id} className="flex gap-4 px-5 py-4">
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <Link to={flagLink(sc.flag_key)} className="font-mono font-semibold text-brand-700 hover:underline">
                          {sc.flag_key}
                        </Link>
                        <StatusBadge sc={sc} />
                      </div>
                      <p className="text-xs text-gray-600">
                        Applies <strong className="text-gray-800"><Timestamp value={sc.scheduled_at} /></strong>
                      </p>
                      <PatchSummary patch={sc.patch} />
                    </div>
                    {canWrite && (
                      <div className="shrink-0">
                        <IconButton
                          label={`Cancel scheduled change to ${sc.flag_key}`}
                          icon={<Trash2 />}
                          tone="danger"
                          disabled={deleting === sc.id}
                          onClick={() => void handleDelete(sc)}
                        />
                      </div>
                    )}
                  </li>
                ))}
              </ul>
            </SectionCard>
          )}

          {done.length > 0 && (
            <SectionCard title={`Applied (${done.length})`} bodyClassName="">
              <ul className="divide-y divide-gray-100">
                {done.map(sc => (
                  <li key={sc.id} className="space-y-1.5 px-5 py-4">
                    <div className="flex flex-wrap items-center gap-2">
                      <Link to={flagLink(sc.flag_key)} className="font-mono font-semibold text-gray-800 hover:underline">
                        {sc.flag_key}
                      </Link>
                      <StatusBadge sc={sc} />
                    </div>
                    <p className="text-xs text-gray-600">
                      Applied <Timestamp value={sc.executed_at} /> · scheduled for <Timestamp value={sc.scheduled_at} />
                    </p>
                    <PatchSummary patch={sc.patch} />
                  </li>
                ))}
              </ul>
            </SectionCard>
          )}
        </>
      )}
    </div>
  )
}
