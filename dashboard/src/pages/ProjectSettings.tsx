import { useState, useEffect, useCallback } from 'react'
import { Link, useParams, useNavigate, useSearchParams } from 'react-router-dom'
import { ChevronLeft, FolderCog, KeyRound, Lock, Plus, Trash2, UserMinus, UsersRound } from 'lucide-react'
import {
  projectsApi,
  keysApi,
  rolesApi,
  type ProjectMemberInfo,
  type RoleInfo,
  type SdkKeyInfo,
  type NewKeyResponse,
  environmentsApi,
} from '../api'
import type { Project } from '../types'
import { useProject } from '../context/ProjectContext'
import { useEnvironment } from '../context/EnvironmentContext'
import { useAuth } from '../context/AuthContext'
import { can, P } from '../permissions'
import { ProjectAccess, ProjectGroups } from '../components/ProjectGroups'
import {
  Button,
  CredentialKinds,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  Notice,
  PageHeader,
  Pagination,
  SecretReveal,
  SectionCard,
  TabPanel,
  Table,
  Tabs,
  Td,
  Th,
  buttonClass,
  codeClass,
  inputClass,
  pageOf,
  selectClass,
  useConfirm,
  useToast,
  Timestamp,
} from '../components/ui'

type Section = 'members' | 'keys' | 'settings'

const PAGE_SIZE = 50

/** The project fields these panels need (the context's project or a summary). */
type ProjectInfo = Pick<Project, 'id' | 'name' | 'slug'>

/** An environment, as far as choosing one for a key goes. */
interface EnvOption {
  id: string
  name: string
}

