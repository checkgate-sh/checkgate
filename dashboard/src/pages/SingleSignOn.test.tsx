import { render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { LinkedIdentitiesSection, SingleSignOnSection, SsoButtons, ssoErrorMessage } from './SingleSignOn'
import { SsoEnforcementSection } from './SsoAdmin'
import { renderWithProviders } from '../test/render'
import { ssoApi, type IdentityProvider, type ProviderPreset, type SsoPolicy } from '../api'

vi.mock('../api', () => ({
  errorCode: (e: unknown) => (e as { code?: string } | null)?.code,
  ssoApi: {
    presets: vi.fn(),
    testSignIn: vi.fn(),
    testResult: vi.fn(),
    policy: vi.fn(),
    setPolicy: vi.fn(),
    setEmergencyAccess: vi.fn(),
    createInvite: vi.fn(),
    startInvite: vi.fn(),
    reauthenticate: vi.fn(),
    reauthenticateSso: vi.fn(),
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
  preset: 'kanidm',
  preset_label: 'Kanidm',
  compatibility: 'verified',
  subject_strategy: 'sub',
  tenant_id: null,
  allowed_domains: [],
  groups_claim: 'groups',
  roles_claim: null,
  verified: true,
  verified_at: '2026-12-11T10:00:00Z',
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

const preset = (p: ProviderPreset['preset'], label: string, extra: Partial<ProviderPreset> = {}): ProviderPreset => ({
  preset: p, label, compatibility: p === 'kanidm' || p === 'keycloak' ? 'verified' : p === 'generic' ? 'standard' : 'unverified',
  scopes: ['openid', 'profile', 'email'], signing_algs: ['RS256'], allowed_algs: ['RS256'],
  token_auth_method: 'client_secret_basic', subject_strategy: 'sub', userinfo: false,
  groups_claim: null, roles_claim: null, tenant_label: null, public_only: false, ...extra,
})

const PRESETS: ProviderPreset[] = [
  preset('kanidm', 'Kanidm', { signing_algs: ['ES256'], allowed_algs: ['ES256', 'RS256'] }),
  preset('keycloak', 'Keycloak'),
  preset('entra', 'Microsoft Entra ID', { subject_strategy: 'tid_oid', public_only: true }),
  preset('okta', 'Okta', { public_only: true }),
  preset('google', 'Google Workspace', { public_only: true }),
  preset('generic', 'OpenID Connect'),
]

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(ssoApi.presets).mockResolvedValue(PRESETS)
  window.history.replaceState(null, '', '/')
  vi.mocked(ssoApi.buttons).mockResolvedValue([{ slug: 'kanidm', name: 'Kanidm' }])
  vi.mocked(ssoApi.identities).mockResolvedValue([])
  vi.mocked(ssoApi.providers).mockResolvedValue([KANIDM])
})

describe('error messages', () => {
  it('explains every code in plain words, never echoing unknown input', () => {
    for (const code of ['expired', 'cancelled', 'provider_error', 'unavailable', 'invalid_response',
      'not_linked', 'account_disabled', 'already_linked', 'link_conflict', 'session_ended', 'busy',
      'organization_not_allowed', 'invite_invalid', 'not_admin', 'not_fresh', 'auth_time_missing']) {
      const msg = ssoErrorMessage(code)
      expect(msg).toBeTruthy()
      expect(msg).not.toMatch(/\btoken\b|nonce|jwks|iss\b/i)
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
    renderWithProviders(<LinkedIdentitiesSection />)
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
    renderWithProviders(<LinkedIdentitiesSection />)
    expect(await screen.findByRole('alert')).toHaveTextContent('already linked to another Checkgate account')
  })
})

describe('provider administration', () => {
  it('never shows the client secret and keeps it write-only', async () => {
    renderWithProviders(<SingleSignOnSection />)
    await screen.findAllByText('Kanidm')
    expect(screen.getByText(/Secret set/)).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Edit Kanidm' }))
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
    renderWithProviders(<SingleSignOnSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Test connection of Kanidm' }))
    expect(await screen.findByText('Something needs attention:')).toBeInTheDocument()
    expect(screen.getByText(/OIDC_EXTRA_CA_FILE/)).toBeInTheDocument()
    expect(screen.getByText('Failed')).toBeInTheDocument()
    expect(screen.getByText('Passed')).toBeInTheDocument()
  })
})

describe('presets and verification (M2)', () => {
  it('guides each provider kind, and asks Google for its Workspace domains', async () => {
    renderWithProviders(<SingleSignOnSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Add a provider' }))
    // Kanidm is the default card, with its own issuer shape.
    expect(screen.getByLabelText('Issuer URL').getAttribute('placeholder')).toMatch(/oauth2\/openid/)
    expect(screen.getAllByText(/Tested/).length).toBeGreaterThan(0)
    await userEvent.click(screen.getByText('Google Workspace'))
    expect(screen.getByLabelText('Allowed Workspace domains')).toBeInTheDocument()
    expect(screen.getAllByText('Not yet tested with a real tenant').length).toBeGreaterThan(0)
    await userEvent.click(screen.getByText('Microsoft Entra ID'))
    expect(screen.getByText(/Multi-tenant issuers/)).toBeInTheDocument()
    expect(screen.queryByLabelText('Allowed Workspace domains')).not.toBeInTheDocument()
  })

  it('shows verification, copies the callback URL and starts a test sign-in', async () => {
    vi.mocked(ssoApi.testSignIn).mockResolvedValue({ authorize_url: 'https://idm.example.com/ui/oauth2?x=1' })
    const assign = vi.fn()
    Object.defineProperty(window, 'location', { value: { ...window.location, assign, search: '' }, writable: true })
    renderWithProviders(<SingleSignOnSection />)
    expect(await screen.findByText(/^Test sign-in passed/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Copy the callback URL/ })).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Test sign-in with Kanidm' }))
    expect(ssoApi.testSignIn).toHaveBeenCalledWith(1)
    expect(assign).toHaveBeenCalledWith('https://idm.example.com/ui/oauth2?x=1')
  })

  it('shows the claim preview after a test sign-in, never a token', async () => {
    Object.defineProperty(window, 'location', { value: { ...window.location, search: '?sso_test=kanidm' }, writable: true })
    vi.mocked(ssoApi.testResult).mockResolvedValue({
      provider: 'kanidm', preset: 'kanidm', issuer: 'https://idm.example.com/oauth2/openid/checkgate',
      identity_key: '00000000-0000-0000-0000-000000000001', tenant: null, hosted_domain: null,
      email: 'alice@example.com', name: 'Alice',
      groups: { state: 'present', count: 12, sample: ['cg_users@idm.example.com'] },
      roles: { state: 'incomplete', count: 0, sample: [] },
      linked: 'none', verified: true,
    })
    renderWithProviders(<SingleSignOnSection />)
    expect(await screen.findByText(/Test sign-in worked/)).toBeInTheDocument()
    expect(screen.getByText('cg_users@idm.example.com')).toBeInTheDocument()
    expect(screen.getByText(/and 11 more/)).toBeInTheDocument()
    expect(screen.getByText(/will not use an incomplete list/)).toBeInTheDocument()
    expect(screen.getByText(/never used to sign in or link/)).toBeInTheDocument()
  })

  it('asks to confirm it is you when a change needs a recent sign-in', async () => {
    Object.defineProperty(window, 'location', { value: { ...window.location, search: '' }, writable: true })
    vi.mocked(ssoApi.update)
      .mockRejectedValueOnce(Object.assign(new Error('Confirm it is you.'), { code: 'reauthentication_required' }))
      .mockResolvedValue(KANIDM)
    vi.mocked(ssoApi.reauthenticate).mockResolvedValue(undefined)
    renderWithProviders(<SingleSignOnSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Turn off Kanidm' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Turn off' }))
    expect(await screen.findByRole('dialog')).toHaveTextContent('Confirm it is you')
    await userEvent.type(screen.getByLabelText('Your password'), 'pw')
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }))
    await waitFor(() => expect(ssoApi.update).toHaveBeenCalledTimes(2))
    expect(ssoApi.reauthenticate).toHaveBeenCalledWith('pw')
  })
})

