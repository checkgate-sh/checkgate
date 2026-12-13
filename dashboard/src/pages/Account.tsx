import { useCallback, useEffect, useState } from 'react'
import { useLocation, useNavigate } from 'react-router-dom'
import { KeyRound, Laptop, LogOut, UserCircle } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import { accountApi, type SessionInfo } from '../api'
import { PersonalAccessTokensSection } from '../components/PersonalAccessTokens'
import { SIGN_IN_METHOD, describeDevice, workspaceRoleLabel } from '../components/accessLabels'
import {
  Badge,
  Button,
  DescriptionList,
  ErrorBanner,
  Field,
  Loading,
  Notice,
  PageHeader,
  SectionCard,
  inputClass,
  useConfirm,
  useToast,
} from '../components/ui'
import { LinkedIdentitiesSection } from './SingleSignOn'

// Kept for existing imports; the wording lives in components/accessLabels.
export { describeDevice }

/** "just now", "5 minutes ago", "3 hours ago", "2 days ago". */
export function timeAgo(iso: string, now: number = Date.now()): string {
  const seconds = Math.max(0, Math.round((now - new Date(iso).getTime()) / 1000))
  if (seconds < 60) return 'just now'
  const minutes = Math.round(seconds / 60)
  if (minutes < 60) return `${minutes} minute${minutes === 1 ? '' : 's'} ago`
  const hours = Math.round(minutes / 60)
  if (hours < 48) return `${hours} hour${hours === 1 ? '' : 's'} ago`
  const days = Math.round(hours / 24)
  return `${days} days ago`
}

export function ChangePasswordSection() {
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [confirmation, setConfirmation] = useState('')
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const [done, setDone] = useState('')

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    setError('')
    setDone('')
    if (next.length < 8) {
      setError('The new password must be at least 8 characters.')
      return
    }
    if (next !== confirmation) {
      setError('The two new passwords do not match.')
      return
    }
    setSaving(true)
    try {
      const { other_sessions_ended } = await accountApi.changePassword(current, next)
      setCurrent('')
      setNext('')
      setConfirmation('')
      setDone(
        other_sessions_ended === 0
          ? 'Password changed.'
          : `Password changed. ${other_sessions_ended} other session${other_sessions_ended === 1 ? ' was' : 's were'} signed out.`,
      )
    } catch (err) {
      setError(err instanceof Error && err.message ? err.message : 'Could not change the password.')
    } finally {
      setSaving(false)
    }
  }

  return (
    <SectionCard
      icon={KeyRound}
      title="Password"
      description="Changing your password signs you out everywhere else. Personal access tokens keep working: revoke them below if they may be exposed."
    >
      <form onSubmit={e => void submit(e)} className="max-w-md space-y-4">
        <Field label="Current password">
          {p => <input {...p} type="password" autoComplete="current-password" value={current} onChange={e => setCurrent(e.target.value)} className={inputClass} required />}
        </Field>
        <Field label="New password" hint="At least 8 characters.">
          {p => <input {...p} type="password" autoComplete="new-password" value={next} onChange={e => setNext(e.target.value)} className={inputClass} required />}
        </Field>
        <Field label="Confirm new password">
          {p => <input {...p} type="password" autoComplete="new-password" value={confirmation} onChange={e => setConfirmation(e.target.value)} className={inputClass} required />}
        </Field>
        <ErrorBanner message={error} />
        <div role="status">{done && <Notice tone="success">{done}</Notice>}</div>
        <Button type="submit" variant="primary" loading={saving} disabled={!current || !next || !confirmation}>
          Change password
        </Button>
      </form>
    </SectionCard>
  )
}

