import { useState, useEffect, useCallback } from 'react'
import { UserPlus, Trash2, Shield, Eye, EyeOff, X, Pencil, Ban, RotateCcw, MonitorSmartphone, LifeBuoy, Link2, Layers } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import { ssoApi, userApi, type ApiUser, type SessionInfo } from '../api'
import { CopyButton, useConfirmed } from './SsoAdmin'
import type { UserRole } from '../types'
import { describeDevice, timeAgo } from './Account'
import { AdminGrantRequests, RecoveryRequests, UserAccessModal } from '../components/UserAccess'

const inputClass =
  'w-full bg-white border border-gray-100 rounded-xl px-4 py-2.5 text-gray-900 placeholder-gray-400 text-sm focus:outline-none focus:ring-4 focus:ring-brand-500/10 focus:border-brand-500/30 transition-all shadow-premium'

function RoleBadge({ role }: { role: string }) {
  if (role === 'admin') {
    return (
      <span className="inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-[10px] font-bold uppercase tracking-wide bg-brand-50 text-brand-700 ring-1 ring-brand-200">
        <Shield className="w-2 h-2" /> Admin
      </span>
    )
  }
  if (role === 'editor') {
    return (
      <span className="inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-[10px] font-bold uppercase tracking-wide bg-blue-50 text-blue-700 ring-1 ring-blue-200">
        <Pencil className="w-2 h-2" /> Editor
      </span>
    )
  }
  return (
    <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium bg-gray-100 text-gray-600 ring-1 ring-gray-200">
      <Eye className="w-3 h-3" /> Viewer
    </span>
  )
}

export function StatusBadge({ user }: { user: ApiUser }) {
  if (user.disabled_at) {
    return (
      <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium bg-amber-50 text-amber-800 ring-1 ring-amber-200">
        <Ban className="w-3 h-3" /> Disabled
      </span>
    )
  }
  return (
    <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium bg-emerald-50 text-emerald-700 ring-1 ring-emerald-200">
      Active
    </span>
  )
}

/** An administrator's view of one person's signed-in sessions. */
function SessionsModal({ user, onClose, onChanged }: {
  user: ApiUser
  onClose: () => void
  onChanged: () => void
}) {
  const [sessions, setSessions] = useState<SessionInfo[] | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)

  const load = useCallback(async () => {
    try {
      setSessions(await userApi.sessions(user.id))
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load sessions.')
    }
  }, [user.id])

  useEffect(() => { void load() }, [load])

  async function endOne(s: SessionInfo) {
    setBusy(true)
    try {
      await userApi.revokeSession(user.id, s.id)
      setSessions(prev => prev?.filter(x => x.id !== s.id) ?? null)
      onChanged()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not sign out that session.')
    } finally {
      setBusy(false)
    }
  }

  async function endAll() {
    if (!confirm(`Sign ${user.name} out everywhere? They can sign in again unless you also disable the account.`)) return
    setBusy(true)
    try {
      await userApi.revokeSessions(user.id)
      setSessions([])
      onChanged()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not sign out.')
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center p-4" role="dialog" aria-modal="true" aria-labelledby="sessions-title">
      <div className="absolute inset-0 bg-gray-900/40 backdrop-blur-sm" onClick={onClose} />
      <div className="relative bg-white border border-gray-50 shadow-premium-xl rounded-2xl w-full max-w-lg">
        <div className="flex items-center justify-between px-6 py-5 border-b border-gray-50">
          <h3 id="sessions-title" className="text-gray-900 font-display font-bold text-lg">
            {user.name}'s sessions
          </h3>
          <button
            onClick={onClose}
            className="p-1.5 rounded-lg text-gray-500 hover:text-gray-900 hover:bg-gray-100 transition-colors"
            aria-label="Close"
          >
            <X className="w-4 h-4" />
          </button>
        </div>
        <div className="p-5">
          {error && <p role="alert" className="text-rose-600 text-sm mb-3">{error}</p>}
          {sessions === null ? (
            <p className="text-gray-400 text-sm">Loading…</p>
          ) : sessions.length === 0 ? (
            <p className="text-gray-500 text-sm">Not signed in anywhere.</p>
          ) : (
            <ul className="divide-y divide-gray-50">
              {sessions.map(s => (
                <li key={s.id} className="flex items-center justify-between gap-3 py-2.5">
                  <div className="min-w-0">
                    <p className="text-gray-900 text-sm font-medium">
                      {describeDevice(s.user_agent)}
                      {s.current && <span className="ml-2 text-xs font-normal text-gray-400">(this browser)</span>}
                    </p>
                    <p className="text-gray-500 text-xs">
                      {s.client_ip ?? 'Unknown address'} · last active {timeAgo(s.last_seen_at)}
                    </p>
                  </div>
                  <button
                    onClick={() => void endOne(s)}
                    disabled={busy}
                    className="shrink-0 px-3 py-1.5 rounded-lg text-xs font-semibold text-gray-600 hover:text-rose-600 hover:bg-rose-50 disabled:opacity-50"
                    aria-label={`Sign out ${describeDevice(s.user_agent)}`}
                  >
                    Sign out
                  </button>
                </li>
              ))}
            </ul>
          )}
          <div className="flex justify-end gap-3 pt-4">
            <button
              onClick={() => void endAll()}
              disabled={busy || !sessions || sessions.length === 0}
              className="px-4 py-2.5 rounded-xl text-sm font-semibold text-rose-600 bg-rose-50 hover:bg-rose-100 disabled:opacity-50"
            >
              Sign out everywhere
            </button>
          </div>
        </div>
      </div>
    </div>
  )
}

