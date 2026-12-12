import { useCallback, useEffect, useState } from 'react'
import { AlertTriangle, Check, Copy, KeyRound, LifeBuoy, ShieldCheck } from 'lucide-react'
import {
  errorCode,
  ssoApi,
  type Compatibility,
  type PresetName,
  type ProviderPreset,
  type SignInPreview,
  type SsoButton,
  type SsoPolicy,
} from '../api'
import { SectionCard } from './Settings'

export const inputClass =
  'w-full bg-white border border-gray-100 rounded-xl px-4 py-2.5 text-gray-900 placeholder-gray-400 text-sm focus:outline-none focus:ring-4 focus:ring-brand-500/10 focus:border-brand-500/30 transition-all shadow-premium'

/** Plain English for each compatibility level. Never "supported" without a real provider. */
export function compatibilityText(c: Compatibility): { label: string; detail: string; tone: string } {
  switch (c) {
    case 'verified':
      return {
        label: 'Tested',
        detail: 'Tested in Checkgate CI against the real provider.',
        tone: 'bg-brand-50 text-brand-700 ring-brand-200',
      }
    case 'unverified':
      return {
        label: 'Not yet tested with a real tenant',
        detail: 'Built from the provider documentation and tested against a simulated provider only. Run a test sign-in before relying on it.',
        tone: 'bg-gray-50 text-gray-600 ring-gray-200',
      }
    default:
      return {
        label: 'Standard OpenID Connect',
        detail: 'Works with providers that follow the OpenID Connect standards.',
        tone: 'bg-gray-50 text-gray-600 ring-gray-200',
      }
  }
}

/** What each preset needs, in plain English, for the guided form. */
export const PRESET_GUIDE: Record<PresetName, { issuer: string; issuerHint: string; steps: string[] }> = {
  kanidm: {
    issuer: 'https://idm.example.com/oauth2/openid/checkgate',
    issuerHint: 'Kanidm gives every client its own issuer: https://<kanidm host>/oauth2/openid/<client ID>.',
    steps: [
      'kanidm system oauth2 create checkgate "Checkgate" <your Checkgate address>',
      'kanidm system oauth2 add-redirect-url checkgate <callback URL below>',
      'kanidm system oauth2 update-scope-map checkgate <group> openid profile email groups',
      'kanidm system oauth2 show-basic-secret checkgate',
    ],
  },
  keycloak: {
    issuer: 'https://keycloak.example.com/realms/acme',
    issuerHint: 'The realm issuer: https://<keycloak host>/realms/<realm>.',
    steps: [
      'Create a confidential OpenID Connect client with the standard flow only.',
      'Set "Valid redirect URIs" to the callback URL below and PKCE to S256.',
      'Optional: add a "Group Membership" mapper named groups for the claim preview.',
    ],
  },
  entra: {
    issuer: 'https://login.microsoftonline.com/<tenant ID>/v2.0',
    issuerHint: 'Your own tenant only. Multi-tenant issuers (common, organizations) are refused.',
    steps: [
      'App registrations → New registration → Web, with the callback URL below.',
      'Certificates & secrets → New client secret.',
      'Token configuration: add the groups claim or app roles if you want them in the preview.',
      'Accounts are identified by tenant and object ID, never by email.',
    ],
  },
  okta: {
    issuer: 'https://acme.okta.com',
    issuerHint: 'Your Okta domain (org authorization server), or https://<domain>/oauth2/<server ID> for a custom one.',
    steps: [
      'Applications → Create App Integration → OIDC, Web Application.',
      'Sign-in redirect URI: the callback URL below. Require PKCE.',
      'Optional: a groups claim filter, for the claim preview.',
    ],
  },
  google: {
    issuer: 'https://accounts.google.com',
    issuerHint: 'Always https://accounts.google.com. Restrict it to your Workspace domains below.',
    steps: [
      'Google Cloud console → APIs & Services → Credentials → OAuth client ID (Web application).',
      'Authorized redirect URI: the callback URL below.',
      'Only accounts of the Workspace domains you list can be linked (the hd claim, not the email address).',
    ],
  },
  generic: {
    issuer: 'https://idp.example.com',
    issuerHint: 'Copy the issuer exactly from the provider, including any trailing slash.',
    steps: ['Register a confidential client with the authorization code flow and PKCE (S256), and the callback URL below.'],
  },
}

