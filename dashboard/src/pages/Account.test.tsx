import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Account, { ChangePasswordSection, SessionsSection, describeDevice, timeAgo } from './Account'
import { StatusBadge } from './Users'
import { accountApi, tokensApi, type SessionInfo, type ApiUser } from '../api'
import { renderWithProviders } from '../test/render'

const logout = vi.fn()

vi.mock('../api', () => ({
  accountApi: { sessions: vi.fn(), revokeSession: vi.fn(), revokeAll: vi.fn(), changePassword: vi.fn() },
  userApi: {},
  tokensApi: { list: vi.fn(), create: vi.fn(), revoke: vi.fn() },
  errorCode: () => undefined,
  ssoApi: { buttons: vi.fn().mockResolvedValue([]), identities: vi.fn().mockResolvedValue([]) },
  adminGrantsApi: { list: vi.fn() },
}))

vi.mock('../context/AuthContext', () => ({
  useAuth: () => ({ logout, session: { user: { name: 'Ana', email: 'ana@acme.io', role: 'viewer' } } }),
}))

const HERE: SessionInfo = {
  id: 1,
  auth_method: 'password',
  created_at: new Date(Date.now() - 3_600_000).toISOString(),
  last_seen_at: new Date().toISOString(),
  expires_at: new Date(Date.now() + 86_400_000).toISOString(),
  idle_expires_at: null,
  client_ip: '203.0.113.7',
  user_agent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/131.0 Safari/537.36',
  current: true,
}
const PHONE: SessionInfo = {
  ...HERE,
  id: 2,
  current: false,
  client_ip: '198.51.100.4',
  user_agent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile Safari/604.1',
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(accountApi.sessions).mockResolvedValue([HERE, PHONE])
  vi.mocked(accountApi.revokeSession).mockResolvedValue(undefined)
  vi.mocked(accountApi.changePassword).mockResolvedValue({ other_sessions_ended: 2 })
})

describe('device and time labels', () => {
  it('names common browsers and systems', () => {
    expect(describeDevice(HERE.user_agent)).toBe('Chrome on macOS')
    expect(describeDevice(PHONE.user_agent)).toBe('Safari on iOS')
    expect(describeDevice('curl/8.5.0')).toBe('curl')
    expect(describeDevice(null)).toBe('Unknown device')
  })

  it('says how long ago in plain words', () => {
    const now = Date.parse('2026-12-11T12:00:00Z')
    expect(timeAgo('2026-12-11T11:59:40Z', now)).toBe('just now')
    expect(timeAgo('2026-12-11T11:55:00Z', now)).toBe('5 minutes ago')
    expect(timeAgo('2026-12-11T09:00:00Z', now)).toBe('3 hours ago')
    expect(timeAgo('2026-12-08T12:00:00Z', now)).toBe('3 days ago')
  })
})

