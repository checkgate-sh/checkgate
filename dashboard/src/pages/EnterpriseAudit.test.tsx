import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { renderWithProviders } from '../test/render'
import EnterpriseAudit, { actionLabel, actorText, auditErrorText, changedFields, CATEGORY_LABELS, periodText, retentionChoices, targetText } from './EnterpriseAudit'
import { ApiError, auditLogApi, auditQuery, type AuditEvent, type AuditSettings } from '../api'

vi.mock('../api', async () => {
  const actual = await vi.importActual<typeof import('../api')>('../api')
  return {
    ...actual,
    auditLogApi: {
      search: vi.fn(),
      get: vi.fn(),
      settings: vi.fn(),
      setRetention: vi.fn(),
      exportToFile: vi.fn(),
      exportUrl: vi.fn(),
    },
  }
})

const auth = { session: { user: { name: 'Admin', role: 'admin' } } }
vi.mock('../context/AuthContext', () => ({ useAuth: () => auth }))

const project = { id: 'p1', name: 'Web', permissions: [] as string[] }
const other = { id: 'p2', name: 'Billing', permissions: [] as string[] }
vi.mock('../context/ProjectContext', () => ({ useProject: () => ({ activeProject: project, projects: [project, other] }) }))

const SETTINGS: AuditSettings = {
  retention_days: null,
  source: 'default',
  editable: true,
  min_days: 30,
  max_days: 3650,
  last_purge_at: null,
  workspace_access: true,
  page_limit: 200,
  export_max_days: 31,
  export_max_rows: 1_000_000,
  categories: [{ id: 'flags', actions: ['flag.update'] }, { id: 'authentication', actions: ['auth.login'] }],
}

function event(over: Partial<AuditEvent> = {}): AuditEvent {
  return {
    id: 7,
    occurred_at: '2026-12-13T10:00:00Z',
    category: 'flags',
    action: 'flag.update',
    outcome: 'success',
    actor: { type: 'user', id: 3, display: 'ed@acme.test', current: 'edward@acme.test', deleted: false, auth_method: 'session', credential_id: 9 },
    client: { ip: '10.0.0.1', user_agent: 'Firefox' },
    target: { type: 'flag', id: 'checkout' },
    project: { id: 'p1', name: 'Web' },
    environment: { id: 'e1', name: 'Production' },
    has_details: true,
    ...over,
  }
}

function renderPage() {
  return renderWithProviders(<EnterpriseAudit />, { route: '/audit-log' })
}

beforeEach(() => {
  vi.clearAllMocks()
  auth.session.user.role = 'admin'
  project.permissions = []
  vi.mocked(auditLogApi.settings).mockResolvedValue(SETTINGS)
  vi.mocked(auditLogApi.search).mockResolvedValue({ events: [event()], next_cursor: null, scope: 'workspace' })
})

describe('labels', () => {
  it('describes every action in plain words, never the raw code', () => {
    const codes = [
      'auth.login', 'admin.service_account.token.create', 'project.group_grant.remove', 'flag.update',
      'change_request.approve', 'admin.idp.group_mapping.delete', 'audit.retention.purge', 'env.policy.update',
    ]
    for (const c of codes) {
      const label = actionLabel(c)
      expect(label).not.toContain('.')
      expect(label).not.toContain('_')
      expect(label.length).toBeGreaterThan(5)
    }
    expect(actionLabel('admin.service_account.token.create')).toBe('Service account token created')
    expect(actionLabel('flag.update')).toBe('Flag changed')
    expect(Object.keys(CATEGORY_LABELS)).toContain('credentials')
  })

  it('keeps attribution after renaming and deletion', () => {
    expect(actorText(event())).toBe('ed@acme.test (now edward@acme.test)')
    expect(actorText(event({ actor: { ...event().actor, deleted: true, current: null } }))).toBe('ed@acme.test (deleted)')
    expect(actorText(event({ actor: { ...event().actor, type: 'system', display: 'scheduler', id: null } }))).toBe('Checkgate (scheduler)')
  })

  it('lists changed fields', () => {
    expect(changedFields({ a: 1, b: [1] }, { a: 1, b: [2], c: true })).toEqual(['b', 'c'])
    expect(changedFields(null, { a: 1 })).toEqual([])
  })

  it('explains permission errors', () => {
    expect(auditErrorText(new ApiError('x', 403, 'project_required'))).toMatch(/Choose a project/)
    expect(auditErrorText(new ApiError('x', 403, 'forbidden'))).toMatch(/permission/)
    expect(auditErrorText(new ApiError('x', 503, 'query_timeout'))).toMatch(/shorter date range/)
  })

  it('builds queries without empty values', () => {
    expect(auditQuery({ projectId: 'p1', q: '  ', category: '' }, { limit: '50' })).toBe('?project_id=p1&limit=50')
    expect(auditQuery({})).toBe('')
  })
})

