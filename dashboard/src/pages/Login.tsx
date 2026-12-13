import { useState, useEffect, useRef } from 'react'
import { useNavigate, Link } from 'react-router-dom'
import { Eye, EyeOff, LogIn, Clock } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import { SsoButtons, ssoErrorMessage } from './SingleSignOn'
import { Button, inputClass, labelClass } from '../components/ui'

export default function Login() {
  const { login } = useAuth()
  const navigate = useNavigate()
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  // A failed single sign-on comes back as /login?sso_error=<code>.
  const [error, setError] = useState(
    () => ssoErrorMessage(new URLSearchParams(window.location.search).get('sso_error')) ?? '',
  )
  const [attemptsRemaining, setAttemptsRemaining] = useState<number | null>(null)
  const [loading, setLoading] = useState(false)
  const [workspaceName, setWorkspaceName] = useState('')
  // Single sign-on required (M2): provider buttons first; the password form
  // is for emergency administrators.
  const [ssoRequired, setSsoRequired] = useState(false)
  const [emergency, setEmergency] = useState(false)
  const [lockoutSeconds, setLockoutSeconds] = useState(0)
  const timerRef = useRef<ReturnType<typeof setInterval> | null>(null)

  // Fetch workspace name to personalise the page.
  useEffect(() => {
    fetch('/api/auth/workspace', { credentials: 'same-origin' })
      .then(res => (res.ok ? (res.json() as Promise<{ workspace_name: string; sso_required?: boolean }>) : null))
      .then(data => {
        if (data?.workspace_name) setWorkspaceName(data.workspace_name)
        setSsoRequired(Boolean(data?.sso_required))
      })
      .catch(() => {/* non-critical */})
  }, [])

  // Lockout countdown timer.
  useEffect(() => {
    if (lockoutSeconds <= 0) return
    timerRef.current = setInterval(() => {
      setLockoutSeconds(s => {
        if (s <= 1) {
          if (timerRef.current) clearInterval(timerRef.current)
          return 0
        }
        return s - 1
      })
    }, 1000)
    return () => {
      if (timerRef.current) clearInterval(timerRef.current)
    }
  }, [lockoutSeconds])

  const isLocked = lockoutSeconds > 0

  function formatLockout(seconds: number) {
    const m = Math.floor(seconds / 60)
    const s = seconds % 60
    return m > 0 ? `${m}m ${s}s` : `${s}s`
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault()
    if (isLocked) return
    setError('')
    setAttemptsRemaining(null)
    setLoading(true)
    const result = await login(email.trim(), password)
    setLoading(false)

    if (result.ok) {
      navigate('/')
      return
    }

    if (result.retryAfterSeconds != null) {
      setLockoutSeconds(result.retryAfterSeconds)
      setError('Too many failed attempts.')
      return
    }

    setError(result.error ?? 'Login failed.')
    if (result.attemptsRemaining != null) {
      setAttemptsRemaining(result.attemptsRemaining)
    }
  }

  return (
    <div className="flex min-h-screen bg-gray-50">
      {/* Left branding panel (large screens) */}
      <div className="hidden flex-col justify-between border-r border-gray-200 bg-white p-12 lg:flex lg:w-5/12 xl:p-20">
        <div className="flex items-center gap-3">
          <img src="/logo.svg" alt="" className="h-8 w-8 object-contain" />
          <span className="font-display text-2xl font-bold tracking-tight text-gray-900">Checkgate</span>
        </div>

        <div className="max-w-lg">
          <p className="mb-6 font-display text-4xl font-bold leading-[1.1] tracking-tight text-gray-900">
            Ship with confidence. <span className="text-brand-700">Roll back in seconds.</span>
          </p>
          <p className="text-lg leading-relaxed text-gray-600">
            Self-hosted feature flags built for teams that move fast.
          </p>
        </div>

        <p className="text-sm text-gray-600">Apache 2.0 licensed · Open source</p>
      </div>

      {/* Right form panel */}
      <main className="flex flex-1 flex-col items-center justify-center p-4 sm:p-8">
        {/* Mobile logo */}
        <div className="mb-8 flex items-center gap-3 lg:hidden">
          <img src="/logo.svg" alt="" className="h-7 w-7 object-contain" />
          <span className="font-display text-xl font-bold tracking-tight text-gray-900">Checkgate</span>
        </div>

        <div className="w-full max-w-lg rounded-2xl border border-gray-200 bg-white p-6 shadow-sm sm:p-10">
          <h1 className="mb-1 text-center font-display text-3xl font-bold tracking-tight text-gray-900 sm:text-left">
            Welcome back
          </h1>
          {workspaceName ? (
            <p className="mb-1 text-center text-sm font-semibold text-brand-700 sm:text-left">{workspaceName}</p>
          ) : null}
          <p className="mb-8 text-center text-sm text-gray-600 sm:text-left">Sign in to your workspace.</p>

          {/* Lockout banner */}
          {isLocked && (
            <div className="mb-5 flex items-center gap-3 rounded-lg border border-amber-200 bg-amber-50 p-3.5">
              <Clock className="h-4 w-4 shrink-0 text-amber-700" aria-hidden="true" />
              <div>
                <p role="alert" className="text-sm font-semibold text-amber-950">Account temporarily locked after too many failed attempts.</p>
                <p className="mt-0.5 text-xs text-amber-950">
                  Try again in <span className="font-bold tabular-nums">{formatLockout(lockoutSeconds)}</span>
                </p>
              </div>
            </div>
          )}

          {/* Error banner */}
          {!isLocked && error && (
            <div role="alert" className="mb-5 rounded-lg border border-red-200 bg-red-50 p-3 text-sm text-red-800">
              <p>{error}</p>
              {attemptsRemaining != null && attemptsRemaining > 0 && (
                <p className="mt-1 text-xs text-red-800">
                  {attemptsRemaining} attempt{attemptsRemaining !== 1 ? 's' : ''} remaining before lockout.
                </p>
              )}
            </div>
          )}

          {ssoRequired && (
            <div className="mb-2">
              <p className="mb-3 text-sm text-gray-700">This workspace signs in with your organization&apos;s identity provider.</p>
              <SsoButtons lead />
            </div>
          )}
          {(!ssoRequired || emergency) && (
            <form onSubmit={e => void handleSubmit(e)} className="space-y-4">
              <div>
                <label htmlFor="login-email" className={labelClass}>
                  Email address
                </label>
                <input
                  id="login-email"
                  type="email"
                  required
                  autoComplete="email"
                  disabled={isLocked}
                  value={email}
                  onChange={e => { setEmail(e.target.value); setError(''); setAttemptsRemaining(null) }}
                  placeholder="jane@acme.com"
                  className={`${inputClass} mt-1.5`}
                />
              </div>

              <div>
                <label htmlFor="login-password" className={labelClass}>
                  Password
                </label>
                <div className="relative mt-1.5">
                  <input
                    id="login-password"
                    type={showPassword ? 'text' : 'password'}
                    required
                    autoComplete="current-password"
                    disabled={isLocked}
                    value={password}
                    onChange={e => { setPassword(e.target.value); setError(''); setAttemptsRemaining(null) }}
                    className={`${inputClass} pr-11`}
                  />
                  <button
                    type="button"
                    onClick={() => setShowPassword(s => !s)}
                    disabled={isLocked}
                    aria-label="Show password"
                    aria-pressed={showPassword}
                    title={showPassword ? 'Hide password' : 'Show password'}
                    className="absolute right-1 top-1/2 inline-flex h-8 w-8 -translate-y-1/2 items-center justify-center rounded-md text-gray-600 hover:bg-gray-100 hover:text-gray-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 disabled:opacity-50"
                  >
                    {showPassword ? <EyeOff className="h-4 w-4" aria-hidden="true" /> : <Eye className="h-4 w-4" aria-hidden="true" />}
                  </button>
                </div>
              </div>

              <Button
                type="submit"
                variant="primary"
                className="mt-4 h-11 w-full"
                loading={loading}
                disabled={isLocked || !email.trim() || !password}
                icon={<LogIn className="h-4 w-4" aria-hidden="true" />}
              >
                {loading ? 'Signing in…' : isLocked ? `Locked (${formatLockout(lockoutSeconds)})` : 'Sign in'}
              </Button>
            </form>
          )}
          {ssoRequired && !emergency && (
            <button
              type="button"
              onClick={() => setEmergency(true)}
              className="mt-6 w-full text-center text-sm font-medium text-gray-700 underline-offset-2 hover:text-gray-900 hover:underline"
            >
              Emergency administrator sign-in
            </button>
          )}

          {!ssoRequired && <SsoButtons />}

          <p className="mt-6 text-center text-sm text-gray-600">
            No account yet?{' '}
            <Link to="/setup" className="font-medium text-brand-700 hover:underline">
              Run setup
            </Link>
          </p>
        </div>
      </main>
    </div>
  )
}