function messageOf(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

// ---------------------------------------------------------------------------
// SDK keys
// ---------------------------------------------------------------------------

/**
 * The environments of `projectId`, for the key environment picker. The
 * active project's come from the context; another project's (an
 * administrator at /projects/:id) are read from the server, so a key is
 * never offered for an environment of a different project.
 */
function useProjectEnvironments(projectId: string): { environments: EnvOption[] | null; error: string } {
  const { activeProject } = useProject()
  const ctx = useEnvironment()
  const isActive = activeProject?.id === projectId
  const [own, setOwn] = useState<EnvOption[] | null>(null)
  const [error, setError] = useState('')

  useEffect(() => {
    if (isActive) return
    let cancelled = false
    setOwn(null)
    setError('')
    environmentsApi
      .list(projectId)
      .then(envs => {
        if (!cancelled) setOwn(envs)
      })
      .catch(err => {
        if (!cancelled) setError(messageOf(err))
      })
    return () => {
      cancelled = true
    }
  }, [projectId, isActive])

  if (isActive) return { environments: ctx.loading ? null : ctx.environments, error: ctx.error ?? '' }
  return { environments: own, error }
}

function SdkKeysPanel({ projectId, projectName }: { projectId: string; projectName: string }) {
  const confirm = useConfirm()
  const toast = useToast()
  const { environments, error: envError } = useProjectEnvironments(projectId)
  const [keys, setKeys] = useState<SdkKeyInfo[] | null>(null)
  const [loadError, setLoadError] = useState('')
  const [offset, setOffset] = useState(0)
  const [showCreate, setShowCreate] = useState(false)
  const [newKeyName, setNewKeyName] = useState('')
  const [newKeyEnvId, setNewKeyEnvId] = useState('')
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState('')
  const [revealedKey, setRevealedKey] = useState<NewKeyResponse | null>(null)
  const [revoking, setRevoking] = useState<number | null>(null)

  const load = useCallback(async () => {
    setLoadError('')
    try {
      setKeys(await keysApi.list(projectId))
    } catch (err) {
      setLoadError(`The SDK keys could not be loaded. ${messageOf(err)}`)
    }
  }, [projectId])

  useEffect(() => { void load() }, [load])

  // Default to the first environment of this project (and re-pick if the
  // chosen one is not in the list).
  useEffect(() => {
    if (!environments || environments.length === 0) return
    if (!environments.some(e => e.id === newKeyEnvId)) setNewKeyEnvId(environments[0].id)
  }, [environments, newKeyEnvId])

  async function handleCreate(e: React.FormEvent) {
    e.preventDefault()
    if (!newKeyName.trim() || !newKeyEnvId) return
    setCreating(true)
    setCreateError('')
    try {
      const created = await keysApi.create(projectId, newKeyName.trim(), newKeyEnvId)
      setRevealedKey(created)
      setNewKeyName('')
      setShowCreate(false)
      await load()
    } catch (err) {
      setCreateError(`The SDK key was not created. ${messageOf(err)}`)
    } finally {
      setCreating(false)
    }
  }

  async function handleRevoke(k: SdkKeyInfo) {
    const ok = await confirm({
      title: `Revoke SDK key "${k.name}"?`,
      message: `Applications using it in ${k.environment_name} stop receiving flag values immediately. This cannot be undone.`,
      confirmLabel: 'Revoke SDK key',
      tone: 'danger',
    })
    if (!ok) return
    setRevoking(k.id)
    try {
      await keysApi.revoke(projectId, k.id)
      toast.success(`SDK key "${k.name}" revoked.`)
      await load()
    } catch (err) {
      toast.error(`The SDK key was not revoked. ${messageOf(err)}`)
    } finally {
      setRevoking(null)
    }
  }

  const list = keys ?? []
  const page = pageOf(list, offset, PAGE_SIZE)
  const noEnvironments = environments !== null && environments.length === 0
  const closeCreate = () => { setShowCreate(false); setNewKeyName(''); setCreateError('') }

  return (
    <div className="space-y-6">
      <CredentialKinds highlight="sdk" />

      <Dialog
        open={showCreate}
        onClose={closeCreate}
        dismissible={!creating}
        title="New SDK key"
        description={`The key reads flag values from one environment of ${projectName}. It is shown once.`}
        footer={
          <>
            <Button onClick={closeCreate} disabled={creating}>Cancel</Button>
            <Button type="submit" form="new-sdk-key-form" variant="primary" loading={creating} disabled={!newKeyName.trim() || !newKeyEnvId}>
              Create SDK key
            </Button>
          </>
        }
      >
        <form id="new-sdk-key-form" onSubmit={e => void handleCreate(e)} className="space-y-4">
          {createError && <ErrorBanner message={createError} />}
          <Field label="Key name" hint="For example: iOS app, production">
            {props => (
              <input {...props} data-autofocus type="text" value={newKeyName} onChange={e => setNewKeyName(e.target.value)} className={inputClass} />
            )}
          </Field>
          <Field label="Environment">
            {props => (
              <select {...props} value={newKeyEnvId} onChange={e => setNewKeyEnvId(e.target.value)} disabled={!environments} className={selectClass}>
                {(environments ?? []).map(env => (
                  <option key={env.id} value={env.id}>{env.name}</option>
                ))}
              </select>
            )}
          </Field>
        </form>
      </Dialog>

      {revealedKey && (
        <SecretReveal
          title={`SDK key "${revealedKey.name}" created for ${revealedKey.environment_name}`}
          value={revealedKey.key}
          kind="SDK key"
          onDismiss={() => setRevealedKey(null)}
        />
      )}

      <SectionCard
        icon={KeyRound}
        title="SDK keys"
        description={`Each key belongs to one environment of ${projectName}. Applications use it to read flag values.`}
        bodyClassName=""
        actions={
          <Button variant="primary" size="sm" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setShowCreate(true)} disabled={noEnvironments}>
            New SDK key
          </Button>
        }
      >
        {envError && <ErrorBanner className="m-5" message={envError} />}
        {noEnvironments && !envError && (
          <Notice className="m-5" tone="info">This project has no environments yet. Add one before creating an SDK key.</Notice>
        )}

        {loadError ? (
          <ErrorBanner className="m-5" message={loadError} onRetry={() => void load()} />
        ) : keys === null ? (
          <Loading label="Loading SDK keys…" />
        ) : list.length === 0 ? (
          <EmptyState
            icon={KeyRound}
            title="No SDK keys yet"
            description="Create a key for an environment, then give it to your application's SDK so it can read flag values."
          />
        ) : (
          <>
            <Table
              caption={`SDK keys of ${projectName}`}
              head={
                <>
                  <Th>Name</Th>
                  <Th>Environment</Th>
                  <Th>Key starts with</Th>
                  <Th>Created</Th>
                  <Th srOnly>Actions</Th>
                </>
              }
            >
              {page.map(k => {
                const last = list.length <= 1
                return (
                  <tr key={k.id}>
                    <Td className="font-medium text-gray-900">{k.name}</Td>
                    <Td>{k.environment_name}</Td>
                    <Td><code className={codeClass}>{k.prefix.endsWith('…') ? k.prefix : `${k.prefix}…`}</code></Td>
                    <Td className="whitespace-nowrap text-gray-600"><Timestamp value={k.created_at} format="date" /></Td>
                    <Td className="text-right">
                      <IconButton
                        label={`Revoke SDK key ${k.name}`}
                        icon={<Trash2 />}
                        tone="danger"
                        onClick={() => void handleRevoke(k)}
                        disabled={revoking === k.id || last}
                        {...(last ? { title: 'The last SDK key cannot be revoked: create another one first.' } : {})}
                      />
                    </Td>
                  </tr>
                )
              })}
            </Table>
            <Pagination offset={offset} pageSize={PAGE_SIZE} count={page.length} total={list.length} onChange={setOffset} noun="SDK keys" />
          </>
        )}
      </SectionCard>
    </div>
  )
}

