import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Groups, { memberSource } from './Groups'
import { ProjectGroups } from '../components/ProjectGroups'
import { RecoveryRequests } from '../components/UserAccess'
import { ProviderProvisioning, provisionReasonText, syncStatusText } from '../components/ProviderProvisioning'
import { groupsApi, ssoApi, userApi, type GroupSummary, type RoleInfo } from '../api'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    groupsApi: {
      list: vi.fn(),
      get: vi.fn(),
      create: vi.fn(),
      update: vi.fn(),
      remove: vi.fn(),
      addMember: vi.fn(),
      removeMember: vi.fn(),
      projectGroups: vi.fn(),
      candidates: vi.fn(),
      setGrant: vi.fn(),
      removeGrant: vi.fn(),
      projectAccess: vi.fn(),
      userAccess: vi.fn(),
      clearExternal: vi.fn(),
    },
    userApi: { list: vi.fn() },
    ssoApi: {
      buttons: vi.fn().mockResolvedValue([]),
      identities: vi.fn().mockResolvedValue([]),
      reauthenticate: vi.fn(),
      recoveryRequests: vi.fn(),
      approveRecovery: vi.fn(),
      rejectRecovery: vi.fn(),
      provisioning: vi.fn(),
      setProvisioning: vi.fn(),
      addMapping: vi.fn(),
      removeMapping: vi.fn(),
    },
  }
})

const ENG: GroupSummary = {
  id: 1, name: 'Engineering', description: 'Builds things', manual_members: 2,
  external_members: 5, projects: 1, mappings: 1, updated_at: '',
}
const VIEWER: RoleInfo = { id: 1, key: 'viewer', builtin: true, name: 'Viewer', description: '', permissions: ['project.read'], updated_at: '' }
const EDITOR: RoleInfo = { id: 2, key: 'editor', builtin: true, name: 'Editor', description: '', permissions: ['project.read', 'flag.write'], updated_at: '' }

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(groupsApi.list).mockResolvedValue([ENG])
  vi.mocked(userApi.list).mockResolvedValue([])
})

describe('Groups page', () => {
  it('lists groups with where their members come from', async () => {
    render(<Groups />)
    expect(await screen.findByText('Engineering')).toBeInTheDocument()
    expect(screen.getByText(/2 added by hand · 5 from sign-in · 1 project/)).toBeInTheDocument()
    expect(screen.getByText(/never make anyone a workspace administrator/)).toBeInTheDocument()
  })

  it('creates a group', async () => {
    vi.mocked(groupsApi.create).mockResolvedValue({ ...ENG, id: 2, name: 'Ops' })
    render(<Groups />)
    await userEvent.click(await screen.findByRole('button', { name: /New group/ }))
    await userEvent.type(screen.getByLabelText('Name'), 'Ops')
    await userEvent.click(screen.getByRole('button', { name: 'Create group' }))
    await waitFor(() => expect(groupsApi.create).toHaveBeenCalledWith({ name: 'Ops', description: '' }))
  })

  it('explains membership sources in plain words', () => {
    expect(memberSource({ source: 'manual', provider: null, expires_at: null, expired: false }))
      .toBe('Added by an administrator')
    expect(memberSource({ source: 'provider', provider: 'kanidm', expires_at: '2026-12-13T10:00:00Z', expired: false }))
      .toMatch(/^From sign-in with kanidm, until /)
    expect(memberSource({ source: 'provider', provider: 'kanidm', expires_at: '2026-12-13T10:00:00Z', expired: true }))
      .toMatch(/lapsed/)
  })
})

describe('Group roles in a project', () => {
  it('shows each group role and the server refusal in plain words', async () => {
    vi.mocked(groupsApi.projectGroups).mockResolvedValue([
      { group_id: 1, group_name: 'Engineering', project_id: 'p', project_name: 'Web', role: 'editor', role_id: 2, role_name: 'Editor' },
    ])
    vi.mocked(groupsApi.candidates).mockResolvedValue([])
    vi.mocked(groupsApi.setGrant).mockRejectedValue(
      new Error('You are in this group, so you cannot change its role. Ask another project admin or a workspace admin.'),
    )
    render(<ProjectGroups projectId="p" roles={[VIEWER, EDITOR]} canManage />)
    const select = await screen.findByLabelText('Role of group Engineering')
    await userEvent.selectOptions(select, '1')
    expect(await screen.findByRole('alert')).toHaveTextContent('You are in this group')
  })
})

describe('Administrator recovery', () => {
  it('approves without ever showing the link to the approver', async () => {
    vi.mocked(ssoApi.recoveryRequests).mockResolvedValue([{
      id: 7, user_id: 3, user_email: 'ann@acme.test', user_name: 'Ann', requested_by: 1,
      requested_by_email: 'admin@acme.test', created_at: '', expires_at: '2026-12-13T10:00:00Z',
      status: 'pending', decided_by_email: null, can_approve: true,
    }])
    vi.mocked(ssoApi.approveRecovery).mockResolvedValue(undefined)
    render(<RecoveryRequests refreshKey={0} />)
    await userEvent.click(await screen.findByRole('button', { name: 'Approve' }))
    expect(await screen.findByText(/The link the requester holds for ann@acme.test works now/)).toBeInTheDocument()
    expect(screen.queryByText(/sso-invite#/)).not.toBeInTheDocument()
  })

  it('offers no approval to the requester or the account itself', async () => {
    vi.mocked(ssoApi.recoveryRequests).mockResolvedValue([{
      id: 7, user_id: 3, user_email: 'ann@acme.test', user_name: 'Ann', requested_by: 1,
      requested_by_email: 'admin@acme.test', created_at: '', expires_at: '2026-12-13T10:00:00Z',
      status: 'pending', decided_by_email: null, can_approve: false,
    }])
    render(<RecoveryRequests refreshKey={0} />)
    expect(await screen.findByText('Ann')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument()
  })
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
    vi.mocked(ssoApi.provisioning).mockResolvedValue({
      provider_id: 4, slug: 'kc', preset: 'keycloak', jit_mode: 'off', jit_values: [],
      group_grant_hours: 24, groups_claim: 'groups', roles_claim: null, tenant_restricted: false,
      mappings: [{ id: 1, claim: 'groups', value: '/eng', group_id: 1, group_name: 'Engineering' }],
      sync: [{ status: 'claim_incomplete', people: 2 }], recent: [],
    })
    render(<ProviderProvisioning providerId={4} />)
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
    render(<ProviderProvisioning providerId={5} />)
    expect(await screen.findByText(/Google Workspace does not send groups/)).toBeInTheDocument()
    expect(screen.getByRole('radio', { name: /Everyone from your organization/ })).toBeChecked()
  })
})
