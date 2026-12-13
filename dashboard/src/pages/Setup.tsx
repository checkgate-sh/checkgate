import { useState, useEffect, type ReactNode } from 'react'
import { useNavigate, Link } from 'react-router-dom'
import { Flag, ArrowRight, CheckCircle2, Shield, Zap, Globe, Eye, EyeOff, Building2, KeyRound } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import QuickstartSnippets from '../components/QuickstartSnippets'
import { Button, ErrorBanner, Field, Loading, SecretReveal, hintClass, inputClass } from '../components/ui'

const STEPS = ['Welcome', 'Workspace', 'Your account', 'SDK key', 'Done'] as const

const FEATURES = [
  { icon: Zap, title: 'In-process evaluation', desc: 'Flags are evaluated inside your application, without a network call.' },
  { icon: Globe, title: 'Real-time updates', desc: 'Changes reach connected SDKs within moments.' },
  { icon: Shield, title: 'Self-hosted and private', desc: 'Your data stays on your infrastructure.' },
]

const bigButton = 'h-11 w-full'

/** A password input with a labelled show/hide button. */
function PasswordInput({
  inputProps,
  value,
  onChange,
  shown,
  onToggle,
  what,
  autoComplete,
}: {
  inputProps: { id: string; 'aria-describedby'?: string; 'aria-invalid'?: boolean }
  value: string
  onChange: (v: string) => void
  shown: boolean
  onToggle: () => void
  what: string
  autoComplete: string
}) {
  return (
    <div className="relative">
      <input
        {...inputProps}
        type={shown ? 'text' : 'password'}
        autoComplete={autoComplete}
        value={value}
        onChange={e => onChange(e.target.value)}
        className={`${inputClass} pr-11`}
      />
      <button
        type="button"
        onClick={onToggle}
        aria-label={`Show ${what}`}
        aria-pressed={shown}
        title={shown ? `Hide ${what}` : `Show ${what}`}
        className="absolute right-1 top-1/2 inline-flex h-8 w-8 -translate-y-1/2 items-center justify-center rounded-md text-gray-600 hover:bg-gray-100 hover:text-gray-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
      >
        {shown ? <EyeOff className="h-4 w-4" aria-hidden="true" /> : <Eye className="h-4 w-4" aria-hidden="true" />}
      </button>
    </div>
  )
}

function StepIcon({ children }: { children: ReactNode }) {
  return (
    <div className="mb-5 flex h-12 w-12 items-center justify-center rounded-xl border border-brand-100 bg-brand-50 text-brand-700" aria-hidden="true">
      {children}
    </div>
  )
}