// ---------------------------------------------------------------------------
// Members
// ---------------------------------------------------------------------------

function MembersPanel({ projectId, projectName, canManage }: { projectId: string; projectName: string; canManage: boolean }) {
  const confirm = useConfirm()
  const toast = useToast()
  const [members, setMembers] = useState<ProjectMemberInfo[] | null>(null)
  const [candidates, setCandidates] = useState<{ id: number; name: string; email: string }[]>([])
  const [roles, setRoles] = useState<RoleInfo[]>([])
  const [loadError, setLoadError] = useState('')
  const [actionError, setActionError] = useState('')
  const [offset, setOffset] = useState(0)
  const [showAddForm, setShowAddForm] = useState(false)
  const [addUserId, setAddUserId] = useState<number | ''>('')
  const [addRole, setAddRole] = useState<number | ''>('')
  const [adding, setAdding] = useState(false)
  const [addError, setAddError] = useState('')
  const [updatingId, setUpdatingId] = useState<number | null>(null)
  const [removingId, setRemovingId] = useState<number | null>(null)

  const load = useCallback(async () => {
    setLoadError('')
    try {
      const [m, u, r] = await Promise.all([
        projectsApi.listMembers(projectId),
        // Project admins cannot list workspace users: candidates only.
        canManage ? projectsApi.memberCandidates(projectId).catch(() => []) : Promise.resolve([]),
        rolesApi.list(),
      ])
      setMembers(m)
      setCandidates(u)
      setRoles(r)
      setAddRole(prev => prev === '' ? (r.find(x => x.key === 'viewer')?.id ?? '') : prev)
    } catch (err) {
      setLoadError(`The members could not be loaded. ${messageOf(err)}`)
    }
  }, [projectId, canManage])

  useEffect(() => { void load() }, [load])

  const list = members ?? []
  const memberIds = new Set(list.map(m => m.user_id))
  const availableUsers = candidates.filter(u => !memberIds.has(u.id))
  const page = pageOf(list, offset, PAGE_SIZE)

  async function handleAdd(e: React.FormEvent) {
    e.preventDefault()
    if (addUserId === '' || addRole === '') return
    setAdding(true)
    setAddError('')
    try {
      await projectsApi.addMember(projectId, addUserId, addRole)
      const name = availableUsers.find(u => u.id === addUserId)?.name ?? 'The person'
      setShowAddForm(false)
      setAddUserId('')
      toast.success(`${name} added to ${projectName}.`)
      await load()
    } catch (err) {
      setAddError(messageOf(err))
    } finally {
      setAdding(false)
    }
  }

  async function handleRoleChange(m: ProjectMemberInfo, roleId: number) {
    setUpdatingId(m.user_id)
    setActionError('')
    try {
      await projectsApi.updateMemberRole(projectId, m.user_id, roleId)
      await load()
    } catch (err) {
      setActionError(messageOf(err))
    } finally {
      setUpdatingId(null)
    }
  }

  async function handleRemove(m: ProjectMemberInfo) {
    const ok = await confirm({
      title: `Remove ${m.name} from ${projectName}?`,
      message: 'They lose the access this membership gives. Access through a group is not affected.',
      confirmLabel: 'Remove member',
      tone: 'danger',
    })
    if (!ok) return
    setRemovingId(m.user_id)
    setActionError('')
    try {
      await projectsApi.removeMember(projectId, m.user_id)
      toast.success(`${m.name} removed from the project.`)
      await load()
    } catch (err) {
      setActionError(messageOf(err))
    } finally {
      setRemovingId(null)
    }
  }

  function closeAdd() {
    setShowAddForm(false)
    setAddUserId('')
    setAddError('')
  }

  const roleOptions = roles.map(r => (
    <option key={r.id} value={r.id}>{r.name}{r.builtin ? '' : ' (custom)'}</option>
  ))

  return (
    <div className="space-y-6">
      <SectionCard
        icon={UsersRound}
        title="People"
        description={
          canManage
            ? 'You can give or take away only roles whose permissions you have yourself, and you cannot change your own membership.'
            : 'People with a direct role in this project.'
        }
        bodyClassName=""
        actions={
          canManage && (
            <Button
              variant="primary"
              size="sm"
              icon={<Plus className="h-4 w-4" aria-hidden="true" />}
              onClick={() => setShowAddForm(true)}
              disabled={availableUsers.length === 0}
              {...(availableUsers.length === 0 ? { title: 'Everyone you can add is already a member.' } : {})}
            >
              Add member
            </Button>
          )
        }
      >
        {actionError && <ErrorBanner className="m-5" message={actionError} />}

        <Dialog
          open={canManage && showAddForm}
          onClose={closeAdd}
          dismissible={!adding}
          title="Add member"
          description={`Gives a person a direct role in ${projectName}.`}
          footer={
            <>
              <Button onClick={closeAdd} disabled={adding}>Cancel</Button>
              <Button type="submit" form="add-member-form" variant="primary" loading={adding} disabled={addUserId === '' || addRole === ''}>Add member</Button>
            </>
          }
        >
          <form id="add-member-form" onSubmit={e => void handleAdd(e)} className="space-y-4">
            {addError && <ErrorBanner message={addError} />}
            <Field label="Person">
              {props => (
                <select {...props} value={addUserId} onChange={e => setAddUserId(e.target.value === '' ? '' : Number(e.target.value))} className={selectClass}>
                  <option value="">Choose a person…</option>
                  {availableUsers.map(u => (
                    <option key={u.id} value={u.id}>{u.name} ({u.email})</option>
                  ))}
                </select>
              )}
            </Field>
            <Field label="Role">
              {props => (
                <select {...props} value={addRole} onChange={e => setAddRole(Number(e.target.value))} className={selectClass}>
                  {roleOptions}
                </select>
              )}
            </Field>
          </form>
        </Dialog>

        {loadError ? (
          <ErrorBanner className="m-5" message={loadError} onRetry={() => void load()} />
        ) : members === null ? (
          <Loading label="Loading members…" />
        ) : list.length === 0 ? (
          <EmptyState
            icon={UsersRound}
            title="No one has a direct role here yet"
            description={canManage ? 'Add a member, or give a group a role below.' : 'People may still have access through a group.'}
          />
        ) : (
          <>
            <Table
              caption={`Members of ${projectName}`}
              head={
                <>
                  <Th>Name</Th>
                  <Th>Role</Th>
                  {canManage && <Th srOnly>Actions</Th>}
                </>
              }
            >
              {page.map(m => (
                <tr key={m.user_id}>
                  <Td>
                    <p className="font-medium text-gray-900">{m.name}</p>
                    <p className="text-xs text-gray-600">{m.email}</p>
                  </Td>
                  <Td>
                    {canManage ? (
                      <select
                        aria-label={`Role of ${m.name}`}
                        value={m.role_id}
                        onChange={e => void handleRoleChange(m, Number(e.target.value))}
                        disabled={updatingId === m.user_id}
                        className={`${selectClass} w-auto min-w-[10rem]`}
                      >
                        {roleOptions}
                      </select>
                    ) : (
                      m.role_name
                    )}
                  </Td>
                  {canManage && (
                    <Td className="text-right">
                      <IconButton
                        label={`Remove ${m.name} from the project`}
                        icon={<UserMinus />}
                        tone="danger"
                        onClick={() => void handleRemove(m)}
                        disabled={removingId === m.user_id}
                      />
                    </Td>
                  )}
                </tr>
              ))}
            </Table>
            <Pagination offset={offset} pageSize={PAGE_SIZE} count={page.length} total={list.length} onChange={setOffset} noun="members" />
          </>
        )}
      </SectionCard>

      <ProjectGroups projectId={projectId} roles={roles} canManage={canManage} />
      <ProjectAccess projectId={projectId} />
    </div>
  )
}