describe('change password', () => {
  it('checks the confirmation before calling the server', async () => {
    const user = userEvent.setup()
    renderWithProviders(<ChangePasswordSection />)
    await user.type(screen.getByLabelText('Current password'), 'old-password')
    await user.type(screen.getByLabelText('New password'), 'new-password-1')
    await user.type(screen.getByLabelText('Confirm new password'), 'new-password-2')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('do not match')
    expect(accountApi.changePassword).not.toHaveBeenCalled()
  })

  it('reports how many other sessions were signed out', async () => {
    const user = userEvent.setup()
    renderWithProviders(<ChangePasswordSection />)
    await user.type(screen.getByLabelText('Current password'), 'old-password')
    await user.type(screen.getByLabelText('New password'), 'new-password-1')
    await user.type(screen.getByLabelText('Confirm new password'), 'new-password-1')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(accountApi.changePassword).toHaveBeenCalledWith('old-password', 'new-password-1')
    expect(await screen.findByRole('status')).toHaveTextContent('2 other sessions were signed out')
  })

  it('shows the server message for a wrong current password', async () => {
    vi.mocked(accountApi.changePassword).mockRejectedValue(new Error('Your current password is incorrect.'))
    const user = userEvent.setup()
    renderWithProviders(<ChangePasswordSection />)
    await user.type(screen.getByLabelText('Current password'), 'nope')
    await user.type(screen.getByLabelText('New password'), 'new-password-1')
    await user.type(screen.getByLabelText('Confirm new password'), 'new-password-1')
    await user.click(screen.getByRole('button', { name: 'Change password' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Your current password is incorrect.')
  })
})

describe('sessions', () => {
  it('marks this browser and signs out another one', async () => {
    const user = userEvent.setup()
    renderWithProviders(<SessionsSection />)
    const list = await screen.findByRole('list', { name: 'Signed-in sessions' })
    const items = within(list).getAllByRole('listitem')
    expect(items).toHaveLength(2)
    expect(within(items[0]).getByText('This browser')).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /Sign out Safari on iOS/ }))
    expect(accountApi.revokeSession).toHaveBeenCalledWith(2)
    expect(within(list).getAllByRole('listitem')).toHaveLength(1)
    expect(logout).not.toHaveBeenCalled()
  })

  it('signing out this browser logs out instead of revoking by id', async () => {
    const user = userEvent.setup()
    renderWithProviders(<SessionsSection />)
    await user.click(await screen.findByRole('button', { name: 'Sign out of this browser' }))
    expect(logout).toHaveBeenCalled()
    expect(accountApi.revokeSession).not.toHaveBeenCalled()
  })

  it('sign out everywhere asks first and then logs out', async () => {
    const user = userEvent.setup()
    vi.mocked(accountApi.revokeAll).mockResolvedValue({ sessions_ended: 2 })
    renderWithProviders(<SessionsSection />)
    await user.click(await screen.findByRole('button', { name: /Sign out everywhere/ }))
    const dialog = screen.getByRole('dialog', { name: 'Sign out everywhere?' })
    expect(dialog).toHaveTextContent('including this browser')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(accountApi.revokeAll).not.toHaveBeenCalled()
    await user.click(screen.getByRole('button', { name: /Sign out everywhere/ }))
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Sign out everywhere' }))
    await waitFor(() => expect(accountApi.revokeAll).toHaveBeenCalled())
    expect(logout).toHaveBeenCalled()
  })
})

describe('My account page', () => {
  it('has one page heading, a plain workspace role and the token section at #tokens', async () => {
    vi.mocked(tokensApi.list).mockResolvedValue([])
    const { container } = renderWithProviders(<Account />, { route: '/account#tokens' })
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByText('Member')).toBeInTheDocument()
    expect(container.textContent).not.toMatch(/\bviewer\b/)
    expect(container.querySelectorAll('#tokens')).toHaveLength(1)
    const kinds = await screen.findByRole('list', { name: 'Kinds of credentials' })
    const current = within(kinds).getAllByRole('listitem').find(li => li.getAttribute('aria-current') === 'true')
    expect(current).toHaveTextContent('Personal access token')
  })

  it('shows why a personal access token was not created', async () => {
    const user = userEvent.setup()
    vi.mocked(tokensApi.list).mockResolvedValue([])
    vi.mocked(tokensApi.create).mockRejectedValue(new Error('Token limit reached.'))
    renderWithProviders(<Account />)
    await user.click(await screen.findByRole('button', { name: /New token/ }))
    const dialog = screen.getByRole('dialog', { name: 'New personal access token' })
    expect(within(dialog).getByLabelText('Token name')).toHaveFocus()
    await user.type(within(dialog).getByLabelText('Token name'), 'cli')
    await user.click(within(dialog).getByRole('button', { name: 'Create token' }))
    expect(await within(dialog).findByText(/Token limit reached/)).toBeInTheDocument()
  })
})

describe('user status', () => {
  const base: ApiUser = { id: 3, email: 'b@acme.io', name: 'Ben', role: 'viewer', created_at: '2026-01-01T00:00:00Z' }
  it('shows disabled and active accounts', () => {
    const { rerender } = render(<StatusBadge user={{ ...base, disabled_at: '2026-12-11T00:00:00Z' }} />)
    expect(screen.getByText('Disabled')).toBeInTheDocument()
    rerender(<StatusBadge user={{ ...base, disabled_at: null }} />)
    expect(screen.getByText('Active')).toBeInTheDocument()
  })
})
