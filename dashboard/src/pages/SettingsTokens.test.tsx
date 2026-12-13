import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { PersonalAccessTokensSection, scopeLabel } from '../components/PersonalAccessTokens'
import * as SettingsModule from './Settings'
import Settings from './Settings'
import { tokensApi, type TokenInfo } from '../api'
import { renderWithProviders } from '../test/render'

vi.mock('../api', () => ({
  tokensApi: { list: vi.fn(), create: vi.fn(), revoke: vi.fn() },
}))

vi.mock('../context/AuthContext', () => ({
  useAuth: () => ({ session: { user: { name: 'Ada', email: 'ada@example.com', role: 'admin' }, workspaceName: 'Acme' } }),
}))

const AGENT: TokenInfo = {
  id: 1,
  name: 'Claude',
  prefix: 'pat_0123abcd…',
  scope: 'propose',
  created_at: '2026-11-21T00:00:00Z',
  last_used_at: null,
  expires_at: null,
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(tokensApi.list).mockResolvedValue([AGENT])
  vi.mocked(tokensApi.create).mockResolvedValue({ ...AGENT, id: 2, token: 'pat_x' })
})

describe('personal access token scopes', () => {
  it('labels every scope', () => {
    expect(scopeLabel('read_only')).toBe('Read only')
    expect(scopeLabel('propose')).toBe('Propose changes')
    expect(scopeLabel('read_write')).toBe('Read and write')
  })

  it('is still exported from Settings for older imports', () => {
    expect(SettingsModule.PersonalAccessTokensSection).toBe(PersonalAccessTokensSection)
    expect(SettingsModule.scopeLabel).toBe(scopeLabel)
  })
})

describe('PersonalAccessTokensSection', () => {
  it('lists a propose token and can create one, explaining what it may do', async () => {
    const user = userEvent.setup()
    const { container } = renderWithProviders(<PersonalAccessTokensSection />)
    expect(await screen.findByRole('cell', { name: 'Propose changes' })).toBeInTheDocument()
    // `/account#tokens` lands here.
    expect(container.querySelector('#tokens')).not.toBeNull()

    await user.click(screen.getByRole('button', { name: /new token/i }))
    expect(screen.queryByText(/someone else must approve/)).not.toBeInTheDocument()
    await user.type(screen.getByLabelText('Token name'), 'Claude')
    await user.selectOptions(screen.getByLabelText('Access'), 'propose')
    expect(screen.getByText(/someone else must approve/)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Create token' }))
    expect(tokensApi.create).toHaveBeenCalledWith('Claude', 'propose', 90)
    // The new token is shown once, outside any live region.
    const value = await screen.findByText('pat_x')
    expect(value.closest('[aria-live],[role="status"]')).toBeNull()
  })

  it('shows why a token could not be created', async () => {
    const user = userEvent.setup()
    vi.mocked(tokensApi.create).mockRejectedValue(new Error('Tokens may last at most 30 days.'))
    renderWithProviders(<PersonalAccessTokensSection />)
    await screen.findByRole('cell', { name: 'Propose changes' })

    await user.click(screen.getByRole('button', { name: /new token/i }))
    await user.type(screen.getByLabelText('Token name'), 'CI')
    await user.click(screen.getByRole('button', { name: 'Create token' }))

    expect(await screen.findByRole('alert')).toHaveTextContent('Tokens may last at most 30 days.')
  })

  it('revokes only after confirming, and reports a failure', async () => {
    const user = userEvent.setup()
    vi.mocked(tokensApi.revoke).mockRejectedValue(new Error('Forbidden'))
    renderWithProviders(<PersonalAccessTokensSection />)
    await screen.findByRole('cell', { name: 'Propose changes' })

    await user.click(screen.getByRole('button', { name: 'Revoke token Claude' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(tokensApi.revoke).not.toHaveBeenCalled()

    await user.click(screen.getByRole('button', { name: 'Revoke token Claude' }))
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Revoke token' }))
    await waitFor(() => expect(tokensApi.revoke).toHaveBeenCalledWith(1))
    expect(await screen.findByRole('alert')).toHaveTextContent(/not revoked.*Forbidden/)
  })
})

describe('Workspace settings page', () => {
  it('has one heading, no tokens, and no false security claims', async () => {
    renderWithProviders(<Settings />)
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Workspace settings')
    // Tokens live on My account now.
    expect(screen.queryByText('Your personal access tokens')).not.toBeInTheDocument()
    expect(tokensApi.list).not.toHaveBeenCalled()

    const text = document.body.textContent ?? ''
    expect(text).not.toMatch(/admin-equivalent/i)
    expect(text).not.toMatch(/never exposed to JavaScript/i)
    expect(text).not.toMatch(/validated server-side at login/i)
    expect(text).not.toMatch(/7 days/)
    expect(screen.getByRole('link', { name: /single sign-on/i })).toHaveAttribute('href', '/sso')
    expect(screen.getByRole('link', { name: /personal access tokens/i })).toHaveAttribute('href', '/account#tokens')
    expect(screen.getByRole('link', { name: /^service accounts/i })).toHaveAttribute('href', '/service-accounts')
  })
})
