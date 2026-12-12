import { useCallback, useEffect, useState } from 'react'
import { LifeBuoy, X } from 'lucide-react'
import { groupsApi, ssoApi, type ApiUser, type RecoveryRequest, type UserAccess } from '../api'
import { useConfirmed } from '../pages/SsoAdmin'
import { memberSource } from '../pages/Groups'

/** A person's projects (own role and groups) and group memberships. */
export function UserAccessModal({ user, onClose }: { user: ApiUser; onClose: () => void }) {
  const [access, setAccess] = useState<UserAccess | null>(null)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')

  const load = useCallback(async () => {
    try {
      setAccess(await groupsApi.userAccess(user.id))
    } catch {
      setError('Could not load access.')
    }
  }, [user.id])

  useEffect(() => { void load() }, [load])
  const external = access?.groups.filter(g => g.source === 'provider' && !g.expired).length ?? 0

  return (
    <div role="dialog" aria-modal="true" aria-label={`Access of ${user.name}`} className="fixed inset-0 z-50 flex items-center justify-center bg-gray-900/30 p-4">
      <div className="w-full max-w-2xl max-h-[85vh] overflow-y-auto rounded-2xl bg-white shadow-premium p-6 space-y-4">
        <div className="flex items-start justify-between gap-3">
          <div>
            <p className="text-lg font-bold text-gray-900">Access of {user.name}</p>
            <p className="text-xs text-gray-500">{user.email}</p>
          </div>
          <button aria-label="Close" onClick={onClose} className="p-1.5 rounded-lg text-gray-500 hover:bg-gray-100"><X className="w-4 h-4" /></button>
        </div>
        <div aria-live="polite">
          {error && <p role="alert" className="text-sm text-red-700">{error}</p>}
          {notice && <p role="status" className="text-sm text-emerald-700">{notice}</p>}
        </div>
        {!access ? (
          <p className="text-sm text-gray-500">Loading…</p>
        ) : (
          <>
            {access.workspace_role === 'admin' && (
              <p className="text-sm text-gray-700">Workspace administrator: may do everything in every project.</p>
            )}
            <section aria-label="Projects">
              <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Projects</h3>
              {access.projects.length === 0 ? (
                <p className="text-sm text-gray-500">No project access of their own or through groups.</p>
              ) : (
                <table className="w-full text-xs">
                  <thead><tr className="text-left text-gray-400"><th className="py-1">Project</th><th>Own role</th><th>Through groups</th></tr></thead>
                  <tbody>
                    {access.projects.map(p => (
                      <tr key={p.project_id} className="border-t border-gray-50 align-top">
                        <td className="py-1.5 text-gray-800" title={p.permissions.join(', ')}>{p.project_name}</td>
                        <td className="text-gray-700">{p.direct?.role_name ?? '—'}</td>
                        <td className="text-gray-700">{p.groups.length === 0 ? '—' : p.groups.map(g => `${g.group_name}: ${g.role_name}`).join(', ')}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              )}
            </section>
            <section aria-label="Groups">
              <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Groups</h3>
              {access.groups.length === 0 ? (
                <p className="text-sm text-gray-500">In no group.</p>
              ) : (
                <ul className="space-y-1 text-sm">
                  {access.groups.map(g => (
                    <li key={`${g.group_id}-${g.provider_id ?? 'manual'}`}>
                      <span className="text-gray-900">{g.group_name}</span>{' '}
                      <span className="text-xs text-gray-500">{memberSource(g)}</span>
                    </li>
                  ))}
                </ul>
              )}
              {external > 0 && (
                <button
                  onClick={() => {
                    if (!confirm(`Remove ${user.name}'s group access from sign-in now? They get it back only at their next sign-in, if the provider still says so.`)) return
                    groupsApi.clearExternal(user.id)
                      .then(r => {
                        setNotice(`Removed ${r.memberships_removed} membership${r.memberships_removed === 1 ? '' : 's'}.`)
                        return load()
                      })
                      .catch(err => setError(err instanceof Error ? err.message : 'That did not work.'))
                  }}
                  className="mt-3 px-3 py-1.5 rounded-lg text-xs font-semibold text-rose-600 hover:bg-rose-50"
                >
                  Remove group access from sign-in
                </button>
              )}
            </section>
          </>
        )}
      </div>
    </div>
  )
}

/** Sign-in recovery for administrators: one asks, another approves. */
export function RecoveryRequests({ refreshKey }: { refreshKey: number }) {
  const [requests, setRequests] = useState<RecoveryRequest[]>([])
  const [approved, setApproved] = useState<string | null>(null)
  const [error, setError] = useState('')
  const { run, prompt } = useConfirmed('/users', 'Recovery approvals')

  const load = useCallback(async () => {
    try {
      setRequests(await ssoApi.recoveryRequests())
    } catch {
      setRequests([])
    }
  }, [])

  useEffect(() => { void load() }, [load, refreshKey])

  async function act(action: () => Promise<void>) {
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

  const pending = requests.filter(r => r.status === 'pending')
  if (pending.length === 0 && !approved && !error && !prompt) return null

  return (
    <div className="p-4 rounded-xl border border-amber-100 bg-amber-50/40 space-y-3">
      <p className="text-sm font-semibold text-gray-900 flex items-center gap-2"><LifeBuoy className="w-4 h-4 text-amber-600" /> Administrator sign-in recovery</p>
      <p className="text-xs text-gray-600">
        Recovering an administrator's sign-in needs a second administrator: not the one who asked, not the account itself,
        and an administrator since at least a day before the request. The administrator who asked holds the link; it works
        only after your approval. Approve only if you know who asked and why.
      </p>
      {prompt}
      <div aria-live="polite">{error && <p role="alert" className="text-sm text-red-700">{error}</p>}</div>
      {approved && (
        <p role="status" className="text-xs text-emerald-700">
          Approved. The link the requester holds for {approved} works now, once.
        </p>
      )}
      <ul className="space-y-2">
        {pending.map(r => (
          <li key={r.id} className="flex flex-wrap items-center gap-2 text-sm">
            <span className="flex-1 min-w-0">
              <span className="font-medium text-gray-900">{r.user_name}</span> <span className="text-gray-400">{r.user_email}</span>
              <span className="block text-xs text-gray-500">Asked by {r.requested_by_email ?? 'a former administrator'}; open until {new Date(r.expires_at).toLocaleString()}</span>
            </span>
            {r.can_approve && (
              <button
                onClick={() => void act(async () => {
                  await ssoApi.approveRecovery(r.id)
                  setApproved(r.user_email)
                })}
                className="px-3 py-1.5 rounded-lg text-xs font-bold text-white bg-brand-600 hover:bg-brand-700"
              >
                Approve
              </button>
            )}
            <button
              onClick={() => void act(() => ssoApi.rejectRecovery(r.id))}
              title="Reject it (or withdraw your own request)"
              className="px-3 py-1.5 rounded-lg text-xs font-semibold text-gray-600 hover:bg-gray-100"
            >
              Reject
            </button>
          </li>
        ))}
      </ul>
    </div>
  )
}
