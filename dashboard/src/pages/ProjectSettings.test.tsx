import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { Route, Routes } from 'react-router-dom'
import ProjectSettings from './ProjectSettings'
import { keysApi, projectsApi, rolesApi } from '../api'
import { renderWithProviders } from '../test/render'
import { P } from '../permissions'

vi.mock('../api', () => ({
  keysApi: { list: vi.fn(), create: vi.fn(), revoke: vi.fn() },
  projectsApi: {
    list: vi.fn(),
    listMembers: vi.fn(),
    memberCandidates: vi.fn(),
    addMember: vi.fn(),
    updateMemberRole: vi.fn(),
    removeMember: vi.fn(),
    rename: vi.fn(),
    delete: vi.fn(),
  },
  rolesApi: { list: vi.fn() },
  // The real client: these tests stub fetch and check the request it sends.
  environmentsApi: {
    list: (id: string) =>
      fetch(`/api/projects/${encodeURIComponent(id)}/environments`, { credentials: 'same-origin' }).then(async r => {
        if (!r.ok) throw new Error(`The environments could not be loaded (the server answered ${r.status}).`)
        return r.json()
      }),
  },
}))

const groupsProps = vi.fn()
vi.mock('../components/ProjectGroups', () => ({
  ProjectGroups: (props: { canManage: boolean }) => {
    groupsProps(props)
    return <p>Group roles</p>
  },
  ProjectAccess: () => <p>Effective access</p>,
}))

const auth = { session: { user: { name: 'Ada', role: 'admin' } } }
vi.mock('../context/AuthContext', () => ({ useAuth: () => auth }))

const ACTIVE = { id: 'p1', name: 'Web shop', slug: 'web-shop', created_at: '2026-01-01', permissions: [] as string[] }
const OTHER = { id: 'p2', name: 'Mobile', slug: 'mobile', created_at: '2026-01-01', permissions: [] as string[] }
vi.mock('../context/ProjectContext', () => ({
  useProject: () => ({ projects: [ACTIVE, OTHER], activeProject: ACTIVE, loading: false, error: null, reload: vi.fn(), setActiveProject: vi.fn() }),
}))

const ACTIVE_ENVS = [{ id: 'e1', name: 'Web production' }]
vi.mock('../context/EnvironmentContext', () => ({
  useEnvironment: () => ({ environments: ACTIVE_ENVS, activeEnv: ACTIVE_ENVS[0], loading: false, error: null, reload: vi.fn() }),
}))

const fetchMock = vi.fn()

function renderAdminView(path: string) {
  return renderWithProviders(
    <Routes>
      <Route path="/projects/:projectId" element={<ProjectSettings />} />
    </Routes>,
    { route: path },
  )
}

