import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Users from './Users'
import { adminGrantsApi, groupsApi, rolesApi, ssoApi, userApi, type ApiUser, type UserAccess } from '../api'
import { renderWithProviders } from '../test/render'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    userApi: {
      list: vi.fn(), page: vi.fn(), setRole: vi.fn(), create: vi.fn(), remove: vi.fn(), disable: vi.fn(),
      enable: vi.fn(), tokens: vi.fn(), revokeToken: vi.fn(), revokeTokens: vi.fn(), sessions: vi.fn(),
      revokeSessions: vi.fn(), revokeSession: vi.fn(),
    },
    adminGrantsApi: { list: vi.fn(), approve: vi.fn(), reject: vi.fn() },
    groupsApi: { userAccess: vi.fn(), clearExternal: vi.fn() },
    rolesApi: { permissions: vi.fn() },
    ssoApi: {
      buttons: vi.fn().mockResolvedValue([]), identities: vi.fn().mockResolvedValue([]), reauthenticate: vi.fn(),
      recoveryRequests: vi.fn(), createInvite: vi.fn(), setEmergencyAccess: vi.fn(),
    },
  }
})

vi.mock('../context/AuthContext', () => ({
  useAuth: () => ({ session: { user: { id: 'admin@acme.test', name: 'Admin', email: 'admin@acme.test', role: 'admin' } } }),
}))

function person(i: number, extra: Partial<ApiUser> = {}): ApiUser {
  return { id: i, name: `Person ${i}`, email: `p${i}@acme.test`, role: 'viewer', created_at: '2026-01-01T00:00:00Z', ...extra }
}

// A short page keeps the render fast; the total says there are more.
const FIRST = [person(1), person(2)]

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(userApi.page).mockResolvedValue({ items: FIRST, total: 120, truncated: false })
  vi.mocked(adminGrantsApi.list).mockResolvedValue([])
  vi.mocked(ssoApi.recoveryRequests).mockResolvedValue([])
  vi.mocked(rolesApi.permissions).mockResolvedValue([
    { id: 'flag.write', scope: 'project', grantable: true, description: 'Change flags in unprotected environments' },
  ])
})

