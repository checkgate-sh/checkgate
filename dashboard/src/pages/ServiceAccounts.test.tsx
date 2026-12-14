import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import ServiceAccounts, { usageExamples } from './ServiceAccounts'
import { renderWithProviders } from '../test/render'
import {
  projectsApi,
  rolesApi,
  serviceAccountsApi,
  type ServiceAccountDetail,
  type ServiceAccountSummary,
} from '../api'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    serviceAccountsApi: {
      list: vi.fn(),
      get: vi.fn(),
      create: vi.fn(),
      update: vi.fn(),
      disable: vi.fn(),
      enable: vi.fn(),
      remove: vi.fn(),
      setGrant: vi.fn(),
      removeGrant: vi.fn(),
      createToken: vi.fn(),
      rotateToken: vi.fn(),
      revokeToken: vi.fn(),
      revokeTokens: vi.fn(),
    },
    rolesApi: { list: vi.fn(), permissions: vi.fn() },
    projectsApi: { list: vi.fn() },
    ssoApi: { buttons: vi.fn().mockResolvedValue([]), identities: vi.fn().mockResolvedValue([]), reauthenticate: vi.fn() },
  }
})

vi.mock('../context/ProjectContext', () => ({
  useProject: () => ({ projects: [{ id: 'p1', name: 'Web' }] }),
}))

const SUMMARY: ServiceAccountSummary = {
  id: 41, name: 'deploy-pipeline', description: 'GitHub Actions', status: 'active', disabled_at: null,
  created_at: '2026-12-12T10:00:00Z', created_by: 'Admin', updated_at: '2026-12-12T10:00:00Z',
  projects: 1, tokens: 1, last_used_at: null, next_expiry: '2027-03-12T10:00:00Z',
}

const DETAIL: ServiceAccountDetail = {
  ...SUMMARY,
  grants: [{
    project_id: 'p1', project_name: 'Web', role: 'admin', role_id: 3, role_name: 'Project admin',
    permissions: ['project.read', 'flag.write'],
    withheld: ['change.approve', 'sdk_key.manage'],
  }],
  token_list: [{
    id: 9, name: 'ci', prefix: 'cgs_0123abcd…', scope: 'read_write', created_at: '2026-12-12T10:00:00Z',
    created_by: 'Admin', expires_at: '2027-03-12T10:00:00Z', expired: false, last_used_at: null,
    rotated_from: null, replaced_at: null,
  }],
  ceiling: ['project.read', 'flag.write'],
}

const SECRET = 'cgs_' + 'f'.repeat(64)

beforeEach(() => {
  vi.mocked(serviceAccountsApi.list).mockResolvedValue([SUMMARY])
  vi.mocked(serviceAccountsApi.get).mockResolvedValue(DETAIL)
  vi.mocked(rolesApi.list).mockResolvedValue([])
  vi.mocked(rolesApi.permissions).mockResolvedValue([
    { id: 'change.approve', scope: 'project', description: 'Approve or reject other people\'s change requests', grantable: true },
    { id: 'flag.write', scope: 'project', description: 'Change flags in unprotected environments', grantable: true },
  ] as never)
  vi.mocked(projectsApi.list).mockResolvedValue([{ id: 'p1', name: 'Web' }] as never)
})