beforeEach(() => {
  vi.clearAllMocks()
  auth.session.user.role = 'admin'
  ACTIVE.permissions = []
  vi.stubGlobal('fetch', fetchMock)
  fetchMock.mockResolvedValue(new Response(JSON.stringify([{ id: 'e2', name: 'Mobile staging' }]), { status: 200 }))
  vi.mocked(keysApi.list).mockResolvedValue([
    { id: 7, name: 'Android', prefix: 'sk_live_ab', environment_id: 'e2', environment_name: 'Mobile staging', created_at: '2026-02-01' },
    { id: 8, name: 'iOS', prefix: 'sk_live_cd', environment_id: 'e2', environment_name: 'Mobile staging', created_at: '2026-02-01' },
  ])
  vi.mocked(projectsApi.listMembers).mockResolvedValue([])
  vi.mocked(projectsApi.memberCandidates).mockResolvedValue([])
  vi.mocked(rolesApi.list).mockResolvedValue([])
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('administrators viewing a project (/projects/:id)', () => {
  it('offers only that project\'s environments when creating an SDK key', async () => {
    const user = userEvent.setup()
    vi.mocked(keysApi.create).mockResolvedValue({
      id: 9, name: 'Tablet', key: 'sk_live_secret', prefix: 'sk_live_se', environment_id: 'e2', environment_name: 'Mobile staging', created_at: '2026-02-02',
    })
    renderAdminView('/projects/p2?tab=keys')

    expect(await screen.findByRole('heading', { level: 1, name: 'Mobile' })).toBeInTheDocument()
    expect(screen.getByRole('tab', { name: 'SDK keys' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.getByRole('link', { name: /projects/i })).toHaveAttribute('href', '/projects')
    await screen.findByText('Android')

    await user.click(screen.getByRole('button', { name: 'New SDK key' }))
    const select = screen.getByLabelText('Environment')
    await waitFor(() => expect(within(select).getAllByRole('option').map(o => o.textContent)).toEqual(['Mobile staging']))
    expect(fetchMock).toHaveBeenCalledWith('/api/projects/p2/environments', expect.objectContaining({ credentials: 'same-origin' }))

    await user.type(screen.getByLabelText('Key name'), 'Tablet')
    await user.click(screen.getByRole('button', { name: 'Create SDK key' }))
    expect(keysApi.create).toHaveBeenCalledWith('p2', 'Tablet', 'e2')
    const secret = await screen.findByText('sk_live_secret')
    expect(secret.closest('[aria-live],[role="status"]')).toBeNull()
  })

  it('creates an SDK key in a dialog, like every other create flow, and gives focus back on cancel', async () => {
    const user = userEvent.setup()
    renderAdminView('/projects/p2?tab=keys')
    await screen.findByText('Android')
    const opener = screen.getByRole('button', { name: 'New SDK key' })
    await user.click(opener)
    const dialog = screen.getByRole('dialog', { name: 'New SDK key' })
    expect(dialog).toHaveAttribute('aria-modal', 'true')
    expect(within(dialog).getByLabelText('Key name')).toHaveFocus()
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(opener).toHaveFocus()
    expect(keysApi.create).not.toHaveBeenCalled()
  })

  it('shows why an SDK key could not be created', async () => {
    const user = userEvent.setup()
    vi.mocked(keysApi.create).mockRejectedValue(new Error('Environment not found.'))
    renderAdminView('/projects/p2?tab=keys')
    await screen.findByText('Android')

    await user.click(screen.getByRole('button', { name: 'New SDK key' }))
    await waitFor(() => expect(screen.getByLabelText('Environment')).toHaveValue('e2'))
    await user.type(screen.getByLabelText('Key name'), 'Tablet')
    await user.click(screen.getByRole('button', { name: 'Create SDK key' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('Environment not found.')
  })

  it('revokes a key only after a danger confirmation', async () => {
    const user = userEvent.setup()
    vi.mocked(keysApi.revoke).mockResolvedValue(undefined)
    renderAdminView('/projects/p2?tab=keys')
    await screen.findByText('Android')

    await user.click(screen.getByRole('button', { name: 'Revoke SDK key Android' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Revoke SDK key' }))
    await waitFor(() => expect(keysApi.revoke).toHaveBeenCalledWith('p2', 7))
  })

  it('shows only the tabs the person may use in that project', async () => {
    auth.session.user.role = 'member'
    ACTIVE.permissions = [P.read, P.sdkKeyManage]
    renderWithProviders(
      <Routes>
        <Route path="/projects/:projectId" element={<ProjectSettings />} />
      </Routes>,
      { route: '/projects/p1' },
    )

    expect(await screen.findByRole('tab', { name: 'SDK keys' })).toHaveAttribute('aria-selected', 'true')
    expect(screen.queryByRole('tab', { name: 'Members' })).not.toBeInTheDocument()
    expect(screen.queryByRole('tab', { name: 'General' })).not.toBeInTheDocument()
    // The active project's environments come from the context: no extra request.
    expect(fetchMock).not.toHaveBeenCalled()
  })
})

describe('sections of the active project', () => {
  it('Members passes the real permission to the group roles', async () => {
    auth.session.user.role = 'member'
    ACTIVE.permissions = [P.read, P.membersManage]
    renderWithProviders(<ProjectSettings section="members" />)

    expect(await screen.findByRole('heading', { level: 1, name: 'Members' })).toBeInTheDocument()
    await screen.findByText('Group roles')
    expect(groupsProps).toHaveBeenLastCalledWith(expect.objectContaining({ canManage: true }))
    expect(projectsApi.listMembers).toHaveBeenCalledWith('p1')
  })

  it('refuses a section the person may not use', async () => {
    auth.session.user.role = 'member'
    ACTIVE.permissions = [P.read]
    renderWithProviders(<ProjectSettings section="settings" />)

    expect(screen.getByRole('heading', { level: 1, name: 'General' })).toBeInTheDocument()
    expect(screen.getByText('You do not have access to this page')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Delete project' })).not.toBeInTheDocument()
  })

  it('SDK keys explains the credential kinds and lists the active project\'s keys', async () => {
    renderWithProviders(<ProjectSettings section="keys" />)

    expect(screen.getByRole('heading', { level: 1, name: 'SDK keys' })).toBeInTheDocument()
    expect(screen.getByRole('list', { name: 'Kinds of credentials' })).toBeInTheDocument()
    await screen.findByText('Android')
    expect(keysApi.list).toHaveBeenCalledWith('p1')
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
  })
})
