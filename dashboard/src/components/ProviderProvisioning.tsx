import { useCallback, useEffect, useId, useState } from 'react'
import { Trash2 } from 'lucide-react'
import {
  groupsApi,
  ssoApi,
  type GroupSummary,
  type JitMode,
  type Provisioning,
} from '../api'
import { useConfirmed } from './Reauth'
import {
  Button,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  codeClass,
  formatDateTime,
  inputClass,
  selectClass,
  textareaClass,
  useConfirm,
  useToast,
} from './ui'

/** What a group synchronization outcome means, for administrators. */
export function syncStatusText(status: string): string {
  switch (status) {
    case 'ok':
      return 'Groups up to date'
    case 'no_mappings':
      return 'No groups mapped from this provider'
    case 'claim_absent':
      return 'The provider sent no group list, so no group access was given'
    case 'claim_incomplete':
      return 'The provider sent an incomplete group list (too many groups), so no group access was given'
    case 'claim_invalid':
      return 'The provider sent groups Checkgate cannot read, so no group access was given'
    case 'claim_not_configured':
      return 'The group or role claim is not set up for this provider'
    case 'stale_token':
      return 'A sign-in that started before access was removed finished later: nothing changed'
    case 'skipped_emergency':
      return 'Emergency administrator: groups are never changed by sign-in'
    case 'pending':
      return 'Sign-in in progress'
    default:
      return 'Unknown'
  }
}

/** Why someone did not get an account at their first sign-in. */
export function provisionReasonText(reason: string | null): string {
  switch (reason) {
    case 'jit_not_admitted':
      return 'Not admitted: none of their groups or roles is on the list'
    case 'jit_claim_unusable':
      return "Not admitted: the provider's group list was missing or incomplete"
    case 'jit_email_missing':
      return 'Not created: the provider sent no verified email address'
    case 'jit_email_in_use':
      return 'Not created: an account with this email already exists. Send that person a sign-in invite to link it.'
    default:
      return 'Not admitted'
  }
}

