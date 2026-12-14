import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Groups, { memberSource } from './Groups'
import { ProjectAccess, ProjectGroups } from '../components/ProjectGroups'
import { groupsApi, rolesApi, userApi, type GroupDetail, type GroupMember, type GroupSummary, type RoleInfo } from '../api'
import { renderWithProviders } from '../test/render'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    groupsApi: {
      list: vi.fn(),
      get: vi.fn(),
      create: vi.fn(),
      update: vi.fn(),
      remove: vi.fn(),
      addMember: vi.fn(),
      removeMember: vi.fn(),
      projectGroups: vi.fn(),
      candidates: vi.fn(),
      setGrant: vi.fn(),
      removeGrant: vi.fn(),
      projectAccess: vi.fn(),
      projectAccessPage: vi.fn(),
      userAccess: vi.fn(),
      clearExternal: vi.fn(),
    },
    userApi: { list: vi.fn(), page: vi.fn() },
    rolesApi: { permissions: vi.fn() },
    ssoApi: {
      buttons: vi.fn().mockResolvedValue([]),
      identities: vi.fn().mockResolvedValue([]),
      reauthenticate: vi.fn(),
    },
  }
})

const ENG: GroupSummary = {
  id: 1, name: 'Engineering', description: 'Builds things', manual_members: 2,
  external_members: 5, projects: 1, mappings: 1, updated_at: '',
}
const VIEWER: RoleInfo = { id: 1, key: 'viewer', builtin: true, name: 'Viewer', description: '', permissions: ['project.read'], updated_at: '' }
const EDITOR: RoleInfo = { id: 2, key: 'editor', builtin: true, name: 'Editor', description: '', permissions: ['project.read', 'flag.write'], updated_at: '' }

function member(i: number, extra: Partial<GroupMember> = {}): GroupMember {
  return {
    user_id: i, name: `Person ${i}`, email: `p${i}@acme.test`, disabled: false, source: 'manual',
    provider_id: null, provider: null, expires_at: null, expired: false, added_at: '', ...extra,
  }
}

function detail(members: GroupMember[], memberCount?: number): GroupDetail {
  return {
    ...ENG, members, member_count: memberCount, grants: [
      { group_id: 1, group_name: 'Engineering', project_id: 'p', project_name: 'Web', role: 'editor', role_id: 2, role_name: 'Editor' },
    ],
    mapping_rules: [],
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(groupsApi.list).mockResolvedValue([ENG])
  vi.mocked(userApi.page).mockResolvedValue({ items: [], total: 0, truncated: false })
  vi.mocked(rolesApi.permissions).mockResolvedValue([
    { id: 'project.read', scope: 'project', grantable: true, description: 'View flags, segments and members' },
    { id: 'flag.write', scope: 'project', grantable: true, description: 'Change flags in unprotected environments' },
  ])
})