describe('guided setup and verification wording (M7)', () => {
  it('says "Tested" only for verified presets and shows the per-provider test result', async () => {
    vi.mocked(ssoApi.providers).mockResolvedValue([
      KANIDM,
      { ...KANIDM, id: 2, slug: 'okta', display_name: 'Okta', preset: 'okta', preset_label: 'Okta', compatibility: 'unverified', verified: false, verified_at: null },
    ])
    renderWithProviders(<SingleSignOnSection />)
    const okta = await screen.findByRole('article', { name: 'Okta' })
    expect(within(okta).getByText('Not yet tested with a real tenant')).toBeInTheDocument()
    expect(within(okta).getByText('No test sign-in since the last change')).toBeInTheDocument()
    expect(within(okta).queryByText(/^Tested/)).not.toBeInTheDocument()
    const kanidm = screen.getByRole('article', { name: 'Kanidm' })
    expect(within(kanidm).getByText('Tested in CI')).toBeInTheDocument()
    expect(within(kanidm).getByText(/^Test sign-in passed/)).toBeInTheDocument()
  })

  it('shows the setup steps, marked from what exists', async () => {
    vi.mocked(ssoApi.providers).mockResolvedValue([{ ...KANIDM, verified: false, verified_at: null }])
    renderWithProviders(<SingleSignOnSection />)
    const steps = await screen.findByRole('list', { name: 'Setup steps' })
    const items = within(steps).getAllByRole('listitem')
    expect(items).toHaveLength(4)
    expect(items[0]).toHaveTextContent('Choose the provider type')
    expect(items[0]).toHaveTextContent('Done')
    expect(items[1]).toHaveTextContent('Done')
    expect(items[2]).toHaveTextContent('Run a test sign-in')
    expect(items[2]).toHaveTextContent('To do')
    expect(within(items[3]).getByRole('link', { name: 'Require single sign-on' })).toHaveAttribute('href', '#sso-enforcement')
  })

  it('guides the first provider from an empty state', async () => {
    vi.mocked(ssoApi.providers).mockResolvedValue([])
    renderWithProviders(<SingleSignOnSection />)
    expect(await screen.findByText('No identity provider yet')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Add a provider' }))
    expect(screen.getByRole('form', { name: 'Add a provider' })).toBeInTheDocument()
  })

  it('deletes a provider only after the danger confirmation', async () => {
    vi.mocked(ssoApi.remove).mockResolvedValue(undefined)
    renderWithProviders(<SingleSignOnSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Delete Kanidm' }))
    let dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('2 linked accounts lose this sign-in method')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(ssoApi.remove).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('button', { name: 'Delete Kanidm' }))
    dialog = await screen.findByRole('dialog')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Delete provider' }))
    await waitFor(() => expect(ssoApi.remove).toHaveBeenCalledWith(1))
  })

  it('turning off asks first; cancelling changes nothing', async () => {
    renderWithProviders(<SingleSignOnSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Turn off Kanidm' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(ssoApi.update).not.toHaveBeenCalled()
  })

  it('unlinks a sign-in method only after confirmation', async () => {
    vi.mocked(ssoApi.identities).mockResolvedValue([{
      id: 3, provider: 'kanidm', provider_name: 'Kanidm', provider_enabled: true, email_at_link: 'ana@acme.test',
      linked_at: '2026-12-01T10:00:00Z', last_login_at: null,
    }])
    vi.mocked(ssoApi.unlink).mockResolvedValue(undefined)
    renderWithProviders(<LinkedIdentitiesSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Unlink Kanidm' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Unlink' }))
    await waitFor(() => expect(ssoApi.unlink).toHaveBeenCalledWith(3))
    expect(await screen.findByText('Kanidm unlinked.')).toBeInTheDocument()
  })
})

