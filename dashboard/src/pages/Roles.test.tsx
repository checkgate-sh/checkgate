import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Roles from './Roles'
import { rolesApi, type PermissionInfo, type RoleInfo } from '../api'
import { can, canAdministerProject, P } from '../permissions'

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
    render(<Roles />)
    expect(await screen.findByText('Built-in')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Edit Editor' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Duplicate Editor' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Edit Developer' })).toBeInTheDocument()
  })

  it('cannot delete a role that is still assigned', async () => {
    render(<Roles />)
    expect(await screen.findByRole('button', { name: 'Delete Developer' })).toBeDisabled()
  })

  it('creates a role from grantable permissions only; project.read is always on', async () => {
    const user = userEvent.setup()
    render(<Roles />)
    await user.click(await screen.findByRole('button', { name: /new role/i }))
    expect(screen.queryByText('webhook.manage')).not.toBeInTheDocument()
    const read = screen.getByRole('checkbox', { name: /project\.read/ })
    expect(read).toBeChecked()
    expect(read).toBeDisabled()
    await user.type(screen.getByLabelText('Name'), 'Approver')
    await user.click(screen.getByRole('checkbox', { name: /change\.approve/ }))
    await user.click(screen.getByRole('button', { name: 'Create role' }))
    expect(rolesApi.create).toHaveBeenCalledWith({
      name: 'Approver',
      description: '',
      permissions: ['project.read', 'change.approve'],
    })
  })

  it('shows the server explanation when a change is refused', async () => {
    const user = userEvent.setup()
    vi.mocked(rolesApi.create).mockRejectedValue(new Error('A role with this name already exists.'))
    render(<Roles />)
    await user.click(await screen.findByRole('button', { name: /new role/i }))
    await user.type(screen.getByLabelText('Name'), 'Editor')
    await user.click(screen.getByRole('button', { name: 'Create role' }))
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
