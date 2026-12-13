import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { Link } from 'react-router-dom'
import {
  Ban,
  Eye,
  EyeOff,
  Layers,
  LifeBuoy,
  Link2,
  ListChecks,
  MonitorSmartphone,
  RotateCcw,
  Search,
  Trash2,
  UserPlus,
  Users as UsersIcon,
} from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import { useIsAdmin } from '../permissions'
import { adminGrantsApi, ssoApi, userApi, type ApiUser, type Paged, type SessionInfo } from '../api'
import { useConfirmed } from '../components/Reauth'
import { UserAccessModal } from '../components/UserAccess'
import { SIGN_IN_METHOD, WORKSPACE_ROLE_HELP, describeDevice, workspaceRoleLabel } from '../components/accessLabels'
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  Notice,
  PageHeader,
  Pagination,
  SecretReveal,
  Table,
  Td,
  Th,
  formatDate,
  formatDateTime,
  inputClass,
  relativeTime,
  selectClass,
  useConfirm,
  useToast,
} from '../components/ui'

const PAGE = 50

export function StatusBadge({ user }: { readonly user: ApiUser }) {
  return user.disabled_at ? (
    <Badge tone="warning" icon={<Ban />}>Disabled</Badge>
  ) : (
    <Badge tone="success">Active</Badge>
  )
}

function errorText(err: unknown, fallback = 'That did not work.'): string {
  return err instanceof Error && err.message ? err.message : fallback
}