describe('enforcement (M2)', () => {
  const POLICY: SsoPolicy = {
    mode: 'optional', enforced_since: null, pat_max_days: 90, pat_idle_days: 30, sso_fresh_days: 30,
    recovery_override_active: false, verified_providers: [],
    emergency_admins: [], accounts_without_sso: 3,
    blockers: ['No enabled provider is verified. Run a test sign-in on a provider (after its last change).'],
  }

  it('cannot be turned on until it is safe, and says why', async () => {
    vi.mocked(ssoApi.policy).mockResolvedValue(POLICY)
    renderWithProviders(<SsoEnforcementSection />)
    const button = await screen.findByRole('button', { name: 'Require single sign-on' })
    expect(button).toHaveAttribute('aria-disabled', 'true')
    expect(screen.getByText(/No enabled provider is verified/)).toBeInTheDocument()
    expect(screen.getByText(/None yet/)).toBeInTheDocument()
    expect(screen.getByText(/CHECKGATE_SSO_RECOVERY=admin-password/)).toBeInTheDocument()
  })

  it('warns about the recovery override and shows emergency administrators', async () => {
    vi.mocked(ssoApi.policy).mockResolvedValue({
      ...POLICY, mode: 'required', enforced_since: '2026-12-11T10:00:00Z', blockers: [],
      recovery_override_active: true,
      emergency_admins: [{ id: 1, email: 'ops@acme.test', name: 'Ops', usable: true },
        { id: 2, email: 'old@acme.test', name: 'Old', usable: false }],
    })
    renderWithProviders(<SsoEnforcementSection />)
    expect(await screen.findByText('Required')).toBeInTheDocument()
    expect(screen.getByText(/recovery override/)).toBeInTheDocument()
    expect(screen.getByText('Cannot sign in')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Make optional' })).not.toHaveAttribute('aria-disabled')
  })

  it('requires single sign-on only after a danger confirmation', async () => {
    vi.mocked(ssoApi.policy).mockResolvedValue({ ...POLICY, blockers: [], emergency_admins: [{ id: 1, email: 'ops@acme.test', name: 'Ops', usable: true }] })
    vi.mocked(ssoApi.setPolicy).mockResolvedValue({ mode: 'required', accounts_signed_out: 2, you_were_signed_out: false })
    renderWithProviders(<SsoEnforcementSection />)
    await userEvent.click(await screen.findByRole('button', { name: 'Require single sign-on' }))
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('3 accounts have no linked sign-in yet')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Require single sign-on' }))
    await waitFor(() => expect(ssoApi.setPolicy).toHaveBeenCalledWith({ mode: 'required' }))
    expect(await screen.findByText(/2 accounts were signed out/)).toBeInTheDocument()
  })
})