describe('Audit log page', () => {
  it('shows workspace events to administrators, with details on click', async () => {
    vi.mocked(auditLogApi.get).mockResolvedValue({
      ...event(),
      details: { before: { enabled: false }, after: { enabled: true }, flag_audit_id: 5 },
    })
    renderPage()
    expect(await screen.findByText('Flag changed')).toBeInTheDocument()
    expect(auditLogApi.search).toHaveBeenCalledWith(expect.objectContaining({ projectId: undefined }), undefined)
    await userEvent.click(screen.getByText('Flag changed'))
    expect(await screen.findByRole('heading', { name: 'Before and after' })).toBeInTheDocument()
    expect(screen.getByText(/^Changed:/).parentElement).toHaveTextContent('enabled')
    expect(screen.getByText(/10.0.0.1/)).toBeInTheDocument()
  })

  it('switches to the project and applies filters', async () => {
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.click(screen.getByRole('tab', { name: /Project: Web/ }))
    await waitFor(() => expect(auditLogApi.search).toHaveBeenLastCalledWith(expect.objectContaining({ projectId: 'p1' }), undefined))
    await userEvent.type(screen.getByLabelText('Search'), 'checkout')
    await userEvent.selectOptions(screen.getByLabelText('Result'), 'denied')
    await userEvent.click(screen.getByRole('button', { name: /Apply/ }))
    await waitFor(() => expect(auditLogApi.search).toHaveBeenLastCalledWith(
      expect.objectContaining({ projectId: 'p1', q: 'checkout', outcome: 'denied' }), undefined))
  })

  it('lets administrators pick another project without the top bar', async () => {
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.click(screen.getByRole('tab', { name: /Project: Web/ }))
    await userEvent.selectOptions(await screen.findByLabelText('Project'), 'p2')
    await waitFor(() => expect(auditLogApi.search).toHaveBeenLastCalledWith(expect.objectContaining({ projectId: 'p2' }), undefined))
    expect(screen.getByRole('tab', { name: /Project: Billing/ })).toBeInTheDocument()
  })

  it('names what was affected in words', () => {
    expect(targetText({ type: 'user', id: '12' })).toBe('Account #12')
    expect(targetText({ type: 'flag', id: 'checkout' })).toBe('Flag checkout')
    expect(targetText({ type: 'workspace', id: null })).toBe('Workspace')
    expect(actionLabel('project.group_grant.remove')).toBe("Group's project access removed")
    expect(actionLabel('admin.service_account.token.create')).toBe('Service account token created')
  })

  it('pages with the cursor', async () => {
    vi.mocked(auditLogApi.search).mockResolvedValueOnce({ events: [event()], next_cursor: 'c2', scope: 'workspace' })
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.click(screen.getByRole('button', { name: 'Older' }))
    await waitFor(() => expect(auditLogApi.search).toHaveBeenLastCalledWith(expect.anything(), 'c2'))
    expect(screen.getByText('Page 2')).toBeInTheDocument()
  })

  it('tells a member without audit permission so, without calling the API', async () => {
    auth.session.user.role = 'viewer'
    project.permissions = ['project.read']
    renderPage()
    expect(await screen.findByText(/cannot read this project's audit log/)).toBeInTheDocument()
    expect(auditLogApi.search).not.toHaveBeenCalled()
  })

  it('shows members their project only, without the client of others', async () => {
    auth.session.user.role = 'viewer'
    project.permissions = ['project.read', 'audit.read']
    vi.mocked(auditLogApi.search).mockResolvedValue({ events: [event({ client: null, has_details: false })], next_cursor: null, scope: 'project' })
    renderPage()
    await screen.findByText('Flag changed')
    expect(screen.queryByRole('tablist')).not.toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'How long events are kept' })).not.toBeInTheDocument()
    expect(auditLogApi.search).toHaveBeenCalledWith(expect.objectContaining({ projectId: 'p1' }), undefined)
    await userEvent.click(screen.getByText('Flag changed'))
    expect(await screen.findByText(/Only workspace administrators see where/)).toBeInTheDocument()
  })

  it('applies a longer period at once', async () => {
    vi.mocked(auditLogApi.settings).mockResolvedValue({ ...SETTINGS, retention_days: 90, source: 'workspace' })
    vi.mocked(auditLogApi.setRetention).mockResolvedValue({ ...SETTINGS, retention_days: 365, source: 'workspace' })
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.selectOptions(screen.getByLabelText('Keep events for'), '365')
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(auditLogApi.setRetention).toHaveBeenCalledWith(365))
    expect(await screen.findByText('Events are kept for 1 year.')).toBeInTheDocument()
  })

  it('asks for approval before a shorter period, and shows it waiting', async () => {
    vi.mocked(auditLogApi.setRetention).mockResolvedValue({
      ...SETTINGS,
      pending_reduction: { id: 4, retention_days: 90, requested_by: 1, requested_by_name: 'Admin', created_at: '2026-12-13T10:00:00Z', expires_at: '2026-12-20T10:00:00Z' },
      retention_request: { id: 4, status: 'pending', retention_days: 90, message: 'x' },
    })
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.selectOptions(screen.getByLabelText('Keep events for'), '90')
    await userEvent.click(screen.getByRole('button', { name: 'Ask for approval' }))
    const dialog = await screen.findByRole('dialog', { name: /Ask to keep events for 90 days/ })
    expect(dialog).toHaveTextContent(/another workspace administrator/i)
    expect(auditLogApi.setRetention).not.toHaveBeenCalled()
    await userEvent.click(within(dialog).getByRole('button', { name: 'Ask for approval' }))
    await waitFor(() => expect(auditLogApi.setRetention).toHaveBeenCalledWith(90))
    expect(await screen.findByText(/Waiting for approval: keep events for 90 days/)).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Open Approvals' })).toHaveAttribute('href', '/approvals')
    expect(screen.getByText('Events are kept forever.')).toBeInTheDocument()
  })

  it('cancelling the confirmation changes nothing', async () => {
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.selectOptions(screen.getByLabelText('Keep events for'), '30')
    await userEvent.click(screen.getByRole('button', { name: 'Ask for approval' }))
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }))
    expect(auditLogApi.setRetention).not.toHaveBeenCalled()
  })

  it('offers exactly the periods the server accepts', () => {
    expect(retentionChoices({ min_days: 30, max_days: 3650, retention_days: null })).toEqual([30, 90, 180, 365, 730, 1095, 1825, 3650])
    expect(retentionChoices({ min_days: 30, max_days: 3650, retention_days: 400 })).toContain(400)
    expect(retentionChoices({ min_days: 60, max_days: 400, retention_days: null })).toEqual([90, 180, 365])
    expect(periodText(3650)).toBe('10 years')
    expect(periodText(45)).toBe('45 days')
    expect(periodText(null)).toBe('forever')
  })

  it('shows an operator-set period as read-only', async () => {
    vi.mocked(auditLogApi.settings).mockResolvedValue({ ...SETTINGS, retention_days: 400, source: 'operator', editable: false })
    renderPage()
    expect(await screen.findByText(/server operator sets this/)).toBeInTheDocument()
    expect(screen.queryByLabelText('Keep events for')).not.toBeInTheDocument()
  })

  it('explains a refused export', async () => {
    vi.mocked(auditLogApi.exportToFile).mockRejectedValue(new ApiError('too big', 422, 'export_too_large'))
    renderPage()
    await screen.findByText('Flag changed')
    const exportButton = screen.getByRole('button', { name: /^Export$/ })
    await userEvent.click(exportButton)
    expect(await screen.findByRole('alert')).toHaveTextContent(/export is too large/)
    // The button that started it keeps focus.
    expect(screen.getByRole('button', { name: /^Export$/ })).toBe(exportButton)
    expect(exportButton).toHaveFocus()
    expect(auditLogApi.exportToFile).toHaveBeenCalledWith(
      expect.objectContaining({ from: expect.any(String) }),
      'csv',
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    )
  })

  it('streams the export and reports its size', async () => {
    vi.mocked(auditLogApi.exportToFile).mockImplementation(async (_f, _fmt, opts) => {
      opts?.onProgress?.(2048)
      return { mode: 'stream', bytes: 3 * 1024 * 1024 }
    })
    renderPage()
    await screen.findByText('Flag changed')
    await userEvent.selectOptions(screen.getByLabelText('Export format'), 'ndjson')
    await userEvent.click(screen.getByRole('button', { name: /^Export$/ }))
    expect(await screen.findByText('Export saved (3.0 MB).')).toBeInTheDocument()
    expect(auditLogApi.exportToFile).toHaveBeenCalledWith(expect.anything(), 'ndjson', expect.objectContaining({ suggestedName: expect.stringMatching(/\.ndjson$/) }))
  })

  it('puts Export next to Apply, in the filters', async () => {
    renderPage()
    await screen.findByText('Flag changed')
    const filters = screen.getByRole('form', { name: 'Filters' })
    const apply = within(filters).getByRole('button', { name: 'Apply' })
    const exportGroup = within(filters).getByRole('group', { name: 'Export' })
    expect(within(exportGroup).getByRole('button', { name: /^Export$/ })).toBeInTheDocument()
    expect(apply.parentElement?.parentElement).toBe(exportGroup.parentElement)
  })

  it('cancels a running export and gives focus back to the Export button', async () => {
    vi.mocked(auditLogApi.exportToFile).mockImplementation((_f, _fmt, opts) => new Promise(resolve => {
      opts?.onProgress?.(4096)
      opts?.signal?.addEventListener('abort', () => resolve({ mode: 'cancelled', bytes: 4096 }))
    }))
    renderPage()
    await screen.findByText('Flag changed')
    const exportButton = screen.getByRole('button', { name: /^Export$/ })
    await userEvent.click(exportButton)
    expect(await screen.findByRole('button', { name: /Exporting… 4 KB/ })).toHaveAttribute('aria-busy', 'true')
    await userEvent.click(screen.getByRole('button', { name: 'Cancel export' }))
    expect(await screen.findByText('Export canceled; the partial file was discarded.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Cancel export' })).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: /^Export$/ })).toHaveFocus()
  })
})
