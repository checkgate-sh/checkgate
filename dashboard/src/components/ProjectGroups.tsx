import { useCallback, useEffect, useState } from 'react'
import { ChevronDown, Eye, Plus, Trash2, UsersRound } from 'lucide-react'
import {
  groupsApi,
  type GroupGrant,
  type ProjectAccessRow,
  type RoleInfo,
} from '../api'
import { useConfirmed } from '../pages/SsoAdmin'

const selectClass =
  'appearance-none text-xs bg-white border border-gray-200 rounded-lg px-2.5 py-1.5 pr-6 text-gray-700 focus:outline-none focus:ring-2 focus:ring-brand-500/20 disabled:opacity-50'

/** The roles groups have in a project; project admins change them. */
export function ProjectGroups({ projectId, roles, canManage }: {
  projectId: string
  roles: RoleInfo[]
  canManage: boolean
}) {
  const [grants, setGrants] = useState<GroupGrant[]>([])
  const [candidates, setCandidates] = useState<{ id: number; name: string }[]>([])
  const [error, setError] = useState('')
  const [addGroup, setAddGroup] = useState<number | ''>('')
  const [addRole, setAddRole] = useState<number | ''>('')
  const [busy, setBusy] = useState(false)
  const { run, prompt } = useConfirmed('/project-settings', 'Project roles')

  const load = useCallback(async () => {
    try {
      const [g, c] = await Promise.all([
        groupsApi.projectGroups(projectId),
        canManage ? groupsApi.candidates(projectId).catch(() => []) : Promise.resolve([]),
      ])
      setGrants(g)
      setCandidates(c)
      setError('')
    } catch {
      setError('Could not load group roles.')
    }
  }, [projectId, canManage])

  useEffect(() => { void load() }, [load])
  useEffect(() => {
    setAddRole(prev => prev === '' ? (roles.find(r => r.key === 'viewer')?.id ?? '') : prev)
  }, [roles])

  async function act(action: () => Promise<unknown>) {
    setBusy(true)
    setError('')
    try {
      await run(async () => {
        await action()
        await load()
      })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'That did not work.')
    } finally {
      setBusy(false)
    }
  }

  const roleOptions = roles.map(r => (
    <option key={r.id} value={r.id}>{r.name}{r.builtin ? '' : ' (custom)'}</option>
  ))

  return (
    <section aria-label="Groups" className="mt-8">
      <h3 className="text-sm font-bold text-gray-900 flex items-center gap-2 mb-1"><UsersRound className="w-4 h-4 text-brand-600" /> Groups</h3>
      <p className="text-xs text-gray-500 mb-3">
        Everyone in a group gets its role here, on top of their own. You cannot change the role of a group you are in.
      </p>
      {prompt}
      <div aria-live="polite">{error && <p role="alert" className="text-rose-600 text-sm mb-3">{error}</p>}</div>
      <div className="space-y-2 mb-3">
        {grants.map(g => (
          <div key={g.group_id} className="flex items-center gap-3 p-3 rounded-lg bg-gray-50 border border-gray-100">
            <p className="flex-1 min-w-0 text-gray-900 text-sm font-medium truncate">{g.group_name}</p>
            {canManage ? (
              <>
                <div className="relative shrink-0">
                  <select
                    aria-label={`Role of group ${g.group_name}`}
                    value={g.role_id}
                    disabled={busy}
                    onChange={e => void act(() => groupsApi.setGrant(projectId, g.group_id, Number(e.target.value)))}
                    className={selectClass}
                  >
                    {roleOptions}
                  </select>
                  <ChevronDown className="absolute right-1.5 top-1/2 -translate-y-1/2 w-3 h-3 text-gray-400 pointer-events-none" />
                </div>
                <button
                  aria-label={`Remove group ${g.group_name}`}
                  disabled={busy}
                  onClick={() => {
                    if (confirm(`Take this project's role away from "${g.group_name}"?`)) {
                      void act(() => groupsApi.removeGrant(projectId, g.group_id))
                    }
                  }}
                  className="p-1.5 rounded hover:bg-rose-50 text-gray-400 hover:text-rose-500 disabled:opacity-30"
                >
                  <Trash2 className="w-3.5 h-3.5" />
                </button>
              </>
            ) : (
              <span className="text-xs text-gray-600">{g.role_name}</span>
            )}
          </div>
        ))}
        {grants.length === 0 && <p className="text-gray-400 text-sm">No group has a role in this project.</p>}
      </div>
      {canManage && candidates.length > 0 && (
        <div className="flex gap-2 flex-wrap">
          <select aria-label="Group to add" value={addGroup} onChange={e => setAddGroup(e.target.value === '' ? '' : Number(e.target.value))} className={selectClass}>
            <option value="">Choose a group…</option>
            {candidates.map(c => <option key={c.id} value={c.id}>{c.name}</option>)}
          </select>
          <select aria-label="Role for the group" value={addRole} onChange={e => setAddRole(Number(e.target.value))} className={selectClass}>
            {roleOptions}
          </select>
          <button
            disabled={busy || addGroup === '' || addRole === ''}
            onClick={() => {
              if (addGroup === '' || addRole === '') return
              void act(() => groupsApi.setGrant(projectId, addGroup, addRole)).then(() => setAddGroup(''))
            }}
            className="flex items-center gap-1.5 px-3 py-1.5 bg-brand-600 hover:bg-brand-700 disabled:opacity-50 text-white text-xs font-bold rounded-lg"
          >
            <Plus className="w-3.5 h-3.5" /> Give role
          </button>
        </div>
      )}
    </section>
  )
}

