import { useCallback, useEffect, useState } from 'react'
import { Trash2 } from 'lucide-react'
import {
  groupsApi,
  ssoApi,
  type GroupSummary,
  type JitMode,
  type Provisioning,
} from '../api'
import { inputClass, useConfirmed } from '../pages/SsoAdmin'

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

/** Settings → Single sign-on → a provider's groups and new accounts. */
export function ProviderProvisioning({ providerId }: { providerId: number }) {
  const [data, setData] = useState<Provisioning | null>(null)
  const [groups, setGroups] = useState<GroupSummary[]>([])
  const [error, setError] = useState('')
  const [saved, setSaved] = useState('')
  const [mode, setMode] = useState<JitMode>('off')
  const [values, setValues] = useState('')
  const [hours, setHours] = useState(24)
  const [claim, setClaim] = useState<'groups' | 'roles'>('groups')
  const [value, setValue] = useState('')
  const [groupId, setGroupId] = useState<number | ''>('')
  const { run, prompt } = useConfirmed('/settings/sso', 'Provisioning and group mappings')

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
    setSaved('')
    try {
      await run(async () => {
        await action()
        await load()
        if (done) setSaved(done)
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  if (!data) return <p className="text-xs text-gray-500 mt-3">{error || 'Loading…'}</p>
  const hasClaim = Boolean(data.groups_claim || data.roles_claim)

  return (
    <div className="mt-4 border-t border-gray-100 pt-4 space-y-6">
      {prompt}
      <div aria-live="polite">
        {error && <p role="alert" className="text-sm text-red-700">{error}</p>}
        {saved && <p role="status" className="text-sm text-emerald-700">{saved}</p>}
      </div>

      <section aria-label="New accounts at first sign-in">
        <h4 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">New accounts at first sign-in</h4>
        <fieldset className="space-y-2 text-sm text-gray-700">
          <legend className="sr-only">Who gets an account</legend>
          <label className="flex items-start gap-2">
            <input type="radio" name={`jit-${providerId}`} checked={mode === 'off'} onChange={() => setMode('off')} className="mt-1" />
            <span>Nobody. People need an account first (the default).</span>
          </label>
          <label className="flex items-start gap-2">
            <input type="radio" name={`jit-${providerId}`} checked={mode === 'claim'} disabled={!hasClaim} onChange={() => setMode('claim')} className="mt-1" />
            <span>
              People in one of these groups or roles at the provider
              {!hasClaim && <span className="block text-xs text-gray-500">Set the groups or roles claim in Edit first.</span>}
            </span>
          </label>
          {mode === 'claim' && (
            <textarea
              aria-label="Groups or roles that admit new accounts, one per line"
              rows={3}
              value={values}
              onChange={e => setValues(e.target.value)}
              placeholder={'/checkgate/users\ncheckgate-users'}
              className={`${inputClass} font-mono text-xs`}
            />
          )}
          <label className="flex items-start gap-2">
            <input type="radio" name={`jit-${providerId}`} checked={mode === 'tenant'} disabled={!data.tenant_restricted} onChange={() => setMode('tenant')} className="mt-1" />
            <span>
              Everyone from your organization
              <span className="block text-xs text-gray-500">
                {data.tenant_restricted
                  ? 'Everyone the provider signs in from your tenant or domain.'
                  : 'Only for Microsoft Entra ID with a tenant, or Google Workspace with allowed domains.'}
              </span>
            </span>
          </label>
        </fieldset>
        <label className="block text-sm text-gray-700 mt-3">
          Group access from this provider lasts
          <input
            type="number"
            min={1}
            max={720}
            value={hours}
            onChange={e => setHours(Number(e.target.value))}
            aria-label="Hours group access lasts after each sign-in"
            className="mx-2 w-20 border border-gray-200 rounded-lg px-2 py-1 text-sm"
          />
          hours after each sign-in (1 to 720). Without a new sign-in it ends, for personal access tokens too.
        </label>
        <p className="text-xs text-gray-500 mt-2">
          New accounts have no project access unless a group below gives it, and never become administrators.
          An existing account with the same email is never joined: send that person a sign-in invite instead.
        </p>
        <button
          onClick={() => void act(
            () => ssoApi.setProvisioning(providerId, {
              jit_mode: mode,
              jit_values: values.split('\n').map(v => v.trim()).filter(Boolean),
              group_grant_hours: hours,
            }),
            'Saved.',
          )}
          className="mt-3 px-4 py-2 bg-brand-600 hover:bg-brand-700 text-white text-xs font-bold rounded-lg"
        >
          Save
        </button>
      </section>

      <section aria-label="Groups from sign-in">
        <h4 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Groups from sign-in</h4>
        {!hasClaim ? (
          <p className="text-sm text-gray-500">
            {data.preset === 'google'
              ? 'Google Workspace does not send groups at sign-in. Add people to groups by hand under Groups.'
              : 'This provider sends no group or role claim yet. Set one in Edit to put people in groups when they sign in.'}
          </p>
        ) : (
          <>
            <p className="text-xs text-gray-500 mb-2">
              At every sign-in, people are put in exactly the groups their provider values map to, and taken out of the others.
              If the provider's list is missing or incomplete, they keep no group access from it until it is complete again.
            </p>
            <ul className="space-y-1.5 mb-3">
              {data.mappings.map(m => (
                <li key={m.id} className="flex items-center gap-2 text-sm">
                  <span className="flex-1">
                    {m.claim === 'roles' ? 'Role' : 'Group'}{' '}
                    <span className="font-mono text-xs bg-gray-50 border border-gray-100 rounded px-1">{m.value}</span>{' '}
                    → <span className="font-medium text-gray-900">{m.group_name}</span>
                  </span>
                  <button
                    aria-label={`Remove mapping ${m.value} to ${m.group_name}`}
                    title="Remove. People it put in the group lose that membership now."
                    onClick={() => void act(() => ssoApi.removeMapping(providerId, m.id))}
                    className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600"
                  >
                    <Trash2 className="w-3.5 h-3.5" />
                  </button>
                </li>
              ))}
              {data.mappings.length === 0 && <li className="text-sm text-gray-500">Nothing mapped yet.</li>}
            </ul>
            <div className="flex flex-wrap gap-2">
              <select aria-label="Claim" value={claim} onChange={e => setClaim(e.target.value as 'groups' | 'roles')} className="text-xs border border-gray-200 rounded-lg px-2 py-1.5">
                <option value="groups" disabled={!data.groups_claim}>Group</option>
                <option value="roles" disabled={!data.roles_claim}>Role</option>
              </select>
              <input aria-label="Value at the provider" value={value} onChange={e => setValue(e.target.value)} placeholder="/checkgate/release" className="text-xs border border-gray-200 rounded-lg px-2 py-1.5 font-mono" />
              <select aria-label="Checkgate group" value={groupId} onChange={e => setGroupId(e.target.value === '' ? '' : Number(e.target.value))} className="text-xs border border-gray-200 rounded-lg px-2 py-1.5">
                <option value="">Checkgate group…</option>
                {groups.map(g => <option key={g.id} value={g.id}>{g.name}</option>)}
              </select>
              <button
                disabled={!value.trim() || groupId === ''}
                onClick={() => {
                  if (groupId === '') return
                  void act(() => ssoApi.addMapping(providerId, { claim, value: value.trim(), group_id: groupId }))
                    .then(() => setValue(''))
                }}
                className="px-3 py-1.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-xs font-bold rounded-lg"
              >
                Map
              </button>
            </div>
          </>
        )}
      </section>

      <section aria-label="Recent sign-ins">
        <h4 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Recent sign-ins</h4>
        {data.sync.length > 0 && (
          <ul className="text-sm text-gray-700 mb-2 space-y-0.5">
            {data.sync.map(s => (
              <li key={s.status}>{s.people} {s.people === 1 ? 'person' : 'people'}: {syncStatusText(s.status)}</li>
            ))}
          </ul>
        )}
        {data.recent.length === 0 ? (
          <p className="text-sm text-gray-500">Nothing to show yet.</p>
        ) : (
          <ul className="text-xs text-gray-600 space-y-1">
            {data.recent.map((e, i) => (
              <li key={`${e.at}-${i}`}>
                <span className="text-gray-400">{new Date(e.at).toLocaleString()}</span>{' '}
                {e.action === 'auth.sso.provision'
                  ? (e.outcome === 'success' ? 'New account created' : provisionReasonText(e.reason))
                  : `${syncStatusText(e.status ?? '')}${e.added || e.removed ? ` (+${e.added} / −${e.removed} groups)` : ''}`}
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  )
}