export function CompatibilityBadge({ c }: { c: Compatibility }) {
  const t = compatibilityText(c)
  return (
    <span title={t.detail} className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wide ring-1 ${t.tone}`}>
      {t.label}
    </span>
  )
}

/** Choose a provider kind. */
export function PresetCards({ presets, value, onChange }: {
  presets: ProviderPreset[]
  value: PresetName
  onChange: (p: ProviderPreset) => void
}) {
  return (
    <fieldset>
      <legend className="block text-sm font-medium text-gray-700 mb-2">Provider</legend>
      <div className="grid grid-cols-2 sm:grid-cols-3 gap-2" role="radiogroup">
        {presets.map(p => (
          <label
            key={p.preset}
            className={`cursor-pointer p-3 rounded-xl border text-sm transition-colors focus-within:ring-4 focus-within:ring-brand-500/10 ${
              value === p.preset ? 'border-brand-500 bg-brand-50/50' : 'border-gray-100 bg-white hover:bg-gray-50'
            }`}
          >
            <input
              type="radio"
              name="sso-preset"
              className="sr-only"
              checked={value === p.preset}
              onChange={() => onChange(p)}
            />
            <span className="block font-semibold text-gray-900">{p.label}</span>
            <span className="block text-[11px] text-gray-500 mt-0.5">{compatibilityText(p.compatibility).label}</span>
          </label>
        ))}
      </div>
    </fieldset>
  )
}

export function CopyButton({ text, label }: { text: string; label: string }) {
  const [done, setDone] = useState(false)
  return (
    <button
      type="button"
      onClick={() => {
        void navigator.clipboard?.writeText(text).then(() => {
          setDone(true)
          setTimeout(() => setDone(false), 1500)
        })
      }}
      className="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] font-semibold text-gray-600 hover:bg-gray-100"
      aria-label={label}
    >
      {done ? <Check className="w-3 h-3" aria-hidden="true" /> : <Copy className="w-3 h-3" aria-hidden="true" />}
      {done ? 'Copied' : 'Copy'}
    </button>
  )
}

/** What a test sign-in found. */
export function ClaimPreview({ preview, onClose }: { preview: SignInPreview; onClose: () => void }) {
  const list = (title: string, l: SignInPreview['groups']) => {
    const state: Record<string, string> = {
      not_configured: 'Not mapped for this provider.',
      absent: 'Not in the sign-in token.',
      incomplete: 'The provider left some out (too many to include). Checkgate will not use an incomplete list.',
      invalid: 'Not a list of names; ignored.',
      present: `${l.count} found.`,
    }
    return (
      <div>
        <dt className="text-xs font-semibold text-gray-700">{title}</dt>
        <dd className="text-xs text-gray-600 mt-0.5">
          {state[l.state]}
          {l.sample.length > 0 && (
            <span className="block mt-1">
              {l.sample.map(v => <code key={v} className="mr-1 px-1.5 py-0.5 rounded bg-gray-100 text-gray-700">{v}</code>)}
              {l.count > l.sample.length && ` and ${l.count - l.sample.length} more`}
            </span>
          )}
        </dd>
      </div>
    )
  }
  const linked = {
    yours: 'Linked to your account.',
    another_account: 'Linked to another Checkgate account.',
    none: 'Not linked to any account yet.',
  }[preview.linked]
  return (
    <div role="status" className="mt-3 p-4 rounded-xl border border-brand-100 bg-brand-50/30">
      <div className="flex items-start justify-between gap-3">
        <p className="text-sm font-semibold text-gray-900">
          Test sign-in worked{preview.verified ? ' — provider verified' : ''}
        </p>
        <button onClick={onClose} className="text-xs font-semibold text-gray-500 hover:text-gray-800">Close</button>
      </div>
      <p className="text-xs text-gray-500 mt-1">Only what Checkgate maps is shown; the token itself is never displayed or stored.</p>
      <dl className="mt-3 grid sm:grid-cols-2 gap-3">
        <div>
          <dt className="text-xs font-semibold text-gray-700">Identity</dt>
          <dd className="text-xs text-gray-600 mt-0.5 break-all"><code>{preview.identity_key}</code><span className="block">{linked}</span></dd>
        </div>
        <div>
          <dt className="text-xs font-semibold text-gray-700">Shown as</dt>
          <dd className="text-xs text-gray-600 mt-0.5">{preview.name ?? '—'} · {preview.email ?? 'no email shared'} <span className="block text-gray-400">(display only: never used to sign in or link)</span></dd>
        </div>
        {preview.tenant && (
          <div>
            <dt className="text-xs font-semibold text-gray-700">Tenant</dt>
            <dd className="text-xs text-gray-600 mt-0.5"><code>{preview.tenant}</code></dd>
          </div>
        )}
        {preview.hosted_domain && (
          <div>
            <dt className="text-xs font-semibold text-gray-700">Workspace domain</dt>
            <dd className="text-xs text-gray-600 mt-0.5"><code>{preview.hosted_domain}</code></dd>
          </div>
        )}
        {list('Groups', preview.groups)}
        {list('Roles', preview.roles)}
      </dl>
      <p className="text-xs text-gray-400 mt-3">Groups and roles are not used for access yet.</p>
    </div>
  )
}

/**
 * Asks the administrator to confirm it is them (password, or a linked
 * provider), then calls `onConfirmed`. Shown when the server answers
 * "reauthentication_required".
 */
export function ConfirmIdentity({ onConfirmed, onCancel, returnTo, subject = 'Single sign-on settings' }: {
  onConfirmed: () => void
  onCancel: () => void
  returnTo: string
  /** What needs the recent sign-in, for the explanation line. */
  subject?: string
}) {
  const [password, setPassword] = useState('')
  const [buttons, setButtons] = useState<SsoButton[]>([])
  const [linked, setLinked] = useState<Set<string>>(new Set())
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    Promise.all([ssoApi.buttons(), ssoApi.identities()])
      .then(([b, ids]) => {
        setButtons(b)
        setLinked(new Set(ids.map(i => i.provider)))
      })
      .catch(() => undefined)
  }, [])
  const providers = buttons.filter(b => linked.has(b.slug))
  return (
    <div role="dialog" aria-labelledby="confirm-identity-title" className="p-4 rounded-xl border border-amber-200 bg-amber-50/50 space-y-3">
      <p id="confirm-identity-title" className="text-sm font-semibold text-gray-900">Confirm it is you</p>
      <p className="text-xs text-gray-600">{subject} need a sign-in from the last 15 minutes.</p>
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={e => {
          e.preventDefault()
          setBusy(true)
          setError('')
          ssoApi
            .reauthenticate(password)
            .then(onConfirmed)
            .catch(err => setError(err instanceof Error ? err.message : 'That did not work.'))
            .finally(() => setBusy(false))
        }}
      >
        <div className="flex-1 min-w-[200px]">
          <label htmlFor="confirm-password" className="block text-xs font-medium text-gray-700 mb-1">Your password</label>
          <input id="confirm-password" type="password" autoComplete="current-password" value={password} onChange={e => setPassword(e.target.value)} className={inputClass} />
        </div>
        <button type="submit" disabled={!password || busy} className="px-4 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">Confirm</button>
        <button type="button" onClick={onCancel} className="px-4 py-2.5 text-sm font-semibold text-gray-600 hover:bg-gray-100 rounded-xl">Cancel</button>
      </form>
      {providers.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {providers.map(p => (
            <button
              key={p.slug}
              type="button"
              onClick={() => {
                ssoApi
                  .reauthenticateSso(p.slug, returnTo)
                  .then(r => window.location.assign(r.authorize_url))
                  .catch(err => setError(err instanceof Error ? err.message : 'That did not work.'))
              }}
              className="px-3 py-2 rounded-lg text-xs font-semibold bg-white border border-gray-200 hover:bg-gray-50"
            >
              Confirm with {p.name}
            </button>
          ))}
        </div>
      )}
      <div aria-live="polite">{error && <p role="alert" className="text-xs text-red-700">{error}</p>}</div>
    </div>
  )
}

/** Runs `action`; if the server asks for a recent sign-in, shows the confirmation first. */
export function useConfirmed(returnTo = '/settings/sso', subject?: string) {
  const [pending, setPending] = useState<(() => Promise<void>) | null>(null)
  const run = useCallback(async (action: () => Promise<void>) => {
    try {
      await action()
    } catch (err) {
      if (errorCode(err) === 'reauthentication_required') {
        setPending(() => action)
        return
      }
      throw err
    }
  }, [])
  const prompt = pending ? (
    <ConfirmIdentity
      returnTo={returnTo}
      subject={subject}
      onCancel={() => setPending(null)}
      onConfirmed={() => {
        const action = pending
        setPending(null)
        void action().catch(() => undefined)
      }}
    />
  ) : null
  return { run, prompt }
}

/** Settings → Single sign-on enforcement and emergency access. */
export function SsoEnforcementSection() {
  const [policy, setPolicy] = useState<SsoPolicy | null>(null)
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const [busy, setBusy] = useState(false)
  const { run, prompt } = useConfirmed()

  const load = useCallback(async () => {
    try {
      setPolicy(await ssoApi.policy())
    } catch {
      setError('Could not load the sign-in policy.')
    }
  }, [])
  useEffect(() => { void load() }, [load])

  async function change(input: Parameters<typeof ssoApi.setPolicy>[0], confirmText?: string) {
    if (confirmText && !confirm(confirmText)) return
    setBusy(true)
    setError('')
    setNotice('')
    try {
      await run(async () => {
        const r = await ssoApi.setPolicy(input)
        if (r.you_were_signed_out) {
          window.location.assign('/login')
          return
        }
        setNotice(
          input.mode === 'required'
            ? `Single sign-on is now required. ${r.accounts_signed_out} account${r.accounts_signed_out === 1 ? ' was' : 's were'} signed out of password sessions.`
            : 'Saved.',
        )
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    } finally {
      setBusy(false)
    }
  }

  if (!policy) {
    return error ? <p role="alert" className="text-sm text-red-700">{error}</p> : null
  }
  const required = policy.mode === 'required'
  const usable = policy.emergency_admins.filter(a => a.usable)
  return (
    <SectionCard
      icon={ShieldCheck}
      title="Require single sign-on"
      description="When required, people sign in only through your identity provider. Emergency administrators keep their password for when the provider is down."
    >
      <div aria-live="polite">
        {error && <p role="alert" className="mb-4 p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">{error}</p>}
        {notice && <p role="status" className="mb-4 p-3 rounded-lg bg-brand-50 border border-brand-100 text-brand-800 text-sm">{notice}</p>}
      </div>
      {policy.recovery_override_active && (
        <p className="mb-4 p-3 rounded-lg bg-amber-50 border border-amber-200 text-amber-800 text-sm flex gap-2">
          <AlertTriangle className="w-4 h-4 shrink-0 mt-0.5" aria-hidden="true" />
          The recovery override (CHECKGATE_SSO_RECOVERY) is set on this server: administrators can sign in with a password. Remove it once access is restored.
        </p>
      )}
      <div className="flex flex-wrap items-center justify-between gap-4 p-4 rounded-xl border border-gray-100">
        <div>
          <p className="text-sm font-semibold text-gray-900">{required ? 'Required' : 'Optional'}</p>
          <p className="text-xs text-gray-500 mt-0.5">
            {required
              ? `Since ${policy.enforced_since ? new Date(policy.enforced_since).toLocaleString() : 'now'}. Password sign-in works only for emergency administrators.`
              : 'People may sign in with a password or with single sign-on.'}
          </p>
        </div>
        <button
          disabled={busy || (!required && policy.blockers.length > 0)}
          onClick={() =>
            void change(
              { mode: required ? 'optional' : 'required' },
              required
                ? 'Allow password sign-in again for everyone?'
                : `Require single sign-on? Everyone without emergency access is signed out of password sessions now${policy.accounts_without_sso > 0 ? `, and ${policy.accounts_without_sso} account${policy.accounts_without_sso === 1 ? ' has' : 's have'} no linked sign-in yet (send them an invite from Users)` : ''}.`,
            )
          }
          className="px-4 py-2.5 rounded-xl text-sm font-bold bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white"
        >
          {required ? 'Make optional' : 'Require single sign-on'}
        </button>
      </div>
      {prompt && <div className="mt-3">{prompt}</div>}
      {!required && policy.blockers.length > 0 && (
        <div className="mt-3">
          <p className="text-xs font-semibold text-gray-700">Before you can require it:</p>
          <ul className="mt-1 list-disc list-inside text-xs text-gray-600 space-y-0.5">
            {policy.blockers.map(b => <li key={b}>{b}</li>)}
          </ul>
        </div>
      )}
      <div className="grid sm:grid-cols-2 gap-4 mt-5">
        <div>
          <p className="text-sm font-semibold text-gray-900 flex items-center gap-2"><KeyRound className="w-4 h-4 text-brand-600" aria-hidden="true" /> Personal access tokens</p>
          <p className="text-xs text-gray-500 mt-1">
            While single sign-on is required, tokens expire after at most {policy.pat_max_days} days, stop working after {policy.pat_idle_days} days without use, and stop working once their owner has not signed in through single sign-on for {policy.sso_fresh_days} days (emergency administrators excepted). Older tokens get {policy.pat_max_days} days from when enforcement starts. A token refused once stays refused, even if you relax these limits. Service-account tokens are not affected. Turning someone off at your provider does not stop their tokens at once: revoke them or disable the account in Users.
          </p>
          <form
            className="flex flex-wrap items-end gap-2 mt-2"
            onSubmit={e => {
              e.preventDefault()
              const data = new FormData(e.currentTarget)
              void change({
                pat_max_days: Number(data.get('max')),
                pat_idle_days: Number(data.get('idle')),
                sso_fresh_days: Number(data.get('fresh')),
              })
            }}
          >
            <label className="text-xs text-gray-600">Maximum days
              <input name="max" type="number" min={1} max={90} defaultValue={policy.pat_max_days} className={`${inputClass} mt-1 w-24`} />
            </label>
            <label className="text-xs text-gray-600">Unused days
              <input name="idle" type="number" min={1} max={90} defaultValue={policy.pat_idle_days} className={`${inputClass} mt-1 w-24`} />
            </label>
            <label className="text-xs text-gray-600">Days without sign-in
              <input name="fresh" type="number" min={1} max={90} defaultValue={policy.sso_fresh_days} className={`${inputClass} mt-1 w-24`} />
            </label>
            <button type="submit" disabled={busy} className="px-3 py-2.5 rounded-xl text-xs font-semibold bg-gray-100 hover:bg-gray-200 text-gray-700 disabled:opacity-50">Save</button>
          </form>
        </div>
        <div>
          <p className="text-sm font-semibold text-gray-900 flex items-center gap-2"><LifeBuoy className="w-4 h-4 text-brand-600" aria-hidden="true" /> Emergency administrators</p>
          {policy.emergency_admins.length === 0 ? (
            <p className="text-xs text-amber-700 mt-1">None yet. Give at least one administrator emergency access in Users.</p>
          ) : (
            <ul className="mt-1 text-xs text-gray-600 space-y-0.5">
              {policy.emergency_admins.map(a => (
                <li key={a.id}>
                  {a.name} <span className="text-gray-400">({a.email})</span>
                  {!a.usable && <span className="ml-1 text-amber-700">— cannot sign in (disabled, not an administrator, or no password)</span>}
                </li>
              ))}
            </ul>
          )}
          <p className="text-xs text-gray-500 mt-2">
            {usable.length} can sign in with a password. Keep their passwords in your break-glass process. If every emergency account is lost, the server operator can set{' '}
            <code className="text-gray-700">CHECKGATE_SSO_RECOVERY=admin-password</code> on one server to let administrators sign in with a password (audited), then remove it.
          </p>
        </div>
      </div>
    </SectionCard>
  )
}

/** /sso-invite#<code>: link your identity and sign in (no password needed). */
export function InviteRedeem() {
  const [code] = useState(() => window.location.hash.replace(/^#/, ''))
  const [buttons, setButtons] = useState<SsoButton[]>([])
  const [error, setError] = useState('')
  useEffect(() => {
    // The code stays in the fragment, never in a request URL or a log.
    ssoApi.buttons().then(setButtons).catch(() => setButtons([]))
  }, [])
  return (
    <main className="min-h-screen flex items-center justify-center p-6 bg-gray-50">
      <div className="w-full max-w-md bg-white rounded-2xl border border-gray-100 p-8 shadow-premium">
        <h1 className="text-xl font-bold text-gray-900">Set up single sign-on</h1>
        <p className="text-sm text-gray-500 mt-2">
          A workspace administrator invited you to sign in with your organization&apos;s identity provider. Choose it and sign in there; your identity is then linked to your Checkgate account.
        </p>
        <div aria-live="polite">{error && <p role="alert" className="mt-4 p-3 rounded-lg bg-red-50 border border-red-200 text-red-700 text-sm">{error}</p>}</div>
        {!code ? (
          <p className="mt-4 text-sm text-red-700">This link is incomplete. Ask for a new invite.</p>
        ) : buttons.length === 0 ? (
          <p className="mt-4 text-sm text-gray-500">No sign-in provider is available right now.</p>
        ) : (
          <div className="mt-6 space-y-2">
            {buttons.map(b => (
              <button
                key={b.slug}
                onClick={() => {
                  setError('')
                  ssoApi
                    .startInvite(code, b.slug)
                    .then(r => window.location.assign(r.authorize_url))
                    .catch(err => setError(err instanceof Error ? err.message : 'This invite does not work.'))
                }}
                className="w-full py-3 px-4 bg-white hover:bg-gray-50 border border-gray-200 text-gray-800 font-semibold rounded-xl text-sm"
              >
                Continue with {b.name}
              </button>
            ))}
          </div>
        )}
      </div>
    </main>
  )
}
