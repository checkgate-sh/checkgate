import { useState, useEffect, useCallback } from 'react'
import { useNavigate } from 'react-router-dom'
import { KeyRound, Laptop, LogOut, ShieldCheck, UserCircle } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import { accountApi, type SessionInfo } from '../api'
import { PersonalAccessTokensSection, SectionCard } from './Settings'
import { LinkedIdentitiesSection } from './SingleSignOn'

const inputClass =
  'w-full bg-white border border-gray-100 rounded-xl px-4 py-2.5 text-gray-900 placeholder-gray-400 text-sm focus:outline-none focus:ring-4 focus:ring-brand-500/10 focus:border-brand-500/30 transition-all shadow-premium'

/** "Chrome on macOS" from a User-Agent; "Unknown device" when it says nothing useful. */
export function describeDevice(userAgent: string | null): string {
  if (!userAgent) return 'Unknown device'
  const ua = userAgent
  const browser = /Edg\//.test(ua)
    ? 'Edge'
    : /Firefox\//.test(ua)
    ? 'Firefox'
    : /Chrome\//.test(ua)
    ? 'Chrome'
    : /Safari\//.test(ua)
    ? 'Safari'
    : /curl\//.test(ua)
    ? 'curl'
    : null
  const os = /Windows/.test(ua)
    ? 'Windows'
    : /iPhone|iPad/.test(ua)
    ? 'iOS'
    : /Mac OS X|Macintosh/.test(ua)
    ? 'macOS'
    : /Android/.test(ua)
    ? 'Android'
    : /Linux/.test(ua)
    ? 'Linux'
    : null
  if (browser && os) return `${browser} on ${os}`
  return browser ?? os ?? 'Unknown device'
}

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

const METHOD_LABEL: Record<SessionInfo['auth_method'], string> = {
  password: 'Password',
  setup: 'First-run setup',
  legacy: 'Signed in before the upgrade',
  oidc: 'Single sign-on',
  break_glass: 'Emergency sign-in',
}

export function ChangePasswordSection() {
  const [current, setCurrent] = useState('')
  const [next, setNext] = useState('')
  const [confirm, setConfirm] = useState('')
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
    if (next !== confirm) {
      setError('The two new passwords do not match.')
      return
    }
    setSaving(true)
    try {
      const { other_sessions_ended } = await accountApi.changePassword(current, next)
      setCurrent('')
      setNext('')
      setConfirm('')
      setDone(
        other_sessions_ended === 0
          ? 'Password changed.'
          : `Password changed. ${other_sessions_ended} other session${other_sessions_ended === 1 ? ' was' : 's were'} signed out.`,
      )
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not change the password.')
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
      <form onSubmit={e => void submit(e)} className="space-y-4 max-w-md">
        <div>
          <label htmlFor="current-password" className="block text-sm font-medium text-gray-700 mb-1.5">
            Current password
          </label>
          <input
            id="current-password"
            type="password"
            autoComplete="current-password"
            value={current}
            onChange={e => setCurrent(e.target.value)}
            className={inputClass}
            required
          />
        </div>
        <div>
          <label htmlFor="new-password" className="block text-sm font-medium text-gray-700 mb-1.5">
            New password
          </label>
          <input
            id="new-password"
            type="password"
            autoComplete="new-password"
            value={next}
            onChange={e => setNext(e.target.value)}
            placeholder="At least 8 characters"
            className={inputClass}
            required
          />
        </div>
        <div>
          <label htmlFor="confirm-password" className="block text-sm font-medium text-gray-700 mb-1.5">
            Confirm new password
          </label>
          <input
            id="confirm-password"
            type="password"
            autoComplete="new-password"
            value={confirm}
            onChange={e => setConfirm(e.target.value)}
            className={inputClass}
            required
          />
        </div>
        <div aria-live="polite">
          {error && (
            <p role="alert" className="p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">
              {error}
            </p>
          )}
          {done && (
            <p role="status" className="p-3 rounded-lg bg-emerald-50 border border-emerald-200 text-emerald-700 text-sm">
              {done}
            </p>
          )}
        </div>
        <button
          type="submit"
          disabled={saving || !current || !next || !confirm}
          className="px-5 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl transition-all shadow-lg shadow-brand-200"
        >
          {saving ? 'Changing…' : 'Change password'}
        </button>
      </form>
    </SectionCard>
  )
}

export function SessionsSection() {
  const { logout } = useAuth()
  const navigate = useNavigate()
  const [sessions, setSessions] = useState<SessionInfo[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState<number | 'all' | null>(null)

  const load = useCallback(async () => {
    setError('')
    try {
      setSessions(await accountApi.sessions())
    } catch {
      setError('Could not load your sessions.')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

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
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not sign out that session.')
    } finally {
      setBusy(null)
    }
  }

  async function endAll() {
    if (!confirm(`Sign out of all ${sessions.length} session${sessions.length === 1 ? '' : 's'}, including this browser? You will need to sign in again.`)) return
    setBusy('all')
    try {
      await accountApi.revokeAll()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not sign out everywhere.')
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
    >
      {error && <p role="alert" className="text-rose-600 text-sm mb-4">{error}</p>}
      {loading ? (
        <p className="text-gray-400 text-sm">Loading…</p>
      ) : (
        <ul className="divide-y divide-gray-50" aria-label="Signed-in sessions">
          {sessions.map(s => (
            <li key={s.id} className="flex items-center justify-between gap-4 py-3">
              <div className="min-w-0">
                <p className="text-gray-900 text-sm font-medium flex items-center gap-2">
                  {describeDevice(s.user_agent)}
                  {s.current && (
                    <span className="px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wide bg-brand-50 text-brand-700 ring-1 ring-brand-200">
                      This browser
                    </span>
                  )}
                </p>
                <p className="text-gray-500 text-xs mt-0.5">
                  {s.client_ip ?? 'Unknown address'} · {METHOD_LABEL[s.auth_method] ?? s.auth_method} · signed in{' '}
                  {timeAgo(s.created_at)} · last active {timeAgo(s.last_seen_at)}
                </p>
              </div>
              <button
                onClick={() => void end(s)}
                disabled={busy !== null}
                className="shrink-0 px-3 py-1.5 rounded-lg text-xs font-semibold text-gray-600 hover:text-rose-600 hover:bg-rose-50 disabled:opacity-50 transition-colors"
                aria-label={s.current ? 'Sign out of this browser' : `Sign out ${describeDevice(s.user_agent)} at ${s.client_ip ?? 'unknown address'}`}
              >
                Sign out
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="mt-4 pt-4 border-t border-gray-50">
        <button
          onClick={() => void endAll()}
          disabled={busy !== null || sessions.length === 0}
          className="flex items-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold text-rose-600 bg-rose-50 hover:bg-rose-100 disabled:opacity-50 transition-colors"
        >
          <LogOut className="w-4 h-4" /> Sign out everywhere
        </button>
      </div>
    </SectionCard>
  )
}

export default function Account() {
  const { session } = useAuth()
  return (
    <div className="w-full max-w-3xl space-y-6">
      <SectionCard
        icon={UserCircle}
        title={session?.user.name ?? 'My account'}
        description={session ? `${session.user.email} · workspace ${session.user.role}` : ''}
      >
        <p className="text-gray-500 text-sm flex items-center gap-2">
          <ShieldCheck className="w-4 h-4 text-brand-600" />
          Your name, email and role are managed by a workspace administrator.
        </p>
      </SectionCard>
      <ChangePasswordSection />
      <LinkedIdentitiesSection />
      <SessionsSection />
      <PersonalAccessTokensSection />
    </div>
  )
}
