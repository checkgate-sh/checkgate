import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Approvals, { requestTitle, retentionText } from './Approvals'
import { adminGrantsApi, ssoApi, userApi, type AdminGrantRequest } from '../api'
import { renderWithProviders } from '../test/render'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    adminGrantsApi: { list: vi.fn(), approve: vi.fn(), reject: vi.fn() },
    userApi: { page: vi.fn().mockResolvedValue({ items: [{ id: 1, email: 'ana@acme.test', name: 'Ana' }], total: 1, truncated: false }) },
    ssoApi: {
      recoveryRequests: vi.fn(),
      approveRecovery: vi.fn(),
      rejectRecovery: vi.fn(),
      buttons: vi.fn().mockResolvedValue([]),
      identities: vi.fn().mockResolvedValue([]),
    },
  }
})
vi.mock('../context/AuthContext', () => ({ useAuth: () => ({ session: { user: { id: 'ana@acme.test', accountId: 1, email: 'ana@acme.test', name: 'Ana', role: 'admin' } } }) }))

function req(over: Partial<AdminGrantRequest>): AdminGrantRequest {
  return {
    id: 1, user_id: 5, user_name: 'Bo', user_email: 'bo@acme.test', kind: 'promote', requested_by: 2,
    requested_by_name: 'Cy', created_at: new Date().toISOString(), expires_at: '2026-12-20T00:00:00Z',
    status: 'pending', decided_by_name: null, decided_at: null, ...over,
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(ssoApi.recoveryRequests).mockResolvedValue([])
})

describe('Approvals', () => {
  it('words every kind of request plainly', () => {
    expect(requestTitle(req({}))).toBe('Make Bo a workspace administrator')
    expect(requestTitle(req({ kind: 'audit_retention', user_id: null, user_name: null, retention_days: 90 }))).toBe('Keep audit events for 90 days')
    expect(retentionText(730)).toBe('2 years')
  })

  it('approves another administrator\'s retention request after a confirmation', async () => {
    vi.mocked(adminGrantsApi.list).mockResolvedValue([
      req({ id: 9, kind: 'audit_retention', user_id: null, user_name: null, user_email: null, retention_days: 30 }),
    ])
    vi.mocked(adminGrantsApi.approve).mockResolvedValue(undefined)
    renderWithProviders(<Approvals />, { route: '/approvals' })
    expect(await screen.findByText('Keep audit events for 30 days')).toBeInTheDocument()
    expect(screen.getByText(/Deleted events cannot be recovered/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Approve' }))
    const dialog = await screen.findByRole('dialog', { name: 'Approve this change?' })
    await userEvent.click(within(dialog).getByRole('button', { name: 'Approve' }))
    await waitFor(() => expect(adminGrantsApi.approve).toHaveBeenCalledWith(9))
    expect(await screen.findByText('Approved and applied.')).toBeInTheDocument()
  })

  it('lets the requester withdraw but not approve their own request', async () => {
    vi.mocked(adminGrantsApi.list).mockResolvedValue([req({ id: 3, requested_by: 1 })])
    renderWithProviders(<Approvals />, { route: '/approvals' })
    await screen.findByText(/You asked for this/)
    expect(screen.queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument()
    expect(screen.getByText(/You asked for this/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Withdraw' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Withdraw' }))
    await waitFor(() => expect(adminGrantsApi.reject).toHaveBeenCalledWith(3))
  })

  it('uses the account id from the session, without looking it up', async () => {
    vi.mocked(adminGrantsApi.list).mockResolvedValue([req({ id: 3, requested_by: 1 })])
    renderWithProviders(<Approvals />, { route: '/approvals' })
    await screen.findByText(/You asked for this/)
    expect(userApi.page).not.toHaveBeenCalled()
  })

  it('shows a server refusal as an error', async () => {
    vi.mocked(adminGrantsApi.list).mockResolvedValue([req({ id: 4 })])
    vi.mocked(adminGrantsApi.approve).mockRejectedValue(new Error('Your administrator account is too new to approve this.'))
    renderWithProviders(<Approvals />, { route: '/approvals' })
    await screen.findByText('Make Bo a workspace administrator')
    await userEvent.click(screen.getByRole('button', { name: 'Approve' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Approve' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/too new/)
  })

  it('guides when nothing is waiting, and lists decisions', async () => {
    vi.mocked(adminGrantsApi.list).mockResolvedValue([req({ id: 5, status: 'approved', decided_by_name: 'Di', decided_at: '2026-12-12T00:00:00Z' })])
    renderWithProviders(<Approvals />, { route: '/approvals' })
    expect(await screen.findByText('Nothing is waiting')).toBeInTheDocument()
    expect(screen.getByRole('table', { name: 'Decided requests' })).toHaveTextContent('Approved')
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
  })
})
