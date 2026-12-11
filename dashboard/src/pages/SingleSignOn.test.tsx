import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { LinkedIdentitiesSection, SingleSignOnSection, SsoButtons, ssoErrorMessage } from './SingleSignOn'
import { ssoApi, type IdentityProvider } from '../api'

vi.mock('../api', () => ({
  ssoApi: {
    buttons: vi.fn(),
    startUrl: (slug: string, returnTo = '/') =>
      `/api/auth/oidc/${encodeURIComponent(slug)}/start?return_to=${encodeURIComponent(returnTo)}`,
    providers: vi.fn(),
    create: vi.fn(),
    update: vi.fn(),
    remove: vi.fn(),
    test: vi.fn(),
    identities: vi.fn(),
    link: vi.fn(),
    unlink: vi.fn(),
  },
  tokensApi: { list: vi.fn(), create: vi.fn(), revoke: vi.fn() },
}))

const KANIDM: IdentityProvider = {
  id: 1,
  slug: 'kanidm',
  display_name: 'Kanidm',
  preset: 'generic',
  issuer: 'https://idm.example.com/oauth2/openid/checkgate',
  client_id: 'checkgate',
  secret_source: 'db',
  has_client_secret: true,
  secret_env_var: null,
  secret_env_issuer_var: null,
  token_auth_method: 'client_secret_basic',
  scopes: ['openid', 'profile', 'email'],
  signing_algs: ['ES256'],
  userinfo: false,
  enabled: true,
  redirect_uri: 'https://flags.example.com/api/auth/oidc/kanidm/callback',
  linked_identities: 2,
  updated_at: '2026-12-11T10:00:00Z',
}

beforeEach(() => {
  vi.clearAllMocks()
  window.history.replaceState(null, '', '/')
  vi.mocked(ssoApi.buttons).mockResolvedValue([{ slug: 'kanidm', name: 'Kanidm' }])
  vi.mocked(ssoApi.identities).mockResolvedValue([])
  vi.mocked(ssoApi.providers).mockResolvedValue([KANIDM])
})

describe('error messages', () => {
  it('explains every code in plain words, never echoing unknown input', () => {
    for (const code of ['expired', 'cancelled', 'provider_error', 'unavailable', 'invalid_response',
      'not_linked', 'account_disabled', 'already_linked', 'link_conflict', 'session_ended', 'busy']) {
      const msg = ssoErrorMessage(code)
      expect(msg).toBeTruthy()
      expect(msg).not.toMatch(/token|nonce|jwks|iss\b/i)
    }
    expect(ssoErrorMessage('<script>alert(1)</script>')).toBe('Single sign-on did not complete. Please try again.')
    expect(ssoErrorMessage(null)).toBeNull()
    expect(ssoErrorMessage('not_linked')).toMatch(/link it from My account/)
  })
})

describe('sign-in buttons', () => {
  it('links to the start route of each enabled provider', async () => {
    render(<SsoButtons returnTo="/flags" />)
    const link = await screen.findByRole('link', { name: 'Sign in with Kanidm' })
    expect(link.getAttribute('href')).toBe('/api/auth/oidc/kanidm/start?return_to=%2Fflags')
  })

  it('renders nothing without providers', async () => {
    vi.mocked(ssoApi.buttons).mockResolvedValue([])
    const { container } = render(<SsoButtons />)
    await waitFor(() => expect(ssoApi.buttons).toHaveBeenCalled())
    expect(container).toBeEmptyDOMElement()
  })
})

describe('linked identities', () => {
  it('asks for the password when the sign-in is not recent', async () => {
    vi.mocked(ssoApi.link)
      .mockRejectedValueOnce(new Error('Enter your password to confirm it is you.'))
      .mockRejectedValueOnce(new Error('Your password is incorrect.'))
    render(<LinkedIdentitiesSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Link Kanidm' }))
    const input = await screen.findByLabelText('Enter your password to confirm it is you')
    expect(input.getAttribute('type')).toBe('password')
    await userEvent.type(input, 'wrong')
    await userEvent.click(screen.getByRole('button', { name: 'Continue' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Your password is incorrect.')
    expect(ssoApi.link).toHaveBeenLastCalledWith('kanidm', 'wrong')
  })

  it('shows the outcome of a link that came back from the provider', async () => {
    window.history.replaceState(null, '', '/account?sso_error=already_linked')
    render(<LinkedIdentitiesSection />)
    expect(await screen.findByRole('alert')).toHaveTextContent('already linked to another Checkgate account')
  })
})

describe('provider administration', () => {
  it('never shows the client secret and keeps it write-only', async () => {
    render(<SingleSignOnSection />)
    await screen.findByText('Kanidm')
    expect(screen.getByText(/secret set/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Edit' }))
    const secret = screen.getByLabelText('Client secret')
    expect(secret.getAttribute('type')).toBe('password')
    expect((secret as HTMLInputElement).value).toBe('')
    expect(secret.getAttribute('placeholder')).toMatch(/Leave blank to keep/)
    vi.mocked(ssoApi.update).mockResolvedValue(KANIDM)
    await userEvent.click(screen.getByRole('button', { name: 'Save changes' }))
    // Not typed, so not sent.
    expect(vi.mocked(ssoApi.update).mock.calls[0][1]).not.toHaveProperty('client_secret')
  })

  it('shows connection test results in plain words', async () => {
    vi.mocked(ssoApi.test).mockResolvedValue({
      ok: false,
      checks: [
        { name: 'discovery', ok: true, detail: 'Found; the issuer matches.' },
        { name: 'signing_keys', ok: false, detail: 'The TLS connection failed. If the provider uses a private certificate authority, set OIDC_EXTRA_CA_FILE.' },
      ],
    })
    render(<SingleSignOnSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Test connection' }))
    expect(await screen.findByText('Something needs attention:')).toBeInTheDocument()
    expect(screen.getByText(/OIDC_EXTRA_CA_FILE/)).toBeInTheDocument()
    expect(screen.getByLabelText('failed')).toBeInTheDocument()
  })
})