/** Everyone with access to the project and why: their own role and their groups. */
export function ProjectAccess({ projectId }: { projectId: string }) {
  const [rows, setRows] = useState<ProjectAccessRow[] | null>(null)
  const [error, setError] = useState('')

  return (
    <section aria-label="Who has access" className="mt-8">
      <h3 className="text-sm font-bold text-gray-900 flex items-center gap-2 mb-1"><Eye className="w-4 h-4 text-brand-600" /> Who has access</h3>
      <p className="text-xs text-gray-500 mb-3">
        What each person may do here, from their own role and their groups together. Workspace administrators can do everything and are not listed.
      </p>
      {rows === null ? (
        <button
          onClick={() => {
            groupsApi.projectAccess(projectId)
              .then(setRows)
              .catch(() => setError('Could not load who has access.'))
          }}
          className="px-3 py-1.5 text-xs font-semibold text-brand-700 bg-brand-50 hover:bg-brand-100 rounded-lg"
        >
          Show
        </button>
      ) : (
        <table className="w-full text-xs">
          <thead>
            <tr className="text-left text-gray-400">
              <th className="py-1">Person</th><th>Own role</th><th>Through groups</th><th>May</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(r => (
              <tr key={r.user_id} className="align-top border-t border-gray-50">
                <td className="py-1.5 text-gray-800">{r.name}{r.disabled && ' (disabled)'}<span className="block text-gray-400">{r.service ? 'Service account' : r.email}</span></td>
                <td className="text-gray-700">{r.direct?.role_name ?? '—'}</td>
                <td className="text-gray-700">{r.groups.length === 0 ? '—' : r.groups.map(g => `${g.group_name}: ${g.role_name}`).join(', ')}</td>
                <td className="text-gray-500" title={r.permissions.join(', ')}>{r.permissions.length} permission{r.permissions.length === 1 ? '' : 's'}</td>
              </tr>
            ))}
            {rows.length === 0 && <tr><td colSpan={4} className="py-2 text-gray-400">Nobody but workspace administrators.</td></tr>}
          </tbody>
        </table>
      )}
      <div aria-live="polite">{error && <p role="alert" className="text-rose-600 text-sm mt-2">{error}</p>}</div>
    </section>
  )
}
