import { useCallback, useEffect, useId, useState } from 'react'
import { Eye, Plus, Trash2, UsersRound } from 'lucide-react'
import { groupsApi, type GroupGrant, type Paged, type ProjectAccessRow, type RoleInfo } from '../api'
import { useConfirmed } from './Reauth'
import { PermissionSummary, usePermissionCatalog } from './accessLabels'
import {
  Badge,
  Button,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  Notice,
  Pagination,
  SectionCard,
  Table,
  Td,
  Th,
  labelClass,
  pageOf,
  selectClass,
  useConfirm,
  useToast,
} from './ui'

const PAGE = 50
/** The server's cap on effective-access rows (groups.rs ACCESS_ROWS_MAX). */
const ACCESS_ROWS_MAX = 10_000

function errorText(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

/**
 * The roles groups have in a project. Shown to anyone who may see the
 * project's members; only those who may manage members (`canManage`) can
 * change them. The server checks every change.
 */
export function ProjectGroups({ projectId, roles, canManage }: {
  readonly projectId: string
  readonly roles: RoleInfo[]
  readonly canManage: boolean
}) {
  const [grants, setGrants] = useState<GroupGrant[] | null>(null)
  const [candidates, setCandidates] = useState<{ id: number; name: string }[]>([])
  const [error, setError] = useState('')
  const [addGroup, setAddGroup] = useState<number | ''>('')
  const [addRole, setAddRole] = useState<number | ''>('')
  const [busy, setBusy] = useState(false)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing project roles', err => toast.error(errorText(err)))
  const groupFieldId = useId()
  const roleFieldId = useId()

  const load = useCallback(async () => {
    try {
      const [g, c] = await Promise.all([
        groupsApi.projectGroups(projectId),
        canManage ? groupsApi.candidates(projectId).catch(() => []) : Promise.resolve([]),
      ])
      setGrants(g)
      setCandidates(c)
      setError('')
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load group roles.')
    }
  }, [projectId, canManage])

  useEffect(() => {
    void load()
  }, [load])
  useEffect(() => {
    setAddRole(prev => (prev === '' ? (roles.find(r => r.key === 'viewer')?.id ?? '') : prev))
  }, [roles])

  async function act(action: () => Promise<unknown>, done: string) {
    setBusy(true)
    setError('')
    try {
      await run(async () => {
        await action()
        toast.success(done)
        await load()
      })
    } catch (err) {
      // Shown inline: the server explains refusals ("you are in this group").
      setError(errorText(err))
    } finally {
      setBusy(false)
    }
  }

  const roleOptions = roles.map(r => (
    <option key={r.id} value={r.id}>{r.name}{r.builtin ? '' : ' (custom)'}</option>
  ))
  const roleName = (id: number | '') => roles.find(r => r.id === id)?.name ?? 'the role'

  return (
    <SectionCard
      icon={UsersRound}
      title="Groups"
      description="Everyone in a group gets its role here, on top of their own. You cannot change the role of a group you are in."
      bodyClassName=""
    >
      {prompt}
      <ErrorBanner message={error} className="m-4" />
      {grants === null ? (
        !error && <Loading label="Loading group roles…" />
      ) : grants.length === 0 ? (
        <EmptyState
          title="No group has a role in this project"
          description={canManage
            ? 'Give a group a role below to grant everyone in it access at once.'
            : 'A project administrator can give groups a role here.'}
          className="py-8"
        />
      ) : (
        <Table
          caption="Group roles in this project"
          head={
            <>
              <Th>Group</Th>
              <Th>Role</Th>
              {canManage && <Th srOnly>Actions</Th>}
            </>
          }
        >
          {grants.map(g => (
            <tr key={g.group_id}>
              <Td className="font-medium text-gray-900">{g.group_name}</Td>
              <Td>
                {canManage ? (
                  <select
                    aria-label={`Role of group ${g.group_name}`}
                    value={g.role_id}
                    disabled={busy}
                    onChange={e => {
                      const roleId = Number(e.target.value)
                      void act(() => groupsApi.setGrant(projectId, g.group_id, roleId), `${g.group_name} now has the role ${roleName(roleId)}.`)
                    }}
                    className={`${selectClass} w-auto py-1.5`}
                  >
                    {roleOptions}
                  </select>
                ) : (
                  <Badge>{g.role_name}</Badge>
                )}
              </Td>
              {canManage && (
                <Td className="text-right">
                  <IconButton
                    label={`Remove group ${g.group_name}`}
                    icon={<Trash2 />}
                    tone="danger"
                    disabled={busy}
                    onClick={async () => {
                      const ok = await confirm({
                        title: `Take this project's role away from "${g.group_name}"?`,
                        message: 'Its members keep only their own role here, if they have one.',
                        confirmLabel: 'Remove group',
                        tone: 'danger',
                      })
                      if (ok) await act(() => groupsApi.removeGrant(projectId, g.group_id), `${g.group_name} no longer has a role here.`)
                    }}
                  />
                </Td>
              )}
            </tr>
          ))}
        </Table>
      )}
      {canManage && candidates.length > 0 && (
        <form
          className="flex flex-col gap-3 border-t border-gray-200 px-5 py-4 sm:flex-row sm:items-end"
          onSubmit={e => {
            e.preventDefault()
            if (addGroup === '' || addRole === '') return
            const name = candidates.find(c => c.id === addGroup)?.name ?? 'The group'
            void act(() => groupsApi.setGrant(projectId, addGroup, addRole), `${name} now has the role ${roleName(addRole)}.`).then(() => setAddGroup(''))
          }}
        >
          <div className="sm:w-56">
            <label htmlFor={groupFieldId} className={labelClass}>Group to add</label>
            <select
              id={groupFieldId}
              value={addGroup}
              onChange={e => setAddGroup(e.target.value === '' ? '' : Number(e.target.value))}
              className={`${selectClass} mt-1.5`}
            >
              <option value="">Choose a group…</option>
              {candidates.map(c => <option key={c.id} value={c.id}>{c.name}</option>)}
            </select>
          </div>
          <div className="sm:w-48">
            <label htmlFor={roleFieldId} className={labelClass}>Role for the group</label>
            <select
              id={roleFieldId}
              value={addRole}
              onChange={e => setAddRole(Number(e.target.value))}
              className={`${selectClass} mt-1.5`}
            >
              {roleOptions}
            </select>
          </div>
          <Button type="submit" variant="primary" icon={<Plus className="h-4 w-4" />} disabled={busy || addGroup === '' || addRole === ''}>
            Give role
          </Button>
        </form>
      )}
    </SectionCard>
  )
}

/** Everyone with access to the project and why: their own role and their groups. */
export function ProjectAccess({ projectId }: { readonly projectId: string }) {
  const [page, setPage] = useState<Paged<ProjectAccessRow> | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')
  const [offset, setOffset] = useState(0)
  const catalog = usePermissionCatalog(page !== null)

  function show() {
    setLoading(true)
    setError('')
    groupsApi
      .projectAccessPage(projectId)
      .then(p => {
        setPage(p)
        setOffset(0)
      })
      .catch(err => setError(err instanceof Error ? err.message : 'Could not load who has access.'))
      .finally(() => setLoading(false))
  }

  const rows = page?.items ?? []
  const shown = pageOf(rows, offset, PAGE)

  return (
    <SectionCard
      icon={Eye}
      title="Who has access"
      description="What each person and service account may do here, from their own role and their groups together. Workspace administrators can do everything and are not listed."
      bodyClassName=""
      actions={page === null && (
        <Button size="sm" onClick={show} loading={loading}>Show who has access</Button>
      )}
    >
      <ErrorBanner message={error} onRetry={show} className="m-4" />
      {page === null ? (
        <p className="px-5 py-4 text-sm text-gray-600">Loaded on request, because the list can be long.</p>
      ) : (
        <>
          {page.truncated && (
            <Notice tone="warning" className="m-4" title={`Showing the first ${ACCESS_ROWS_MAX.toLocaleString()} grants`}>
              More people have access than the server lists at once. Give access through fewer, larger groups to keep this list readable.
            </Notice>
          )}
          {rows.length === 0 ? (
            <EmptyState title="Nobody but workspace administrators" className="py-8" />
          ) : (
            <>
              <Table
                caption="Who has access to this project"
                head={
                  <>
                    <Th>Person</Th>
                    <Th>Own role</Th>
                    <Th>Through groups</Th>
                    <Th>May</Th>
                  </>
                }
              >
                {shown.map(r => (
                  <tr key={`${r.service ? 's' : 'u'}${r.user_id}`} className="align-top">
                    <Td className="min-w-[12rem]">
                      <span className="font-medium text-gray-900">{r.name}</span>
                      {r.disabled && <span className="ml-2"><Badge tone="warning">Disabled</Badge></span>}
                      <span className="block text-xs text-gray-600">{r.service ? 'Service account' : r.email}</span>
                    </Td>
                    <Td>{r.direct?.role_name ?? '—'}</Td>
                    <Td>{r.groups.length === 0 ? '—' : r.groups.map(g => `${g.group_name}: ${g.role_name}`).join(', ')}</Td>
                    <Td className="min-w-[12rem]"><PermissionSummary ids={r.permissions} catalog={catalog} /></Td>
                  </tr>
                ))}
              </Table>
              <Pagination
                offset={offset}
                pageSize={PAGE}
                count={shown.length}
                total={rows.length}
                onChange={setOffset}
                noun="people"
                truncatedAt={page.truncated ? rows.length : null}
              />
            </>
          )}
        </>
      )}
    </SectionCard>
  )
}