export function SessionsSection() {
  const { logout } = useAuth()
  const navigate = useNavigate()
  const confirm = useConfirm()
  const toast = useToast()
  const [sessions, setSessions] = useState<SessionInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState<number | 'all' | null>(null)

  const load = useCallback(async () => {
    setError('')
    try {
      setSessions(await accountApi.sessions())
    } catch (err) {
      setError(err instanceof Error && err.message ? err.message : 'Could not load your sessions.')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  async function end(session: SessionInfo) {
    if (session.current) {
      await logout()
      navigate('/login', { replace: true })
      return
    }
    setBusy(session.id)
    try {
      await accountApi.revokeSession(session.id)
      setSessions(prev => prev.filter(s => s.id !== session.id))
      toast.success(`Signed out ${describeDevice(session.user_agent)}.`)
    } catch (err) {
      toast.error(err instanceof Error && err.message ? err.message : 'Could not sign out that session.')
    } finally {
      setBusy(null)
    }
  }

  async function endAll() {
    const ok = await confirm({
      title: 'Sign out everywhere?',
      message: `All ${sessions.length} session${sessions.length === 1 ? '' : 's'} end, including this browser. You will need to sign in again.`,
      confirmLabel: 'Sign out everywhere',
      tone: 'danger',
    })
    if (!ok) return
    setBusy('all')
    try {
      await accountApi.revokeAll()
    } catch (err) {
      toast.error(err instanceof Error && err.message ? err.message : 'Could not sign out everywhere.')
      setBusy(null)
      return
    }
    await logout()
    navigate('/login', { replace: true })
  }

  return (
    <SectionCard
      icon={Laptop}
      title="Where you're signed in"
      description="Every browser signed in to your account. Sign out any you don't recognise; it ends at once on every server."
      actions={
        <Button
          variant="secondary"
          size="sm"
          icon={<LogOut className="h-4 w-4" />}
          onClick={() => void endAll()}
          disabled={busy !== null || sessions.length === 0}
        >
          Sign out everywhere
        </Button>
      }
    >
      <ErrorBanner message={error} onRetry={() => void load()} className="mb-4" />
      {loading ? (
        <Loading label="Loading your sessions…" />
      ) : (
        <ul className="divide-y divide-gray-100" aria-label="Signed-in sessions">
          {sessions.map(s => (
            <li key={s.id} className="flex items-center justify-between gap-4 py-3">
              <div className="min-w-0">
                <p className="flex items-center gap-2 text-sm font-medium text-gray-900">
                  {describeDevice(s.user_agent)}
                  {s.current && <Badge tone="brand">This browser</Badge>}
                </p>
                <p className="mt-0.5 text-xs text-gray-600">
                  {s.client_ip ?? 'Unknown address'} · {SIGN_IN_METHOD[s.auth_method] ?? 'Other sign-in'} · signed in{' '}
                  {timeAgo(s.created_at)} · last active {timeAgo(s.last_seen_at)}
                </p>
              </div>
              <Button
                size="sm"
                onClick={() => void end(s)}
                disabled={busy !== null}
                aria-label={s.current ? 'Sign out of this browser' : `Sign out ${describeDevice(s.user_agent)} at ${s.client_ip ?? 'unknown address'}`}
              >
                Sign out
              </Button>
            </li>
          ))}
        </ul>
      )}
    </SectionCard>
  )
}

/** My account: profile, password, linked sign-in, sessions and personal access tokens. */
export default function Account() {
  const { session } = useAuth()
  const { hash } = useLocation()

  // `/account#tokens` (from Settings and the credential guide) lands on the section.
  useEffect(() => {
    if (!hash) return
    document.getElementById(decodeURIComponent(hash.slice(1)))?.scrollIntoView?.({ block: 'start' })
  }, [hash])

  return (
    <div className="max-w-4xl space-y-6">
      <PageHeader
        icon={UserCircle}
        title="My account"
        description="Your password, sign-in methods, sessions and personal access tokens."
      />
      <SectionCard title="Profile" description="Your name, email and workspace role are managed by a workspace administrator.">
        <DescriptionList
          items={[
            { term: 'Name', detail: session?.user.name ?? '—' },
            { term: 'Email', detail: session?.user.email ?? '—' },
            { term: 'Workspace role', detail: workspaceRoleLabel(session?.user.role) },
          ]}
        />
      </SectionCard>
      <ChangePasswordSection />
      <LinkedIdentitiesSection />
      <SessionsSection />
      <PersonalAccessTokensSection id="tokens" />
    </div>
  )
}