describe('Service accounts', () => {
  it('shows status, access, what is withheld and token metadata, never a token value', async () => {
    renderWithProviders(<ServiceAccounts />)
    await userEvent.click(await screen.findByRole('button', { name: /^deploy-pipeline/ }))
    const access = await screen.findByRole('region', { name: 'Project access' })
    expect(within(access).getByText(/Project admin/)).toBeInTheDocument()
    expect(within(access).getByText(/Never, whatever the role:/).parentElement).toHaveTextContent(/Never, whatever the role: Approve or reject/)
    expect(access.textContent).not.toMatch(/sdk_key\.manage|change\.approve|flag\.write/)
    const tokens = screen.getByRole('region', { name: 'Tokens' })
    expect(within(tokens).getByText('cgs_0123abcd…')).toBeInTheDocument()
    expect(within(tokens).getByText(/Never used/)).toBeInTheDocument()
    expect(screen.queryByText(SECRET)).not.toBeInTheDocument()
    expect(screen.getByText('Active')).toBeInTheDocument()
  })

  it('shows a new token once, outside any live region, with copy and usage tabs, then forgets it', async () => {
    vi.mocked(serviceAccountsApi.createToken).mockResolvedValue({
      id: 10, service_account_id: 41, name: 'terraform', token: SECRET, prefix: 'cgs_ffffffff…',
      scope: 'read_write', created_at: '2026-12-12T10:00:00Z', expires_at: '2027-03-12T10:00:00Z', rotated_from: null,
    })
    renderWithProviders(<ServiceAccounts />)
    await userEvent.click(await screen.findByRole('button', { name: /^deploy-pipeline/ }))
    await userEvent.type(await screen.findByLabelText('Token name'), 'terraform')
    await userEvent.click(screen.getByRole('button', { name: /New token/ }))
    const value = await screen.findByText(SECRET)
    expect(value.closest('[aria-live], [role="status"], [role="alert"]')).toBeNull()
    expect(serviceAccountsApi.createToken).toHaveBeenCalledWith(41, { name: 'terraform', scope: 'read_only', expires_in_days: 90 })
    expect(screen.getByRole('button', { name: 'Copy token' })).toBeInTheDocument()
    await userEvent.click(screen.getByRole('tab', { name: 'Terraform' }))
    expect(screen.getByRole('tabpanel')).toHaveTextContent('server_url')
    await userEvent.click(screen.getByRole('button', { name: 'I have stored it' }))
    expect(screen.queryByText(SECRET)).not.toBeInTheDocument()
  })

  it('explains the three credential kinds, this one highlighted', async () => {
    renderWithProviders(<ServiceAccounts />)
    const kinds = await screen.findByRole('list', { name: 'Kinds of credentials' })
    const current = within(kinds).getAllByRole('listitem').find(li => li.getAttribute('aria-current') === 'true')
    expect(current).toHaveTextContent('Service account token')
  })

  it('asks before revoking a token and before disabling the account', async () => {
    vi.mocked(serviceAccountsApi.revokeToken).mockResolvedValue(undefined)
    renderWithProviders(<ServiceAccounts />)
    await userEvent.click(await screen.findByRole('button', { name: /^deploy-pipeline/ }))
    await userEvent.click(await screen.findByRole('button', { name: 'Revoke ci' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(serviceAccountsApi.revokeToken).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('button', { name: 'Revoke ci' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Revoke token' }))
    await waitFor(() => expect(serviceAccountsApi.revokeToken).toHaveBeenCalledWith(41, 9))

    await userEvent.click(screen.getByRole('button', { name: 'Disable' }))
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(serviceAccountsApi.disable).not.toHaveBeenCalled()
  })

  it('rotates with a chosen grace period', async () => {
    vi.mocked(serviceAccountsApi.rotateToken).mockResolvedValue({
      id: 11, service_account_id: 41, name: 'ci', token: SECRET, prefix: 'cgs_ffffffff…',
      scope: 'read_write', created_at: '2026-12-12T10:00:00Z', expires_at: '2027-03-12T10:00:00Z', rotated_from: 9,
    })
    renderWithProviders(<ServiceAccounts />)
    await userEvent.click(await screen.findByRole('button', { name: /^deploy-pipeline/ }))
    await userEvent.click(await screen.findByRole('button', { name: 'Rotate ci' }))
    const dialog = screen.getByRole('dialog', { name: 'Rotate "ci"?' })
    await userEvent.selectOptions(within(dialog).getByLabelText('When the old token ends'), '60')
    await userEvent.click(within(dialog).getByRole('button', { name: 'Rotate' }))
    await waitFor(() => expect(serviceAccountsApi.rotateToken).toHaveBeenCalledWith(41, 9, 60))
    expect(await screen.findByText(/replaces the old one/)).toBeInTheDocument()
  })

  it('usage examples carry the server address and never a token', () => {
    const all = usageExamples('https://flags.acme.test', null)
    expect(all.map(e => e.label)).toEqual(['CI/CD', 'CLI', 'Terraform', 'Kubernetes'])
    for (const e of all) {
      expect(e.code).toContain('https://flags.acme.test')
      expect(e.code).not.toMatch(/cgs_[0-9a-f]{8}/)
    }
  })
})