/** An administrator's view of one person's signed-in sessions. */
function SessionsDialog({ user, onClose, onChanged }: {
  readonly user: ApiUser
  readonly onClose: () => void
  readonly onChanged: () => void
}) {
  const [sessions, setSessions] = useState<SessionInfo[] | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const confirm = useConfirm()
  const toast = useToast()

  const load = useCallback(async () => {
    setError('')
    try {
      setSessions(await userApi.sessions(user.id))
    } catch (err) {
      setError(errorText(err, 'Could not load sessions.'))
    }
  }, [user.id])

  useEffect(() => {
    void load()
  }, [load])

  async function endOne(s: SessionInfo) {
    setBusy(true)
    try {
      await userApi.revokeSession(user.id, s.id)
      setSessions(prev => prev?.filter(x => x.id !== s.id) ?? null)
      toast.success(`Signed out ${describeDevice(s.user_agent)}.`)
      onChanged()
    } catch (err) {
      toast.error(errorText(err, 'Could not sign out that session.'))
    } finally {
      setBusy(false)
    }
  }

  async function endAll() {
    const ok = await confirm({
      title: `Sign ${user.name} out everywhere?`,
      message: 'Every session ends at once. They can sign in again unless you also disable the account.',
      confirmLabel: 'Sign out everywhere',
      tone: 'danger',
    })
    if (!ok) return
    setBusy(true)
    try {
      await userApi.revokeSessions(user.id)
      setSessions([])
      toast.success(`${user.name} was signed out everywhere.`)
      onChanged()
    } catch (err) {
      toast.error(errorText(err, 'Could not sign out.'))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog
      open
      onClose={onClose}
      title={`Sessions of ${user.name}`}
      description="Every browser signed in to this account."
      footer={
        <>
          <Button onClick={onClose}>Close</Button>
          <Button variant="danger" onClick={() => void endAll()} disabled={busy || !sessions || sessions.length === 0}>
            Sign out everywhere
          </Button>
        </>
      }
    >
      <ErrorBanner message={error} onRetry={() => void load()} />
      {sessions === null ? (
        !error && <Loading label="Loading sessions…" />
      ) : sessions.length === 0 ? (
        <p className="text-sm text-gray-600">Not signed in anywhere.</p>
      ) : (
        <ul className="divide-y divide-gray-100" aria-label={`Sessions of ${user.name}`}>
          {sessions.map(s => (
            <li key={s.id} className="flex items-center justify-between gap-3 py-2.5">
              <div className="min-w-0">
                <p className="flex items-center gap-2 text-sm font-medium text-gray-900">
                  {describeDevice(s.user_agent)}
                  {s.current && <Badge tone="brand">This browser</Badge>}
                </p>
                <p className="text-xs text-gray-600">
                  {s.client_ip ?? 'Unknown address'} · {SIGN_IN_METHOD[s.auth_method] ?? 'Other sign-in'} · last active{' '}
                  {relativeTime(s.last_seen_at)}
                </p>
              </div>
              <Button
                size="sm"
                onClick={() => void endOne(s)}
                disabled={busy}
                aria-label={`Sign out ${describeDevice(s.user_agent)} at ${s.client_ip ?? 'unknown address'}`}
              >
                Sign out
              </Button>
            </li>
          ))}
        </ul>
      )}
    </Dialog>
  )
}

type MemberRole = 'admin' | 'viewer'

function AddUserDialog({ onClose, onAdd }: {
  readonly onClose: () => void
  readonly onAdd: (name: string, email: string, role: MemberRole, password: string) => Promise<void>
}) {
  const [name, setName] = useState('')
  const [email, setEmail] = useState('')
  const [role, setRole] = useState<MemberRole>('viewer')
  const [password, setPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const formId = useId()

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault()
    if (!name.trim() || !email.trim()) {
      setError('Enter a name and an email address.')
      return
    }
    if (password.length < 8) {
      setError('The password must be at least 8 characters.')
      return
    }
    setSaving(true)
    setError('')
    try {
      await onAdd(name.trim(), email.trim(), role, password)
      onClose()
    } catch (err) {
      setError(errorText(err, 'Could not add the user.'))
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog
      open
      onClose={onClose}
      title="Add user"
      description="They sign in with this email and password, or link single sign-on later."
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" type="submit" form={formId} loading={saving}>Add user</Button>
        </>
      }
    >
      <form id={formId} onSubmit={e => void handleSubmit(e)} className="space-y-4" noValidate>
        <ErrorBanner message={error} />
        <Field label="Full name">
          {p => <input {...p} type="text" autoComplete="off" value={name} onChange={e => setName(e.target.value)} className={inputClass} data-autofocus />}
        </Field>
        <Field label="Email address">
          {p => <input {...p} type="email" autoComplete="off" value={email} onChange={e => setEmail(e.target.value)} className={inputClass} />}
        </Field>
        <Field label="Password" hint="At least 8 characters. Share it through a channel you trust.">
          {p => (
            <div className="relative">
              <input
                {...p}
                type={showPassword ? 'text' : 'password'}
                autoComplete="new-password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                className={`${inputClass} pr-10`}
              />
              <IconButton
                label={showPassword ? 'Hide password' : 'Show password'}
                icon={showPassword ? <EyeOff /> : <Eye />}
                size="sm"
                onClick={() => setShowPassword(s => !s)}
                className="absolute right-1.5 top-1/2 -translate-y-1/2"
              />
            </div>
          )}
        </Field>
        <Field
          label="Workspace role"
          hint={
            role === 'admin'
              ? 'They are added as a member first. Administrator access then waits on Approvals until another workspace administrator approves it.'
              : 'Project access comes from project roles: add them to a project on its Members page, or to a group.'
          }
        >
          {p => (
            <select {...p} value={role} onChange={e => setRole(e.target.value as MemberRole)} className={selectClass}>
              <option value="viewer">Member</option>
              <option value="admin">Workspace administrator</option>
            </select>
          )}
        </Field>
      </form>
    </Dialog>
  )
}

interface OneTimeLink {
  user: ApiUser
  url: string
  expires_at: string
  /** An administrator's recovery link: works only after another administrator approves. */
  awaiting: boolean
}

/** Workspace → Users (workspace administrators). */
export default function Users() {
  const { session } = useAuth()
  const isAdmin = useIsAdmin()
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'This change', err => toast.error(errorText(err)))
  const helpId = useId()

  const [query, setQuery] = useState('')
  const [q, setQ] = useState('')
  const [offset, setOffset] = useState(0)
  const [page, setPage] = useState<Paged<ApiUser> | null>(null)
  const [error, setError] = useState('')
  const [pendingApprovals, setPendingApprovals] = useState(0)
  const [adding, setAdding] = useState(false)
  const [sessionsOf, setSessionsOf] = useState<ApiUser | null>(null)
  const [accessOf, setAccessOf] = useState<ApiUser | null>(null)
  const [link, setLink] = useState<OneTimeLink | null>(null)
  const seq = useRef(0)

  // Debounce the search box; a new search starts at the first page.
  useEffect(() => {
    const next = query.trim()
    if (next === q) return
    const t = setTimeout(() => {
      setQ(next)
      setOffset(0)
    }, 300)
    return () => clearTimeout(t)
  }, [query, q])

  const load = useCallback(async () => {
    const id = ++seq.current
    setError('')
    try {
      const p = await userApi.page({ q, limit: PAGE, offset })
      if (id === seq.current) setPage(p)
    } catch (err) {
      if (id === seq.current) setError(errorText(err, 'Could not load users.'))
    }
  }, [q, offset])

  useEffect(() => {
    void load()
  }, [load])

  /** One lightweight check: is anything waiting on Approvals? */
  const checkApprovals = useCallback(async () => {
    const [g, r] = await Promise.allSettled([adminGrantsApi.list(), ssoApi.recoveryRequests()])
    const grants = g.status === 'fulfilled' ? g.value.filter(x => x.status === 'pending').length : 0
    const recoveries = r.status === 'fulfilled' ? r.value.filter(x => x.status === 'pending').length : 0
    setPendingApprovals(grants + recoveries)
  }, [])

  useEffect(() => {
    if (isAdmin) void checkApprovals()
  }, [isAdmin, checkApprovals])

  /** A change another administrator must approve (the server answered 202). */
  function awaitApproval(what: string, request: unknown) {
    if (!request) return false
    toast.info(
      <>
        {what} now waits on <Link to="/approvals" className="font-medium text-brand-700 underline underline-offset-2">Approvals</Link>:
        another workspace administrator must approve it.
      </>,
    )
    void checkApprovals()
    return true
  }

  const isMe = (u: ApiUser) => u.email === session?.user.email

  async function changeRole(user: ApiUser, role: string) {
    const toAdmin = role === 'admin'
    const ok = await confirm(
      toAdmin
        ? {
            title: `Make ${user.name} a workspace administrator?`,
            message: 'They get every permission in every project and can manage the workspace. Another administrator must approve it.',
            confirmLabel: 'Ask for approval',
          }
        : {
            title: `Remove workspace administrator from ${user.name}?`,
            message: 'They keep only what their project roles and groups give them.',
            confirmLabel: 'Make member',
            tone: 'danger',
          },
    )
    if (!ok) return
    try {
      await run(async () => {
        const r = await userApi.setRole(user.id, role)
        if (!awaitApproval(`Making ${user.name} an administrator`, r.admin_grant_request)) {
          toast.success(`${user.name} is now ${toAdmin ? 'a workspace administrator' : 'a member'}.`)
        }
        await load()
      })
    } catch (err) {
      toast.error(errorText(err, 'Could not change the role.'))
    }
  }

  async function toggleEmergency(user: ApiUser) {
    const enable = !user.emergency_access
    const ok = await confirm(
      enable
        ? {
            title: `Give ${user.name} emergency access?`,
            message: 'They can sign in with their password even when single sign-on is required. Another administrator must approve it.',
            confirmLabel: 'Ask for approval',
          }
        : {
            title: `Remove emergency access from ${user.name}?`,
            message: 'If single sign-on is required, their password sessions end now.',
            confirmLabel: 'Remove emergency access',
            tone: 'danger',
          },
    )
    if (!ok) return
    try {
      await run(async () => {
        const r = await ssoApi.setEmergencyAccess(user.id, enable)
        if (!awaitApproval(`Emergency access for ${user.name}`, r.admin_grant_request)) {
          toast.success(enable ? `${user.name} has emergency access.` : `Emergency access removed from ${user.name}.`)
        }
        await load()
      })
    } catch (err) {
      toast.error(errorText(err, 'Could not change emergency access.'))
    }
  }

  async function createInvite(user: ApiUser) {
    try {
      await run(async () => {
        const r = await ssoApi.createInvite(user.id)
        const awaiting = r.status === 'approval_required'
        // An administrator: the requester (this administrator) holds the link;
        // it works only after another administrator approves, and the approver
        // never sees it (M4 maker–checker).
        setLink({ user, url: r.url, expires_at: r.expires_at, awaiting })
        if (awaiting) void checkApprovals()
      })
    } catch (err) {
      toast.error(errorText(err, 'Could not create an invite.'))
    }
  }

  async function handleAdd(name: string, email: string, role: MemberRole, password: string) {
    const created = await userApi.create({ name, email, role, password })
    if (!awaitApproval(`${created.name} was added as a member. Administrator access`, created.admin_grant_request)) {
      toast.success(`${created.name} was added.`)
    }
    await load()
  }

  async function handleRemove(user: ApiUser) {
    const ok = await confirm({
      title: `Remove ${user.name}?`,
      message: 'They can no longer sign in, and their personal access tokens stop working. This cannot be undone.',
      confirmLabel: 'Remove user',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await userApi.remove(user.id)
      toast.success(`${user.name} was removed.`)
      await load()
    } catch (err) {
      toast.error(errorText(err, 'Could not remove the user.'))
    }
  }

  async function handleDisable(user: ApiUser) {
    const ok = await confirm({
      title: `Disable ${user.name}?`,
      message: 'They are signed out everywhere at once and cannot sign in. Their personal access tokens stop working until you reactivate the account.',
      confirmLabel: 'Disable account',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await userApi.disable(user.id)
      toast.success(`${user.name} is disabled.`)
      await load()
    } catch (err) {
      toast.error(
        err instanceof Error && err.message && !/^\d|Conflict|Unprocessable/.test(err.message)
          ? err.message
          : 'Could not disable this account. The workspace needs at least one active administrator, and while single sign-on is required, at least one emergency administrator.',
      )
    }
  }

  async function handleEnable(user: ApiUser) {
    const ok = await confirm({
      title: `Reactivate ${user.name}?`,
      message: 'They can sign in again, and their personal access tokens work again.',
      confirmLabel: 'Reactivate',
    })
    if (!ok) return
    try {
      const r = await userApi.enable(user.id)
      if (!awaitApproval(`Reactivating ${user.name}`, r.admin_grant_request)) toast.success(`${user.name} is active again.`)
      await load()
    } catch (err) {
      toast.error(errorText(err, 'Could not reactivate this account.'))
    }
  }

  const users = page?.items ?? []
  const searching = q !== ''

  let body: ReactNode
  if (page === null) {
    body = error ? null : <Loading label="Loading users…" />
  } else if (users.length === 0) {
    body = searching ? (
      <EmptyState icon={Search} title="No one matches" description={`Nobody's name or email contains "${q}".`} />
    ) : (
      <EmptyState
        icon={UsersIcon}
        title="No users yet"
        description="Add the people who manage flags. Give them project access on each project's Members page, or through a group."
        action={isAdmin && <Button variant="primary" icon={<UserPlus className="h-4 w-4" />} onClick={() => setAdding(true)}>Add user</Button>}
      />
    )
  } else {
    body = (
      <>
        <Table
          caption="Users"
          head={
            <>
              <Th>User</Th>
              <Th>Workspace role</Th>
              <Th className="hidden md:table-cell">Status</Th>
              {isAdmin && <Th className="hidden lg:table-cell">Sessions</Th>}
              <Th className="hidden lg:table-cell">Joined</Th>
              {isAdmin && <Th srOnly>Actions</Th>}
            </>
          }
        >
          {users.map(user => (
            <tr key={user.id}>
              <Td className="min-w-[12rem] md:min-w-[16rem]">
                <div className="flex items-center gap-3">
                  <span aria-hidden="true" className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-brand-50 text-sm font-semibold text-brand-800">
                    {user.name.charAt(0).toUpperCase()}
                  </span>
                  <div className="min-w-0">
                    <p className="font-medium text-gray-900">
                      {user.name}
                      {isMe(user) && <span className="ml-2 text-xs font-normal text-gray-600">(you)</span>}
                    </p>
                    <p className="text-xs text-gray-600">{user.email}</p>
                    <div className="mt-1 md:hidden"><StatusBadge user={user} /></div>
                    {(user.emergency_access || (user.sso_identities ?? 0) > 0) && (
                      <p className="mt-1 flex flex-wrap gap-1">
                        {user.emergency_access && (
                          <Badge tone="warning" icon={<LifeBuoy />} title="May sign in with a password when single sign-on is required">
                            Emergency access
                          </Badge>
                        )}
                        {(user.sso_identities ?? 0) > 0 && <Badge icon={<Link2 />}>Single sign-on linked</Badge>}
                      </p>
                    )}
                  </div>
                </div>
              </Td>
              <Td>
                {isAdmin && !isMe(user) ? (
                  <select
                    aria-label={`Workspace role of ${user.name}`}
                    aria-describedby={helpId}
                    value={user.role === 'admin' ? 'admin' : user.role}
                    onChange={e => void changeRole(user, e.target.value)}
                    className={`${selectClass} w-auto py-1.5`}
                  >
                    <option value="admin">Workspace administrator</option>
                    <option value={user.role === 'admin' ? 'viewer' : user.role}>Member</option>
                  </select>
                ) : (
                  <Badge tone={user.role === 'admin' ? 'brand' : 'neutral'}>{workspaceRoleLabel(user.role)}</Badge>
                )}
              </Td>
              <Td className="hidden md:table-cell"><StatusBadge user={user} /></Td>
              {isAdmin && <Td className="hidden lg:table-cell">{user.active_sessions ?? 0}</Td>}
              <Td className="hidden whitespace-nowrap lg:table-cell">{formatDate(user.created_at)}</Td>
              {isAdmin && (
                <Td>
                  <div className="flex justify-end gap-0.5">
                    <IconButton label={`Access of ${user.name}`} icon={<Layers />} onClick={() => setAccessOf(user)} />
                    <IconButton label={`Sessions of ${user.name}`} icon={<MonitorSmartphone />} onClick={() => setSessionsOf(user)} />
                    {!user.disabled_at && (
                      <IconButton
                        label={`Single sign-on invite for ${user.name}`}
                        icon={<Link2 />}
                        onClick={() => void createInvite(user)}
                      />
                    )}
                    {user.role === 'admin' && (
                      <IconButton
                        label={`${user.emergency_access ? 'Remove emergency access from' : 'Give emergency access to'} ${user.name}`}
                        icon={<LifeBuoy />}
                        aria-pressed={Boolean(user.emergency_access)}
                        className={user.emergency_access ? 'text-amber-800' : ''}
                        onClick={() => void toggleEmergency(user)}
                      />
                    )}
                    {user.disabled_at ? (
                      <IconButton label={`Reactivate ${user.name}`} icon={<RotateCcw />} onClick={() => void handleEnable(user)} />
                    ) : (
                      <IconButton
                        label={isMe(user) ? 'You cannot disable your own account' : `Disable ${user.name}`}
                        icon={<Ban />}
                        disabled={isMe(user)}
                        onClick={() => void handleDisable(user)}
                      />
                    )}
                    <IconButton
                      label={isMe(user) ? 'You cannot remove your own account' : `Remove ${user.name}`}
                      icon={<Trash2 />}
                      tone="danger"
                      disabled={isMe(user)}
                      onClick={() => void handleRemove(user)}
                    />
                  </div>
                </Td>
              )}
            </tr>
          ))}
        </Table>
        <Pagination
          offset={offset}
          pageSize={PAGE}
          count={users.length}
          total={page.total}
          onChange={setOffset}
          noun="users"
          truncatedAt={page.truncated ? (page.total ?? offset + users.length) : null}
        />
      </>
    )
  }

  return (
    <div className="space-y-6">
      <PageHeader
        icon={UsersIcon}
        title="Users"
        description="Everyone who can sign in to this workspace. Project access comes from project roles and groups."
        actions={isAdmin && (
          <Button variant="primary" icon={<UserPlus className="h-4 w-4" />} onClick={() => setAdding(true)}>
            Add user
          </Button>
        )}
      />
      {prompt}
      {adding && <AddUserDialog onClose={() => setAdding(false)} onAdd={handleAdd} />}
      {sessionsOf && <SessionsDialog user={sessionsOf} onClose={() => setSessionsOf(null)} onChanged={() => void load()} />}
      {accessOf && <UserAccessModal user={accessOf} onClose={() => setAccessOf(null)} />}

      {isAdmin && pendingApprovals > 0 && (
        <Notice
          tone="warning"
          title={`${pendingApprovals} request${pendingApprovals === 1 ? '' : 's'} waiting for a second administrator`}
          action={
            <Link to="/approvals" className="inline-flex items-center gap-1.5 text-sm font-semibold text-amber-950 underline underline-offset-2">
              <ListChecks className="h-4 w-4" aria-hidden="true" /> Open Approvals
            </Link>
          }
        >
          New administrators, emergency access, reactivations and sign-in recovery are approved on the Approvals page.
        </Notice>
      )}

      {link && (
        <SecretReveal
          title={link.awaiting ? `Sign-in recovery link for ${link.user.name}` : `Single sign-on invite for ${link.user.name}`}
          value={link.url}
          kind={link.awaiting ? 'recovery link' : 'invite link'}
          onDismiss={() => setLink(null)}
          dismissLabel="I have sent it"
        >
          <p className="text-sm text-amber-950">
            {link.awaiting ? (
              <>
                {link.user.name} is an administrator, so this link works only after another workspace administrator approves
                the request on <Link to="/approvals" className="font-medium underline underline-offset-2">Approvals</Link>.{' '}
              </>
            ) : (
              'Whoever opens it links their identity provider account to this Checkgate account. '
            )}
            Send it to {link.user.email} through a channel you trust. It works once, until {formatDateTime(link.expires_at)}.
          </p>
        </SecretReveal>
      )}

      <section aria-label="People" className="rounded-xl border border-gray-200 bg-white shadow-sm">
        <div className="flex flex-col gap-3 border-b border-gray-200 px-4 py-3 sm:flex-row sm:items-end sm:justify-between">
          <div className="w-full sm:max-w-sm">
            <label htmlFor="users-search" className="sr-only">Search users by name or email</label>
            <div className="relative">
              <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-gray-500" aria-hidden="true" />
              <input
                id="users-search"
                type="search"
                value={query}
                onChange={e => setQuery(e.target.value)}
                placeholder="Search by name or email"
                className={`${inputClass} pl-9`}
              />
            </div>
          </div>
          <p id={helpId} className="max-w-xl text-xs text-gray-600">{WORKSPACE_ROLE_HELP}</p>
        </div>
        <ErrorBanner message={error} onRetry={() => void load()} className="m-4" />
        {body}
      </section>
    </div>
  )
}