/** Single sign-on → a provider's groups and new accounts. */
export function ProviderProvisioning({ providerId }: { providerId: number }) {
  const [data, setData] = useState<Provisioning | null>(null)
  const [groups, setGroups] = useState<GroupSummary[]>([])
  const [error, setError] = useState('')
  const [mode, setMode] = useState<JitMode>('off')
  const [values, setValues] = useState('')
  const [hours, setHours] = useState(24)
  const [claim, setClaim] = useState<'groups' | 'roles'>('groups')
  const [value, setValue] = useState('')
  const [groupId, setGroupId] = useState<number | ''>('')
  const [busy, setBusy] = useState(false)
  const confirm = useConfirm()
  const toast = useToast()
  const headingId = useId()
  const { run, prompt } = useConfirmed(undefined, 'Provisioning and group mappings', err =>
    toast.error(err instanceof Error ? err.message : 'That did not work.'),
  )

  const load = useCallback(async () => {
    try {
      const [p, g] = await Promise.all([ssoApi.provisioning(providerId), groupsApi.list().catch(() => [])])
      setData(p)
      setGroups(g)
      setMode(p.jit_mode)
      setValues(p.jit_values.join('\n'))
      setHours(p.group_grant_hours)
      setClaim(p.groups_claim ? 'groups' : 'roles')
      setError('')
    } catch {
      setError('Could not load provisioning settings.')
    }
  }, [providerId])

  useEffect(() => { void load() }, [load])

  async function act(action: () => Promise<unknown>, done?: string) {
    setError('')
    setBusy(true)
    try {
      await run(async () => {
        await action()
        await load()
        if (done) toast.success(done)
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    } finally {
      setBusy(false)
    }
  }

  if (!data) {
    return error ? <ErrorBanner className="mt-4" message={error} onRetry={() => void load()} /> : <Loading label="Loading groups and new accounts…" />
  }
  const hasClaim = Boolean(data.groups_claim || data.roles_claim)
  const sub = 'text-sm font-semibold text-gray-900'

  return (
    <section aria-labelledby={headingId} className="mt-4 space-y-6 border-t border-gray-200 pt-4">
      <h3 id={headingId} className="sr-only">Groups and new accounts</h3>
      {prompt}
      <ErrorBanner message={error} />

      <section aria-label="New accounts at first sign-in">
        <h4 className={sub}>New accounts at first sign-in</h4>
        <fieldset className="mt-2 space-y-2 text-sm text-gray-800">
          <legend className="sr-only">Who gets an account</legend>
          <label className="flex items-start gap-2">
            <input type="radio" name={`jit-${providerId}`} checked={mode === 'off'} onChange={() => setMode('off')} className="mt-1" />
            <span>Nobody. People need an account first (the default).</span>
          </label>
          <label className="flex items-start gap-2">
            <input type="radio" name={`jit-${providerId}`} checked={mode === 'claim'} disabled={!hasClaim} onChange={() => setMode('claim')} className="mt-1" />
            <span>
              People in one of these groups or roles at the provider
              {!hasClaim && <span className="block text-xs text-gray-600">Set the groups or roles claim in Edit first.</span>}
            </span>
          </label>
          {mode === 'claim' && (
            <Field label="Groups or roles that admit new accounts" hint="One per line, exactly as the provider sends them." className="ml-6">
              {props => (
                <textarea
                  {...props}
                  rows={3}
                  value={values}
                  onChange={e => setValues(e.target.value)}
                  placeholder={'/checkgate/users\ncheckgate-users'}
                  className={textareaClass}
                />
              )}
            </Field>
          )}
          <label className="flex items-start gap-2">
            <input type="radio" name={`jit-${providerId}`} checked={mode === 'tenant'} disabled={!data.tenant_restricted} onChange={() => setMode('tenant')} className="mt-1" />
            <span>
              Everyone from your organization
              <span className="block text-xs text-gray-600">
                {data.tenant_restricted
                  ? 'Everyone the provider signs in from your tenant or domain.'
                  : 'Only for Microsoft Entra ID with a tenant, or Google Workspace with allowed domains.'}
              </span>
            </span>
          </label>
        </fieldset>
        <Field
          className="mt-4 max-w-md"
          label="Hours group access lasts after each sign-in"
          hint="1 to 720. Without a new sign-in it ends, for personal access tokens too."
        >
          {props => (
            <input {...props} type="number" min={1} max={720} value={hours} onChange={e => setHours(Number(e.target.value))} className={`${inputClass} w-28`} />
          )}
        </Field>
        <p className="mt-3 text-sm text-gray-600">
          New accounts have no project access unless a group below gives it, and never become administrators.
          An existing account with the same email is never joined: send that person a sign-in invite instead.
        </p>
        <Button
          className="mt-3"
          variant="primary"
          size="sm"
          loading={busy}
          onClick={() => void act(
            () => ssoApi.setProvisioning(providerId, {
              jit_mode: mode,
              jit_values: values.split('\n').map(v => v.trim()).filter(Boolean),
              group_grant_hours: hours,
            }),
            'Saved.',
          )}
        >
          Save new-account settings
        </Button>
      </section>

      <section aria-label="Groups from sign-in">
        <h4 className={sub}>Groups from sign-in</h4>
        {!hasClaim ? (
          <p className="mt-1 text-sm text-gray-600">
            {data.preset === 'google'
              ? 'Google Workspace does not send groups at sign-in. Add people to groups by hand under Groups.'
              : 'This provider sends no group or role claim yet. Set one in Edit to put people in groups when they sign in.'}
          </p>
        ) : (
          <>
            <p className="mt-1 text-sm text-gray-600">
              At every sign-in, people are put in exactly the groups their provider values map to, and taken out of the others.
              If the provider's list is missing or incomplete, they keep no group access from it until it is complete again.
            </p>
            <ul className="mt-3 divide-y divide-gray-100 rounded-lg border border-gray-200">
              {data.mappings.map(m => (
                <li key={m.id} className="flex items-center gap-2 px-3 py-2 text-sm">
                  <span className="min-w-0 flex-1 text-gray-800">
                    {m.claim === 'roles' ? 'Role' : 'Group'} <code className={codeClass}>{m.value}</code> →{' '}
                    <span className="font-medium text-gray-900">{m.group_name}</span>
                  </span>
                  <IconButton
                    label={`Remove mapping ${m.value} to ${m.group_name}`}
                    icon={<Trash2 />}
                    tone="danger"
                    disabled={busy}
                    onClick={async () => {
                      const ok = await confirm({
                        title: `Remove the mapping ${m.value} → ${m.group_name}?`,
                        message: 'People it put in the group lose that membership now.',
                        confirmLabel: 'Remove mapping',
                        tone: 'danger',
                      })
                      if (ok) await act(() => ssoApi.removeMapping(providerId, m.id), 'Mapping removed.')
                    }}
                  />
                </li>
              ))}
              {data.mappings.length === 0 && <li className="px-3 py-2 text-sm text-gray-600">Nothing mapped yet. Add the first mapping below.</li>}
            </ul>
            <form
              className="mt-3 grid gap-3 sm:grid-cols-[8rem_1fr_1fr_auto] sm:items-end"
              onSubmit={e => {
                e.preventDefault()
                if (groupId === '' || !value.trim()) return
                void act(() => ssoApi.addMapping(providerId, { claim, value: value.trim(), group_id: groupId }), 'Mapping added.')
                  .then(() => setValue(''))
              }}
            >
              <Field label="Claim">
                {props => (
                  <select {...props} value={claim} onChange={e => setClaim(e.target.value as 'groups' | 'roles')} className={selectClass}>
                    <option value="groups" disabled={!data.groups_claim}>Group</option>
                    <option value="roles" disabled={!data.roles_claim}>Role</option>
                  </select>
                )}
              </Field>
              <Field label="Value at the provider">
                {props => <input {...props} value={value} onChange={e => setValue(e.target.value)} placeholder="/checkgate/release" className={`${inputClass} font-mono`} />}
              </Field>
              <Field label="Checkgate group">
                {props => (
                  <select {...props} value={groupId} onChange={e => setGroupId(e.target.value === '' ? '' : Number(e.target.value))} className={selectClass}>
                    <option value="">Choose a group…</option>
                    {groups.map(g => <option key={g.id} value={g.id}>{g.name}</option>)}
                  </select>
                )}
              </Field>
              <Button type="submit" variant="primary" disabled={busy || !value.trim() || groupId === ''}>Add mapping</Button>
            </form>
          </>
        )}
      </section>

      <section aria-label="Recent sign-ins">
        <h4 className={sub}>Recent sign-ins</h4>
        {data.sync.length > 0 && (
          <ul className="mt-1 space-y-0.5 text-sm text-gray-800">
            {data.sync.map(s => (
              <li key={s.status}>{s.people} {s.people === 1 ? 'person' : 'people'}: {syncStatusText(s.status)}</li>
            ))}
          </ul>
        )}
        {data.recent.length === 0 ? (
          <p className="mt-1 text-sm text-gray-600">Nothing to show yet. Sign-ins through this provider appear here.</p>
        ) : (
          <ul className="mt-2 space-y-1 text-sm text-gray-800">
            {data.recent.map((e, i) => (
              <li key={`${e.at}-${i}`}>
                <span className="text-gray-600">{formatDateTime(e.at)}</span>{' '}
                {e.action === 'auth.sso.provision'
                  ? (e.outcome === 'success' ? 'New account created' : provisionReasonText(e.reason))
                  : `${syncStatusText(e.status ?? '')}${e.added || e.removed ? ` (${e.added} added, ${e.removed} removed)` : ''}`}
              </li>
            ))}
          </ul>
        )}
      </section>
    </section>
  )
}
