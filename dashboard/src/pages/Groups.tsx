import { useCallback, useEffect, useId, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { ChevronDown, ChevronRight, Plus, Search, Trash2, UserMinus, UserPlus, UsersRound } from 'lucide-react'
import { groupsApi, userApi, type ApiUser, type GroupDetail, type GroupMember, type GroupSummary } from '../api'
import { useConfirmed } from '../components/Reauth'
import { MembershipSource, memberSource, useDebounced } from '../components/accessLabels'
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
  codeClass,
  inputClass,
  pageOf,
  useConfirm,
  useToast,
} from '../components/ui'

// Kept for existing imports; the wording lives in components/accessLabels.
export { memberSource }

const PAGE = 50
const MAX_GROUPS = 500

function errorText(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

/** Search-as-you-type for a person to add (never loads every user). */
function AddMember({ groupName, memberIds, onAdd }: {
  readonly groupName: string
  readonly memberIds: ReadonlySet<number>
  readonly onAdd: (user: ApiUser) => Promise<void>
}) {
  const [text, setText] = useState('')
  const q = useDebounced(text)
  const [results, setResults] = useState<ApiUser[] | null>(null)
  const [error, setError] = useState('')
  const inputId = useId()
  const listId = useId()
  const seq = useRef(0)

  useEffect(() => {
    if (!q) {
      setResults(null)
      return
    }
    const id = ++seq.current
    setError('')
    userApi
      .page({ q, limit: 20, offset: 0 })
      .then(p => {
        if (id === seq.current) setResults(p.items.filter(u => !u.disabled_at))
      })
      .catch(err => {
        if (id === seq.current) setError(errorText(err))
      })
  }, [q])

  return (
    <div className="mt-4 max-w-xl">
      <label htmlFor={inputId} className="block text-sm font-medium text-gray-800">Add a person to {groupName}</label>
      <div className="relative mt-1.5">
        <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-gray-500" aria-hidden="true" />
        <input
          id={inputId}
          type="search"
          value={text}
          onChange={e => setText(e.target.value)}
          placeholder="Type a name or email"
          aria-controls={listId}
          className={`${inputClass} pl-9`}
        />
      </div>
      <div id={listId} aria-live="polite">
        <ErrorBanner message={error} className="mt-2" />
        {results !== null && (
          results.length === 0 ? (
            <p className="mt-2 text-sm text-gray-600">No active account matches "{q}".</p>
          ) : (
            <ul aria-label="Matching people" className="mt-2 divide-y divide-gray-100 rounded-lg border border-gray-200">
              {results.map(u => {
                const already = memberIds.has(u.id)
                return (
                  <li key={u.id} className="flex items-center gap-3 px-3 py-2 text-sm">
                    <span className="min-w-0 flex-1">
                      <span className="font-medium text-gray-900">{u.name}</span>{' '}
                      <span className="text-gray-600">{u.email}</span>
                    </span>
                    {already ? (
                      <span className="text-xs text-gray-600">Already added</span>
                    ) : (
                      <Button
                        size="sm"
                        icon={<UserPlus className="h-3.5 w-3.5" />}
                        aria-label={`Add ${u.name} to ${groupName}`}
                        onClick={() => {
                          void onAdd(u).then(() => setText(''))
                        }}
                      >
                        Add
                      </Button>
                    )}
                  </li>
                )
              })}
            </ul>
          )
        )}
      </div>
    </div>
  )
}

function GroupPanel({ id, onChanged }: { readonly id: number; readonly onChanged: () => Promise<void> }) {
  const [group, setGroup] = useState<GroupDetail | null>(null)
  const [error, setError] = useState('')
  const [search, setSearch] = useState('')
  const q = useDebounced(search)
  // The page belongs to one search: a new search starts at the first page.
  const [pos, setPos] = useState({ q: '', offset: 0 })
  const offset = pos.q === q ? pos.offset : 0
  const setOffset = (o: number) => setPos({ q, offset: o })
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing group membership', err => toast.error(errorText(err)))
  const searchId = useId()
  const seq = useRef(0)

  const load = useCallback(async () => {
    const n = ++seq.current
    try {
      const g = await groupsApi.get(id, { q, limit: PAGE, offset })
      if (n === seq.current) {
        setGroup(g)
        setError('')
      }
    } catch (err) {
      if (n === seq.current) setError(err instanceof Error ? err.message : 'Could not load the group.')
    }
  }, [id, q, offset])

  useEffect(() => {
    void load()
  }, [load])

  async function act(action: () => Promise<unknown>, done: string) {
    try {
      await run(async () => {
        await action()
        toast.success(done)
        await load()
        await onChanged()
      })
    } catch (err) {
      toast.error(errorText(err))
    }
  }

  if (!group) return error ? <ErrorBanner message={error} onRetry={() => void load()} className="mt-4" /> : <Loading label="Loading the group…" />

  // A server with member paging reports `member_count` and returns one page;
  // an older one returns everyone, so filter and page here.
  const serverPaged = group.member_count !== undefined
  const needle = q.toLowerCase()
  const filtered = serverPaged
    ? group.members
    : group.members.filter(m => !needle || m.name.toLowerCase().includes(needle) || m.email.toLowerCase().includes(needle))
  const shown = serverPaged ? group.members : pageOf(filtered, offset, PAGE)
  const total = serverPaged ? group.member_count ?? group.members.length : filtered.length
  const manualIds = new Set(group.members.filter(m => m.source === 'manual').map(m => m.user_id))

  async function remove(m: GroupMember) {
    const fromProvider = m.source === 'provider'
    const ok = await confirm({
      title: `Remove ${m.name} from ${group!.name}?`,
      message: fromProvider
        ? `This removes the membership from ${m.provider ?? 'the identity provider'} now. The provider can add them again at their next sign-in.`
        : 'They lose the project access this group gives them.',
      confirmLabel: 'Remove from group',
      tone: 'danger',
    })
    if (!ok) return
    await act(() => groupsApi.removeMember(group!.id, m.user_id, m.provider_id), `${m.name} was removed from ${group!.name}.`)
  }

  return (
    <div className="space-y-6 border-t border-gray-200 px-5 py-5">
      {prompt}
      <ErrorBanner message={error} onRetry={() => void load()} />

      <section aria-label="Members">
        <div className="mb-3 flex flex-col gap-2 sm:flex-row sm:items-end sm:justify-between">
          <h3 className="text-sm font-semibold text-gray-900">Members</h3>
          <div className="w-full sm:max-w-xs">
            <label htmlFor={searchId} className="sr-only">Search members of {group.name}</label>
            <input
              id={searchId}
              type="search"
              value={search}
              onChange={e => setSearch(e.target.value)}
              placeholder="Search members"
              className={inputClass}
            />
          </div>
        </div>
        {shown.length === 0 ? (
          <p className="text-sm text-gray-600">
            {q ? `No member matches "${q}".` : 'Nobody is in this group yet. Add people below, or map a group from your identity provider under Single sign-on.'}
          </p>
        ) : (
          <div className="rounded-lg border border-gray-200">
            <Table
              caption={`Members of ${group.name}`}
              head={
                <>
                  <Th>Person</Th>
                  <Th>Membership</Th>
                  <Th srOnly>Actions</Th>
                </>
              }
            >
              {shown.map(m => (
                <tr key={`${m.user_id}-${m.provider_id ?? 'manual'}`}>
                  <Td className="min-w-[14rem]">
                    <span className="font-medium text-gray-900">{m.name}</span>
                    {m.disabled && <span className="ml-2"><Badge tone="warning">Disabled</Badge></span>}
                    <span className="block text-xs text-gray-600">{m.email}</span>
                  </Td>
                  <Td><MembershipSource m={m} /></Td>
                  <Td className="text-right">
                    <IconButton
                      label={`Remove ${m.name}${m.source === 'provider' ? ` (from ${m.provider ?? 'the identity provider'})` : ''}`}
                      icon={<UserMinus />}
                      tone="danger"
                      onClick={() => void remove(m)}
                    />
                  </Td>
                </tr>
              ))}
            </Table>
            <Pagination offset={offset} pageSize={PAGE} count={shown.length} total={total} onChange={setOffset} noun="members" />
          </div>
        )}
        <AddMember
          groupName={group.name}
          memberIds={manualIds}
          onAdd={u => act(() => groupsApi.addMember(group.id, u.id), `${u.name} was added to ${group.name}.`)}
        />
      </section>

      <section aria-label="Project roles">
        <h3 className="mb-2 text-sm font-semibold text-gray-900">Project roles</h3>
        {group.grants.length === 0 ? (
          <p className="text-sm text-gray-600">This group has no role in any project yet.</p>
        ) : (
          <ul className="space-y-1 text-sm">
            {group.grants.map(g => (
              <li key={g.project_id}>
                <span className="font-medium text-gray-900">{g.project_name}</span>: <span className="text-gray-700">{g.role_name}</span>
              </li>
            ))}
          </ul>
        )}
        <p className="mt-1 text-xs text-gray-600">Give or change a group's role on the project's Members page.</p>
      </section>

      <section aria-label="Filled from sign-in">
        <h3 className="mb-2 text-sm font-semibold text-gray-900">Filled from sign-in</h3>
        {group.mapping_rules.length === 0 ? (
          <p className="text-sm text-gray-600">No identity provider adds people to this group.</p>
        ) : (
          <ul className="space-y-1 text-sm text-gray-800">
            {group.mapping_rules.map(m => (
              <li key={m.id}>
                {m.provider_name}: people whose {m.claim === 'roles' ? 'roles' : 'groups'} include <code className={codeClass}>{m.value}</code>
              </li>
            ))}
          </ul>
        )}
        <p className="mt-1 text-xs text-gray-600">
          Set this up under <Link to="/sso" className="font-medium text-brand-700 underline underline-offset-2">Single sign-on</Link>.
        </p>
      </section>
    </div>
  )
}

function NewGroupDialog({ onClose, onCreate }: {
  readonly onClose: () => void
  readonly onCreate: (input: { name: string; description: string }) => Promise<void>
}) {
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [busy, setBusy] = useState(false)
  const formId = useId()
  return (
    <Dialog
      open
      onClose={onClose}
      title="New group"
      description="Everyone in a group gets the group's role in the projects you choose."
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" type="submit" form={formId} disabled={!name.trim()} loading={busy}>Create group</Button>
        </>
      }
    >
      <form
        id={formId}
        className="space-y-4"
        onSubmit={e => {
          e.preventDefault()
          if (!name.trim()) return
          setBusy(true)
          void onCreate({ name, description }).finally(() => setBusy(false))
        }}
      >
        <Field label="Name">
          {p => <input {...p} maxLength={64} value={name} onChange={e => setName(e.target.value)} className={inputClass} data-autofocus />}
        </Field>
        <Field label="Description" optional hint="What the group is for, so others know when to use it.">
          {p => <input {...p} maxLength={500} value={description} onChange={e => setDescription(e.target.value)} className={inputClass} />}
        </Field>
      </form>
    </Dialog>
  )
}