describe('Users page', () => {
  it('pages users on the server and searches by name or email', async () => {
    renderWithProviders(<Users />)
    expect(await screen.findByText('Showing 1–2 of 120 users')).toBeInTheDocument()
    expect(userApi.page).toHaveBeenCalledWith({ q: '', limit: 50, offset: 0 })
    expect(userApi.list).not.toHaveBeenCalled()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)

    await userEvent.click(screen.getByRole('button', { name: /Next/ }))
    await waitFor(() => expect(userApi.page).toHaveBeenLastCalledWith({ q: '', limit: 50, offset: 50 }))

    await userEvent.type(screen.getByLabelText('Search users by name or email'), 'ann')
    await waitFor(() => expect(userApi.page).toHaveBeenLastCalledWith({ q: 'ann', limit: 50, offset: 0 }))
    // Debounced: one request for the whole word, not one per key.
    expect(vi.mocked(userApi.page).mock.calls.filter(c => c[0].q && c[0].q !== 'ann')).toHaveLength(0)
  })

  it('links to Approvals when something is waiting, instead of listing requests here', async () => {
    vi.mocked(adminGrantsApi.list).mockResolvedValue([{
      id: 5, user_id: 7, user_name: 'Cy', user_email: 'cy@acme.test', kind: 'promote', requested_by: 1,
      requested_by_name: 'Admin', created_at: '', expires_at: '', status: 'pending', decided_by_name: null, decided_at: null,
    }])
    renderWithProviders(<Users />)
    expect(await screen.findByText(/1 request waiting for a second administrator/)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: /Open Approvals/ })).toHaveAttribute('href', '/approvals')
    expect(screen.queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument()
  })

  it('names workspace roles plainly and says a promotion waits on Approvals', async () => {
    vi.mocked(userApi.page).mockResolvedValue({ items: [person(3, { role: 'editor' })], total: 1, truncated: false })
    vi.mocked(userApi.setRole).mockResolvedValue({
      id: 3, role: 'editor', admin_grant_request: { id: 9, kind: 'promote', status: 'pending', message: 'Waiting' },
    })
    renderWithProviders(<Users />)
    const select = await screen.findByLabelText('Workspace role of Person 3')
    expect(within(select).getAllByRole('option').map(o => o.textContent)).toEqual(['Workspace administrator', 'Member'])
    expect(screen.queryByText(/editor|viewer|EDITOR/)).not.toBeInTheDocument()
    expect(screen.getByText(/project roles and groups give them/)).toBeInTheDocument()

    await userEvent.selectOptions(select, 'admin')
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Ask for approval' }))
    await waitFor(() => expect(userApi.setRole).toHaveBeenCalledWith(3, 'admin'))
    expect(await screen.findByText(/now waits on/)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Approvals' })).toHaveAttribute('href', '/approvals')
  })

  it('asks before removing someone, and cancelling changes nothing', async () => {
    vi.mocked(userApi.remove).mockResolvedValue(undefined)
    renderWithProviders(<Users />)
    const more = await screen.findByRole('button', { name: 'More actions for Person 1' })
    await userEvent.click(more)
    await userEvent.click(screen.getByRole('menuitem', { name: 'Remove user' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(userApi.remove).not.toHaveBeenCalled()
    expect(more).toHaveFocus()
    await userEvent.click(more)
    await userEvent.click(screen.getByRole('menuitem', { name: 'Remove user' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Remove user' }))
    await waitFor(() => expect(userApi.remove).toHaveBeenCalledWith(1))
  })

  it('shows a one-time invite link outside any live region', async () => {
    vi.mocked(ssoApi.createInvite).mockResolvedValue({ url: 'https://flags.acme.test/sso-invite#secret-code', expires_at: '2026-12-20T10:00:00Z' })
    renderWithProviders(<Users />)
    await userEvent.click(await screen.findByRole('button', { name: 'More actions for Person 1' }))
    await userEvent.click(screen.getByRole('menuitem', { name: 'Single sign-on invite' }))
    const value = await screen.findByText('https://flags.acme.test/sso-invite#secret-code')
    expect(value.closest('[aria-live], [role="status"], [role="alert"]')).toBeNull()
  })
})

describe('Access of a person', () => {
  const ACCESS: UserAccess = {
    user_id: 1,
    workspace_role: 'member',
    projects: [{ project_id: 'p', project_name: 'Web', direct: { role_id: 2, role_name: 'Editor' }, groups: [], permissions: ['flag.write'] }],
    groups: [{ group_id: 1, group_name: 'Engineering', source: 'provider', provider_id: 4, provider: 'kanidm', expires_at: '2026-12-20T10:00:00Z', expired: false }],
    truncated: true,
  }

  it('loads access and tokens together, shows truncation and plain words only', async () => {
    let release: (v: UserAccess) => void = () => undefined
    vi.mocked(groupsApi.userAccess).mockReturnValue(new Promise(r => { release = r }))
    vi.mocked(userApi.tokens).mockResolvedValue([{
      id: 3, parent_token_id: null, name: 'agent', prefix: 'pat_abcd…', scope: 'propose',
      created_at: '', last_used_at: null, expires_at: null,
    }])
    renderWithProviders(<Users />)
    await userEvent.click(await screen.findByRole('button', { name: 'Access of Person 1' }))
    // Both requests start before either answers.
    await waitFor(() => expect(userApi.tokens).toHaveBeenCalledWith(1))
    release(ACCESS)
    const dialog = await screen.findByRole('dialog', { name: 'Access of Person 1' })
    expect(await within(dialog).findByText('Showing the first 10,000 grants')).toBeInTheDocument()
    expect(within(dialog).getByText('Propose changes')).toBeInTheDocument()
    expect(within(dialog).getByText('From kanidm')).toBeInTheDocument()
    await userEvent.click(within(dialog).getByText('1 permission'))
    expect(await within(dialog).findByText('Change flags in unprotected environments')).toBeInTheDocument()
    expect(dialog.textContent).not.toMatch(/flag\.write|\bpropose\b|read_write|read_only|workspace_role/)
  })

  it('revokes a personal access token only after a danger confirmation', async () => {
    vi.mocked(groupsApi.userAccess).mockResolvedValue({ ...ACCESS, truncated: false })
    vi.mocked(userApi.tokens).mockResolvedValue([{
      id: 3, parent_token_id: null, name: 'agent', prefix: 'pat_abcd…', scope: 'read_only',
      created_at: '', last_used_at: null, expires_at: null,
    }])
    vi.mocked(userApi.revokeToken).mockResolvedValue(undefined)
    renderWithProviders(<Users />)
    await userEvent.click(await screen.findByRole('button', { name: 'Access of Person 1' }))
    await userEvent.click(await screen.findByRole('button', { name: 'Revoke token agent' }))
    const confirm = screen.getByRole('dialog', { name: /Revoke Person 1's token "agent"/ })
    await userEvent.click(within(confirm).getByRole('button', { name: 'Revoke token' }))
    await waitFor(() => expect(userApi.revokeToken).toHaveBeenCalledWith(1, 3))
  })
})
