import { useCallback, useEffect, useId, useMemo, useState } from 'react'
import { Copy, KeyRound, Lock, Pencil, Plus, Trash2, Users as UsersIcon } from 'lucide-react'
import { rolesApi, type PermissionInfo, type RoleAssignment, type RoleInfo } from '../api'
import { useConfirmed } from '../components/Reauth'
import { PERMISSION_GROUPS, catalogOf, permissionLabel, permissionText, type PermissionCatalog } from '../components/accessLabels'
import {
  Badge,
  Button,
  Card,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  PageHeader,
  Pagination,
  Table,
  Td,
  Th,
  inputClass,
  pageOf,
  useConfirm,
  useToast,
} from '../components/ui'

const READ = 'project.read'
const MAX_CUSTOM = 50
const PAGE = 50

type RoleInput = { name: string; description: string; permissions: string[] }

function errorText(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

/** Editor for a custom role's name, description and permissions, grouped by area. */
function RoleDialog({ permissions, initial, onSave, onCancel }: {
  readonly permissions: PermissionInfo[]
  readonly initial?: RoleInfo
  readonly onSave: (data: RoleInput) => Promise<void>
  readonly onCancel: () => void
}) {
  const [name, setName] = useState(initial?.name ?? '')
  const [description, setDescription] = useState(initial?.description ?? '')
  const [chosen, setChosen] = useState<Set<string>>(new Set(initial?.permissions ?? [READ]))
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const formId = useId()

  const grantable = permissions.filter(p => p.grantable)
  const known = new Set(PERMISSION_GROUPS.flatMap(g => g.ids))
  const groups = [
    ...PERMISSION_GROUPS.map(g => ({ title: g.title, items: g.ids.map(id => grantable.find(p => p.id === id)).filter((p): p is PermissionInfo => !!p) })),
    { title: 'Other', items: grantable.filter(p => !known.has(p.id)) },
  ].filter(g => g.items.length > 0)

  function toggle(id: string) {
    setChosen(prev => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  return (
    <Dialog
      open
      size="lg"
      onClose={onCancel}
      title={initial ? `Edit ${initial.name}` : 'New role'}
      description="What someone with this role may do in each project where it is given."
      footer={
        <>
          <Button onClick={onCancel}>Cancel</Button>
          <Button variant="primary" type="submit" form={formId} disabled={!name.trim()} loading={busy}>
            {initial ? 'Save role' : 'Create role'}
          </Button>
        </>
      }
    >
      <form
        id={formId}
        className="space-y-5"
        onSubmit={e => {
          e.preventDefault()
          setBusy(true)
          setError('')
          // project.read is part of every role.
          const ids = [READ, ...[...chosen].filter(id => id !== READ)]
          onSave({ name, description, permissions: ids })
            .catch(err => setError(err instanceof Error ? err.message : 'Could not save the role.'))
            .finally(() => setBusy(false))
        }}
      >
        <div className="grid gap-4 md:grid-cols-2">
          <Field label="Name">
            {p => <input {...p} maxLength={64} value={name} onChange={e => setName(e.target.value)} className={inputClass} data-autofocus />}
          </Field>
          <Field label="Description" optional>
            {p => <input {...p} maxLength={500} value={description} onChange={e => setDescription(e.target.value)} className={inputClass} />}
          </Field>
        </div>
        {groups.map(g => (
          <fieldset key={g.title}>
            <legend className="mb-2 text-sm font-semibold text-gray-900">{g.title}</legend>
            <div className="grid gap-2 md:grid-cols-2">
              {g.items.map(p => (
                <label key={p.id} className="flex items-start gap-2.5 rounded-lg border border-gray-200 p-3 text-sm">
                  <input
                    type="checkbox"
                    className="mt-0.5 h-4 w-4 rounded border-gray-300 text-brand-600 focus:ring-brand-600"
                    checked={p.id === READ || chosen.has(p.id)}
                    disabled={p.id === READ}
                    onChange={() => toggle(p.id)}
                  />
                  <span>
                    <span className="block font-medium text-gray-900">
                      {permissionLabel(p.id) === 'Another permission' ? p.description : permissionLabel(p.id)}
                      {p.id === READ && <span className="font-normal text-gray-600"> (every role)</span>}
                    </span>
                    <span className="block text-gray-600">{p.description}</span>
                  </span>
                </label>
              ))}
            </div>
          </fieldset>
        ))}
        <p className="text-xs text-gray-600">
          Webhooks, chat alerts, users, roles and single sign-on stay with workspace administrators.
          Changes apply to everyone with the role at their next request.
        </p>
        <ErrorBanner message={error} />
      </form>
    </Dialog>
  )
}

/** Who has a role: members and groups, per project. */
function Assignments({ role, rows, onClose }: { readonly role: RoleInfo; readonly rows: RoleAssignment[]; readonly onClose: () => void }) {
  const [offset, setOffset] = useState(0)
  const shown = pageOf(rows, offset, PAGE)
  return (
    <div className="border-t border-gray-200">
      {rows.length === 0 ? (
        <p className="px-5 py-4 text-sm text-gray-600">Nobody has this role.</p>
      ) : (
        <>
          <Table
            caption={`Who has the role ${role.name}`}
            head={
              <>
                <Th>Project</Th>
                <Th>Member or group</Th>
              </>
            }
          >
            {shown.map(a => (
              <tr key={`${a.project_id}-${a.user_id ?? `g${a.group_id}`}`}>
                <Td>{a.project_name}</Td>
                <Td>
                  {a.group_id !== null ? (
                    <>Group: <span className="font-medium text-gray-900">{a.group_name}</span></>
                  ) : (
                    <>
                      <span className="font-medium text-gray-900">{a.name}</span>{' '}
                      <span className="text-gray-600">{a.email}</span>
                    </>
                  )}
                </Td>
              </tr>
            ))}
          </Table>
          {rows.length > PAGE && (
            <Pagination offset={offset} pageSize={PAGE} count={shown.length} total={rows.length} onChange={setOffset} noun="assignments" />
          )}
        </>
      )}
      <div className="px-5 pb-4 pt-2">
        <Button variant="link" onClick={onClose}>Hide who has this role</Button>
      </div>
    </div>
  )
}

function RoleCard({ role, catalog, usage, onUsage, onDuplicate, onEdit, onDelete, onHideUsage }: {
  readonly role: RoleInfo
  readonly catalog: PermissionCatalog
  readonly usage: RoleAssignment[] | null
  readonly onUsage: () => void
  readonly onDuplicate: () => void
  readonly onEdit: () => void
  readonly onDelete: () => void
  readonly onHideUsage: () => void
}) {
  const assigned = role.assignments ?? 0
  return (
    <li>
      <Card>
        <div className="flex flex-col gap-3 px-5 py-4 sm:flex-row sm:items-start">
          <div className="min-w-0 flex-1">
            <p className="flex flex-wrap items-center gap-2 font-semibold text-gray-900">
              {role.name}
              {role.builtin && <Badge icon={<Lock />}>Built-in</Badge>}
            </p>
            {role.description && <p className="text-sm text-gray-600">{role.description}</p>}
            <ul aria-label={`What ${role.name} may do`} className="mt-2 grid gap-x-6 gap-y-0.5 text-sm text-gray-800 md:grid-cols-2">
              {role.permissions.map(p => (
                <li key={p} className="flex gap-2">
                  <span aria-hidden="true" className="text-brand-700">✓</span>
                  {permissionText(p, catalog)}
                </li>
              ))}
            </ul>
          </div>
          <div className="flex shrink-0 items-center gap-1">
            <Button size="sm" variant="ghost" icon={<UsersIcon className="h-3.5 w-3.5" />} onClick={onUsage} aria-expanded={usage !== null}>
              {assigned} assignment{assigned === 1 ? '' : 's'}
            </Button>
            <IconButton label={`Duplicate ${role.name}`} icon={<Copy />} onClick={onDuplicate} />
            {!role.builtin && (
              <>
                <IconButton label={`Edit ${role.name}`} icon={<Pencil />} onClick={onEdit} />
                <IconButton
                  label={assigned > 0 ? `Delete ${role.name} (still assigned: give its members and groups another role first)` : `Delete ${role.name}`}
                  aria-label={`Delete ${role.name}`}
                  icon={<Trash2 />}
                  tone="danger"
                  disabled={assigned > 0}
                  onClick={onDelete}
                />
              </>
            )}
          </div>
        </div>
        {usage !== null && <Assignments role={role} rows={usage} onClose={onHideUsage} />}
      </Card>
    </li>
  )
}

/** Workspace → Roles: built-in and custom project roles (workspace administrators). */
export default function Roles() {
  const [roles, setRoles] = useState<RoleInfo[] | null>(null)
  const [permissions, setPermissions] = useState<PermissionInfo[]>([])
  const [error, setError] = useState('')
  const [editing, setEditing] = useState<RoleInfo | 'new' | null>(null)
  const [usage, setUsage] = useState<{ id: number; rows: RoleAssignment[] } | null>(null)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing roles', err => toast.error(errorText(err)))

  const load = useCallback(async () => {
    try {
      const [r, p] = await Promise.all([rolesApi.list(), rolesApi.permissions()])
      setRoles(r)
      setPermissions(p)
      setError('')
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load roles.')
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  const catalog = useMemo(() => catalogOf(permissions), [permissions])

  async function act(action: () => Promise<unknown>, done: string) {
    try {
      await run(async () => {
        await action()
        toast.success(done)
        await load()
      })
    } catch (err) {
      toast.error(errorText(err))
    }
  }

  /** Saving from the editor: errors stay in the dialog. */
  async function save(data: RoleInput) {
    await run(async () => {
      if (editing === 'new' || editing === null) await rolesApi.create(data)
      else await rolesApi.update(editing.id, data)
      setEditing(null)
      toast.success(`Role "${data.name}" saved.`)
      await load()
    })
  }

  async function remove(role: RoleInfo) {
    const ok = await confirm({
      title: `Delete the role "${role.name}"?`,
      message: 'This cannot be undone.',
      confirmLabel: 'Delete role',
      tone: 'danger',
    })
    if (ok) await act(() => rolesApi.delete(role.id), `Role "${role.name}" deleted.`)
  }

  function showUsage(role: RoleInfo) {
    if (usage?.id === role.id) {
      setUsage(null)
      return
    }
    rolesApi
      .assignments(role.id)
      .then(rows => setUsage({ id: role.id, rows }))
      .catch(err => toast.error(err instanceof Error ? err.message : 'Could not load who has this role.'))
  }

  const builtin = roles?.filter(r => r.builtin) ?? []
  const custom = roles?.filter(r => !r.builtin) ?? []
  const full = custom.length >= MAX_CUSTOM
  const newButton = (
    <Button variant="primary" icon={<Plus className="h-4 w-4" />} onClick={() => setEditing('new')} disabled={full || roles === null}>
      New role
    </Button>
  )

  const card = (role: RoleInfo) => (
    <RoleCard
      key={role.id}
      role={role}
      catalog={catalog}
      usage={usage?.id === role.id ? usage.rows : null}
      onUsage={() => showUsage(role)}
      onHideUsage={() => setUsage(null)}
      onDuplicate={() => void act(() => rolesApi.duplicate(role.id), `Copied "${role.name}". Edit the copy to change it.`)}
      onEdit={() => setEditing(role)}
      onDelete={() => void remove(role)}
    />
  )

  return (
    <div className="space-y-6">
      <PageHeader
        icon={KeyRound}
        title="Roles"
        description="A role is what a member may do in a project. Built-in roles cannot be changed: duplicate one to start a custom role."
        actions={newButton}
      />
      {prompt}
      <ErrorBanner message={error} onRetry={() => void load()} />
      {editing !== null && (
        <RoleDialog
          permissions={permissions}
          initial={editing === 'new' ? undefined : editing}
          onCancel={() => setEditing(null)}
          onSave={save}
        />
      )}

      {roles === null ? (
        !error && <Loading label="Loading roles…" />
      ) : (
        <>
          <section aria-labelledby="builtin-roles" className="space-y-3">
            <h2 id="builtin-roles" className="text-base font-semibold text-gray-900">Built-in roles</h2>
            <ul className="space-y-3">{builtin.map(card)}</ul>
          </section>
          <section aria-labelledby="custom-roles" className="space-y-3">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <h2 id="custom-roles" className="text-base font-semibold text-gray-900">Custom roles</h2>
              <p className="text-sm text-gray-600">{custom.length} of {MAX_CUSTOM}</p>
            </div>
            {custom.length === 0 ? (
              <Card>
                <EmptyState
                  icon={KeyRound}
                  title="No custom roles yet"
                  description="Duplicate Viewer, Editor or Project admin and change what it may do, or create a role from scratch. Then give it to members or groups on a project's Members page."
                  action={newButton}
                />
              </Card>
            ) : (
              <ul className="space-y-3">{custom.map(card)}</ul>
            )}
          </section>
        </>
      )}
    </div>
  )
}
