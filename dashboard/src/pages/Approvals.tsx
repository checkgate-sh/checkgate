import { useCallback, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { History, ListChecks, LifeBuoy, ScrollText, ShieldCheck } from 'lucide-react'
import { adminGrantsApi, ssoApi, userApi, type AdminGrantRequest, type RecoveryRequest } from '../api'
import { useAuth } from '../context/AuthContext'
import { useConfirmed } from '../components/Reauth'
import { invalidatePendingApprovals } from '../hooks/usePendingApprovals'
import {
  Badge,
  Button,
  EmptyState,
  ErrorBanner,
  Loading,
  Notice,
  PageHeader,
  SectionCard,
  Table,
  Td,
  Th,
  useConfirm,
  useToast,
  type Tone,
  Timestamp,
} from '../components/ui'

/** What a request asks for, in plain words. */
export function requestTitle(r: AdminGrantRequest): string {
  switch (r.kind) {
    case 'promote':
      return `Make ${r.user_name ?? 'a deleted account'} a workspace administrator`
    case 'emergency_access':
      return `Give ${r.user_name ?? 'a deleted account'} emergency access`
    case 'reactivate':
      return `Reactivate ${r.user_name ?? 'a deleted account'}`
    case 'audit_retention':
      return `Keep audit events for ${retentionText(r.retention_days ?? null)}`
  }
}

/** "90 days", "1 year", "forever". */
export function retentionText(days: number | null): string {
  if (days == null) return 'forever'
  if (days % 365 === 0) return days === 365 ? '1 year' : `${days / 365} years`
  return `${days} days`
}

const STATUS: Record<AdminGrantRequest['status'], { label: string; tone: Tone }> = {
  pending: { label: 'Waiting', tone: 'warning' },
  approved: { label: 'Approved', tone: 'success' },
  rejected: { label: 'Rejected', tone: 'danger' },
  cancelled: { label: 'Withdrawn', tone: 'neutral' },
  expired: { label: 'Expired', tone: 'neutral' },
}

/**
 * Access → Approvals (v0.3.0 M7): every change that needs a second workspace
 * administrator, in one place: new administrators, emergency access,
 * reactivations, shorter audit retention, and administrator sign-in
 * recovery. The server enforces who may approve; this page explains it.
 */
export default function Approvals() {
  const { session } = useAuth()
  // The account id comes with the session (servers from M7); an older
  // server gives only the email, then the administrator-only user list.
  const sessionId = session?.user.accountId
  const [lookedUpId, setLookedUpId] = useState<number | undefined>(undefined)
  const email = session?.user.email
  useEffect(() => {
    if (sessionId !== undefined || !email) return
    let cancelled = false
    userApi
      .page({ q: email, limit: 5, offset: 0 })
      .then(p => {
        if (!cancelled) setLookedUpId(p.items.find(u => u.email.toLowerCase() === email.toLowerCase())?.id)
      })
      .catch(() => undefined)
    return () => {
      cancelled = true
    }
  }, [sessionId, email])
  const myId = sessionId ?? lookedUpId
  const [grants, setGrants] = useState<AdminGrantRequest[] | null>(null)
  const [recoveries, setRecoveries] = useState<RecoveryRequest[] | null>(null)
  const [error, setError] = useState('')
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Approvals', err =>
    toast.error(err instanceof Error ? err.message : 'That did not work.'),
  )

  const load = useCallback(async () => {
    setError('')
    const [g, r] = await Promise.allSettled([adminGrantsApi.list(), ssoApi.recoveryRequests()])
    if (g.status === 'fulfilled') setGrants(g.value)
    else {
      setGrants([])
      setError(g.reason instanceof Error ? g.reason.message : 'The approvals could not be loaded.')
    }
    setRecoveries(r.status === 'fulfilled' ? r.value : [])
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  async function act(action: () => Promise<void>, done: string) {
    try {
      await run(async () => {
        await action()
        toast.success(done)
        invalidatePendingApprovals()
        await load()
      })
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'That did not work.')
      await load()
    }
  }

  if (grants === null || recoveries === null) return <Loading />

  const pendingGrants = grants.filter(r => r.status === 'pending')
  const pendingRecoveries = recoveries.filter(r => r.status === 'pending')
  const history = grants.filter(r => r.status !== 'pending')
  const waiting = pendingGrants.length + pendingRecoveries.length

  return (
    <div className="space-y-6">
      <PageHeader
        icon={ListChecks}
        title="Approvals"
        description="Changes that need a second workspace administrator. Approve only what you expected and can explain."
      />
      {prompt}
      <ErrorBanner message={error} onRetry={() => void load()} />

      <Notice tone="info" title="Who can approve">
        Another workspace administrator: not the one who asked, not the account concerned, and an administrator without
        interruption since at least a day before the request, after a recent sign-in. Requests expire after seven days.
        Approving applies the change at once and is recorded in the{' '}
        <Link to="/audit-log" className="font-medium underline underline-offset-2">audit log</Link>.
      </Notice>

      <SectionCard
        icon={ShieldCheck}
        title="Waiting for a decision"
        description={waiting === 0 ? undefined : `${waiting} waiting`}
        bodyClassName=""
      >
        {pendingGrants.length === 0 ? (
          <EmptyState
            title="Nothing is waiting"
            description="Making someone an administrator, giving emergency access, reactivating an administrator or shortening how long audit events are kept will appear here for a second administrator."
          />
        ) : (
          <ul className="divide-y divide-gray-200">
            {pendingGrants.map(r => {
              const mine = myId !== undefined && r.requested_by === myId
              const self = myId !== undefined && r.user_id === myId
              return (
                <li key={r.id} className="flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-center">
                  <div className="min-w-0 flex-1">
                    <p className="font-medium text-gray-900">{requestTitle(r)}</p>
                    <p className="mt-0.5 text-sm text-gray-600">
                      {r.user_email && <span className="mr-2">{r.user_email}</span>}
                      Asked by {mine ? 'you' : r.requested_by_name ?? 'a former administrator'} <Timestamp value={r.created_at} format="relative" />
                      {' · '}expires <Timestamp value={r.expires_at} />
                    </p>
                    {r.kind === 'audit_retention' && (
                      <p className="mt-1 text-sm text-gray-700">
                        Once approved, events older than {retentionText(r.retention_days ?? null)} are deleted at the next
                        hourly pass. Deleted events cannot be recovered.
                      </p>
                    )}
                    {(mine || self) && (
                      <p className="mt-1 text-sm text-gray-700">
                        {mine ? 'You asked for this, so another administrator must approve it.' : 'This is about your account, so another administrator must approve it.'}
                      </p>
                    )}
                  </div>
                  <div className="flex shrink-0 gap-2">
                    {!mine && !self && (
                      <Button
                        variant="primary"
                        size="sm"
                        onClick={async () => {
                          const ok = await confirm({
                            title: 'Approve this change?',
                            message: `${requestTitle(r)}. It takes effect immediately.`,
                            confirmLabel: 'Approve',
                            tone: r.kind === 'audit_retention' ? 'danger' : 'default',
                          })
                          if (ok) await act(() => adminGrantsApi.approve(r.id), 'Approved and applied.')
                        }}
                      >
                        Approve
                      </Button>
                    )}
                    <Button
                      size="sm"
                      onClick={async () => {
                        const ok = await confirm({
                          title: mine ? 'Withdraw your request?' : 'Reject this request?',
                          message: 'Nothing changes. Someone can ask again later.',
                          confirmLabel: mine ? 'Withdraw' : 'Reject',
                        })
                        if (ok) await act(() => adminGrantsApi.reject(r.id), mine ? 'Request withdrawn.' : 'Request rejected.')
                      }}
                    >
                      {mine ? 'Withdraw' : 'Reject'}
                    </Button>
                  </div>
                </li>
              )
            })}
          </ul>
        )}
      </SectionCard>

      <SectionCard
        icon={LifeBuoy}
        title="Administrator sign-in recovery"
        description="An administrator who lost their single sign-on access asks for a one-time link; it works only after a second administrator approves."
        bodyClassName=""
      >
        {pendingRecoveries.length === 0 ? (
          <EmptyState title="No recovery requests" />
        ) : (
          <ul className="divide-y divide-gray-200">
            {pendingRecoveries.map(r => (
              <li key={r.id} className="flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-center">
                <div className="min-w-0 flex-1">
                  <p className="font-medium text-gray-900">Recover sign-in for {r.user_name}</p>
                  <p className="mt-0.5 text-sm text-gray-600">
                    {r.user_email} · asked by {r.requested_by_email ?? 'a former administrator'} · expires <Timestamp value={r.expires_at} />
                  </p>
                </div>
                <div className="flex shrink-0 gap-2">
                  {r.can_approve && (
                    <Button
                      variant="primary"
                      size="sm"
                      onClick={async () => {
                        const ok = await confirm({
                          title: `Approve recovery for ${r.user_name}?`,
                          message: 'The link the requester holds starts to work, once. Approve only if you know who asked and why.',
                          confirmLabel: 'Approve',
                        })
                        if (ok) await act(() => ssoApi.approveRecovery(r.id), `Approved. The link for ${r.user_email} works now, once.`)
                      }}
                    >
                      Approve
                    </Button>
                  )}
                  <Button
                    size="sm"
                    onClick={async () => {
                      const ok = await confirm({ title: 'Reject this recovery request?', confirmLabel: 'Reject' })
                      if (ok) await act(() => ssoApi.rejectRecovery(r.id), 'Recovery request rejected.')
                    }}
                  >
                    Reject
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </SectionCard>

      <SectionCard icon={History} title="Decided in the last 30 days" bodyClassName="">
        {history.length === 0 ? (
          <EmptyState title="No decisions yet" />
        ) : (
          <Table
            caption="Decided requests"
            head={
              <>
                <Th>Change</Th>
                <Th>Result</Th>
                <Th>Asked by</Th>
                <Th>Decided</Th>
              </>
            }
          >
            {history.map(r => (
              <tr key={r.id}>
                <Td className="min-w-[16rem]">{requestTitle(r)}</Td>
                <Td><Badge tone={STATUS[r.status].tone}>{STATUS[r.status].label}</Badge></Td>
                <Td>{r.requested_by_name ?? '—'}</Td>
                <Td className="whitespace-nowrap">
                  {r.decided_by_name ? `${r.decided_by_name}, ` : ''}
                  <Timestamp value={r.decided_at} />
                </Td>
              </tr>
            ))}
          </Table>
        )}
      </SectionCard>

      <p className="flex items-center gap-2 text-sm text-gray-600">
        <ScrollText className="h-4 w-4" aria-hidden="true" />
        Every request and decision is in the <Link to="/audit-log" className="font-medium text-brand-700 underline underline-offset-2">audit log</Link> (category Administrators).
      </p>
    </div>
  )
}