// ---------------------------------------------------------------------------
// General (rename, delete)
// ---------------------------------------------------------------------------

function GeneralPanel({ project, onRenamed, onDeleted }: {
  project: ProjectInfo
  onRenamed: (name: string) => void
  onDeleted: () => void
}) {
  const confirm = useConfirm()
  const toast = useToast()
  const [name, setName] = useState(project.name)
  const [renaming, setRenaming] = useState(false)
  const [renameError, setRenameError] = useState('')
  const [deleting, setDeleting] = useState(false)

  useEffect(() => setName(project.name), [project.name])

  async function handleRename(e: React.FormEvent) {
    e.preventDefault()
    if (!name.trim() || name.trim() === project.name) return
    setRenaming(true)
    setRenameError('')
    try {
      const updated = await projectsApi.rename(project.id, name.trim())
      toast.success('Project renamed.')
      onRenamed(updated.name)
    } catch (err) {
      setRenameError(messageOf(err))
    } finally {
      setRenaming(false)
    }
  }

  async function handleDelete() {
    const ok = await confirm({
      title: `Delete project "${project.name}"?`,
      message: 'This permanently removes its environments, flags, impressions and SDK keys. It cannot be undone.',
      confirmLabel: 'Delete project',
      tone: 'danger',
    })
    if (!ok) return
    setDeleting(true)
    try {
      await projectsApi.delete(project.id)
      toast.success(`Project "${project.name}" deleted.`)
      onDeleted()
    } catch (err) {
      toast.error(`The project was not deleted. ${messageOf(err)}`)
      setDeleting(false)
    }
  }

  return (
    <div className="space-y-6">
      <SectionCard icon={FolderCog} title="Project name">
        <form onSubmit={e => void handleRename(e)} className="space-y-3">
          <Field label="Name" hint={<>Identifier: <code className={codeClass}>{project.slug}</code> (it does not change when you rename the project)</>} error={renameError || undefined}>
            {props => (
              <input {...props} type="text" value={name} onChange={e => setName(e.target.value)} className={`${inputClass} max-w-md`} />
            )}
          </Field>
          <Button type="submit" variant="primary" loading={renaming} disabled={!name.trim() || name.trim() === project.name}>
            Rename
          </Button>
        </form>
      </SectionCard>

      <SectionCard
        icon={Trash2}
        title="Delete project"
        description="Permanently removes all environments, flags, impressions and SDK keys of this project. This cannot be undone."
      >
        <Button variant="danger" loading={deleting} icon={<Trash2 className="h-4 w-4" aria-hidden="true" />} onClick={() => void handleDelete()}>
          Delete project
        </Button>
      </SectionCard>
    </div>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

const SECTION_PERMISSION: Record<Section, string> = {
  members: P.membersManage,
  keys: P.sdkKeyManage,
  settings: P.projectManage,
}

const SECTION_TITLE: Record<Section, string> = {
  members: 'Members',
  keys: 'SDK keys',
  settings: 'General',
}

const TAB_ORDER: Section[] = ['members', 'keys', 'settings']

function NoAccess() {
  return (
    <EmptyState
      icon={Lock}
      title="You do not have access to this page"
      description="Your role in this project does not include it. Ask a project or workspace administrator."
    />
  )
}

/**
 * `/members`, `/sdk-keys`, `/project-settings`: one section of the ACTIVE
 * project. Without `section` (`/projects/:projectId`): the administrators'
 * tabbed view of any project.
 */
export default function ProjectSettings({ section }: { readonly section?: Section } = {}) {
  if (section) return <ActiveProjectSection section={section} />
  return <ProjectAdminView />
}

function ActiveProjectSection({ section }: { section: Section }) {
  const navigate = useNavigate()
  const { session } = useAuth()
  const { activeProject, reload } = useProject()
  if (!activeProject) return <Loading />
  const role = session?.user.role
  const allowed = can(role, activeProject, SECTION_PERMISSION[section])

  const descriptions: Record<Section, string> = {
    members: `People and groups with a role in ${activeProject.name}, and everyone's effective access.`,
    keys: `Keys your applications use to read flag values from ${activeProject.name}.`,
    settings: `Rename or delete ${activeProject.name}.`,
  }

  return (
    <div>
      <PageHeader title={SECTION_TITLE[section]} description={descriptions[section]} />
      {!allowed ? (
        <NoAccess />
      ) : section === 'members' ? (
        <MembersPanel projectId={activeProject.id} projectName={activeProject.name} canManage={allowed} />
      ) : section === 'keys' ? (
        <SdkKeysPanel projectId={activeProject.id} projectName={activeProject.name} />
      ) : (
        <GeneralPanel
          project={activeProject}
          onRenamed={() => void reload()}
          onDeleted={() => {
            void reload()
            navigate('/')
          }}
        />
      )}
    </div>
  )
}

function ProjectAdminView() {
  const { projectId = '' } = useParams<{ projectId: string }>()
  const navigate = useNavigate()
  const { session } = useAuth()
  const { projects, loading: projectsLoading, reload: reloadContext } = useProject()
  const [searchParams, setSearchParams] = useSearchParams()
  const fromContext = projects.find(p => p.id === projectId) ?? null
  // Only when the project is not in the context list (should be rare).
  const [fetched, setFetched] = useState<ProjectInfo | null>(null)
  const [fetchState, setFetchState] = useState<'idle' | 'loading' | 'done' | 'failed'>('idle')

  useEffect(() => {
    if (projectsLoading || fromContext || !projectId) return
    let cancelled = false
    setFetchState('loading')
    projectsApi
      .list()
      .then(list => {
        if (cancelled) return
        setFetched(list.find(p => p.id === projectId) ?? null)
        setFetchState('done')
      })
      .catch(() => {
        if (!cancelled) setFetchState('failed')
      })
    return () => {
      cancelled = true
    }
  }, [projectsLoading, fromContext, projectId])

  const project: (ProjectInfo & { permissions?: string[] }) | null = fromContext ?? fetched
  const role = session?.user.role
  const tabs = TAB_ORDER.filter(t => project && can(role, project as Project, SECTION_PERMISSION[t]))
  const requested = searchParams.get('tab') as Section | null
  const [chosen, setChosen] = useState<Section | null>(requested)
  const tab: Section | undefined = chosen && tabs.includes(chosen) ? chosen : tabs[0]

  function selectTab(t: Section) {
    setChosen(t)
    const next = new URLSearchParams(searchParams)
    next.set('tab', t)
    setSearchParams(next, { replace: true })
  }

  const back = (
    <Link to="/projects" className={`${buttonClass('link')} mb-3`}>
      <ChevronLeft className="h-4 w-4" aria-hidden="true" /> Projects
    </Link>
  )

  if (!project) {
    if (projectsLoading || fetchState === 'loading' || fetchState === 'idle') return <Loading label="Loading project…" />
    return (
      <div>
        {back}
        <PageHeader title="Project not found" />
        {fetchState === 'failed' ? (
          <ErrorBanner message="The project could not be loaded." onRetry={() => void reloadContext()} />
        ) : (
          <EmptyState
            title="This project does not exist or you cannot see it"
            description="It may have been deleted."
            action={<Link to="/projects" className={buttonClass('secondary')}>Back to projects</Link>}
          />
        )}
      </div>
    )
  }

  return (
    <div>
      {back}
      <PageHeader
        title={project.name}
        description="Members, SDK keys and general settings of this project."
        meta={<>Identifier <code className={codeClass}>{project.slug}</code></>}
      />
      {!tab ? (
        <NoAccess />
      ) : (
        <>
          <Tabs
            label="Project settings"
            idPrefix="project-settings"
            value={tab}
            onChange={selectTab}
            tabs={tabs.map(t => ({ id: t, label: SECTION_TITLE[t] }))}
          />
          <TabPanel idPrefix="project-settings" value={tab}>
            {tab === 'members' && (
              <MembersPanel projectId={project.id} projectName={project.name} canManage={can(role, project as Project, P.membersManage)} />
            )}
            {tab === 'keys' && <SdkKeysPanel projectId={project.id} projectName={project.name} />}
            {tab === 'settings' && (
              <GeneralPanel
                project={project}
                onRenamed={name => {
                  if (!fromContext) setFetched(p => (p ? { ...p, name } : p))
                  void reloadContext()
                }}
                onDeleted={() => {
                  void reloadContext()
                  navigate('/projects')
                }}
              />
            )}
          </TabPanel>
        </>
      )}
    </div>
  )
}
