import { useCallback, useEffect, useState } from 'react'
import { CheckCircle2, Fingerprint, Link2, Plus, Trash2, Unlink, XCircle } from 'lucide-react'
import {
  ssoApi,
  type IdentityProvider,
  type IdentityProviderInput,
  type LinkedIdentity,
  type ProviderCheck,
  type SsoButton,
} from '../api'
import { SectionCard } from './Settings'

const inputClass =
  'w-full bg-white border border-gray-100 rounded-xl px-4 py-2.5 text-gray-900 placeholder-gray-400 text-sm focus:outline-none focus:ring-4 focus:ring-brand-500/10 focus:border-brand-500/30 transition-all shadow-premium'

/** Plain-English text for the `sso_error` codes the server redirects with. */
export function ssoErrorMessage(code: string | null): string | null {
  switch (code) {
    case null:
    case '':
      return null
    case 'expired':
      return 'Your sign-in took too long or was started in another tab. Please try again.'
    case 'cancelled':
      return 'Sign-in was cancelled at the identity provider.'
    case 'provider_error':
      return 'The identity provider could not complete the sign-in. Try again, or ask a workspace administrator.'
    case 'unavailable':
      return 'Single sign-on with this provider is not available right now. Sign in with your password, or ask a workspace administrator.'
    case 'invalid_response':
      return "The identity provider's answer could not be verified, so you were not signed in. Ask a workspace administrator to check the provider settings."
    case 'not_linked':
      return 'This sign-in is not linked to a Checkgate account yet. Sign in with your password, then link it from My account.'
    case 'account_disabled':
      return 'This account is disabled. Ask a workspace administrator to reactivate it.'
    case 'already_linked':
      return 'That identity is already linked to another Checkgate account.'
    case 'link_conflict':
      return 'Your account is already linked to a different identity at this provider. Unlink it first.'
    case 'session_ended':
      return 'Your session ended before linking finished. Sign in and try again.'
    case 'busy':
      return 'Too many sign-ins are in progress. Try again in a moment.'
    default:
      return 'Single sign-on did not complete. Please try again.'
  }
}

/** "Sign in with …" buttons under the password form. Renders nothing without providers. */
export function SsoButtons({ returnTo = '/' }: { returnTo?: string }) {
  const [buttons, setButtons] = useState<SsoButton[]>([])
  useEffect(() => {
    ssoApi.buttons().then(setButtons).catch(() => setButtons([]))
  }, [])
  if (buttons.length === 0) return null
  return (
    <div className="mt-6">
      <div className="flex items-center gap-3 mb-4" aria-hidden="true">
        <span className="h-px flex-1 bg-gray-100" />
        <span className="text-xs font-medium text-gray-400">or</span>
        <span className="h-px flex-1 bg-gray-100" />
      </div>
      <div className="space-y-2">
        {buttons.map(b => (
          <a
            key={b.slug}
            href={ssoApi.startUrl(b.slug, returnTo)}
            className="w-full flex items-center justify-center gap-2 py-3 px-4 bg-white hover:bg-gray-50 border border-gray-200 text-gray-800 font-semibold rounded-xl transition-colors text-sm"
          >
            <Fingerprint className="w-4 h-4 text-brand-600" aria-hidden="true" />
            Sign in with {b.name}
          </a>
        ))}
      </div>
    </div>
  )
}

function readQuery(name: string): string | null {
  return new URLSearchParams(window.location.search).get(name)
}

