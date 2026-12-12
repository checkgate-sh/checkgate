import { useCallback, useEffect, useState } from 'react'
import { CheckCircle2, Fingerprint, Link2, Plus, Trash2, Unlink, XCircle } from 'lucide-react'
import {
  errorCode,
  ssoApi,
  type IdentityProvider,
  type IdentityProviderInput,
  type LinkedIdentity,
  type PresetName,
  type ProviderCheck,
  type ProviderPreset,
  type SignInPreview,
  type SsoButton,
} from '../api'
import { SectionCard } from './Settings'
import { ProviderProvisioning } from '../components/ProviderProvisioning'
import {
  ClaimPreview,
  CompatibilityBadge,
  ConfirmIdentity,
  CopyButton,
  PRESET_GUIDE,
  PresetCards,
  inputClass,
  useConfirmed,
} from './SsoAdmin'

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
      return 'This sign-in is not linked to a Checkgate account yet. Sign in with your password and link it from My account, or ask a workspace administrator for access.'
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
    case 'organization_not_allowed':
      return "That account belongs to an organization or domain this workspace does not accept. Sign in with your work account."
    case 'invite_invalid':
      return 'This invite is not valid or has expired. Ask a workspace administrator for a new one.'
    case 'not_admin':
      return 'Only workspace administrators can run a test sign-in.'
    case 'not_fresh':
      return 'The identity provider reused an earlier sign-in. Sign in at the provider again and retry.'
    case 'auth_time_missing':
      return 'The identity provider did not say when you signed in, so Checkgate cannot confirm it is you. For Microsoft Entra ID, add the auth_time optional claim to ID tokens (see the setup guide).'
    default:
      return 'Single sign-on did not complete. Please try again.'
  }
}

