import { useCallback, useEffect, useState } from 'react'
import { KeyRound, LifeBuoy, ShieldCheck } from 'lucide-react'
import {
  ssoApi,
  type Compatibility,
  type PresetName,
  type ProviderPreset,
  type SignInPreview,
  type SsoButton,
  type SsoPolicy,
} from '../api'
import { useConfirmed } from '../components/Reauth'
import {
  Badge,
  Button,
  DescriptionList,
  ErrorBanner,
  Field,
  Loading,
  Notice,
  SectionCard,
  codeClass,
  formatDateTime,
  inputClass,
  useConfirm,
  useToast,
  type Tone,
} from '../components/ui'

// Kit re-exports for files that still import these from here (v0.3.0 M7).
export { CopyButton, inputClass } from '../components/ui'
// Re-authentication moved to components/Reauth (v0.3.0 M7); re-exported for
// existing imports.
export { ConfirmIdentity, useConfirmed } from '../components/Reauth'

/**
 * Plain English for each compatibility level. Only `verified` (tested in CI
 * against the real provider) may say "Tested".
 */
export function compatibilityText(c: Compatibility): { label: string; detail: string; tone: Tone } {
  switch (c) {
    case 'verified':
      return {
        label: 'Tested in CI',
        detail: 'Tested against the real provider in Checkgate CI.',
        tone: 'brand',
      }
    case 'unverified':
      return {
        label: 'Real-tenant validation pending',
        detail: 'Implemented preset, built from the provider documentation and tested against a simulated provider only. Run a test sign-in before relying on it.',
        tone: 'warning',
      }
    default:
      return {
        label: 'Protocol-tested',
        detail: 'Standard OpenID Connect, tested at the protocol level; this provider itself is not tested. Run a test sign-in before relying on it.',
        tone: 'neutral',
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

/** How well Checkgate knows this kind of provider (text, with the detail as a tooltip). */
export function CompatibilityBadge({ c }: { c: Compatibility }) {
  const t = compatibilityText(c)
  return <Badge tone={t.tone} title={t.detail}>{t.label}</Badge>
}

/** Choose a provider kind. */
export function PresetCards({ presets, value, onChange }: {
  presets: ProviderPreset[]
  value: PresetName
  onChange: (p: ProviderPreset) => void
}) {
  return (
    <fieldset>
      <legend className="mb-2 block text-sm font-medium text-gray-800">Provider type</legend>
      <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
        {presets.map(p => (
          <label
            key={p.preset}
            className={`cursor-pointer rounded-lg border p-3 text-sm focus-within:ring-2 focus-within:ring-brand-600 ${
              value === p.preset ? 'border-brand-600 bg-brand-50' : 'border-gray-200 bg-white hover:bg-gray-50'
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
            <span className="mt-0.5 block text-xs text-gray-600">{compatibilityText(p.compatibility).label}</span>
          </label>
        ))}
      </div>
    </fieldset>
  )
}

/** What a test sign-in found (mapped fields only; never the token). */
export function ClaimPreview({ preview, onClose }: { preview: SignInPreview; onClose: () => void }) {
  const list = (l: SignInPreview['groups']) => {
    const state: Record<string, string> = {
      not_configured: 'Not mapped for this provider.',
      absent: 'Not in the sign-in token.',
      incomplete: 'The provider left some out (too many to include). Checkgate will not use an incomplete list.',
      invalid: 'Not a list of names; ignored.',
      present: `${l.count} found.`,
    }
    return (
      <>
        {state[l.state]}
        {l.sample.length > 0 && (
          <span className="mt-1 block">
            {l.sample.map(v => <code key={v} className={`${codeClass} mr-1`}>{v}</code>)}
            {l.count > l.sample.length && ` and ${l.count - l.sample.length} more`}
          </span>
        )}
      </>
    )
  }
  const linked = {
    yours: 'Linked to your account.',
    another_account: 'Linked to another Checkgate account.',
    none: 'Not linked to any account yet.',
  }[preview.linked]
  const items = [
    { term: 'Identity', detail: <span className="break-all"><code className={codeClass}>{preview.identity_key}</code><span className="block text-gray-700">{linked}</span></span> },
    {
      term: 'Shown as',
      detail: (
        <>
          {preview.name ?? '—'} · {preview.email ?? 'no email shared'}
          <span className="block text-gray-600">(display only: never used to sign in or link)</span>
        </>
      ),
    },
    ...(preview.tenant ? [{ term: 'Tenant', detail: <code className={codeClass}>{preview.tenant}</code> }] : []),
    ...(preview.hosted_domain ? [{ term: 'Workspace domain', detail: <code className={codeClass}>{preview.hosted_domain}</code> }] : []),
    { term: 'Groups', detail: list(preview.groups) },
    { term: 'Roles', detail: list(preview.roles) },
  ]
  return (
    <Notice
      tone="success"
      title={`Test sign-in worked${preview.verified ? ': the provider is now verified' : ''}`}
      action={<Button size="sm" variant="ghost" onClick={onClose}>Close</Button>}
    >
      <p>Only what Checkgate maps is shown; the token itself is never displayed or stored.</p>
      <DescriptionList className="mt-3" items={items} />
    </Notice>
  )
}

/** Settings → Single sign-on enforcement and emergency access. */
export function SsoEnforcementSection() {
  const [policy, setPolicy] = useState<SsoPolicy | null>(null)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing the sign-in policy', err =>
    toast.error(err instanceof Error ? err.message : 'That did not work.'),
  )

  const load = useCallback(async () => {
    try {
      setPolicy(await ssoApi.policy())
      setError('')
    } catch {
      setError('Could not load the sign-in policy.')
    }
  }, [])
  useEffect(() => { void load() }, [load])

  async function change(input: Parameters<typeof ssoApi.setPolicy>[0]) {
    setBusy(true)
    setError('')
    try {
      await run(async () => {
        const r = await ssoApi.setPolicy(input)
        if (r.you_were_signed_out) {
          window.location.assign('/login')
          return
        }
        toast.success(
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
    return error ? <ErrorBanner message={error} onRetry={() => void load()} /> : <Loading label="Loading the sign-in policy…" />
  }
  const required = policy.mode === 'required'
  const usable = policy.emergency_admins.filter(a => a.usable)

  async function toggleMode() {
    if (!policy) return
    const ok = required
      ? await confirm({
          title: 'Allow password sign-in again?',
          message: 'Everyone may sign in with a password or with single sign-on again.',
          confirmLabel: 'Make optional',
        })
      : await confirm({
          title: 'Require single sign-on?',
          message: `Everyone without emergency access is signed out of password sessions now${
            policy.accounts_without_sso > 0
              ? `, and ${policy.accounts_without_sso} account${policy.accounts_without_sso === 1 ? ' has' : 's have'} no linked sign-in yet (send them an invite from Users)`
              : ''
          }.`,
          confirmLabel: 'Require single sign-on',
          tone: 'danger',
        })
    if (ok) await change({ mode: required ? 'optional' : 'required' })
  }

  return (
    <SectionCard
      id="sso-enforcement"
      icon={ShieldCheck}
      title="Require single sign-on"
      description="When required, people sign in only through your identity provider. Emergency administrators keep their password for when the provider is down."
    >
      {prompt}
      <div className="space-y-4">
        <ErrorBanner message={error} />
        {policy.recovery_override_active && (
          <Notice tone="warning" title="Recovery override is on">
            The recovery override (<code className={codeClass}>CHECKGATE_SSO_RECOVERY</code>) is set on this server:
            administrators can sign in with a password. Remove it once access is restored.
          </Notice>
        )}
        <div className="flex flex-wrap items-center justify-between gap-4 rounded-lg border border-gray-200 p-4">
          <div>
            <p className="flex items-center gap-2 text-sm font-semibold text-gray-900">
              <Badge tone={required ? 'success' : 'neutral'}>{required ? 'Required' : 'Optional'}</Badge>
            </p>
            <p className="mt-1 text-sm text-gray-600">
              {required
                ? `Since ${policy.enforced_since ? formatDateTime(policy.enforced_since) : 'now'}. Password sign-in works only for emergency administrators.`
                : 'People may sign in with a password or with single sign-on.'}
            </p>
          </div>
          <Button
            variant={required ? 'secondary' : 'primary'}
            loading={busy}
            disabled={!required && policy.blockers.length > 0}
            onClick={() => void toggleMode()}
          >
            {required ? 'Make optional' : 'Require single sign-on'}
          </Button>
        </div>
        {!required && policy.blockers.length > 0 && (
          <Notice tone="info" title="Before you can require it:">
            <ul className="list-inside list-disc space-y-0.5">
              {policy.blockers.map(b => <li key={b}>{b}</li>)}
            </ul>
          </Notice>
        )}
        <div className="grid gap-6 pt-2 lg:grid-cols-2">
          <div>
            <h3 className="flex items-center gap-2 text-sm font-semibold text-gray-900">
              <KeyRound className="h-4 w-4 text-brand-700" aria-hidden="true" /> Personal access tokens
            </h3>
            <p className="mt-1 text-sm text-gray-600">
              While single sign-on is required, tokens expire after at most {policy.pat_max_days} days, stop working after{' '}
              {policy.pat_idle_days} days without use, and stop working once their owner has not signed in through single
              sign-on for {policy.sso_fresh_days} days (emergency administrators excepted). Older tokens get{' '}
              {policy.pat_max_days} days from when enforcement starts. A token refused once stays refused, even if you relax
              these limits. Service-account tokens are not affected. Turning someone off at your provider does not stop
              their tokens at once: revoke them or disable the account in Users.
            </p>
            <form
              className="mt-3 flex flex-wrap items-end gap-3"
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
              <Field label="Maximum days" className="w-32">
                {props => <input {...props} name="max" type="number" min={1} max={90} defaultValue={policy.pat_max_days} className={inputClass} />}
              </Field>
              <Field label="Unused days" className="w-32">
                {props => <input {...props} name="idle" type="number" min={1} max={90} defaultValue={policy.pat_idle_days} className={inputClass} />}
              </Field>
              <Field label="Days without sign-in" className="w-40">
                {props => <input {...props} name="fresh" type="number" min={1} max={90} defaultValue={policy.sso_fresh_days} className={inputClass} />}
              </Field>
              <Button type="submit" disabled={busy}>Save limits</Button>
            </form>
          </div>
          <div>
            <h3 className="flex items-center gap-2 text-sm font-semibold text-gray-900">
              <LifeBuoy className="h-4 w-4 text-brand-700" aria-hidden="true" /> Emergency administrators
            </h3>
            {policy.emergency_admins.length === 0 ? (
              <p className="mt-1 text-sm font-medium text-amber-900">None yet. Give at least one administrator emergency access in Users.</p>
            ) : (
              <ul className="mt-2 space-y-1 text-sm text-gray-800">
                {policy.emergency_admins.map(a => (
                  <li key={a.id} className="flex flex-wrap items-center gap-2">
                    <span>{a.name} <span className="text-gray-600">({a.email})</span></span>
                    {!a.usable && (
                      <Badge tone="warning" title="Disabled, not an administrator, or no password">
                        Cannot sign in
                      </Badge>
                    )}
                  </li>
                ))}
              </ul>
            )}
            <p className="mt-2 text-sm text-gray-600">
              {usable.length} can sign in with a password. Keep their passwords in your break-glass process. If every
              emergency account is lost, the server operator can set{' '}
              <code className={codeClass}>CHECKGATE_SSO_RECOVERY=admin-password</code> on one server to let administrators
              sign in with a password (audited), then remove it.
            </p>
          </div>
        </div>
      </div>
    </SectionCard>
  )
}

/** /sso-invite#<code>: link your identity and sign in (no password needed). */
export function InviteRedeem() {
  const [code] = useState(() => window.location.hash.replace(/^#/, ''))
  const [buttons, setButtons] = useState<SsoButton[] | null>(null)
  const [error, setError] = useState('')
  useEffect(() => {
    // The code stays in the fragment, never in a request URL or a log.
    ssoApi.buttons().then(setButtons).catch(() => setButtons([]))
  }, [])
  return (
    <main className="flex min-h-screen items-center justify-center bg-gray-50 p-6">
      <div className="w-full max-w-md rounded-xl border border-gray-200 bg-white p-8 shadow-sm">
        <h1 className="font-display text-xl font-semibold text-gray-900">Set up single sign-on</h1>
        <p className="mt-2 text-sm text-gray-600">
          A workspace administrator invited you to sign in with your organization&apos;s identity provider. Choose it and
          sign in there; your identity is then linked to your Checkgate account.
        </p>
        <ErrorBanner className="mt-4" message={error} />
        {!code ? (
          <Notice tone="danger" className="mt-4">This link is incomplete. Ask for a new invite.</Notice>
        ) : buttons === null ? (
          <Loading />
        ) : buttons.length === 0 ? (
          <p className="mt-4 text-sm text-gray-600">No sign-in provider is available right now. Try again later or ask the administrator who invited you.</p>
        ) : (
          <div className="mt-6 space-y-2">
            {buttons.map(b => (
              <Button
                key={b.slug}
                className="w-full"
                onClick={() => {
                  setError('')
                  ssoApi
                    .startInvite(code, b.slug)
                    .then(r => window.location.assign(r.authorize_url))
                    .catch(err => setError(err instanceof Error ? err.message : 'This invite does not work.'))
                }}
              >
                Continue with {b.name}
              </Button>
            ))}
          </div>
        )}
      </div>
    </main>
  )
}