/** My account: linked sign-in methods. */
export function LinkedIdentitiesSection() {
  const [identities, setIdentities] = useState<LinkedIdentity[]>([])
  const [buttons, setButtons] = useState<SsoButton[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState(() => ssoErrorMessage(readQuery('sso_error')) ?? '')
  const [notice, setNotice] = useState(() => (readQuery('sso_linked') ? 'Sign-in method linked. You can now use it to sign in.' : ''))
  const [busy, setBusy] = useState<string | number | null>(null)
  const [passwordFor, setPasswordFor] = useState<string | null>(null)
  const [password, setPassword] = useState('')

  const load = useCallback(async () => {
    try {
      const [ids, btns] = await Promise.all([ssoApi.identities(), ssoApi.buttons()])
      setIdentities(ids)
      setButtons(btns)
    } catch {
      setError('Could not load your linked sign-in methods.')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  async function link(slug: string, pw?: string) {
    setError('')
    setNotice('')
    setBusy(slug)
    try {
      const { authorize_url } = await ssoApi.link(slug, pw)
      window.location.assign(authorize_url)
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Could not start linking.'
      if (!pw && /password/i.test(msg)) {
        setPasswordFor(slug)
      } else {
        setError(msg)
      }
      setBusy(null)
    }
  }

  async function unlink(identity: LinkedIdentity) {
    if (!confirm(`Unlink ${identity.provider_name}? You will no longer be able to sign in with it, and its open sessions end.`)) return
    setBusy(identity.id)
    setError('')
    try {
      await ssoApi.unlink(identity.id)
      setIdentities(prev => prev.filter(i => i.id !== identity.id))
      setNotice(`${identity.provider_name} unlinked.`)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not unlink.')
    } finally {
      setBusy(null)
    }
  }

  const linkedSlugs = new Set(identities.map(i => i.provider))
  const available = buttons.filter(b => !linkedSlugs.has(b.slug))
  if (!loading && identities.length === 0 && buttons.length === 0 && !error && !notice) return null

  return (
    <SectionCard
      icon={Link2}
      title="Single sign-on"
      description="Sign in with your organisation's identity provider. Linking is always your choice: Checkgate never links accounts by email address."
    >
      <div aria-live="polite">
        {error && <p role="alert" className="mb-4 p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">{error}</p>}
        {notice && <p role="status" className="mb-4 p-3 rounded-lg bg-emerald-50 border border-emerald-200 text-emerald-700 text-sm">{notice}</p>}
      </div>
      {loading ? (
        <p className="text-gray-400 text-sm">Loading…</p>
      ) : (
        <>
          {identities.length > 0 && (
            <ul className="divide-y divide-gray-50 mb-4" aria-label="Linked sign-in methods">
              {identities.map(i => (
                <li key={i.id} className="flex items-center justify-between gap-4 py-3">
                  <div className="min-w-0">
                    <p className="text-gray-900 text-sm font-medium">
                      {i.provider_name}
                      {!i.provider_enabled && <span className="ml-2 text-xs text-amber-600">(turned off by an administrator)</span>}
                    </p>
                    <p className="text-gray-500 text-xs mt-0.5">
                      {i.email_at_link ?? 'No email shared'} · linked {new Date(i.linked_at).toLocaleDateString()}
                      {i.last_login_at ? ` · last used ${new Date(i.last_login_at).toLocaleString()}` : ' · not used yet'}
                    </p>
                  </div>
                  <button
                    onClick={() => void unlink(i)}
                    disabled={busy !== null}
                    className="shrink-0 flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold text-gray-600 hover:text-rose-600 hover:bg-rose-50 disabled:opacity-50 transition-colors"
                    aria-label={`Unlink ${i.provider_name}`}
                  >
                    <Unlink className="w-3.5 h-3.5" aria-hidden="true" /> Unlink
                  </button>
                </li>
              ))}
            </ul>
          )}
          {available.length > 0 && (
            <div className="flex flex-wrap gap-2">
              {available.map(b => (
                <button
                  key={b.slug}
                  onClick={() => void link(b.slug)}
                  disabled={busy !== null}
                  className="flex items-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold text-brand-700 bg-brand-50 hover:bg-brand-100 disabled:opacity-50 transition-colors"
                >
                  <Link2 className="w-4 h-4" aria-hidden="true" /> Link {b.name}
                </button>
              ))}
            </div>
          )}
          {passwordFor && (
            <form
              className="mt-4 max-w-md space-y-3"
              onSubmit={e => {
                e.preventDefault()
                void link(passwordFor, password)
              }}
            >
              <label htmlFor="link-password" className="block text-sm font-medium text-gray-700">
                Enter your password to confirm it is you
              </label>
              <input
                id="link-password"
                type="password"
                autoComplete="current-password"
                value={password}
                onChange={e => setPassword(e.target.value)}
                className={inputClass}
                required
              />
              <button type="submit" disabled={!password || busy !== null} className="px-5 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">
                Continue
              </button>
            </form>
          )}
        </>
      )}
    </SectionCard>
  )
}

const ALGORITHMS = ['RS256', 'ES256', 'EdDSA', 'RS384', 'RS512', 'PS256', 'PS384', 'PS512', 'ES384']
const DEFAULT_ALGS = ['RS256', 'ES256', 'EdDSA']

interface FormState {
  slug: string
  display_name: string
  issuer: string
  client_id: string
  client_secret: string
  secret_source: 'db' | 'env'
  token_auth_method: 'client_secret_basic' | 'client_secret_post'
  signing_algs: string[]
}

const EMPTY: FormState = {
  slug: '',
  display_name: '',
  issuer: '',
  client_id: '',
  client_secret: '',
  secret_source: 'db',
  token_auth_method: 'client_secret_basic',
  signing_algs: DEFAULT_ALGS,
}

function ProviderForm({ editing, onSaved, onCancel }: {
  editing: IdentityProvider | null
  onSaved: () => void
  onCancel: () => void
}) {
  const [form, setForm] = useState<FormState>(() =>
    editing
      ? {
          slug: editing.slug,
          display_name: editing.display_name,
          issuer: editing.issuer,
          client_id: editing.client_id,
          client_secret: '',
          secret_source: editing.secret_source,
          token_auth_method: editing.token_auth_method,
          signing_algs: editing.signing_algs,
        }
      : EMPTY,
  )
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const set = <K extends keyof FormState>(k: K, v: FormState[K]) => setForm(f => ({ ...f, [k]: v }))

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    setSaving(true)
    setError('')
    const body: IdentityProviderInput = {
      display_name: form.display_name,
      issuer: form.issuer,
      client_id: form.client_id,
      secret_source: form.secret_source,
      token_auth_method: form.token_auth_method,
      signing_algs: form.signing_algs,
    }
    // Write-only: sent only when typed.
    if (form.secret_source === 'db' && form.client_secret) body.client_secret = form.client_secret
    try {
      if (editing) {
        await ssoApi.update(editing.id, body)
      } else {
        await ssoApi.create({ ...body, slug: form.slug })
      }
      onSaved()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not save the provider.')
    } finally {
      setSaving(false)
    }
  }

  const field = (id: string, label: string, hint: string | null, input: React.ReactNode) => (
    <div>
      <label htmlFor={id} className="block text-sm font-medium text-gray-700 mb-1.5">{label}</label>
      {input}
      {hint && <p className="text-xs text-gray-400 mt-1">{hint}</p>}
    </div>
  )

  return (
    <form onSubmit={e => void submit(e)} className="space-y-4 p-4 rounded-xl border border-gray-100 bg-gray-50/50" aria-label={editing ? `Edit ${editing.display_name}` : 'Add a provider'}>
      {!editing &&
        field('sso-slug', 'Short name', 'Lowercase letters, digits and hyphens. It is part of the callback URL and cannot change later.',
          <input id="sso-slug" className={inputClass} value={form.slug} onChange={e => set('slug', e.target.value)} placeholder="kanidm" required />)}
      {field('sso-name', 'Button label', 'Shown as "Sign in with …".',
        <input id="sso-name" className={inputClass} value={form.display_name} onChange={e => set('display_name', e.target.value)} placeholder="Kanidm" required />)}
      {field('sso-issuer', 'Issuer URL', 'Copy it exactly from the provider, including any trailing slash. The discovery URL also works.',
        <input id="sso-issuer" className={inputClass} value={form.issuer} onChange={e => set('issuer', e.target.value)} placeholder="https://idm.example.com/oauth2/openid/checkgate" required />)}
      {field('sso-client', 'Client ID', null,
        <input id="sso-client" className={inputClass} value={form.client_id} onChange={e => set('client_id', e.target.value)} required />)}
      <fieldset>
        <legend className="block text-sm font-medium text-gray-700 mb-1.5">Client secret</legend>
        <div className="flex gap-4 text-sm mb-2">
          <label className="flex items-center gap-2">
            <input type="radio" name="secret-source" checked={form.secret_source === 'db'} onChange={() => set('secret_source', 'db')} />
            Stored encrypted in Checkgate
          </label>
          <label className="flex items-center gap-2">
            <input type="radio" name="secret-source" checked={form.secret_source === 'env'} onChange={() => set('secret_source', 'env')} />
            From the server environment
          </label>
        </div>
        {form.secret_source === 'db' ? (
          <>
            <input
              id="sso-secret"
              type="password"
              autoComplete="new-password"
              aria-label="Client secret"
              className={inputClass}
              value={form.client_secret}
              onChange={e => set('client_secret', e.target.value)}
              placeholder={editing?.has_client_secret ? 'Stored. Leave blank to keep it.' : 'Paste the client secret'}
            />
            <p className="text-xs text-gray-400 mt-1">Write-only: Checkgate never shows it again. Needs CHECKGATE_SECRET_KEY on every server. Changing the issuer or client ID removes it.</p>
          </>
        ) : (
          <p className="text-xs text-gray-500">
            Set <code className="text-gray-700">CHECKGATE_OIDC_{(form.slug || editing?.slug || '<SHORT_NAME>').toUpperCase().replace(/-/g, '_')}_CLIENT_SECRET</code> (or <code>…_FILE</code>) and{' '}
            <code className="text-gray-700">CHECKGATE_OIDC_{(form.slug || editing?.slug || '<SHORT_NAME>').toUpperCase().replace(/-/g, '_')}_ISSUER</code> (this provider&apos;s issuer) on every server. The secret is only sent to that issuer.
          </p>
        )}
      </fieldset>
      <fieldset>
        <legend className="block text-sm font-medium text-gray-700 mb-1.5">Accepted ID token signatures</legend>
        <div className="flex flex-wrap gap-3 text-sm">
          {ALGORITHMS.map(a => (
            <label key={a} className="flex items-center gap-1.5">
              <input
                type="checkbox"
                checked={form.signing_algs.includes(a)}
                onChange={e => set('signing_algs', e.target.checked ? [...form.signing_algs, a] : form.signing_algs.filter(x => x !== a))}
              />
              {a === 'EdDSA' ? 'EdDSA (Ed25519)' : a}
            </label>
          ))}
        </div>
        <p className="text-xs text-gray-400 mt-1">Kanidm signs with ES256 by default. Unsigned and shared-secret (HS256) tokens are always refused.</p>
      </fieldset>
      {field('sso-auth', 'Client authentication', null,
        <select id="sso-auth" className={inputClass} value={form.token_auth_method} onChange={e => set('token_auth_method', e.target.value as FormState['token_auth_method'])}>
          <option value="client_secret_basic">HTTP Basic (client_secret_basic)</option>
          <option value="client_secret_post">Form field (client_secret_post)</option>
        </select>)}
      <div aria-live="polite">{error && <p role="alert" className="p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">{error}</p>}</div>
      <div className="flex gap-2">
        <button type="submit" disabled={saving} className="px-5 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">
          {saving ? 'Saving…' : editing ? 'Save changes' : 'Add provider'}
        </button>
        <button type="button" onClick={onCancel} className="px-5 py-2.5 text-sm font-semibold text-gray-600 hover:bg-gray-100 rounded-xl">Cancel</button>
      </div>
    </form>
  )
}

function CheckList({ checks }: { checks: ProviderCheck[] }) {
  const label: Record<string, string> = {
    callback_url: 'Callback URL',
    client_secret: 'Client secret',
    discovery: 'Discovery',
    signing_keys: 'Signing keys',
  }
  return (
    <ul className="mt-3 space-y-1.5" aria-label="Connection test results">
      {checks.map(c => (
        <li key={c.name} className="flex items-start gap-2 text-xs">
          {c.ok ? <CheckCircle2 className="w-4 h-4 text-emerald-600 shrink-0" aria-label="passed" /> : <XCircle className="w-4 h-4 text-rose-600 shrink-0" aria-label="failed" />}
          <span><span className="font-semibold text-gray-800">{label[c.name] ?? c.name}:</span> <span className="text-gray-600 break-all">{c.detail}</span></span>
        </li>
      ))}
    </ul>
  )
}

/** Settings → Single sign-on (workspace administrators). */
export function SingleSignOnSection() {
  const [providers, setProviders] = useState<IdentityProvider[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [editing, setEditing] = useState<IdentityProvider | 'new' | null>(null)
  const [tests, setTests] = useState<Record<number, { ok: boolean; checks: ProviderCheck[] }>>({})
  const [busy, setBusy] = useState<number | null>(null)

  const load = useCallback(async () => {
    try {
      setProviders(await ssoApi.providers())
      setError('')
    } catch {
      setError('Could not load identity providers.')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  async function act(id: number, f: () => Promise<unknown>) {
    setBusy(id)
    setError('')
    try {
      await f()
      await load()
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    } finally {
      setBusy(null)
    }
  }

  async function test(p: IdentityProvider) {
    setBusy(p.id)
    setError('')
    try {
      const result = await ssoApi.test(p.id)
      setTests(t => ({ ...t, [p.id]: result }))
    } catch (err) {
      setError(err instanceof Error ? err.message : 'The test could not run.')
    } finally {
      setBusy(null)
    }
  }

  return (
    <SectionCard
      icon={Fingerprint}
      title="Single sign-on"
      description="Let people sign in with an OpenID Connect provider such as Kanidm or Keycloak. People link their own accounts from My account; nothing is linked by email."
    >
      <div aria-live="polite">{error && <p role="alert" className="mb-4 p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">{error}</p>}</div>
      {loading ? (
        <p className="text-gray-400 text-sm">Loading…</p>
      ) : (
        <div className="space-y-4">
          {providers.length === 0 && editing === null && (
            <p className="text-sm text-gray-500">No provider yet. Password sign-in works as before.</p>
          )}
          {providers.map(p =>
            editing !== 'new' && editing?.id === p.id ? (
              <ProviderForm key={p.id} editing={p} onCancel={() => setEditing(null)} onSaved={() => { setEditing(null); void load() }} />
            ) : (
              <div key={p.id} className="p-4 rounded-xl border border-gray-100">
                <div className="flex items-start justify-between gap-4">
                  <div className="min-w-0">
                    <p className="text-sm font-semibold text-gray-900 flex items-center gap-2">
                      {p.display_name}
                      <span className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wide ring-1 ${p.enabled ? 'bg-emerald-50 text-emerald-700 ring-emerald-200' : 'bg-gray-50 text-gray-500 ring-gray-200'}`}>
                        {p.enabled ? 'On' : 'Off'}
                      </span>
                    </p>
                    <p className="text-xs text-gray-500 mt-0.5 break-all">{p.issuer}</p>
                    <p className="text-xs text-gray-500 mt-0.5">
                      {p.linked_identities} linked account{p.linked_identities === 1 ? '' : 's'} · secret {p.has_client_secret ? 'set' : 'missing'} · {p.signing_algs.join(', ')}
                    </p>
                    <p className="text-xs text-gray-500 mt-1">
                      Callback URL to register at the provider:{' '}
                      {p.redirect_uri ? <code className="text-gray-700 break-all">{p.redirect_uri}</code> : <span className="text-amber-600">set CHECKGATE_PUBLIC_URL first</span>}
                    </p>
                  </div>
                </div>
                <div className="flex flex-wrap gap-2 mt-3">
                  <button onClick={() => void test(p)} disabled={busy !== null} className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-gray-100 hover:bg-gray-200 text-gray-700 disabled:opacity-50">
                    {busy === p.id ? 'Working…' : 'Test connection'}
                  </button>
                  <button
                    onClick={() => {
                      if (p.enabled && !confirm(`Turn off ${p.display_name}? Everyone signed in with it is signed out now.`)) return
                      void act(p.id, () => ssoApi.update(p.id, { enabled: !p.enabled }))
                    }}
                    disabled={busy !== null}
                    className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-brand-50 hover:bg-brand-100 text-brand-700 disabled:opacity-50"
                  >
                    {p.enabled ? 'Turn off' : 'Turn on'}
                  </button>
                  <button onClick={() => setEditing(p)} disabled={busy !== null} className="px-3 py-1.5 rounded-lg text-xs font-semibold text-gray-600 hover:bg-gray-100 disabled:opacity-50">Edit</button>
                  <button
                    onClick={() => {
                      if (!confirm(`Delete ${p.display_name}? ${p.linked_identities} linked account${p.linked_identities === 1 ? '' : 's'} lose this sign-in method, and its sessions end.`)) return
                      void act(p.id, () => ssoApi.remove(p.id))
                    }}
                    disabled={busy !== null}
                    className="flex items-center gap-1 px-3 py-1.5 rounded-lg text-xs font-semibold text-rose-600 hover:bg-rose-50 disabled:opacity-50"
                    aria-label={`Delete ${p.display_name}`}
                  >
                    <Trash2 className="w-3.5 h-3.5" aria-hidden="true" /> Delete
                  </button>
                </div>
                {tests[p.id] && (
                  <div role="status" className="mt-2">
                    <p className={`text-xs font-semibold ${tests[p.id].ok ? 'text-emerald-700' : 'text-rose-700'}`}>
                      {tests[p.id].ok ? 'Everything Checkgate can check from here works.' : 'Something needs attention:'}
                    </p>
                    <CheckList checks={tests[p.id].checks} />
                  </div>
                )}
              </div>
            ),
          )}
          {editing === 'new' ? (
            <ProviderForm editing={null} onCancel={() => setEditing(null)} onSaved={() => { setEditing(null); void load() }} />
          ) : (
            <button
              onClick={() => setEditing('new')}
              className="flex items-center gap-2 px-4 py-2.5 rounded-xl text-sm font-semibold text-brand-700 bg-brand-50 hover:bg-brand-100"
            >
              <Plus className="w-4 h-4" aria-hidden="true" /> Add a provider
            </button>
          )}
        </div>
      )}
    </SectionCard>
  )
}