/** Workspace → Groups (workspace administrators). */
export default function Groups() {
  const [groups, setGroups] = useState<GroupSummary[] | null>(null)
  const [error, setError] = useState('')
  const [creating, setCreating] = useState(false)
  const [open, setOpen] = useState<number | null>(null)
  const [offset, setOffset] = useState(0)
  const confirm = useConfirm()
  const toast = useToast()
  const { run, prompt } = useConfirmed(undefined, 'Changing groups', err => toast.error(errorText(err)))

  const load = useCallback(async () => {
    try {
      setGroups(await groupsApi.list())
      setError('')
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not load groups.')
    }
  }, [])

  useEffect(() => {
    void load()
  }, [load])

  async function act(action: () => Promise<unknown>, done: string): Promise<boolean> {
    try {
      let ok = false
      await run(async () => {
        await action()
        ok = true
        toast.success(done)
        await load()
      })
      return ok
    } catch (err) {
      toast.error(errorText(err))
      return false
    }
  }

  async function remove(g: GroupSummary) {
    const ok = await confirm({
      title: `Delete the group "${g.name}"?`,
      message: 'Everyone in it loses the project access it gave. This cannot be undone.',
      confirmLabel: 'Delete group',
      tone: 'danger',
    })
    if (ok) await act(() => groupsApi.remove(g.id), `Group "${g.name}" deleted.`)
  }

  const full = (groups?.length ?? 0) >= MAX_GROUPS
  const newButton = (
    <Button variant="primary" icon={<Plus className="h-4 w-4" />} onClick={() => setCreating(true)} disabled={full}>
      New group
    </Button>
  )

  return (
    <div className="space-y-6">
      <PageHeader
        icon={UsersRound}
        title="Groups"
        description="A group gives everyone in it a role in the projects you choose. People are added by hand, or by your identity provider when they sign in. Groups never make anyone a workspace administrator."
        actions={newButton}
      />
      {prompt}
      {creating && (
        <NewGroupDialog
          onClose={() => setCreating(false)}
          onCreate={async input => {
            if (await act(() => groupsApi.create(input), `Group "${input.name}" created.`)) setCreating(false)
          }}
        />
      )}
      {full && <p className="text-sm text-gray-600">A workspace can have up to {MAX_GROUPS} groups. Delete one to add another.</p>}
      <ErrorBanner message={error} onRetry={() => void load()} />

      {groups === null ? (
        !error && <Loading label="Loading groups…" />
      ) : groups.length === 0 ? (
        <Card>
          <EmptyState
            icon={UsersRound}
            title="No groups yet"
            description="Create a group for a team, give it a role on a project's Members page, then add people by hand or map them from your identity provider."
            action={newButton}
          />
        </Card>
      ) : (
        <>
          <ul className="space-y-3" aria-label="Groups">
            {pageOf(groups, offset, PAGE).map(g => {
              const expanded = open === g.id
              return (
                <li key={g.id}>
                  <Card>
                    <div className="flex items-start gap-3 px-5 py-4">
                      <button
                        type="button"
                        className="flex min-w-0 flex-1 items-start gap-2 rounded-md text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                        onClick={() => setOpen(expanded ? null : g.id)}
                        aria-expanded={expanded}
                      >
                        {expanded
                          ? <ChevronDown className="mt-0.5 h-4 w-4 shrink-0 text-gray-600" aria-hidden="true" />
                          : <ChevronRight className="mt-0.5 h-4 w-4 shrink-0 text-gray-600" aria-hidden="true" />}
                        <span className="min-w-0">
                          <span className="block font-semibold text-gray-900">{g.name}</span>
                          {g.description && <span className="block text-sm text-gray-600">{g.description}</span>}
                          <span className="mt-1 block text-xs text-gray-600">
                            {g.manual_members} added by hand · {g.external_members} from sign-in · {g.projects} project{g.projects === 1 ? '' : 's'}
                            {g.mappings > 0 && ` · filled from ${g.mappings} sign-in rule${g.mappings === 1 ? '' : 's'}`}
                          </span>
                        </span>
                      </button>
                      <IconButton label={`Delete group ${g.name}`} icon={<Trash2 />} tone="danger" onClick={() => void remove(g)} />
                    </div>
                    {expanded && <GroupPanel id={g.id} onChanged={load} />}
                  </Card>
                </li>
              )
            })}
          </ul>
          {groups.length > PAGE && (
            <Pagination
              offset={offset}
              pageSize={PAGE}
              count={pageOf(groups, offset, PAGE).length}
              total={groups.length}
              onChange={setOffset}
              noun="groups"
            />
          )}
        </>
      )}
    </div>
  )
}