export default function Setup() {
  const { completeSetup } = useAuth()
  const navigate = useNavigate()
  const [step, setStep] = useState(0)

  // Step 0: one-time setup token. Kept in memory only — never stored or put
  // in a URL. The server prints where to find it on first boot.
  const [setupToken, setSetupToken] = useState('')
  const [tokenChecking, setTokenChecking] = useState(false)
  const [tokenError, setTokenError] = useState('')

  // Step 1: Workspace + first project
  const [workspaceName, setWorkspaceName] = useState('')
  const [projectName, setProjectName] = useState('')

  // Step 2: Account
  const [name, setName] = useState('')
  const [email, setEmail] = useState('')
  const [password, setPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')
  const [showPassword, setShowPassword] = useState(false)
  const [showConfirm, setShowConfirm] = useState(false)

  // Step 3: SDK key
  const [sdkKey, setSdkKey] = useState('')
  const [keyEnvironment, setKeyEnvironment] = useState('')
  const [keyLoading, setKeyLoading] = useState(false)
  const [keyError, setKeyError] = useState('')
  const [confirmed, setConfirmed] = useState(false)

  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)

  function fetchSetupKey(token: string): Promise<Response> {
    return fetch('/api/setup/key', {
      credentials: 'same-origin',
      headers: { 'X-Checkgate-Setup-Token': token },
    })
  }

  // Verify the token up front (the SDK key endpoint requires it) so a wrong
  // token is caught before the user fills in the rest of the wizard.
  async function handleVerifyToken() {
    const token = setupToken.trim()
    if (!token) return
    setTokenError('')
    setTokenChecking(true)
    try {
      const res = await fetchSetupKey(token)
      if (res.status === 401) {
        setTokenError('That setup token is not valid.')
        return
      }
      if (res.status === 404) {
        setTokenError('Setup is already complete. Please sign in instead.')
        return
      }
      if (!res.ok) {
        setTokenError(`The token could not be checked (the server answered ${res.status}). Try again.`)
        return
      }
      const data = await res.json() as { key: string; environment_name?: string }
      setSdkKey(data.key)
      setKeyEnvironment(data.environment_name ?? '')
      setStep(1)
    } catch {
      setTokenError('Could not reach the server.')
    } finally {
      setTokenChecking(false)
    }
  }

  // Fetch the generated key when the user reaches step 3, if not already loaded.
  useEffect(() => {
    if (step !== 3 || sdkKey) return
    setKeyLoading(true)
    setKeyError('')
    fetchSetupKey(setupToken.trim())
      .then(async res => {
        if (!res.ok) throw new Error(`Server returned ${res.status}`)
        const data = await res.json() as { key: string; environment_name?: string }
        setSdkKey(data.key)
        setKeyEnvironment(data.environment_name ?? '')
      })
      .catch(() => setKeyError('Could not load the SDK key. Is the server running?'))
      .finally(() => setKeyLoading(false))
  }, [step, sdkKey, setupToken])

  async function handleFinish() {
    setError('')
    setLoading(true)
    const result = await completeSetup(workspaceName.trim(), projectName.trim() || 'My App', name.trim(), email.trim(), password, setupToken.trim())
    setLoading(false)
    if (!result.ok) {
      setError(result.error ?? 'Setup failed.')
      return
    }
    navigate('/')
  }

  const passwordsMatch = password === confirmPassword
  const accountValid =
    name.trim().length > 0 &&
    email.trim().length > 0 &&
    password.length >= 8 &&
    passwordsMatch

  return (
    <div className="flex min-h-screen bg-gray-50">
      {/* Left panel (large screens) */}
      <div className="hidden flex-col justify-between border-r border-gray-200 bg-white p-12 lg:flex lg:w-1/2 xl:p-20">
        <div className="flex items-center gap-3">
          <img src="/logo.svg" alt="" className="h-8 w-8 object-contain" />
          <span className="font-display text-2xl font-bold tracking-tight text-gray-900">Checkgate</span>
        </div>

        <div className="max-w-lg">
          <p className="mb-6 font-display text-4xl font-bold leading-[1.15] tracking-tight text-gray-900">
            Feature flags built for the <span className="text-brand-700">modern web.</span>
          </p>
          <p className="mb-10 text-lg leading-relaxed text-gray-600">
            Self-hosted, open source, and built in Rust.
          </p>
          <ul className="space-y-5">
            {FEATURES.map(({ icon: Icon, title, desc }) => (
              <li key={title} className="flex gap-4">
                <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-brand-100 bg-brand-50" aria-hidden="true">
                  <Icon className="h-4 w-4 text-brand-700" />
                </div>
                <div>
                  <p className="text-sm font-medium text-gray-900">{title}</p>
                  <p className="text-sm text-gray-600">{desc}</p>
                </div>
              </li>
            ))}
          </ul>
        </div>

        <p className="text-sm text-gray-600">Apache 2.0 licensed · Open source</p>
      </div>

      {/* Right panel */}
      <main className="flex flex-1 flex-col items-center justify-center p-4 sm:p-8">
        <div className="mb-6 flex items-center gap-3 lg:hidden">
          <img src="/logo.svg" alt="" className="h-7 w-7 object-contain" />
          <span className="font-display text-xl font-bold tracking-tight text-gray-900">Checkgate</span>
        </div>

        {/* Progress */}
        <ol aria-label="Setup progress" className="mb-8 flex items-center gap-2">
          {STEPS.map((label, i) => (
            <li key={label} aria-current={i === step ? 'step' : undefined} className="flex items-center gap-2">
              <span
                className={`flex h-8 w-8 items-center justify-center rounded-lg text-xs font-bold ${
                  i < step ? 'bg-brand-600 text-white' : i === step ? 'bg-brand-50 text-brand-800 ring-2 ring-brand-600/30' : 'bg-gray-100 text-gray-600'
                }`}
              >
                {i < step ? <CheckCircle2 className="h-4 w-4" aria-hidden="true" /> : <span aria-hidden="true">{i + 1}</span>}
                <span className="sr-only">
                  Step {i + 1} of {STEPS.length}: {label}
                  {i < step ? ' (done)' : i === step ? ' (current)' : ''}
                </span>
              </span>
              {i < STEPS.length - 1 && (
                <span aria-hidden="true" className={`h-1 w-6 rounded-full sm:w-10 ${i < step ? 'bg-brand-600' : 'bg-gray-200'}`} />
              )}
            </li>
          ))}
        </ol>

        <div className="w-full max-w-lg rounded-2xl border border-gray-200 bg-white p-6 shadow-sm sm:p-10">
          {/* Step 0: Welcome */}
          {step === 0 && (
            <div className="text-center">
              <div className="mx-auto mb-6 flex h-14 w-14 items-center justify-center rounded-2xl border border-brand-100 bg-brand-50 text-brand-700" aria-hidden="true">
                <Flag className="h-7 w-7" />
              </div>
              <h1 className="mb-2 text-2xl font-bold text-gray-900">Welcome to Checkgate</h1>
              <p className="mb-6 text-gray-600">
                Set up your workspace in under a minute: name it, create an administrator account, and get your first SDK key.
              </p>
              <form
                className="mb-6 text-left"
                onSubmit={e => { e.preventDefault(); void handleVerifyToken() }}
              >
                <label htmlFor="setup-token" className="mb-1.5 block text-sm font-medium text-gray-800">
                  Setup token
                </label>
                <div className="relative">
                  <KeyRound className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-gray-500" aria-hidden="true" />
                  <input
                    id="setup-token"
                    autoFocus
                    type="password"
                    autoComplete="off"
                    spellCheck={false}
                    value={setupToken}
                    onChange={e => { setSetupToken(e.target.value); setTokenError('') }}
                    placeholder="Paste the one-time setup token"
                    aria-describedby="setup-token-hint"
                    aria-invalid={tokenError ? true : undefined}
                    className={`${inputClass} pl-9 font-mono`}
                  />
                </div>
                <p id="setup-token-hint" className={hintClass}>
                  The value of <code>SETUP_TOKEN</code>, or the token the server wrote to its{' '}
                  <code>checkgate-setup-token</code> file on first start (see the server log for the path).
                </p>
                {tokenError && (
                  <p role="alert" className="mt-2 text-sm font-medium text-red-700">{tokenError}</p>
                )}
                <Button
                  type="submit"
                  variant="primary"
                  className={`mt-6 ${bigButton}`}
                  loading={tokenChecking}
                  disabled={!setupToken.trim()}
                >
                  Get started <ArrowRight className="h-4 w-4" aria-hidden="true" />
                </Button>
              </form>
              <p className="mt-6 text-sm text-gray-600">
                Already set up?{' '}
                <Link to="/login" className="font-medium text-brand-700 hover:underline">
                  Sign in
                </Link>
              </p>
            </div>
          )}

          {/* Step 1: Workspace */}
          {step === 1 && (
            <form onSubmit={e => { e.preventDefault(); if (workspaceName.trim()) setStep(2) }}>
              <StepIcon><Building2 className="h-6 w-6" /></StepIcon>
              <h1 className="mb-1 text-2xl font-bold text-gray-900">Name your workspace</h1>
              <p className="mb-6 text-sm text-gray-600">Usually your company or team name. It appears in the dashboard.</p>
              <div className="space-y-4">
                <Field label="Company or workspace name">
                  {props => (
                    <input {...props} autoFocus type="text" value={workspaceName} onChange={e => setWorkspaceName(e.target.value)} placeholder="Acme Corp" className={inputClass} />
                  )}
                </Field>
                <Field label="First project name" optional hint={'You can add more projects later. Leave it empty to use "My App".'}>
                  {props => (
                    <input {...props} type="text" value={projectName} onChange={e => setProjectName(e.target.value)} placeholder="My App" className={inputClass} />
                  )}
                </Field>
              </div>
              <div className="mt-6 flex gap-3">
                <Button className="h-10 flex-1" onClick={() => setStep(0)}>Back</Button>
                <Button type="submit" variant="primary" className="h-10 flex-1" disabled={!workspaceName.trim()}>
                  Continue <ArrowRight className="h-4 w-4" aria-hidden="true" />
                </Button>
              </div>
            </form>
          )}

          {/* Step 2: Account details */}
          {step === 2 && (
            <form onSubmit={e => { e.preventDefault(); if (accountValid) setStep(3) }}>
              <h1 className="mb-1 text-2xl font-bold text-gray-900">Create your administrator account</h1>
              <p className="mb-6 text-sm text-gray-600">Use your work email. Your password must be at least 8 characters.</p>
              <div className="space-y-4">
                <Field label="Full name">
                  {props => (
                    <input {...props} autoFocus type="text" autoComplete="name" value={name} onChange={e => setName(e.target.value)} placeholder="Jane Smith" className={inputClass} />
                  )}
                </Field>
                <Field label="Work email">
                  {props => (
                    <input {...props} type="email" autoComplete="email" value={email} onChange={e => setEmail(e.target.value)} placeholder="jane@acme.com" className={inputClass} />
                  )}
                </Field>
                <Field label="Password" hint="At least 8 characters.">
                  {props => (
                    <PasswordInput
                      inputProps={props}
                      value={password}
                      onChange={setPassword}
                      shown={showPassword}
                      onToggle={() => setShowPassword(s => !s)}
                      what="password"
                      autoComplete="new-password"
                    />
                  )}
                </Field>
                <Field label="Confirm password" error={confirmPassword && !passwordsMatch ? "Passwords don't match." : undefined}>
                  {props => (
                    <PasswordInput
                      inputProps={props}
                      value={confirmPassword}
                      onChange={setConfirmPassword}
                      shown={showConfirm}
                      onToggle={() => setShowConfirm(s => !s)}
                      what="password confirmation"
                      autoComplete="new-password"
                    />
                  )}
                </Field>
              </div>
              <div className="mt-6 flex gap-3">
                <Button className="h-10 flex-1" onClick={() => setStep(1)}>Back</Button>
                <Button type="submit" variant="primary" className="h-10 flex-1" disabled={!accountValid}>
                  Continue <ArrowRight className="h-4 w-4" aria-hidden="true" />
                </Button>
              </div>
            </form>
          )}

          {/* Step 3: SDK key — auto-generated by the server */}
          {step === 3 && (
            <div>
              <h1 className="mb-1 text-2xl font-bold text-gray-900">Your SDK key</h1>
              <p className="mb-6 text-sm text-gray-600">
                Your applications use this key to read flag values from the{' '}
                <strong className="text-gray-900">{keyEnvironment || 'Development'}</strong> environment of your first project.
                You can create keys for other environments later, under SDK keys. It is not a sign-in credential.
              </p>

              {keyError && <ErrorBanner className="mb-4" message={keyError} />}
              {error && <ErrorBanner className="mb-4" message={error} />}

              <div className="mb-4">
                {keyLoading ? (
                  <Loading label="Loading your SDK key…" />
                ) : sdkKey ? (
                  <SecretReveal
                    title={`SDK key for ${keyEnvironment || 'Development'}`}
                    value={sdkKey}
                    kind="SDK key"
                    onDismiss={() => setConfirmed(true)}
                  />
                ) : null}
              </div>

              {sdkKey && (
                <div className="mb-5">
                  <p className="mb-1.5 text-sm font-medium text-gray-800">
                    Try it: create a flag called <code className="font-mono">new-checkout</code> after setup, then run
                  </p>
                  <QuickstartSnippets sdkKey={sdkKey} />
                </div>
              )}

              <label className="mb-6 flex cursor-pointer select-none items-start gap-3">
                <input
                  type="checkbox"
                  checked={confirmed}
                  onChange={e => setConfirmed(e.target.checked)}
                  className="mt-0.5 h-4 w-4 accent-brand-600"
                />
                <span className="text-sm text-gray-700">
                  I have copied and saved my SDK key. I understand it will not be shown again.
                </span>
              </label>

              <div className="flex gap-3">
                <Button className="h-11 flex-1" onClick={() => setStep(2)}>Back</Button>
                <Button
                  variant="primary"
                  className="h-11 flex-1"
                  onClick={() => void handleFinish()}
                  loading={loading}
                  disabled={!confirmed || !sdkKey}
                  icon={<CheckCircle2 className="h-4 w-4" aria-hidden="true" />}
                >
                  Finish setup
                </Button>
              </div>
            </div>
          )}
        </div>
      </main>
    </div>
  )
}