describe('Groups page', () => {
  it('lists groups with where their members come from, under one page heading', async () => {
    renderWithProviders(<Groups />)
    expect(await screen.findByText('Engineering')).toBeInTheDocument()
    expect(screen.getByText(/2 added by hand · 5 from sign-in · 1 project/)).toBeInTheDocument()
    expect(screen.getByText(/never make anyone a workspace administrator/)).toBeInTheDocument()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    // The page never downloads every user.
    expect(userApi.list).not.toHaveBeenCalled()
  })

  it('guides the first group when there is none', async () => {
    vi.mocked(groupsApi.list).mockResolvedValue([])
    renderWithProviders(<Groups />)
    expect(await screen.findByText('No groups yet')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: /New group/ }).length).toBeGreaterThan(0)
  })

  it('creates a group in a dialog', async () => {
    vi.mocked(groupsApi.create).mockResolvedValue({ ...ENG, id: 2, name: 'Ops' })
    renderWithProviders(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: /New group/ }))
    const dialog = screen.getByRole('dialog', { name: 'New group' })
    await userEvent.type(within(dialog).getByLabelText('Name'), 'Ops')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Create group' }))
    await waitFor(() => expect(groupsApi.create).toHaveBeenCalledWith({ name: 'Ops', description: '' }))
  })

  it('deletes a group only after a danger confirmation', async () => {
    vi.mocked(groupsApi.remove).mockResolvedValue(undefined)
    renderWithProviders(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: 'Delete group Engineering' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(groupsApi.remove).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('button', { name: 'Delete group Engineering' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete group' }))
    await waitFor(() => expect(groupsApi.remove).toHaveBeenCalledWith(1))
  })

  it('explains membership sources in plain words', () => {
    expect(memberSource({ source: 'manual', provider: null, expires_at: null, expired: false }))
      .toBe('Manual: added by an administrator')
    expect(memberSource({ source: 'provider', provider: 'kanidm', expires_at: '2026-12-13T10:00:00Z', expired: false }))
      .toMatch(/^From kanidm: expires /)
    expect(memberSource({ source: 'provider', provider: 'kanidm', expires_at: '2026-12-13T10:00:00Z', expired: true }))
      .toMatch(/expired/)
  })
})

describe('Group members', () => {
  it('pages members on the server and shows provenance', async () => {
    const members = [
      member(1),
      member(2, { source: 'provider', provider: 'kanidm', provider_id: 4, expires_at: '2026-12-20T10:00:00Z' }),
      member(3, { source: 'provider', provider: 'kanidm', provider_id: 4, expires_at: '2026-12-01T10:00:00Z', expired: true }),
    ]
    vi.mocked(groupsApi.get).mockResolvedValue(detail(members, 120))
    renderWithProviders(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: /Engineering/, expanded: false }))
    expect(await screen.findByText('Person 1')).toBeInTheDocument()
    expect(groupsApi.get).toHaveBeenCalledWith(1, { q: '', limit: 50, offset: 0 })
    const table = screen.getByRole('table', { name: 'Members of Engineering' })
    expect(within(table).getByText('Manual')).toBeInTheDocument()
    expect(within(table).getAllByText('From kanidm')).toHaveLength(2)
    expect(within(table).getByText(/Expired: no sign-in since/)).toBeInTheDocument()
    expect(screen.getByText('Showing 1–3 of 120 members')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: /Next/ }))
    await waitFor(() => expect(groupsApi.get).toHaveBeenLastCalledWith(1, { q: '', limit: 50, offset: 50 }))

    await userEvent.type(screen.getByLabelText('Search members of Engineering'), 'ann')
    await waitFor(() => expect(groupsApi.get).toHaveBeenLastCalledWith(1, { q: 'ann', limit: 50, offset: 0 }))
  })

  it('pages members here when an older server returns them all', async () => {
    vi.mocked(groupsApi.get).mockResolvedValue(detail(Array.from({ length: 60 }, (_, i) => member(i + 1))))
    renderWithProviders(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: /Engineering/, expanded: false }))
    expect(await screen.findByText('Showing 1–50 of 60 members')).toBeInTheDocument()
    expect(screen.queryByText('Person 51')).not.toBeInTheDocument()
  })

  it('finds a person to add by searching, never by loading every user', async () => {
    vi.mocked(groupsApi.get).mockResolvedValue(detail([member(1)], 1))
    vi.mocked(userApi.page).mockResolvedValue({
      items: [{ id: 7, name: 'Ann', email: 'ann@acme.test', role: 'viewer', created_at: '' }],
      total: 1,
      truncated: false,
    })
    vi.mocked(groupsApi.addMember).mockResolvedValue(undefined)
    renderWithProviders(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: /Engineering/, expanded: false }))
    await userEvent.type(await screen.findByLabelText('Add a person to Engineering'), 'an')
    await waitFor(() => expect(userApi.page).toHaveBeenCalledWith({ q: 'an', limit: 20, offset: 0 }))
    await userEvent.click(await screen.findByRole('button', { name: 'Add Ann to Engineering' }))
    await waitFor(() => expect(groupsApi.addMember).toHaveBeenCalledWith(1, 7))
    expect(userApi.list).not.toHaveBeenCalled()
  })

  it('asks before removing a member', async () => {
    vi.mocked(groupsApi.get).mockResolvedValue(detail([member(1)], 1))
    vi.mocked(groupsApi.removeMember).mockResolvedValue(undefined)
    renderWithProviders(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: /Engineering/, expanded: false }))
    await userEvent.click(await screen.findByRole('button', { name: 'Remove Person 1' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Remove from group' }))
    await waitFor(() => expect(groupsApi.removeMember).toHaveBeenCalledWith(1, 1, null))
  })
})

describe('Group roles in a project', () => {
  it('shows each group role and the server refusal in plain words', async () => {
    vi.mocked(groupsApi.projectGroups).mockResolvedValue([
      { group_id: 1, group_name: 'Engineering', project_id: 'p', project_name: 'Web', role: 'editor', role_id: 2, role_name: 'Editor' },
    ])
    vi.mocked(groupsApi.candidates).mockResolvedValue([])
    vi.mocked(groupsApi.setGrant).mockRejectedValue(
      new Error('You are in this group, so you cannot change its role. Ask another project admin or a workspace admin.'),
    )
    renderWithProviders(<ProjectGroups projectId="p" roles={[VIEWER, EDITOR]} canManage />)
    const select = await screen.findByLabelText('Role of group Engineering')
    await userEvent.selectOptions(select, '1')
    expect(await screen.findByRole('alert')).toHaveTextContent('You are in this group')
  })

  it('shows roles read-only and loads no candidates without canManage', async () => {
    vi.mocked(groupsApi.projectGroups).mockResolvedValue([
      { group_id: 1, group_name: 'Engineering', project_id: 'p', project_name: 'Web', role: 'editor', role_id: 2, role_name: 'Editor' },
    ])
    renderWithProviders(<ProjectGroups projectId="p" roles={[VIEWER, EDITOR]} canManage={false} />)
    expect(await screen.findByText('Editor')).toBeInTheDocument()
    expect(screen.queryByLabelText('Role of group Engineering')).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Remove group Engineering' })).not.toBeInTheDocument()
    expect(groupsApi.candidates).not.toHaveBeenCalled()
  })
})

describe('Who has access to a project', () => {
  it('shows the truncation, pages the list and never shows permission ids', async () => {
    vi.mocked(groupsApi.projectAccessPage).mockResolvedValue({
      items: Array.from({ length: 60 }, (_, i) => ({
        user_id: i + 1, name: `Person ${i + 1}`, email: `p${i + 1}@acme.test`, disabled: false,
        direct: { role_id: 2, role_name: 'Editor' }, groups: [], permissions: ['project.read', 'flag.write'],
      })),
      total: null,
      truncated: true,
    })
    const { container } = renderWithProviders(<ProjectAccess projectId="p" />)
    await userEvent.click(screen.getByRole('button', { name: 'Show who has access' }))
    expect(await screen.findByText(/Showing the first 10,000 grants/)).toBeInTheDocument()
    expect(screen.getByText(/Showing 1–50 of 60 people/)).toBeInTheDocument()
    await userEvent.click(screen.getAllByText('2 permissions')[0])
    expect(await screen.findAllByText('Change flags in unprotected environments')).not.toHaveLength(0)
    expect(container.textContent).not.toMatch(/project\.read|flag\.write/)
  })
})
