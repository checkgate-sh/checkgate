import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { ProviderProvisioning, provisionReasonText, syncStatusText } from './ProviderProvisioning'
import { renderWithProviders } from '../test/render'
import { groupsApi, ssoApi, type Provisioning } from '../api'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    groupsApi: { list: vi.fn() },
    ssoApi: {
      buttons: vi.fn().mockResolvedValue([]),
      identities: vi.fn().mockResolvedValue([]),
      reauthenticate: vi.fn(),
      provisioning: vi.fn(),
      setProvisioning: vi.fn(),
      addMapping: vi.fn(),
      removeMapping: vi.fn(),
    },
  }
})

const KEYCLOAK: Provisioning = {
  provider_id: 4, slug: 'kc', preset: 'keycloak', jit_mode: 'off', jit_values: [],
  group_grant_hours: 24, groups_claim: 'groups', roles_claim: null, tenant_restricted: false,
  mappings: [{ id: 1, claim: 'groups', value: '/eng', group_id: 1, group_name: 'Engineering' }],
  sync: [{ status: 'claim_incomplete', people: 2 }], recent: [],
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(groupsApi.list).mockResolvedValue([
    { id: 1, name: 'Engineering', description: '', manual_members: 0, external_members: 0, projects: 0, mappings: 1, updated_at: '' },
  ])
  vi.mocked(ssoApi.provisioning).mockResolvedValue(KEYCLOAK)
})

describe('Provider groups and new accounts', () => {
  it('keeps internal codes off the screen', () => {
    const statuses = ['ok', 'no_mappings', 'claim_absent', 'claim_incomplete', 'claim_invalid',
      'claim_not_configured', 'stale_token', 'skipped_emergency', 'pending']
    const reasons = ['jit_not_admitted', 'jit_claim_unusable', 'jit_email_missing', 'jit_email_in_use']
    for (const text of [...statuses.map(syncStatusText), ...reasons.map(provisionReasonText)]) {
      expect(text).not.toMatch(/jit_|claim_|_token|_emergency|overage|JIT/)
      expect(text.length).toBeGreaterThan(5)
    }
  })

  it('offers organization-wide accounts only where the preset restricts the tenant', async () => {
    renderWithProviders(<ProviderProvisioning providerId={4} />)
    expect(await screen.findByRole('button', { name: 'Remove mapping /eng to Engineering' })).toBeInTheDocument()
    expect(screen.getByRole('radio', { name: /Everyone from your organization/ })).toBeDisabled()
    expect(screen.getByRole('radio', { name: /Nobody/ })).toBeChecked()
    expect(screen.getByText(/2 people: The provider sent an incomplete group list/)).toBeInTheDocument()
  })

  it('tells Google administrators to add people by hand', async () => {
    vi.mocked(ssoApi.provisioning).mockResolvedValue({
      provider_id: 5, slug: 'g', preset: 'google', jit_mode: 'tenant', jit_values: [],
      group_grant_hours: 24, groups_claim: null, roles_claim: null, tenant_restricted: true,
      mappings: [], sync: [], recent: [],
    })
    renderWithProviders(<ProviderProvisioning providerId={5} />)
    expect(await screen.findByText(/Google Workspace does not send groups/)).toBeInTheDocument()
    expect(screen.getByRole('radio', { name: /Everyone from your organization/ })).toBeChecked()
  })

  it('labels every control', async () => {
    renderWithProviders(<ProviderProvisioning providerId={4} />)
    expect(await screen.findByLabelText('Hours group access lasts after each sign-in')).toHaveValue(24)
    expect(screen.getByLabelText('Claim')).toBeInTheDocument()
    expect(screen.getByLabelText('Value at the provider')).toBeInTheDocument()
    expect(screen.getByLabelText('Checkgate group')).toBeInTheDocument()
  })

  it('removes a mapping only after the danger confirmation', async () => {
    vi.mocked(ssoApi.removeMapping).mockResolvedValue(undefined)
    renderWithProviders(<ProviderProvisioning providerId={4} />)
    await userEvent.click(await screen.findByRole('button', { name: 'Remove mapping /eng to Engineering' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(ssoApi.removeMapping).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('button', { name: 'Remove mapping /eng to Engineering' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Remove mapping' }))
    await waitFor(() => expect(ssoApi.removeMapping).toHaveBeenCalledWith(4, 1))
  })

  it('saves who gets an account and says so', async () => {
    vi.mocked(ssoApi.provisioning).mockResolvedValue({ ...KEYCLOAK, jit_mode: 'claim', jit_values: ['/a'] })
    vi.mocked(ssoApi.setProvisioning).mockResolvedValue({})
    renderWithProviders(<ProviderProvisioning providerId={4} />)
    const values = await screen.findByLabelText('Groups or roles that admit new accounts')
    await userEvent.type(values, '{enter}/b')
    await userEvent.click(screen.getByRole('button', { name: 'Save new-account settings' }))
    await waitFor(() => expect(ssoApi.setProvisioning).toHaveBeenCalledWith(4, { jit_mode: 'claim', jit_values: ['/a', '/b'], group_grant_hours: 24 }))
    expect(await screen.findByText('Saved.')).toBeInTheDocument()
  })
})
