import { useCallback, useEffect, useState } from 'react'
import { Copy, KeyRound, Lock, Pencil, Plus, Trash2, Users as UsersIcon } from 'lucide-react'
import {
  rolesApi,
  type PermissionInfo,
  type RoleAssignment,
  type RoleInfo,
} from '../api'
import { inputClass, useConfirmed } from './SsoAdmin'

const READ = 'project.read'

/** Editor for a custom role's name, description and permissions. */
function RoleForm({ permissions, initial, onSave, onCancel }: {
  permissions: PermissionInfo[]
  initial?: RoleInfo
  onSave: (data: { name: string; description: string; permissions: string[] }) => Promise<void>
  onCancel: () => void
}) {
  const [name, setName] = useState(initial?.name ?? '')
  const [description, setDescription] = useState(initial?.description ?? '')
  const [chosen, setChosen] = useState<Set<string>>(new Set(initial?.permissions ?? [READ]))
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const grantable = permissions.filter(p => p.grantable)

  function toggle(id: string) {
    setChosen(prev => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  return (
    <form
      className="space-y-4 p-5 rounded-2xl border border-gray-100 bg-white shadow-premium"
      onSubmit={e => {
        e.preventDefault()
        setBusy(true)
        setError('')
        onSave({ name, description, permissions: [...chosen] })
          .catch(err => setError(err instanceof Error ? err.message : 'Could not save the role.'))
          .finally(() => setBusy(false))
      }}
    >
      <div className="grid gap-3 md:grid-cols-2">
        <div>
          <label htmlFor="role-name" className="block text-xs font-medium text-gray-700 mb-1">Name</label>
          <input id="role-name" maxLength={64} value={name} onChange={e => setName(e.target.value)} className={inputClass} />
        </div>
        <div>
          <label htmlFor="role-description" className="block text-xs font-medium text-gray-700 mb-1">Description</label>
          <input id="role-description" maxLength={500} value={description} onChange={e => setDescription(e.target.value)} className={inputClass} />
        </div>
      </div>
      <fieldset>
        <legend className="text-xs font-medium text-gray-700 mb-2">Permissions in each project where the role is given</legend>
        <div className="grid gap-2 md:grid-cols-2">
          {grantable.map(p => (
            <label key={p.id} className="flex items-start gap-2 text-sm text-gray-700">
              <input
                type="checkbox"
                className="mt-1"
                checked={p.id === READ || chosen.has(p.id)}
                disabled={p.id === READ}
                onChange={() => toggle(p.id)}
              />
              <span>
                <span className="font-mono text-xs text-gray-500">{p.id}</span>
                <span className="block">{p.description}{p.id === READ && ' (every role)'}</span>
              </span>
            </label>
          ))}
        </div>
      </fieldset>
      <p className="text-xs text-gray-500">
        Webhooks, chat alerts, users, roles and single sign-on stay with workspace administrators.
        Changes apply to everyone with the role at their next request.
      </p>
      <div aria-live="polite">{error && <p role="alert" className="text-sm text-red-700">{error}</p>}</div>
      <div className="flex gap-2">
        <button type="submit" disabled={busy || !name.trim()} className="px-5 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">
          {initial ? 'Save role' : 'Create role'}
        </button>
        <button type="button" onClick={onCancel} className="px-4 py-2.5 text-sm font-semibold text-gray-600 hover:bg-gray-100 rounded-xl">Cancel</button>
      </div>
    </form>
  )
}

/** Workspace → Roles: built-in and custom project roles (workspace administrators). */
export default function Roles() {
  const [roles, setRoles] = useState<RoleInfo[]>([])
  const [permissions, setPermissions] = useState<PermissionInfo[]>([])
  const [error, setError] = useState('')
  const [editing, setEditing] = useState<RoleInfo | 'new' | null>(null)
  const [usage, setUsage] = useState<{ role: RoleInfo; rows: RoleAssignment[] } | null>(null)
  const { run, prompt } = useConfirmed('/roles', 'Role changes')

  const load = useCallback(async () => {
    try {
      const [r, p] = await Promise.all([rolesApi.list(), rolesApi.permissions()])
      setRoles(r)
      setPermissions(p)
      setError('')
    } catch {
      setError('Could not load roles.')
    }
  }, [])

  useEffect(() => { void load() }, [load])

  async function act(action: () => Promise<unknown>) {
    setError('')
    try {
      await run(async () => {
        await action()
        setEditing(null)
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  const custom = roles.filter(r => !r.builtin)

  return (
    <div className="max-w-5xl mx-auto px-6 py-8 space-y-6">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-bold text-gray-900 flex items-center gap-2"><KeyRound className="w-6 h-6 text-brand-600" /> Roles</h1>
          <p className="text-sm text-gray-500 mt-1">
            A role is what a member may do in a project. Built-in roles cannot be changed; duplicate one to start a custom role.
            Up to 50 custom roles.
          </p>
        </div>
        {editing === null && (
          <button onClick={() => setEditing('new')} disabled={custom.length >= 50} className="flex items-center gap-2 px-4 py-2.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-sm font-bold rounded-xl">
            <Plus className="w-4 h-4" /> New role
          </button>
        )}
      </div>

      {prompt}
      <div aria-live="polite">{error && <p role="alert" className="text-sm text-red-700">{error}</p>}</div>

      {editing !== null && (
        <RoleForm
          permissions={permissions}
          initial={editing === 'new' ? undefined : editing}
          onCancel={() => setEditing(null)}
          onSave={data =>
            editing === 'new'
              ? act(() => rolesApi.create(data))
              : act(() => rolesApi.update(editing.id, data))
          }
        />
      )}

      <ul className="space-y-3">
        {roles.map(role => (
          <li key={role.id} className="p-5 rounded-2xl border border-gray-100 bg-white shadow-premium">
            <div className="flex items-start gap-3">
              <div className="flex-1 min-w-0">
                <p className="font-semibold text-gray-900 flex items-center gap-2">
                  {role.name}
                  {role.builtin && (
                    <span className="inline-flex items-center gap-1 text-[10px] uppercase tracking-widest font-bold text-gray-500 bg-gray-100 rounded px-1.5 py-0.5">
                      <Lock className="w-2.5 h-2.5" /> Built-in
                    </span>
                  )}
                </p>
                {role.description && <p className="text-sm text-gray-500">{role.description}</p>}
                <div className="flex flex-wrap gap-1 mt-2">
                  {role.permissions.map(p => (
                    <span key={p} className="font-mono text-[11px] bg-gray-50 border border-gray-100 rounded px-1.5 py-0.5 text-gray-600">{p}</span>
                  ))}
                </div>
              </div>
              <div className="flex items-center gap-1 shrink-0">
                <button
                  title="Who has this role"
                  onClick={() => {
                    rolesApi.assignments(role.id)
                      .then(rows => setUsage({ role, rows }))
                      .catch(() => setError('Could not load who has this role.'))
                  }}
                  className="flex items-center gap-1 px-2 py-1.5 rounded-lg text-xs text-gray-600 hover:bg-gray-100"
                >
                  <UsersIcon className="w-3.5 h-3.5" /> {role.assignments ?? 0}
                </button>
                <button title="Duplicate" aria-label={`Duplicate ${role.name}`} onClick={() => void act(() => rolesApi.duplicate(role.id))} className="p-1.5 rounded-lg text-gray-500 hover:bg-gray-100">
                  <Copy className="w-3.5 h-3.5" />
                </button>
                {!role.builtin && (
                  <>
                    <button title="Edit" aria-label={`Edit ${role.name}`} onClick={() => setEditing(role)} className="p-1.5 rounded-lg text-gray-500 hover:bg-gray-100">
                      <Pencil className="w-3.5 h-3.5" />
                    </button>
                    <button
                      title={role.assignments ? 'Still assigned: give its members and groups another role first' : 'Delete'}
                      aria-label={`Delete ${role.name}`}
                      disabled={(role.assignments ?? 0) > 0}
                      onClick={() => {
                        if (confirm(`Delete the role "${role.name}"?`)) void act(() => rolesApi.delete(role.id))
                      }}
                      className="p-1.5 rounded-lg text-gray-500 hover:bg-rose-50 hover:text-rose-600 disabled:opacity-30"
                    >
                      <Trash2 className="w-3.5 h-3.5" />
                    </button>
                  </>
                )}
              </div>
            </div>
            {usage?.role.id === role.id && (
              <div className="mt-3 border-t border-gray-100 pt-3">
                {usage.rows.length === 0 ? (
                  <p className="text-xs text-gray-500">Nobody has this role.</p>
                ) : (
                  <table className="w-full text-xs">
                    <thead><tr className="text-left text-gray-400"><th className="py-1">Project</th><th>Member or group</th></tr></thead>
                    <tbody>
                      {usage.rows.map(a => (
                        <tr key={`${a.project_id}-${a.user_id ?? `g${a.group_id}`}`}>
                          <td className="py-1 text-gray-700">{a.project_name}</td>
                          <td className="text-gray-700">
                            {a.group_id !== null
                              ? <>Group: {a.group_name}</>
                              : <>{a.name} <span className="text-gray-400">{a.email}</span></>}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                )}
                <button onClick={() => setUsage(null)} className="mt-2 text-xs text-gray-500 hover:underline">Close</button>
              </div>
            )}
          </li>
        ))}
      </ul>
    </div>
  )
}
