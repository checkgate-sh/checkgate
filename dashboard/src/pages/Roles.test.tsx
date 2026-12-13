import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Roles from './Roles'
import { rolesApi, type PermissionInfo, type RoleInfo } from '../api'
import { can, canAdministerProject, P } from '../permissions'
import { renderWithProviders } from '../test/render'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    rolesApi: {
      permissions: vi.fn(),
      list: vi.fn(),
      assignments: vi.fn(),
      create: vi.fn(),
      update: vi.fn(),
      duplicate: vi.fn(),
      delete: vi.fn(),
    },
    ssoApi: { buttons: vi.fn().mockResolvedValue([]), identities: vi.fn().mockResolvedValue([]), reauthenticate: vi.fn() },
  }
})

const PERMISSIONS: PermissionInfo[] = [
  { id: 'webhook.manage', scope: 'workspace', grantable: false, description: 'Manage webhooks' },
  { id: 'project.read', scope: 'project', grantable: true, description: 'View the project' },
  { id: 'flag.write', scope: 'project', grantable: true, description: 'Change flags in unprotected environments' },
  { id: 'change.approve', scope: 'project', grantable: true, description: 'Approve changes' },
]

const EDITOR: RoleInfo = {
  id: 2, key: 'editor', builtin: true, name: 'Editor', description: 'Writes flags',
  permissions: ['project.read', 'flag.write', 'change.approve'], assignments: 3, updated_at: '',
}
const CUSTOM: RoleInfo = {
  id: 9, key: null, builtin: false, name: 'Developer', description: '',
  permissions: ['project.read', 'flag.write'], assignments: 1, updated_at: '',
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(rolesApi.permissions).mockResolvedValue(PERMISSIONS)
  vi.mocked(rolesApi.list).mockResolvedValue([EDITOR, CUSTOM])
  vi.mocked(rolesApi.create).mockResolvedValue({ ...CUSTOM, id: 10, name: 'Approver' })
})

describe('Roles page', () => {
  it('marks built-in roles and offers no edit or delete for them', async () => {
    renderWithProviders(<Roles />)
    expect(await screen.findByText('Built-in')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit Editor' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Duplicate Editor' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Edit Developer' })).toBeInTheDocument()
  })

  it('cannot delete a role that is still assigned', async () => {
    renderWithProviders(<Roles />)
    expect(await screen.findByRole('button', { name: 'Delete Developer' })).toHaveAttribute('aria-disabled', 'true')
  })

  it('creates a role from grouped, described permissions; viewing the project is always on', async () => {
    const user = userEvent.setup()
    renderWithProviders(<Roles />)
    await user.click(await screen.findByRole('button', { name: /new role/i }))
    const dialog = screen.getByRole('dialog', { name: 'New role' })
    expect(within(dialog).queryByText('Manage webhooks')).not.toBeInTheDocument()
    expect(within(dialog).getByRole('group', { name: 'Flags and changes' })).toBeInTheDocument()
    const read = within(dialog).getByRole('checkbox', { name: /View the project/ })
    expect(read).toBeChecked()
    expect(read).toBeDisabled()
    await user.type(within(dialog).getByLabelText('Name'), 'Approver')
    await user.click(within(dialog).getByRole('checkbox', { name: /Approve changes/ }))
    await user.click(within(dialog).getByRole('button', { name: 'Create role' }))
    expect(rolesApi.create).toHaveBeenCalledWith({
      name: 'Approver',
      description: '',
      permissions: ['project.read', 'change.approve'],
    })
  })

  it('never shows raw permission ids', async () => {
    const user = userEvent.setup()
    const { container } = renderWithProviders(<Roles />)
    expect(await screen.findAllByText('Change flags in unprotected environments')).not.toHaveLength(0)
    await user.click(screen.getByRole('button', { name: /new role/i }))
    expect(container.ownerDocument.body.textContent).not.toMatch(/project\.read|flag\.write|change\.approve|webhook\.manage/)
  })

  it('guides the first custom role', async () => {
    vi.mocked(rolesApi.list).mockResolvedValue([EDITOR])
    renderWithProviders(<Roles />)
    expect(await screen.findByText('No custom roles yet')).toBeInTheDocument()
  })

  it('deletes an unused custom role after a danger confirmation', async () => {
    const user = userEvent.setup()
    vi.mocked(rolesApi.list).mockResolvedValue([EDITOR, { ...CUSTOM, assignments: 0 }])
    vi.mocked(rolesApi.delete).mockResolvedValue(undefined)
    renderWithProviders(<Roles />)
    await user.click(await screen.findByRole('button', { name: 'Delete Developer' }))
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Delete role' }))
    await waitFor(() => expect(rolesApi.delete).toHaveBeenCalledWith(9))
  })

  it('lists who has a role in a table', async () => {
    const user = userEvent.setup()
    vi.mocked(rolesApi.assignments).mockResolvedValue([
      { project_id: 'p', project_name: 'Web', user_id: 3, email: 'ann@acme.test', name: 'Ann', group_id: null, group_name: null },
      { project_id: 'p', project_name: 'Web', user_id: null, email: null, name: null, group_id: 1, group_name: 'Engineering' },
    ])
    renderWithProviders(<Roles />)
    await user.click(await screen.findByRole('button', { name: '3 assignments' }))
    const table = await screen.findByRole('table', { name: 'Who has the role Editor' })
    expect(within(table).getByText('Ann')).toBeInTheDocument()
    expect(within(table).getByText('Engineering')).toBeInTheDocument()
  })

  it('shows the server explanation when a change is refused', async () => {
    const user = userEvent.setup()
    vi.mocked(rolesApi.create).mockRejectedValue(new Error('A role with this name already exists.'))
    renderWithProviders(<Roles />)
    await user.click(await screen.findByRole('button', { name: /new role/i }))
    const dialog = screen.getByRole('dialog', { name: 'New role' })
    await user.type(within(dialog).getByLabelText('Name'), 'Editor')
    await user.click(within(dialog).getByRole('button', { name: 'Create role' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('already exists')
  })
})

describe('permission checks in the dashboard', () => {
  const project = { id: 'p', name: 'Web', slug: 'web', created_at: '', permissions: ['project.read', 'project.members.manage'] }

  it('workspace admins hold every permission', () => {
    expect(can('admin', null, P.environmentManage)).toBe(true)
  })

  it('members hold what their project role grants', () => {
    expect(can('viewer', project, P.membersManage)).toBe(true)
    expect(can('viewer', project, P.environmentManage)).toBe(false)
    expect(can('editor', undefined, P.read)).toBe(false)
    expect(canAdministerProject('viewer', project)).toBe(true)
    expect(canAdministerProject('viewer', { ...project, permissions: ['project.read'] })).toBe(false)
  })
})
