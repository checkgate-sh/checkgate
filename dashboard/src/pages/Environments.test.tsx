import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import Environments from './Environments'
import { renderWithProviders } from '../test/render'
import { P } from '../permissions'

vi.mock('../api', () => ({ projectsApi: { setProtected: vi.fn() } }))

const env = {
  environments: [
    { id: 'e1', name: 'Development', slug: 'development', color: '#4f46e5', is_default: true, created_at: '', require_approval: false, protected: false },
    { id: 'e2', name: 'Production', slug: 'production', color: '#ef4444', is_default: false, created_at: '', require_approval: true, protected: true },
  ],
  loading: false,
  error: null as string | null,
  reload: vi.fn(),
}
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => env }))

const auth = { session: { user: { role: 'admin' } } }
vi.mock('../context/AuthContext', () => ({ useAuth: () => auth }))

const project = { id: 'p1', name: 'Web shop', permissions: [] as string[] }
vi.mock('../context/ProjectContext', () => ({ useProject: () => ({ activeProject: project, projects: [project] }) }))

const fetchMock = vi.fn()

beforeEach(() => {
  vi.clearAllMocks()
  env.loading = false
  env.error = null
  auth.session.user.role = 'admin'
  project.permissions = []
  vi.stubGlobal('fetch', fetchMock)
})

afterEach(() => vi.unstubAllGlobals())

describe('Environments page', () => {
  it('shows a loading state, not an empty list, while environments load', () => {
    env.loading = true
    renderWithProviders(<Environments />)
    expect(screen.getByRole('status')).toHaveTextContent(/loading environments/i)
    expect(screen.queryByText(/no environments yet/i)).not.toBeInTheDocument()
  })

  it('states each environment status in words', () => {
    renderWithProviders(<Environments />)
    const prod = screen.getByRole('row', { name: /production/i })
    expect(within(prod).getByText('Protected')).toBeInTheDocument()
    expect(within(prod).getByText('Needs approval')).toBeInTheDocument()
    expect(within(screen.getByRole('row', { name: /development/i })).getByText('Default')).toBeInTheDocument()
  })

  it('reports a failed change of the default environment', async () => {
    const user = userEvent.setup()
    fetchMock.mockResolvedValue(new Response('', { status: 500 }))
    renderWithProviders(<Environments />)

    await user.click(screen.getByRole('button', { name: 'Make Production the default environment' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/not made the default.*500/)
    expect(env.reload).not.toHaveBeenCalled()
  })

  it('asks before turning approval off, and does nothing when cancelled', async () => {
    const user = userEvent.setup()
    renderWithProviders(<Environments />)

    await user.click(screen.getByRole('button', { name: 'Stop requiring approval in Production' }))
    const dialog = await screen.findByRole('dialog')
    expect(within(dialog).getByRole('button', { name: 'Stop requiring approval' })).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it('reports a refused approval change', async () => {
    const user = userEvent.setup()
    fetchMock.mockResolvedValue(new Response('', { status: 403 }))
    renderWithProviders(<Environments />)

    await user.click(screen.getByRole('button', { name: 'Require approval for flag changes in Development' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/needs the permissions it guards/)
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
  })

  it('hides management actions from people without the permission', () => {
    auth.session.user.role = 'member'
    project.permissions = [P.read]
    renderWithProviders(<Environments />)
    expect(screen.queryByRole('button', { name: 'New environment' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /delete environment/i })).not.toBeInTheDocument()
  })

  it('labels the fields of the create dialog', async () => {
    const user = userEvent.setup()
    renderWithProviders(<Environments />)
    await user.click(screen.getByRole('button', { name: 'New environment' }))
    const dialog = await screen.findByRole('dialog', { name: 'New environment' })
    await user.type(within(dialog).getByLabelText('Name'), 'Canary Two')
    expect(within(dialog).getByLabelText('Identifier')).toHaveValue('canary-two')
    expect(within(dialog).getByRole('radio', { name: 'Indigo' })).toHaveAttribute('aria-checked', 'true')
  })
})