interface AddUserModalProps {
  onClose: () => void
  onAdd: (name: string, email: string, role: UserRole, password: string) => Promise<void>
}

function AddUserModal({ onClose, onAdd }: AddUserModalProps) {
  const [name, setName] = useState('')
  const [email, setEmail] = useState('')
  const [role, setRole] = useState<UserRole>('viewer')
  const [password, setPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault()
    if (!name.trim() || !email.trim()) {
      setError('Name and email are required.')
      return
    }
    if (password.length < 8) {
      setError('Password must be at least 8 characters.')
      return
    }
    setSaving(true)
    try {
      await onAdd(name.trim(), email.trim(), role, password)
      onClose()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to add user.')
    } finally {
      setSaving(false)
    }
  }

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center p-4">
      <div className="absolute inset-0 bg-gray-900/40 backdrop-blur-sm" onClick={onClose} />
      <div className="relative bg-white border border-gray-50 shadow-premium-xl rounded-2xl w-full max-w-md">
        <div className="flex items-center justify-between px-6 py-5 border-b border-gray-50">
          <h3 className="text-gray-900 font-display font-bold text-lg">Add user</h3>
          <button
            onClick={onClose}
            className="p-1.5 rounded-lg text-gray-500 hover:text-gray-900 hover:bg-gray-100 transition-colors"
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <form onSubmit={e => void handleSubmit(e)} className="p-5 space-y-4">
          {error && (
            <div className="p-3 rounded-lg bg-red-50 border border-red-200 text-red-600 text-sm">
              {error}
            </div>
          )}

          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1.5">Full name</label>
            <input
              type="text"
              value={name}
              onChange={e => { setName(e.target.value); setError('') }}
              placeholder="Jane Smith"
              className={inputClass}
              autoFocus
            />
          </div>

          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1.5">Email address</label>
            <input
              type="email"
              value={email}
              onChange={e => { setEmail(e.target.value); setError('') }}
              placeholder="jane@company.com"
              className={inputClass}
            />
          </div>

          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1.5">Password</label>
            <div className="relative">
              <input
                type={showPassword ? 'text' : 'password'}
                value={password}
                onChange={e => { setPassword(e.target.value); setError('') }}
                placeholder="Min. 8 characters"
                className={inputClass}
              />
              <button
                type="button"
                onClick={() => setShowPassword(s => !s)}
                className="absolute right-3 top-1/2 -translate-y-1/2 text-gray-400 hover:text-gray-700 transition-colors"
                aria-label={showPassword ? 'Hide password' : 'Show password'}
              >
                {showPassword ? <EyeOff className="w-4 h-4" /> : <Eye className="w-4 h-4" />}
              </button>
            </div>
            <p className="mt-1 text-xs text-gray-400">The user will use this to log in.</p>
          </div>

          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1.5">Role</label>
            <div className="flex gap-2">
              {(['admin', 'editor', 'viewer'] as UserRole[]).map(r => (
                <button
                  key={r}
                  type="button"
                  onClick={() => setRole(r)}
                  className={`flex-1 py-2.5 px-3 rounded-xl border text-sm font-bold transition-all capitalize ${
                    role === r
                      ? 'bg-brand-600 border-brand-600 text-white shadow-md shadow-brand-100'
                      : 'bg-white border-gray-100 text-gray-500 hover:border-gray-200 hover:text-gray-900'
                  }`}
                >
                  {r.charAt(0).toUpperCase() + r.slice(1)}
                </button>
              ))}
            </div>
            <p className="mt-1.5 text-xs text-gray-500">
              {role === 'admin'
                ? 'Full access: flags, environments, users, and SDK keys.'
                : role === 'editor'
                ? 'Can create, edit, and delete flags. Cannot manage users or settings.'
                : 'Read-only access to flags and environments.'}
            </p>
          </div>

          <div className="flex gap-3 pt-1">
            <button
              type="button"
              onClick={onClose}
              className="flex-1 py-2.5 px-4 bg-gray-100 hover:bg-gray-200 text-gray-700 text-sm font-medium rounded-lg transition-colors"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={saving}
              className="flex-1 py-3 px-4 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl transition-all shadow-lg shadow-brand-200 hover:shadow-brand-300 hover:-translate-y-0.5"
            >
              {saving ? '…' : 'Add user'}
            </button>
          </div>
        </form>
      </div>
    </div>
  )
}