/** "Sign in with …" buttons under the password form. Renders nothing without providers. */
export function SsoButtons({ returnTo = '/', lead = false }: { returnTo?: string; lead?: boolean }) {
  const [buttons, setButtons] = useState<SsoButton[]>([])
  useEffect(() => {
    ssoApi.buttons().then(setButtons).catch(() => setButtons([]))
  }, [])
  if (buttons.length === 0) return null
  return (
    <div className={lead ? '' : 'mt-6'}>
      <div className={`flex items-center gap-3 mb-4${lead ? ' hidden' : ''}`} aria-hidden="true">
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
  const [confirmFor, setConfirmFor] = useState<string | null>(null)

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
      if (errorCode(err) === 'reauthentication_required') {
        // Single sign-on is required: confirm at a linked provider first.
        setConfirmFor(slug)
      } else if (!pw && /password/i.test(msg)) {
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
          {confirmFor && (
            <div className="mt-4">
              <ConfirmIdentity
                returnTo="/account"
                onCancel={() => setConfirmFor(null)}
                onConfirmed={() => {
                  const slug = confirmFor
                  setConfirmFor(null)
                  void link(slug)
                }}
              />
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

interface FormState {
  preset: PresetName
  slug: string
  display_name: string
  issuer: string
  client_id: string
  client_secret: string
  secret_source: 'db' | 'env'
  token_auth_method: 'client_secret_basic' | 'client_secret_post'
  signing_algs: string[]
  allowed_domains: string
  groups_claim: string
  roles_claim: string
}

function fromPreset(p: ProviderPreset | undefined, prev?: FormState): FormState {
  return {
    preset: p?.preset ?? 'generic',
    slug: prev?.slug || (p && p.preset !== 'generic' ? p.preset : ''),
    display_name: prev?.display_name || (p && p.preset !== 'generic' ? p.label : ''),
    issuer: prev?.issuer ?? '',
    client_id: prev?.client_id ?? '',
    client_secret: prev?.client_secret ?? '',
    secret_source: prev?.secret_source ?? 'db',
    token_auth_method: p?.token_auth_method ?? 'client_secret_basic',
    signing_algs: p?.signing_algs ?? ['RS256', 'ES256', 'EdDSA'],
    allowed_domains: prev?.allowed_domains ?? '',
    groups_claim: p?.groups_claim ?? '',
    roles_claim: p?.roles_claim ?? '',
  }
}

function ProviderForm({ editing, presets, onSaved, onCancel }: {
  editing: IdentityProvider | null
  presets: ProviderPreset[]
  onSaved: () => void
  onCancel: () => void
}) {
  const [form, setForm] = useState<FormState>(() =>
    editing
      ? {
          preset: editing.preset,
          slug: editing.slug,
          display_name: editing.display_name,
          issuer: editing.issuer,
          client_id: editing.client_id,
          client_secret: '',
          secret_source: editing.secret_source,
          token_auth_method: editing.token_auth_method,
          signing_algs: editing.signing_algs,
          allowed_domains: editing.allowed_domains.join(', '),
          groups_claim: editing.groups_claim ?? '',
          roles_claim: editing.roles_claim ?? '',
        }
      : fromPreset(presets.find(p => p.preset === 'kanidm') ?? presets[0]),
  )
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const [advanced, setAdvanced] = useState(false)
  const { run, prompt } = useConfirmed()
  const set = <K extends keyof FormState>(k: K, v: FormState[K]) => setForm(f => ({ ...f, [k]: v }))
  const preset = presets.find(p => p.preset === form.preset)
  const guide = PRESET_GUIDE[form.preset]
  const allowed = preset?.allowed_algs ?? ALGORITHMS
  const locked = (editing?.linked_identities ?? 0) > 0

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
      signing_algs: form.signing_algs.filter(a => allowed.includes(a)),
      preset: form.preset,
      groups_claim: form.groups_claim,
      roles_claim: form.roles_claim,
    }
    if (form.preset === 'google') {
      body.allowed_domains = form.allowed_domains.split(/[\s,]+/).filter(Boolean)
    }
    // Write-only: sent only when typed.
    if (form.secret_source === 'db' && form.client_secret) body.client_secret = form.client_secret
    try {
      await run(async () => {
        if (editing) {
          await ssoApi.update(editing.id, body)
        } else {
          await ssoApi.create({ ...body, slug: form.slug })
        }
        onSaved()
      })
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
      {!editing && presets.length > 0 && (
        <PresetCards presets={presets} value={form.preset} onChange={p => setForm(f => fromPreset(p, f))} />
      )}
      {editing && locked && (
        <p className="text-xs text-gray-500">
          {editing.linked_identities} account{editing.linked_identities === 1 ? ' is' : 's are'} linked, so the provider kind, issuer and identity settings cannot change: their identities were proved under the current ones.
        </p>
      )}
      {preset && (
        <div className="p-3 rounded-lg bg-white border border-gray-100">
          <div className="flex items-center gap-2"><span className="text-xs font-semibold text-gray-800">{preset.label}</span><CompatibilityBadge c={preset.compatibility} /></div>
          <ol className="mt-2 list-decimal list-inside text-xs text-gray-600 space-y-0.5">
            {guide.steps.map(step => <li key={step}>{step}</li>)}
          </ol>
          {preset.public_only && <p className="text-xs text-gray-400 mt-2">Checkgate only connects to this provider on public addresses.</p>}
        </div>
      )}
      {!editing &&
        field('sso-slug', 'Short name', 'Lowercase letters, digits and hyphens. It is part of the callback URL and cannot change later.',
          <input id="sso-slug" className={inputClass} value={form.slug} onChange={e => set('slug', e.target.value)} placeholder="kanidm" required />)}
      {field('sso-name', 'Button label', 'Shown as "Sign in with …".',
        <input id="sso-name" className={inputClass} value={form.display_name} onChange={e => set('display_name', e.target.value)} placeholder={preset?.label ?? 'Kanidm'} required />)}
      {field('sso-issuer', 'Issuer URL', guide.issuerHint,
        <input id="sso-issuer" className={inputClass} value={form.issuer} onChange={e => set('issuer', e.target.value)} placeholder={guide.issuer} required disabled={locked} />)}
      {field('sso-client', 'Client ID', form.preset === 'entra' ? 'The Application (client) ID of your app registration.' : null,
        <input id="sso-client" className={inputClass} value={form.client_id} onChange={e => set('client_id', e.target.value)} required />)}
      {form.preset === 'google' &&
        field('sso-domains', 'Allowed Workspace domains', 'Comma-separated, for example acme.com. Accounts outside these domains (including personal Gmail) are refused.',
          <input id="sso-domains" className={inputClass} value={form.allowed_domains} onChange={e => set('allowed_domains', e.target.value)} placeholder="acme.com" required />)}
      {editing?.tenant_id && (
        <p className="text-xs text-gray-500">Tenant: <code className="text-gray-700">{editing.tenant_id}</code> (from the issuer). Tokens from any other tenant are refused.</p>
      )}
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
      <button type="button" onClick={() => setAdvanced(a => !a)} className="text-xs font-semibold text-brand-700" aria-expanded={advanced}>
        {advanced ? 'Hide advanced settings' : 'Advanced settings'}
      </button>
      {advanced && (
        <div className="space-y-4">
          <fieldset>
            <legend className="block text-sm font-medium text-gray-700 mb-1.5">Accepted ID token signatures</legend>
            <div className="flex flex-wrap gap-3 text-sm">
              {ALGORITHMS.filter(a => allowed.includes(a)).map(a => (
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
            <p className="text-xs text-gray-400 mt-1">Unsigned and shared-secret (HS256) tokens are always refused.</p>
          </fieldset>
          {field('sso-auth', 'Client authentication', null,
            <select id="sso-auth" className={inputClass} value={form.token_auth_method} onChange={e => set('token_auth_method', e.target.value as FormState['token_auth_method'])}>
              <option value="client_secret_basic">HTTP Basic (client_secret_basic)</option>
              <option value="client_secret_post">Form field (client_secret_post)</option>
            </select>)}
          <div className="grid sm:grid-cols-2 gap-4">
            {field('sso-groups', 'Groups claim', 'Shown in the test sign-in preview. Not used for access yet.',
              <input id="sso-groups" className={inputClass} value={form.groups_claim} onChange={e => set('groups_claim', e.target.value)} placeholder="groups" />)}
            {field('sso-roles', 'Roles claim', 'A claim name or dotted path, such as realm_access.roles.',
              <input id="sso-roles" className={inputClass} value={form.roles_claim} onChange={e => set('roles_claim', e.target.value)} placeholder="roles" />)}
          </div>
        </div>
      )}
      {prompt}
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
  const [presets, setPresets] = useState<ProviderPreset[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState(() => {
    const code = readQuery('sso_test_error')
    return code ? `Test sign-in failed: ${ssoErrorMessage(code) ?? code}` : ''
  })
  const [editing, setEditing] = useState<IdentityProvider | 'new' | null>(null)
  const [tests, setTests] = useState<Record<number, { ok: boolean; checks: ProviderCheck[] }>>({})
  const [preview, setPreview] = useState<SignInPreview | null>(null)
  const [busy, setBusy] = useState<number | null>(null)
  const [groupsOpen, setGroupsOpen] = useState<number | null>(null)
  const { run, prompt } = useConfirmed()

  const load = useCallback(async () => {
    try {
      const [list, kinds] = await Promise.all([ssoApi.providers(), ssoApi.presets().catch(() => [])])
      setProviders(list)
      setPresets(kinds)
    } catch {
      setError('Could not load identity providers.')
    } finally {
      setLoading(false)
    }
  }, [])

  useEffect(() => { void load() }, [load])
  useEffect(() => {
    // Back from a test sign-in: show what it found (once).
    if (readQuery('sso_test')) {
      ssoApi.testResult().then(setPreview).catch(() => undefined)
    }
  }, [])

  async function act(id: number, f: () => Promise<unknown>) {
    setBusy(id)
    setError('')
    try {
      await run(async () => {
        await f()
        await load()
      })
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

  async function testSignIn(p: IdentityProvider) {
    setBusy(p.id)
    setError('')
    try {
      const { authorize_url } = await ssoApi.testSignIn(p.id)
      window.location.assign(authorize_url)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'The test sign-in could not start.')
      setBusy(null)
    }
  }

  return (
    <SectionCard
      icon={Fingerprint}
      title="Single sign-on"
      description="Let people sign in with Kanidm, Keycloak, Microsoft Entra ID, Okta, Google Workspace or another OpenID Connect provider. People link their own accounts from My account (or with an invite); nothing is linked by email."
    >
      <div aria-live="polite">{error && <p role="alert" className="mb-4 p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">{error}</p>}</div>
      {preview && <div className="mb-4"><ClaimPreview preview={preview} onClose={() => setPreview(null)} /></div>}
      {prompt && <div className="mb-4">{prompt}</div>}
      {loading ? (
        <p className="text-gray-400 text-sm">Loading…</p>
      ) : (
        <div className="space-y-4">
          {providers.length === 0 && editing === null && (
            <p className="text-sm text-gray-500">No provider yet. Password sign-in works as before.</p>
          )}
          {providers.map(p =>
            editing !== 'new' && editing?.id === p.id ? (
              <ProviderForm key={p.id} editing={p} presets={presets} onCancel={() => setEditing(null)} onSaved={() => { setEditing(null); void load() }} />
            ) : (
              <div key={p.id} className="p-4 rounded-xl border border-gray-100">
                <div className="flex items-start justify-between gap-4">
                  <div className="min-w-0">
                    <p className="text-sm font-semibold text-gray-900 flex flex-wrap items-center gap-2">
                      {p.display_name}
                      <span className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wide ring-1 ${p.enabled ? 'bg-emerald-50 text-emerald-700 ring-emerald-200' : 'bg-gray-50 text-gray-500 ring-gray-200'}`}>
                        {p.enabled ? 'On' : 'Off'}
                      </span>
                      <span className="text-xs font-normal text-gray-500">{p.preset_label}</span>
                      <CompatibilityBadge c={p.compatibility} />
                      <span className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wide ring-1 ${p.verified ? 'bg-brand-50 text-brand-700 ring-brand-200' : 'bg-amber-50 text-amber-700 ring-amber-200'}`}>
                        {p.verified ? 'Test sign-in passed' : 'Not verified'}
                      </span>
                    </p>
                    <p className="text-xs text-gray-500 mt-0.5 break-all">{p.issuer}</p>
                    <p className="text-xs text-gray-500 mt-0.5">
                      {p.linked_identities} linked account{p.linked_identities === 1 ? '' : 's'} · secret {p.has_client_secret ? 'set' : 'missing'} · {p.signing_algs.join(', ')}
                      {p.subject_strategy === 'tid_oid' && ' · identity: tenant + object ID'}
                      {p.allowed_domains.length > 0 && ` · domains: ${p.allowed_domains.join(', ')}`}
                    </p>
                    <p className="text-xs text-gray-500 mt-1 flex flex-wrap items-center gap-1">
                      Callback URL to register at the provider:{' '}
                      {p.redirect_uri ? (
                        <>
                          <code className="text-gray-700 break-all">{p.redirect_uri}</code>
                          <CopyButton text={p.redirect_uri} label={`Copy the callback URL of ${p.display_name}`} />
                        </>
                      ) : <span className="text-amber-600">set CHECKGATE_PUBLIC_URL first</span>}
                    </p>
                  </div>
                </div>
                <div className="flex flex-wrap gap-2 mt-3">
                  <button onClick={() => void test(p)} disabled={busy !== null} className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-gray-100 hover:bg-gray-200 text-gray-700 disabled:opacity-50">
                    {busy === p.id ? 'Working…' : 'Test connection'}
                  </button>
                  <button onClick={() => void testSignIn(p)} disabled={busy !== null || !p.has_client_secret} className="px-3 py-1.5 rounded-lg text-xs font-semibold bg-gray-100 hover:bg-gray-200 text-gray-700 disabled:opacity-50" title="Sign in at the provider yourself and see what Checkgate receives. Nothing is linked.">
                    Test sign-in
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
                    onClick={() => setGroupsOpen(groupsOpen === p.id ? null : p.id)}
                    aria-expanded={groupsOpen === p.id}
                    className="px-3 py-1.5 rounded-lg text-xs font-semibold text-gray-600 hover:bg-gray-100"
                  >
                    Groups and new accounts
                  </button>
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
                      {tests[p.id].ok ? 'Everything Checkgate can check from here works. Run a test sign-in to verify the provider end to end.' : 'Something needs attention:'}
                    </p>
                    <CheckList checks={tests[p.id].checks} />
                  </div>
                )}
                {groupsOpen === p.id && <ProviderProvisioning providerId={p.id} />}
              </div>
            ),
          )}
          {editing === 'new' ? (
            <ProviderForm editing={null} presets={presets} onCancel={() => setEditing(null)} onSaved={() => { setEditing(null); void load() }} />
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
