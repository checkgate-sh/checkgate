import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import ChangeRequests from './ChangeRequests'
import { changeRequestsApi, type ChangeRequest } from '../api'
import { renderWithProviders } from '../test/render'

vi.mock('../api', () => ({
  changeRequestsApi: { list: vi.fn(), approve: vi.fn(), reject: vi.fn(), cancel: vi.fn() },
}))

const ENV = { id: 'env-1', name: 'Production', color: '#4f46e5', require_approval: true }
const ENV_CTX = { environments: [ENV], activeEnv: ENV, setActiveEnv: vi.fn() }
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => ENV_CTX }))

const AUTH = { session: { user: { email: 'me@example.com', role: 'member' } } }
vi.mock('../context/AuthContext', () => ({ useAuth: () => AUTH }))

const granted = new Set<string>()
vi.mock('../permissions', async importOriginal => {
  const actual = await importOriginal<typeof import('../permissions')>()
  return { ...actual, useCan: () => (p: string) => granted.has(p) }
})

function cr(over: Partial<ChangeRequest>): ChangeRequest {
  return {
    id: 1,
    environment_id: 'env-1',
    flag_key: 'new-checkout',
    action: 'update',
    patch: { is_enabled: true, rollout_percentage: 50 },
    requested_by: 'someone@example.com',
    status: 'pending',
    reviewed_by: null,
    reason: null,
    created_at: '2026-12-01T10:00:00Z',
    reviewed_at: null,
    ...over,
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  granted.clear()
})

describe('ChangeRequests', () => {
  it('describes the patch in plain words, without field codes', async () => {
    vi.mocked(changeRequestsApi.list).mockResolvedValue([cr({})])
    renderWithProviders(<ChangeRequests />)
    expect(await screen.findByText('Turned on')).toBeInTheDocument()
    expect(screen.getByText('Rollout set to 50%')).toBeInTheDocument()
    expect(screen.queryByText(/is_enabled|rollout_percentage/)).not.toBeInTheDocument()
  })

  it('hides Approve and Reject without the approve permission', async () => {
    vi.mocked(changeRequestsApi.list).mockResolvedValue([cr({})])
    renderWithProviders(<ChangeRequests />)
    await screen.findByText('new-checkout')
    expect(screen.queryByRole('button', { name: /approve/i })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /reject/i })).not.toBeInTheDocument()
    expect(screen.getByText(/needs permission to approve changes/i)).toBeInTheDocument()
  })

  it('does not offer review of your own request, only withdraw', async () => {
    granted.add('change.approve')
    vi.mocked(changeRequestsApi.list).mockResolvedValue([cr({ requested_by: 'me@example.com' })])
    renderWithProviders(<ChangeRequests />)
    await screen.findByText('new-checkout')
    expect(screen.queryByRole('button', { name: /approve/i })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Withdraw' })).toBeInTheDocument()
  })

  it('asks for a rejection reason in a dialog and sends it', async () => {
    granted.add('change.approve')
    const user = userEvent.setup()
    vi.mocked(changeRequestsApi.list).mockResolvedValue([cr({})])
    vi.mocked(changeRequestsApi.reject).mockResolvedValue(undefined)
    renderWithProviders(<ChangeRequests />)

    await user.click(await screen.findByRole('button', { name: 'Reject change to new-checkout' }))
    const dialog = await screen.findByRole('dialog', { name: /reject the change to new-checkout/i })
    await user.type(within(dialog).getByLabelText(/reason/i), 'Too risky before the sale')
    await user.click(within(dialog).getByRole('button', { name: 'Reject change' }))

    await waitFor(() => {
      expect(changeRequestsApi.reject).toHaveBeenCalledWith('env-1', 1, 'Too risky before the sale')
    })
  })

  it('does not reject when the reason dialog is cancelled', async () => {
    granted.add('change.approve')
    const user = userEvent.setup()
    vi.mocked(changeRequestsApi.list).mockResolvedValue([cr({})])
    renderWithProviders(<ChangeRequests />)

    await user.click(await screen.findByRole('button', { name: 'Reject change to new-checkout' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(changeRequestsApi.reject).not.toHaveBeenCalled()
  })
})
