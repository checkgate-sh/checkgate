import { useCallback, useEffect, useState } from 'react'
import { GitPullRequest, CheckCircle2, XCircle, Ban, Clock } from 'lucide-react'
import { changeRequestsApi, type ChangeRequest, type ChangeRequestStatus } from '../api'
import { useEnvironment } from '../context/EnvironmentContext'
import { useAuth } from '../context/AuthContext'
import { P, useCan } from '../permissions'
import { PatchSummary } from '../components/PatchSummary'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  Loading,
  Notice,
  PageHeader,
  formatDateTime,
  labelClass,
  selectClass,
  useConfirm,
  usePrompt,
  useToast,
  type Tone,
} from '../components/ui'

const STATUS_LABEL: Record<ChangeRequestStatus, string> = {
  pending: 'Pending',
  approved: 'Approved',
  rejected: 'Rejected',
  cancelled: 'Withdrawn',
}

const STATUS_TONE: Record<ChangeRequestStatus, Tone> = {
  pending: 'warning',
  approved: 'success',
  rejected: 'danger',
  cancelled: 'neutral',
}

const FILTER_NOUN: Record<ChangeRequestStatus | '', string> = {
  pending: 'pending ',
  approved: 'approved ',
  rejected: 'rejected ',
  cancelled: 'withdrawn ',
  '': '',
}

export default function ChangeRequests() {
  const { activeEnv } = useEnvironment()
  const { session } = useAuth()
  const can = useCan()
  const confirm = useConfirm()
  const prompt = usePrompt()
  const toast = useToast()
  const [status, setStatus] = useState<ChangeRequestStatus | ''>('pending')
  const [requests, setRequests] = useState<ChangeRequest[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [actingId, setActingId] = useState<number | null>(null)

  const envId = activeEnv?.id
  const canApprove = can(P.changeApprove)

  const load = useCallback(async () => {
    if (!envId) return
    setLoading(true)
    setError(null)
    try {
      setRequests(await changeRequestsApi.list(envId, status || undefined))
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The change requests could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId, status])

  useEffect(() => { void load() }, [load])

  async function act(id: number, run: () => Promise<unknown>, done: string, failed: string) {
    setActingId(id)
    try {
      await run()
      toast.success(done)
      await load()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : failed)
    } finally {
      setActingId(null)
    }
  }

  async function handleApprove(cr: ChangeRequest) {
    if (!envId) return
    await act(cr.id, () => changeRequestsApi.approve(envId, cr.id), `Change to ${cr.flag_key} approved and applied.`, 'The change could not be approved.')
  }

  async function handleReject(cr: ChangeRequest) {
    if (!envId) return
    const reason = await prompt({
      title: `Reject the change to ${cr.flag_key}?`,
      message: 'The requester will see your reason. The flag stays as it is.',
      inputLabel: 'Reason',
      multiline: true,
      maxLength: 500,
      confirmLabel: 'Reject change',
      tone: 'danger',
    })
    if (reason === null) return
    await act(cr.id, () => changeRequestsApi.reject(envId, cr.id, reason || undefined), `Change to ${cr.flag_key} rejected.`, 'The change could not be rejected.')
  }

  async function handleCancel(cr: ChangeRequest) {
    if (!envId) return
    const ok = await confirm({
      title: 'Withdraw this change request?',
      message: `Your change to ${cr.flag_key} will not be applied. You can make it again later.`,
      confirmLabel: 'Withdraw request',
      tone: 'danger',
    })
    if (!ok) return
    await act(cr.id, () => changeRequestsApi.cancel(envId, cr.id), 'Change request withdrawn.', 'The change request could not be withdrawn.')
  }

  return (
    <div className="space-y-4">
      <PageHeader
        title="Change requests"
        icon={GitPullRequest}
        description={`Flag changes in ${activeEnv?.name ?? 'this environment'} that wait for approval. Someone other than the requester must review each one.`}
        actions={
          <div className="flex items-center gap-2">
            <label htmlFor="cr-status" className={labelClass}>Show</label>
            <select
              id="cr-status"
              value={status}
              onChange={e => setStatus(e.target.value as ChangeRequestStatus | '')}
              className={`${selectClass} w-auto`}
            >
              <option value="pending">Pending</option>
              <option value="approved">Approved</option>
              <option value="rejected">Rejected</option>
              <option value="cancelled">Withdrawn</option>
              <option value="">All</option>
            </select>
          </div>
        }
      />

      {!canApprove && (
        <Notice tone="info">
          You can follow change requests here. Approving or rejecting them needs permission to approve changes in this project.
        </Notice>
      )}

      {loading ? (
        <Loading label="Loading change requests…" />
      ) : error ? (
        <ErrorBanner message={error} onRetry={() => void load()} />
      ) : requests.length === 0 ? (
        <Card>
          <EmptyState
            icon={GitPullRequest}
            title={`No ${FILTER_NOUN[status]}change requests`}
            description={
              activeEnv?.require_approval
                ? 'When someone changes a flag in this environment, the change waits here until another person approves it.'
                : 'This environment applies flag changes straight away. Change requests appear here when an environment requires approval.'
            }
          />
        </Card>
      ) : (
        <ul className="space-y-3">
          {requests.map(cr => {
            // Nobody reviews their own request: the server refuses it for
            // administrators too, so the buttons are not offered.
            const isSelf = session?.user.email === cr.requested_by
            const canReview = !isSelf && canApprove
            const busy = actingId === cr.id
            return (
              <li key={cr.id}>
                <Card className="space-y-3 p-4">
                  <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
                    <div className="min-w-0">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono text-sm font-medium text-gray-900">{cr.flag_key}</span>
                        <Badge tone={STATUS_TONE[cr.status]}>{STATUS_LABEL[cr.status]}</Badge>
                        {cr.action === 'create' && <Badge tone="info">New flag</Badge>}
                      </div>
                      <p className="mt-1 text-xs text-gray-600">
                        Requested by {cr.requested_by} · {formatDateTime(cr.created_at)}
                        {cr.reviewed_by && ` · reviewed by ${cr.reviewed_by}`}
                      </p>
                      {cr.reason && <p className="mt-1 text-sm text-red-800">Reason: {cr.reason}</p>}
                    </div>
                    {cr.status === 'pending' && (
                      <div className="flex shrink-0 flex-wrap items-center gap-2">
                        {isSelf && (
                          <>
                            <span className="flex items-center gap-1 text-xs text-gray-600">
                              <Clock className="h-3.5 w-3.5" aria-hidden="true" /> Waiting for another reviewer
                            </span>
                            <Button
                              size="sm"
                              icon={<Ban className="h-3.5 w-3.5" aria-hidden="true" />}
                              disabled={busy}
                              onClick={() => void handleCancel(cr)}
                            >
                              Withdraw
                            </Button>
                          </>
                        )}
                        {canReview && (
                          <>
                            <Button
                              size="sm"
                              icon={<XCircle className="h-3.5 w-3.5" aria-hidden="true" />}
                              disabled={busy}
                              onClick={() => void handleReject(cr)}
                              aria-label={`Reject change to ${cr.flag_key}`}
                            >
                              Reject
                            </Button>
                            <Button
                              size="sm"
                              variant="primary"
                              icon={<CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />}
                              loading={busy}
                              onClick={() => void handleApprove(cr)}
                              aria-label={`Approve change to ${cr.flag_key}`}
                            >
                              Approve
                            </Button>
                          </>
                        )}
                      </div>
                    )}
                  </div>
                  <PatchSummary patch={cr.patch} action={cr.action} />
                </Card>
              </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}
