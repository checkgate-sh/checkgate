import { useCallback, useEffect, useId, useState } from 'react'
import { Fingerprint, Link2, Plus, Unlink } from 'lucide-react'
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
import { ConfirmIdentity, useConfirmed } from '../components/Reauth'
import { ProviderProvisioning } from '../components/ProviderProvisioning'
import {
  Badge,
  Button,
  CopyButton,
  DescriptionList,
  EmptyState,
  ErrorBanner,
  Field,
  Loading,
  Notice,
  SectionCard,
  codeClass,
  inputClass,
  labelClass,
  selectClass,
  useConfirm,
  useToast,
  Timestamp,
} from '../components/ui'
import { ClaimPreview, CompatibilityBadge, PRESET_GUIDE, PresetCards } from './SsoAdmin'

/** Plain-English text for the `sso_error` codes the server redirects with. */
export function ssoErrorMessage(code: string | null): string | null {
  switch (code) {
    case null:
    case '':
      return null
    case 'expired':
      return 'Your sign-in took too long or was started in another tab. Please try again.'
    case 'cancelled':
      return 'Sign-in was canceled at the identity provider.'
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
        <span className="text-xs font-medium text-gray-600">or</span>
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
  const confirm = useConfirm()
  const toast = useToast()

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
    const ok = await confirm({
      title: `Unlink ${identity.provider_name}?`,
      message: 'You will no longer be able to sign in with it, and its open sessions end.',
      confirmLabel: 'Unlink',
      tone: 'danger',
    })
    if (!ok) return
    setBusy(identity.id)
    setError('')
    try {
      await ssoApi.unlink(identity.id)
      setIdentities(prev => prev.filter(i => i.id !== identity.id))
      toast.success(`${identity.provider_name} unlinked.`)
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
      description="Sign in with your organization's identity provider. Linking is always your choice: Checkgate never links accounts by email address."
    >
      <div className="space-y-4">
        <ErrorBanner message={error} />
        {notice && <Notice tone="success">{notice}</Notice>}
        {loading ? (
          <Loading label="Loading your sign-in methods…" />
        ) : (
          <>
            {identities.length > 0 && (
              <ul className="divide-y divide-gray-100" aria-label="Linked sign-in methods">
                {identities.map(i => (
                  <li key={i.id} className="flex flex-wrap items-center justify-between gap-3 py-3">
                    <div className="min-w-0">
                      <p className="flex flex-wrap items-center gap-2 text-sm font-medium text-gray-900">
                        {i.provider_name}
                        {!i.provider_enabled && <Badge tone="warning">Turned off by an administrator</Badge>}
                      </p>
                      <p className="mt-0.5 text-sm text-gray-600">
                        {i.email_at_link ?? 'No email shared'} · linked <Timestamp value={i.linked_at} format="date" />
                        {i.last_login_at ? <> · last used <Timestamp value={i.last_login_at} /></> : ' · not used yet'}
                      </p>
                    </div>
                    <Button
                      size="sm"
                      icon={<Unlink className="h-4 w-4" aria-hidden="true" />}
                      onClick={() => void unlink(i)}
                      disabled={busy !== null}
                      aria-label={`Unlink ${i.provider_name}`}
                    >
                      Unlink
                    </Button>
                  </li>
                ))}
              </ul>
            )}
            {available.length > 0 && (
              <div className="flex flex-wrap gap-2">
                {available.map(b => (
                  <Button
                    key={b.slug}
                    icon={<Link2 className="h-4 w-4" aria-hidden="true" />}
                    onClick={() => void link(b.slug)}
                    disabled={busy !== null}
                  >
                    Link {b.name}
                  </Button>
                ))}
              </div>
            )}
            {confirmFor && (
              <ConfirmIdentity
                returnTo="/account"
                subject="Linking a sign-in method"
                onCancel={() => setConfirmFor(null)}
                onConfirmed={() => {
                  const slug = confirmFor
                  setConfirmFor(null)
                  void link(slug)
                }}
              />
            )}
            {passwordFor && (
              <form
                className="max-w-md space-y-3"
                onSubmit={e => {
                  e.preventDefault()
                  void link(passwordFor, password)
                }}
              >
                <Field label="Enter your password to confirm it is you">
                  {props => (
                    <input
                      {...props}
                      type="password"
                      autoComplete="current-password"
                      value={password}
                      onChange={e => setPassword(e.target.value)}
                      className={inputClass}
                      required
                    />
                  )}
                </Field>
                <Button type="submit" variant="primary" disabled={!password || busy !== null}>
                  Continue
                </Button>
              </form>
            )}
          </>
        )}
      </div>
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
  const formId = useId()
  const { run, prompt } = useConfirmed(undefined, 'Changing a sign-in provider', err =>
    setError(err instanceof Error ? err.message : 'Could not save the provider.'),
  )
  const set = <K extends keyof FormState>(k: K, v: FormState[K]) => setForm(f => ({ ...f, [k]: v }))
  const preset = presets.find(p => p.preset === form.preset)
  const guide = PRESET_GUIDE[form.preset]
  const allowed = preset?.allowed_algs ?? ALGORITHMS
  const locked = (editing?.linked_identities ?? 0) > 0
  const envSlug = (form.slug || editing?.slug || '<SHORT_NAME>').toUpperCase().replace(/-/g, '_')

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

  const sub = 'text-sm font-semibold text-gray-900'

  return (
    <form
      onSubmit={e => void submit(e)}
      className="space-y-5 rounded-lg border border-gray-200 bg-gray-50 p-4"
      aria-label={editing ? `Edit ${editing.display_name}` : 'Add a provider'}
    >
      <h3 className="text-base font-semibold text-gray-900">{editing ? `Edit ${editing.display_name}` : 'Add a provider'}</h3>
      {prompt}
      {!editing && presets.length > 0 && (
        <div>
          <p className={sub}>Step 1: choose the provider type</p>
          <div className="mt-2">
            <PresetCards presets={presets} value={form.preset} onChange={p => setForm(f => fromPreset(p, f))} />
          </div>
        </div>
      )}
      {editing && locked && (
        <Notice tone="info">
          {editing.linked_identities} account{editing.linked_identities === 1 ? ' is' : 's are'} linked, so the provider
          type, issuer and identity settings cannot change: their identities were proved under the current ones.
        </Notice>
      )}
      {preset && (
        <div className="rounded-lg border border-gray-200 bg-white p-3">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-sm font-semibold text-gray-900">At {preset.label}</span>
            <CompatibilityBadge c={preset.compatibility} />
          </div>
          <ol className="mt-2 list-inside list-decimal space-y-0.5 text-sm text-gray-700">
            {guide.steps.map(step => <li key={step}>{step}</li>)}
          </ol>
          {preset.public_only && <p className="mt-2 text-sm text-gray-600">Checkgate only connects to this provider on public addresses.</p>}
        </div>
      )}
      <div className="space-y-4">
        {!editing && <p className={sub}>Step 2: enter the issuer and client details</p>}
        {!editing && (
          <Field label="Short name" hint="Lowercase letters, digits and hyphens. It is part of the callback URL and cannot change later.">
            {props => <input {...props} className={inputClass} value={form.slug} onChange={e => set('slug', e.target.value)} placeholder="kanidm" required />}
          </Field>
        )}
        <Field label="Button label" hint='Shown as "Sign in with …".'>
          {props => <input {...props} className={inputClass} value={form.display_name} onChange={e => set('display_name', e.target.value)} placeholder={preset?.label ?? 'Kanidm'} required />}
        </Field>
        <Field label="Issuer URL" hint={guide.issuerHint}>
          {props => <input {...props} className={inputClass} value={form.issuer} onChange={e => set('issuer', e.target.value)} placeholder={guide.issuer} required disabled={locked} />}
        </Field>
        <Field label="Client ID" hint={form.preset === 'entra' ? 'The Application (client) ID of your app registration.' : undefined}>
          {props => <input {...props} className={inputClass} value={form.client_id} onChange={e => set('client_id', e.target.value)} required />}
        </Field>
        {form.preset === 'google' && (
          <Field label="Allowed Workspace domains" hint="Comma-separated, for example acme.com. Accounts outside these domains (including personal Gmail) are refused.">
            {props => <input {...props} className={inputClass} value={form.allowed_domains} onChange={e => set('allowed_domains', e.target.value)} placeholder="acme.com" required />}
          </Field>
        )}
        {editing?.tenant_id && (
          <p className="text-sm text-gray-600">
            Tenant: <code className={codeClass}>{editing.tenant_id}</code> (from the issuer). Tokens from any other tenant are refused.
          </p>
        )}
        <fieldset>
          <legend className={labelClass}>Where the client secret is kept</legend>
          <div className="mt-1.5 flex flex-wrap gap-4 text-sm text-gray-800">
            <label className="flex items-center gap-2">
              <input type="radio" name={`${formId}-secret-source`} checked={form.secret_source === 'db'} onChange={() => set('secret_source', 'db')} />
              Stored encrypted in Checkgate
            </label>
            <label className="flex items-center gap-2">
              <input type="radio" name={`${formId}-secret-source`} checked={form.secret_source === 'env'} onChange={() => set('secret_source', 'env')} />
              From the server environment
            </label>
          </div>
          {form.secret_source === 'db' ? (
            <Field
              className="mt-3"
              label="Client secret"
              hint="Write-only: Checkgate never shows it again. Needs CHECKGATE_SECRET_KEY on every server. Changing the issuer or client ID removes it."
            >
              {props => (
                <input
                  {...props}
                  type="password"
                  autoComplete="new-password"
                  className={inputClass}
                  value={form.client_secret}
                  onChange={e => set('client_secret', e.target.value)}
                  placeholder={editing?.has_client_secret ? 'Stored. Leave blank to keep it.' : 'Paste the client secret'}
                />
              )}
            </Field>
          ) : (
            <p className="mt-3 text-sm text-gray-700">
              Set <code className={codeClass}>CHECKGATE_OIDC_{envSlug}_CLIENT_SECRET</code> (or <code className={codeClass}>…_FILE</code>) and{' '}
              <code className={codeClass}>CHECKGATE_OIDC_{envSlug}_ISSUER</code> (this provider&apos;s issuer) on every server. The
              secret is only sent to that issuer.
            </p>
          )}
        </fieldset>
      </div>
      <div>
        <Button variant="link" onClick={() => setAdvanced(a => !a)} aria-expanded={advanced}>
          {advanced ? 'Hide advanced settings' : 'Advanced settings'}
        </Button>
        {advanced && (
          <div className="mt-3 space-y-4">
            <fieldset>
              <legend className={labelClass}>Accepted ID token signatures</legend>
              <div className="mt-1.5 flex flex-wrap gap-3 text-sm text-gray-800">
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
              <p className="mt-1 text-xs text-gray-600">Unsigned and shared-secret (HS256) tokens are always refused.</p>
            </fieldset>
            <Field label="Client authentication" hint="Must match what the provider expects for this client.">
              {props => (
                <select {...props} className={selectClass} value={form.token_auth_method} onChange={e => set('token_auth_method', e.target.value as FormState['token_auth_method'])}>
                  <option value="client_secret_basic">HTTP Basic (client_secret_basic)</option>
                  <option value="client_secret_post">Form field (client_secret_post)</option>
                </select>
              )}
            </Field>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field label="Groups claim" optional hint="Used for the test sign-in preview and for groups from sign-in.">
                {props => <input {...props} className={inputClass} value={form.groups_claim} onChange={e => set('groups_claim', e.target.value)} placeholder="groups" />}
              </Field>
              <Field label="Roles claim" optional hint="A claim name or dotted path, such as realm_access.roles.">
                {props => <input {...props} className={inputClass} value={form.roles_claim} onChange={e => set('roles_claim', e.target.value)} placeholder="roles" />}
              </Field>
            </div>
          </div>
        )}
      </div>
      <ErrorBanner message={error} />
      {!editing && (
        <p className="text-sm text-gray-700">
          After saving: step 3, run a test sign-in on the provider. Step 4, once it passes, require single sign-on if you want everyone to use it.
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" variant="primary" loading={saving}>
          {editing ? 'Save changes' : 'Add provider'}
        </Button>
        <Button onClick={onCancel}>Cancel</Button>
      </div>
    </form>
  )
}

const CHECK_LABEL: Record<string, string> = {
  callback_url: 'Callback URL',
  client_secret: 'Client secret',
  discovery: 'Discovery',
  signing_keys: 'Signing keys',
}

function CheckList({ checks }: { checks: ProviderCheck[] }) {
  return (
    <ul className="mt-2 space-y-1.5" aria-label="Connection test results">
      {checks.map(c => (
        <li key={c.name} className="flex items-start gap-2 text-sm">
          <Badge tone={c.ok ? 'success' : 'danger'}>{c.ok ? 'Passed' : 'Failed'}</Badge>
          <span>
            <span className="font-semibold text-gray-900">{CHECK_LABEL[c.name] ?? 'Check'}:</span>{' '}
            <span className="break-all text-gray-700">{c.detail}</span>
          </span>
        </li>
      ))}
    </ul>
  )
}

/** The guided setup, with each step marked done from what exists. */
function SetupSteps({ providers }: { providers: IdentityProvider[] }) {
  const steps = [
    { title: 'Choose the provider type', detail: 'Kanidm, Keycloak, Microsoft Entra ID, Okta, Google Workspace or any OpenID Connect provider.', done: providers.length > 0 },
    {
      title: 'Enter the issuer and client details',
      detail: 'Register Checkgate at the provider with the callback URL shown here, then paste the issuer, client ID and secret.',
      done: providers.some(p => p.issuer && p.client_id && (p.has_client_secret || p.secret_source === 'env')),
    },
    { title: 'Run a test sign-in', detail: 'Sign in at the provider yourself and check what Checkgate receives. Nothing is linked.', done: providers.some(p => p.verified) },
    {
      title: 'Then require single sign-on',
      detail: (
        <>
          Optional. Once a provider passed its test sign-in, decide under{' '}
          <a href="#sso-enforcement" className="font-medium text-brand-700 underline underline-offset-2">Require single sign-on</a>{' '}
          whether everyone must use it.
        </>
      ),
      done: null,
    },
  ]
  return (
    <ol aria-label="Setup steps" className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
      {steps.map((s, i) => (
        <li key={s.title} className="rounded-lg border border-gray-200 p-3">
          <div className="flex items-center justify-between gap-2">
            <p className="text-sm font-semibold text-gray-900">{i + 1}. {s.title}</p>
            {s.done !== null && <Badge tone={s.done ? 'success' : 'neutral'}>{s.done ? 'Done' : 'To do'}</Badge>}
          </div>
          <p className="mt-1 text-sm text-gray-600">{s.detail}</p>
        </li>
      ))}
    </ol>
  )
}

/** Where a provider's client secret comes from, in words. */
function secretText(p: IdentityProvider): string {
  if (p.secret_source === 'env') return p.has_client_secret ? 'Secret set (from the server environment)' : 'Missing from the server environment'
  return p.has_client_secret ? 'Secret set (stored encrypted)' : 'Missing: edit the provider to add it'
}

/** Single sign-on → identity providers (workspace administrators). */
export function SingleSignOnSection() {
  const [providers, setProviders] = useState<IdentityProvider[]>([])
  const [presets, setPresets] = useState<ProviderPreset[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState(() => {
    const code = readQuery('sso_test_error')
    return code ? `Test sign-in failed: ${ssoErrorMessage(code) ?? 'Single sign-on did not complete.'}` : ''
  })
  const [editing, setEditing] = useState<IdentityProvider | 'new' | null>(null)
  const [tests, setTests] = useState<Record<number, { ok: boolean; checks: ProviderCheck[] }>>({})
  const [preview, setPreview] = useState<SignInPreview | null>(null)
  const [busy, setBusy] = useState<number | null>(null)
  const [groupsOpen, setGroupsOpen] = useState<number | null>(null)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing a sign-in provider', err =>
    toast.error(err instanceof Error ? err.message : 'That did not work.'),
  )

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

  async function act(id: number, f: () => Promise<unknown>, done: string) {
    setBusy(id)
    setError('')
    try {
      await run(async () => {
        await f()
        toast.success(done)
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

  async function toggle(p: IdentityProvider) {
    if (p.enabled) {
      const ok = await confirm({
        title: `Turn off ${p.display_name}?`,
        message: 'Nobody can sign in with it until you turn it on again, and everyone signed in with it is signed out now.',
        confirmLabel: 'Turn off',
        tone: 'danger',
      })
      if (!ok) return
    }
    await act(p.id, () => ssoApi.update(p.id, { enabled: !p.enabled }), p.enabled ? `${p.display_name} turned off.` : `${p.display_name} turned on.`)
  }

  async function remove(p: IdentityProvider) {
    const ok = await confirm({
      title: `Delete ${p.display_name}?`,
      message: `${p.linked_identities} linked account${p.linked_identities === 1 ? '' : 's'} lose this sign-in method, and its sessions end. This cannot be undone.`,
      confirmLabel: 'Delete provider',
      tone: 'danger',
    })
    if (ok) await act(p.id, () => ssoApi.remove(p.id), `${p.display_name} deleted.`)
  }

  const saved = () => {
    setEditing(null)
    toast.success('Provider saved. Run a test sign-in to verify it.')
    void load()
  }

  return (
    <SectionCard
      icon={Fingerprint}
      title="Identity providers"
      description="Let people sign in with Kanidm, Keycloak, Microsoft Entra ID, Okta, Google Workspace or another OpenID Connect provider. People link their own accounts from My account (or with an invite); nothing is linked by email."
    >
      {prompt}
      <div className="space-y-4">
        <ErrorBanner message={error} />
        {preview && <ClaimPreview preview={preview} onClose={() => setPreview(null)} />}
        {loading ? (
          <Loading label="Loading identity providers…" />
        ) : (
          <>
            <SetupSteps providers={providers} />
            {providers.length === 0 && editing === null && (
              <EmptyState
                icon={Fingerprint}
                title="No identity provider yet"
                description="Password sign-in works as before. Add your organization's provider to let people sign in with their work account."
                action={
                  <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setEditing('new')}>
                    Add a provider
                  </Button>
                }
              />
            )}
            {providers.map(p =>
              editing !== 'new' && editing?.id === p.id ? (
                <ProviderForm key={p.id} editing={p} presets={presets} onCancel={() => setEditing(null)} onSaved={saved} />
              ) : (
                <article key={p.id} aria-label={p.display_name} className="rounded-lg border border-gray-200 p-4">
                  <h3 className="flex flex-wrap items-center gap-2 text-sm font-semibold text-gray-900">
                    {p.display_name}
                    <Badge tone={p.enabled ? 'success' : 'neutral'}>{p.enabled ? 'On' : 'Off'}</Badge>
                    <span className="text-sm font-normal text-gray-600">{p.preset_label}</span>
                    <CompatibilityBadge c={p.compatibility} />
                    {p.verified ? (
                      <Badge tone="success" title="A test sign-in succeeded since the last change.">
                        Test sign-in passed{p.verified_at ? <> <Timestamp value={p.verified_at} /></> : ''}
                      </Badge>
                    ) : (
                      <Badge tone="warning" title="Run a test sign-in before relying on it or requiring single sign-on.">
                        No test sign-in since the last change
                      </Badge>
                    )}
                  </h3>
                  <DescriptionList
                    className="mt-3"
                    items={[
                      { term: 'Issuer', detail: <span className="break-all">{p.issuer}</span> },
                      { term: 'Client secret', detail: secretText(p) },
                      { term: 'Linked accounts', detail: String(p.linked_identities) },
                      { term: 'Accepted signatures', detail: p.signing_algs.join(', ') },
                      ...(p.subject_strategy === 'tid_oid' ? [{ term: 'Identity', detail: 'Tenant and object ID (never the email address)' }] : []),
                      ...(p.allowed_domains.length > 0 ? [{ term: 'Allowed domains', detail: p.allowed_domains.join(', ') }] : []),
                      {
                        term: 'Callback URL',
                        detail: p.redirect_uri ? (
                          <span className="flex flex-wrap items-center gap-2">
                            <code className={`${codeClass} break-all`}>{p.redirect_uri}</code>
                            <CopyButton text={p.redirect_uri} label={`Copy the callback URL of ${p.display_name}`} />
                          </span>
                        ) : (
                          <span className="text-amber-900">
                            Set <code className={codeClass}>CHECKGATE_PUBLIC_URL</code> on the server first.
                          </span>
                        ),
                      },
                    ]}
                  />
                  <div className="mt-4 flex flex-wrap gap-2">
                    <Button size="sm" aria-label={`Test connection of ${p.display_name}`} onClick={() => void test(p)} disabled={busy !== null} loading={busy === p.id}>
                      Test connection
                    </Button>
                    <Button
                      size="sm"
                      variant={p.verified ? 'secondary' : 'primary'}
                      aria-label={`Test sign-in with ${p.display_name}`}
                      onClick={() => void testSignIn(p)}
                      disabled={busy !== null || !p.has_client_secret}
                      title="Sign in at the provider yourself and see what Checkgate receives. Nothing is linked."
                    >
                      Test sign-in
                    </Button>
                    <Button size="sm" aria-label={`${p.enabled ? 'Turn off' : 'Turn on'} ${p.display_name}`} onClick={() => void toggle(p)} disabled={busy !== null}>
                      {p.enabled ? 'Turn off' : 'Turn on'}
                    </Button>
                    <Button size="sm" aria-label={`Edit ${p.display_name}`} onClick={() => setEditing(p)} disabled={busy !== null}>
                      Edit
                    </Button>
                    <Button size="sm" variant="ghost" aria-label={`Groups and new accounts for ${p.display_name}`} onClick={() => setGroupsOpen(groupsOpen === p.id ? null : p.id)} aria-expanded={groupsOpen === p.id}>
                      Groups and new accounts
                    </Button>
                    <Button size="sm" variant="ghost" className="text-red-700 hover:bg-red-50" aria-label={`Delete ${p.display_name}`} onClick={() => void remove(p)} disabled={busy !== null}>
                      Delete
                    </Button>
                  </div>
                  {!p.verified && (
                    <p className="mt-2 text-sm text-gray-600">
                      Next step: run a test sign-in. Requiring single sign-on needs at least one provider that passed it.
                    </p>
                  )}
                  {tests[p.id] && (
                    <Notice
                      className="mt-3"
                      tone={tests[p.id].ok ? 'success' : 'warning'}
                      title={tests[p.id].ok
                        ? 'Everything Checkgate can check from here works. Run a test sign-in to verify the provider end to end.'
                        : 'Something needs attention:'}
                    >
                      <CheckList checks={tests[p.id].checks} />
                    </Notice>
                  )}
                  {groupsOpen === p.id && <ProviderProvisioning providerId={p.id} />}
                </article>
              ),
            )}
            {editing === 'new' ? (
              <ProviderForm editing={null} presets={presets} onCancel={() => setEditing(null)} onSaved={saved} />
            ) : providers.length > 0 && (
              <Button icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setEditing('new')}>
                Add a provider
              </Button>
            )}
          </>
        )}
      </div>
    </SectionCard>
  )
}