export default function Users() {
  const { session } = useAuth()
  const [users, setUsers] = useState<ApiUser[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [showModal, setShowModal] = useState(false)
  const [sessionsOf, setSessionsOf] = useState<ApiUser | null>(null)
  const [invite, setInvite] = useState<{ user: ApiUser; url: string; expires_at: string } | null>(null)
  const [awaiting, setAwaiting] = useState<{ user: ApiUser; url: string; expires_at: string } | null>(null)
  const [accessOf, setAccessOf] = useState<ApiUser | null>(null)
  const [recoveryKey, setRecoveryKey] = useState(0)
  const [grantKey, setGrantKey] = useState(0)
  const [pendingNotice, setPendingNotice] = useState('')
  const { run, prompt } = useConfirmed()

  /** A change that another administrator must approve (M5): say so, refresh the list. */
  function awaitApproval(what: string, request: unknown) {
    if (!request) return
    setPendingNotice(`${what}: waiting for another administrator to approve. It applies once approved.`)
    setGrantKey(k => k + 1)
  }

  const isAdmin = session?.user.role === 'admin'

  /** Workspace role. Members get what their project roles give them; admin is everything. */
  async function changeRole(user: ApiUser, role: string) {
    const text = role === 'admin'
      ? `Make ${user.name} a workspace administrator? They get every permission in every project.`
      : user.role === 'admin'
        ? `Remove workspace administrator from ${user.name}? They keep only their project roles.`
        : null
    if (text && !confirm(text)) return
    setError('')
    try {
      await run(async () => {
        const r = await userApi.setRole(user.id, role)
        awaitApproval(`Make ${user.name} an administrator`, r.admin_grant_request)
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not change the role.')
    }
  }

  async function toggleEmergency(user: ApiUser) {
    const enable = !user.emergency_access
    const text = enable
      ? `Give ${user.name} emergency access? They can sign in with their password even when single sign-on is required.`
      : `Remove emergency access from ${user.name}? If single sign-on is required, their password sessions end now.`
    if (!confirm(text)) return
    setError('')
    try {
      await run(async () => {
        const r = await ssoApi.setEmergencyAccess(user.id, enable)
        awaitApproval(`Emergency access for ${user.name}`, r.admin_grant_request)
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not change emergency access.')
    }
  }

  async function createInvite(user: ApiUser) {
    setError('')
    try {
      await run(async () => {
        const r = await ssoApi.createInvite(user.id)
        if (r.status === 'approval_required') {
          // An administrator: the requester (this administrator) holds the
          // link; it works only after another administrator approves, and the
          // approver never sees it (M4 maker–checker).
          setInvite(null)
          setAwaiting({ user, url: r.url, expires_at: r.expires_at })
          setRecoveryKey(k => k + 1)
        } else {
          setAwaiting(null)
          setInvite({ user, url: r.url, expires_at: r.expires_at })
        }
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not create an invite.')
    }
  }

  const load = useCallback(async () => {
    setError('')
    try {
      setUsers(await userApi.list())
    } catch {
      setError('Failed to load users.')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  async function handleAdd(name: string, email: string, role: UserRole, password: string) {
    const created = await userApi.create({ name, email, role, password })
    awaitApproval(`${created.name} was added as a member. Administrator access`, created.admin_grant_request)
    setUsers(prev => [...prev, created])
  }

  async function handleRemove(user: ApiUser) {
    if (user.email === session?.user.email) {
      alert("You can't remove your own account.")
      return
    }
    if (!confirm('Remove this user? They will be unable to log in.')) return
    try {
      await userApi.remove(user.id)
      setUsers(prev => prev.filter(u => u.id !== user.id))
    } catch (err) {
      alert(err instanceof Error ? err.message : 'Failed to remove user.')
    }
  }

  async function handleDisable(user: ApiUser) {
    if (!confirm(
      `Disable ${user.name}? They are signed out everywhere at once and cannot sign in. ` +
      'Their personal access tokens stop working until you reactivate the account.',
    )) return
    try {
      await userApi.disable(user.id)
      await load()
    } catch (err) {
      alert(err instanceof Error && !/^\d|Conflict|Unprocessable/.test(err.message) ? err.message : 'Could not disable this account. The workspace needs at least one active administrator, and while single sign-on is required, at least one emergency administrator.')
    }
  }

  async function handleEnable(user: ApiUser) {
    if (!confirm(`Reactivate ${user.name}? They can sign in again, and their personal access tokens work again.`)) return
    try {
      const r = await userApi.enable(user.id)
      awaitApproval(`Reactivate ${user.name}`, r.admin_grant_request)
      await load()
    } catch (err) {
      alert(err instanceof Error ? err.message : 'Could not reactivate this account.')
    }
  }

  if (loading) {
    return (
      <div className="flex items-center justify-center h-40 text-gray-400 text-sm">Loading…</div>
    )
  }

  if (error) {
    return (
      <div className="flex items-center justify-center h-40 text-red-500 text-sm">{error}</div>
    )
  }

  return (
    <div className="w-full space-y-4">
      {showModal && (
        <AddUserModal
          onClose={() => setShowModal(false)}
          onAdd={handleAdd}
        />
      )}
      {sessionsOf && (
        <SessionsModal
          user={sessionsOf}
          onClose={() => setSessionsOf(null)}
          onChanged={() => void load()}
        />
      )}

      {prompt}
      {accessOf && <UserAccessModal user={accessOf} onClose={() => setAccessOf(null)} />}
      {isAdmin && <RecoveryRequests refreshKey={recoveryKey} />}
      {pendingNotice && (
        <div role="status" className="p-3 rounded-xl border border-brand-100 bg-brand-50/40 flex items-start justify-between gap-3">
          <p className="text-sm text-gray-800">{pendingNotice}</p>
          <button onClick={() => setPendingNotice('')} className="text-xs font-semibold text-gray-500 hover:text-gray-800">Close</button>
        </div>
      )}
      {isAdmin && (
        <AdminGrantRequests refreshKey={grantKey} myId={users.find(u => u.email === session?.user.email)?.id} />
      )}
      {awaiting && (
        <div role="status" className="p-4 rounded-xl border border-amber-100 bg-amber-50/40">
          <div className="flex items-start justify-between gap-3">
            <p className="text-sm font-semibold text-gray-900">Recovery of {awaiting.user.name}'s sign-in needs approval</p>
            <button onClick={() => setAwaiting(null)} className="text-xs font-semibold text-gray-500 hover:text-gray-800">Close</button>
          </div>
          <p className="text-xs text-gray-600 mt-1">
            {awaiting.user.name} is an administrator, so this link works only after another administrator approves the request
            on this page. Send it to {awaiting.user.email} through a channel you trust. It works once, until{' '}
            {new Date(awaiting.expires_at).toLocaleString()}, and is not shown again.
          </p>
          <p className="mt-2 flex flex-wrap items-center gap-2">
            <code className="text-xs text-gray-800 break-all">{awaiting.url}</code>
            <CopyButton text={awaiting.url} label="Copy the recovery link" />
          </p>
        </div>
      )}
      {invite && (
        <div role="status" className="p-4 rounded-xl border border-brand-100 bg-brand-50/40">
          <div className="flex items-start justify-between gap-3">
            <p className="text-sm font-semibold text-gray-900">Single sign-on invite for {invite.user.name}</p>
            <button onClick={() => setInvite(null)} className="text-xs font-semibold text-gray-500 hover:text-gray-800">Close</button>
          </div>
          <p className="text-xs text-gray-600 mt-1">
            Send this link to {invite.user.email} through a channel you trust. It works once, until {new Date(invite.expires_at).toLocaleString()}, and is not shown again. Whoever opens it links their provider identity to this account.
          </p>
          <p className="mt-2 flex flex-wrap items-center gap-2">
            <code className="text-xs text-gray-800 break-all">{invite.url}</code>
            <CopyButton text={invite.url} label="Copy the invite link" />
          </p>
        </div>
      )}

      {/* Toolbar */}
      <div className="flex items-center justify-between">
        <p className="text-gray-500 text-sm">{users.length} user{users.length !== 1 ? 's' : ''}</p>
        {isAdmin && (
          <button
            onClick={() => setShowModal(true)}
            className="flex items-center gap-2 px-5 py-2.5 bg-brand-600 hover:bg-brand-700 text-white text-sm font-bold rounded-xl transition-all shadow-lg shadow-brand-200 hover:shadow-brand-300 hover:-translate-y-0.5"
          >
            <UserPlus className="w-4 h-4" /> Add user
          </button>
        )}
      </div>

      <div className="premium-card shadow-premium-lg border-none bg-white">
        <table className="w-full text-sm">
          <thead>
            <tr className="border-b border-gray-50 bg-gray-50/50">
              <th className="text-left px-8 py-4 text-gray-400 font-bold text-[10px] uppercase tracking-widest">User</th>
              <th className="text-left px-8 py-4 text-gray-400 font-bold text-[10px] uppercase tracking-widest">Role</th>
              <th className="text-left px-8 py-4 text-gray-400 font-bold text-[10px] uppercase tracking-widest">Status</th>
              {isAdmin && <th className="text-left px-8 py-4 text-gray-400 font-bold text-[10px] uppercase tracking-widest hidden md:table-cell">Sessions</th>}
              <th className="text-left px-8 py-4 text-gray-400 font-bold text-[10px] uppercase tracking-widest hidden sm:table-cell">Joined</th>
              {isAdmin && <th className="px-8 py-4" />}
            </tr>
          </thead>
          <tbody className="divide-y divide-gray-50/50">
            {users.map(user => (
              <tr key={user.id} className="group hover:bg-gray-50 transition-colors">
                <td className="px-5 py-3.5">
                  <div className="flex items-center gap-3">
                    <div className="w-9 h-9 rounded-xl bg-gradient-to-br from-brand-500 to-brand-600 shadow-md shadow-brand-200 flex items-center justify-center shrink-0">
                      <span className="text-white text-sm font-bold">{user.name.charAt(0).toUpperCase()}</span>
                    </div>
                    <div>
                      <p className="text-gray-800 font-medium flex items-center gap-2">
                        {user.name}
                        {user.email === session?.user.email && (
                          <span className="text-xs font-normal text-gray-400">(you)</span>
                        )}
                      </p>
                      <p className="text-gray-500 text-xs">{user.email}</p>
                      {(user.emergency_access || (user.sso_identities ?? 0) > 0) && (
                        <p className="flex flex-wrap gap-1 mt-1">
                          {user.emergency_access && (
                            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md text-[10px] font-semibold bg-amber-50 text-amber-800 ring-1 ring-amber-200" title="May sign in with a password when single sign-on is required">
                              <LifeBuoy className="w-3 h-3" aria-hidden="true" /> Emergency access
                            </span>
                          )}
                          {(user.sso_identities ?? 0) > 0 && (
                            <span className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md text-[10px] font-semibold bg-gray-50 text-gray-600 ring-1 ring-gray-200">
                              <Link2 className="w-3 h-3" aria-hidden="true" /> Single sign-on linked
                            </span>
                          )}
                        </p>
                      )}
                    </div>
                  </div>
                </td>
                <td className="px-5 py-3.5">
                  {isAdmin && user.email !== session?.user.email ? (
                    <select
                      aria-label={`Workspace role of ${user.name}`}
                      value={user.role === 'admin' ? 'admin' : user.role}
                      onChange={e => void changeRole(user, e.target.value)}
                      className="text-xs bg-white border border-gray-200 rounded-lg px-2 py-1 text-gray-700"
                    >
                      <option value="admin">Admin</option>
                      <option value="editor">Member (editor)</option>
                      <option value="viewer">Member (viewer)</option>
                    </select>
                  ) : (
                    <RoleBadge role={user.role} />
                  )}
                </td>
                <td className="px-5 py-3.5">
                  <StatusBadge user={user} />
                </td>
                {isAdmin && (
                  <td className="px-5 py-3.5 text-gray-500 text-xs hidden md:table-cell">
                    {user.active_sessions ?? 0}
                  </td>
                )}
                <td className="px-5 py-3.5 text-gray-500 text-xs hidden sm:table-cell">
                  {new Date(user.created_at).toLocaleDateString()}
                </td>
                {isAdmin && (
                  <td className="px-5 py-3.5">
                    <div className="flex justify-end gap-1 opacity-0 group-hover:opacity-100 focus-within:opacity-100 transition-opacity">
                      <button
                        onClick={() => setAccessOf(user)}
                        className="p-1.5 rounded-md text-gray-400 hover:text-brand-600 hover:bg-brand-50 transition-colors"
                        aria-label={`Access of ${user.name}`}
                        title="Projects and groups"
                      >
                        <Layers className="w-3.5 h-3.5" />
                      </button>
                      <button
                        onClick={() => setSessionsOf(user)}
                        className="p-1.5 rounded-md text-gray-400 hover:text-brand-600 hover:bg-brand-50 transition-colors"
                        aria-label={`Sessions of ${user.name}`}
                        title="Sessions"
                      >
                        <MonitorSmartphone className="w-3.5 h-3.5" />
                      </button>
                      {!user.disabled_at && (
                        <button
                          onClick={() => void createInvite(user)}
                          className="p-1.5 rounded-md text-gray-400 hover:text-brand-600 hover:bg-brand-50 transition-colors"
                          aria-label={`Single sign-on invite for ${user.name}`}
                          title="Single sign-on invite"
                        >
                          <Link2 className="w-3.5 h-3.5" />
                        </button>
                      )}
                      {user.role === 'admin' && (
                        <button
                          onClick={() => void toggleEmergency(user)}
                          className={`p-1.5 rounded-md transition-colors ${user.emergency_access ? 'text-amber-600 hover:bg-amber-50' : 'text-gray-400 hover:text-amber-600 hover:bg-amber-50'}`}
                          aria-label={`${user.emergency_access ? 'Remove' : 'Give'} emergency access for ${user.name}`}
                          aria-pressed={Boolean(user.emergency_access)}
                          title="Emergency access"
                        >
                          <LifeBuoy className="w-3.5 h-3.5" />
                        </button>
                      )}
                      {user.disabled_at ? (
                        <button
                          onClick={() => void handleEnable(user)}
                          className="p-1.5 rounded-md text-gray-400 hover:text-emerald-600 hover:bg-emerald-50 transition-colors"
                          aria-label={`Reactivate ${user.name}`}
                          title="Reactivate"
                        >
                          <RotateCcw className="w-3.5 h-3.5" />
                        </button>
                      ) : (
                        <button
                          onClick={() => void handleDisable(user)}
                          disabled={user.email === session?.user.email}
                          className="p-1.5 rounded-md text-gray-400 hover:text-amber-600 hover:bg-amber-50 disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                          aria-label={`Disable ${user.name}`}
                          title="Disable"
                        >
                          <Ban className="w-3.5 h-3.5" />
                        </button>
                      )}
                      <button
                        onClick={() => void handleRemove(user)}
                        disabled={user.email === session?.user.email}
                        className="p-1.5 rounded-md text-gray-400 hover:text-rose-500 hover:bg-rose-50 disabled:opacity-30 disabled:cursor-not-allowed transition-colors"
                        aria-label="Remove user"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
        {users.length === 0 && (
          <div className="flex items-center justify-center h-24 text-gray-400 text-sm">
            No users yet.
          </div>
        )}
      </div>
    </div>
  )
}
