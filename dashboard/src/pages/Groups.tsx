import { useCallback, useEffect, useState } from 'react'
import { Plus, Trash2, UserMinus, UserPlus, UsersRound, X } from 'lucide-react'
import {
  groupsApi,
  userApi,
  type ApiUser,
  type GroupDetail,
  type GroupMember,
  type GroupSummary,
} from '../api'
import { inputClass, useConfirmed } from './SsoAdmin'

/** "in 5 h", "3 Dec, 14:05": when an external membership lapses. */
export function formatWhen(iso: string | null): string {
  if (!iso) return ''
  const d = new Date(iso)
  return d.toLocaleString(undefined, { day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' })
}

/** Where a membership comes from, in plain words. */
export function memberSource(m: Pick<GroupMember, 'source' | 'provider' | 'expires_at' | 'expired'>): string {
  if (m.source === 'manual') return 'Added by an administrator'
  const from = `From sign-in with ${m.provider ?? 'a provider'}`
  return m.expired ? `${from} (lapsed: no sign-in since)` : `${from}, until ${formatWhen(m.expires_at)}`
}

function GroupPanel({ id, users, onClose, onChanged }: {
  id: number
  users: ApiUser[]
  onClose: () => void
  onChanged: () => Promise<void>
}) {
  const [group, setGroup] = useState<GroupDetail | null>(null)
  const [error, setError] = useState('')
  const [adding, setAdding] = useState<number | ''>('')
  const { run, prompt } = useConfirmed('/groups', 'Group membership')

  const load = useCallback(async () => {
    try {
      setGroup(await groupsApi.get(id))
    } catch {
      setError('Could not load the group.')
    }
  }, [id])

  useEffect(() => { void load() }, [load])

  async function act(action: () => Promise<unknown>) {
    setError('')
    try {
      await run(async () => {
        await action()
        await load()
        await onChanged()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  if (!group) {
    return <div className="p-5 text-sm text-gray-500">{error || 'Loading…'}</div>
  }
  const memberIds = new Set(group.members.filter(m => m.source === 'manual').map(m => m.user_id))
  const candidates = users.filter(u => !memberIds.has(u.id) && !u.disabled_at)

  return (
    <div className="mt-3 border-t border-gray-100 pt-4 space-y-5">
      {prompt}
      <div aria-live="polite">{error && <p role="alert" className="text-sm text-red-700">{error}</p>}</div>

      <section aria-label="Members">
        <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Members</h3>
        {group.members.length === 0 ? (
          <p className="text-sm text-gray-500">Nobody is in this group yet.</p>
        ) : (
          <ul className="space-y-1.5">
            {group.members.map(m => (
              <li key={`${m.user_id}-${m.provider_id ?? 'manual'}`} className="flex items-center gap-3 text-sm">
                <span className="flex-1 min-w-0">
                  <span className="font-medium text-gray-900">{m.name}</span>{' '}
                  <span className="text-gray-400">{m.email}</span>
                  {m.disabled && <span className="ml-2 text-xs text-gray-500">(disabled)</span>}
                  <span className="block text-xs text-gray-500">{memberSource(m)}</span>
                </span>
                <button
                  title={m.source === 'manual'
                    ? 'Remove from the group'
                    : 'Remove now. The provider can add them again at their next sign-in.'}
                  aria-label={`Remove ${m.name}${m.source === 'provider' ? ` (from ${m.provider})` : ''}`}
                  onClick={() => void act(() => groupsApi.removeMember(group.id, m.user_id, m.provider_id))}
                  className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600"
                >
                  <UserMinus className="w-3.5 h-3.5" />
                </button>
              </li>
            ))}
          </ul>
        )}
        <div className="flex gap-2 mt-3">
          <select
            aria-label="Person to add"
            value={adding}
            onChange={e => setAdding(e.target.value === '' ? '' : Number(e.target.value))}
            className={`${inputClass} max-w-sm`}
          >
            <option value="">Add a person…</option>
            {candidates.map(u => <option key={u.id} value={u.id}>{u.name} ({u.email})</option>)}
          </select>
          <button
            disabled={adding === ''}
            onClick={() => {
              if (adding === '') return
              void act(() => groupsApi.addMember(group.id, adding)).then(() => setAdding(''))
            }}
            className="flex items-center gap-1.5 px-4 py-2 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl"
          >
            <UserPlus className="w-4 h-4" /> Add
          </button>
        </div>
      </section>

      <section aria-label="Project roles">
        <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Project roles</h3>
        {group.grants.length === 0 ? (
          <p className="text-sm text-gray-500">This group has no role in any project yet.</p>
        ) : (
          <ul className="space-y-1 text-sm">
            {group.grants.map(g => (
              <li key={g.project_id}><span className="text-gray-900">{g.project_name}</span>: <span className="text-gray-600">{g.role_name}</span></li>
            ))}
          </ul>
        )}
        <p className="text-xs text-gray-500 mt-1">Give or change a group's role on the project's Members page.</p>
      </section>

      <section aria-label="Filled from sign-in">
        <h3 className="text-xs font-bold uppercase tracking-widest text-gray-400 mb-2">Filled from sign-in</h3>
        {group.mapping_rules.length === 0 ? (
          <p className="text-sm text-gray-500">No sign-in provider adds people to this group.</p>
        ) : (
          <ul className="space-y-1 text-sm">
            {group.mapping_rules.map(m => (
              <li key={m.id}>
                {m.provider_name}: people whose {m.claim === 'roles' ? 'roles' : 'groups'} include{' '}
                <span className="font-mono text-xs bg-gray-50 border border-gray-100 rounded px-1">{m.value}</span>
              </li>
            ))}
          </ul>
        )}
        <p className="text-xs text-gray-500 mt-1">Set this up under Settings → Single sign-on.</p>
      </section>

      <button onClick={onClose} className="text-xs text-gray-500 hover:underline">Close</button>
    </div>
  )
}

/** Workspace → Groups (workspace administrators). */
export default function Groups() {
  const [groups, setGroups] = useState<GroupSummary[]>([])
  const [users, setUsers] = useState<ApiUser[]>([])
  const [error, setError] = useState('')
  const [creating, setCreating] = useState(false)
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [open, setOpen] = useState<number | null>(null)
  const { run, prompt } = useConfirmed('/groups', 'Group changes')

  const load = useCallback(async () => {
    try {
      setGroups(await groupsApi.list())
      setError('')
    } catch {
      setError('Could not load groups.')
    }
  }, [])

  useEffect(() => {
    void load()
    userApi.list().then(setUsers).catch(() => setUsers([]))
  }, [load])

  async function act(action: () => Promise<unknown>) {
    setError('')
    try {
      await run(async () => {
        await action()
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  return (
    <div className="max-w-5xl mx-auto px-6 py-8 space-y-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-gray-900 flex items-center gap-2"><UsersRound className="w-6 h-6 text-brand-600" /> Groups</h1>
          <p className="text-sm text-gray-500 mt-1">
            A group gives everyone in it a role in the projects you choose. People can be added by hand, or by your
            sign-in provider when they sign in. Groups never make anyone a workspace administrator.
          </p>
        </div>
        {!creating && (
          <button onClick={() => setCreating(true)} disabled={groups.length >= 500} className="flex items-center gap-2 px-4 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">
            <Plus className="w-4 h-4" /> New group
          </button>
        )}
      </div>

      {prompt}
      <div aria-live="polite">{error && <p role="alert" className="text-sm text-red-700">{error}</p>}</div>

      {creating && (
        <form
          className="space-y-3 p-5 rounded-2xl border border-gray-100 bg-white shadow-premium"
          onSubmit={e => {
            e.preventDefault()
            void act(() => groupsApi.create({ name, description })).then(() => {
              setCreating(false)
              setName('')
              setDescription('')
            })
          }}
        >
          <div className="grid gap-3 md:grid-cols-2">
            <div>
              <label htmlFor="group-name" className="block text-xs font-medium text-gray-700 mb-1">Name</label>
              <input id="group-name" maxLength={64} value={name} onChange={e => setName(e.target.value)} className={inputClass} />
            </div>
            <div>
              <label htmlFor="group-description" className="block text-xs font-medium text-gray-700 mb-1">Description</label>
              <input id="group-description" maxLength={500} value={description} onChange={e => setDescription(e.target.value)} className={inputClass} />
            </div>
          </div>
          <div className="flex gap-2">
            <button type="submit" disabled={!name.trim()} className="px-5 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">Create group</button>
            <button type="button" onClick={() => setCreating(false)} className="px-4 py-2.5 text-sm font-semibold text-gray-600 hover:bg-gray-100 rounded-xl">Cancel</button>
          </div>
        </form>
      )}

      {groups.length === 0 && !error && !creating && (
        <p className="text-sm text-gray-500">No groups yet.</p>
      )}

      <ul className="space-y-3">
        {groups.map(g => (
          <li key={g.id} className="p-5 rounded-2xl border border-gray-100 bg-white shadow-premium">
            <div className="flex items-start gap-3">
              <button className="flex-1 min-w-0 text-left" onClick={() => setOpen(open === g.id ? null : g.id)} aria-expanded={open === g.id}>
                <p className="font-semibold text-gray-900">{g.name}</p>
                {g.description && <p className="text-sm text-gray-500">{g.description}</p>}
                <p className="text-xs text-gray-500 mt-1">
                  {g.manual_members} added by hand · {g.external_members} from sign-in · {g.projects} project{g.projects === 1 ? '' : 's'}
                  {g.mappings > 0 && ` · filled from ${g.mappings} sign-in rule${g.mappings === 1 ? '' : 's'}`}
                </p>
              </button>
              <div className="flex items-center gap-1 shrink-0">
                {open === g.id && (
                  <button aria-label="Close" onClick={() => setOpen(null)} className="p-1.5 rounded-lg text-gray-500 hover:bg-gray-100"><X className="w-3.5 h-3.5" /></button>
                )}
                <button
                  aria-label={`Delete ${g.name}`}
                  title="Delete the group. Everyone in it loses the access it gave."
                  onClick={() => {
                    if (confirm(`Delete the group "${g.name}"? Everyone in it loses the project access it gave.`)) {
                      void act(() => groupsApi.remove(g.id))
                    }
                  }}
                  className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </div>
            </div>
            {open === g.id && (
              <GroupPanel id={g.id} users={users} onClose={() => setOpen(null)} onChanged={load} />
            )}
          </li>
        ))}
      </ul>
    </div>
  )
}
