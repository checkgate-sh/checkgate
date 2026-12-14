import { render, screen } from '@testing-library/react'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { MemoryRouter } from 'react-router-dom'
import App from './App'
import { useAuth } from './context/AuthContext'
import { FeedbackProvider } from './components/ui'
import { P } from './permissions'

// Mock the AuthContext completely
vi.mock('./context/AuthContext', () => ({
  AuthProvider: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  useAuth: vi.fn(),
}))

vi.mock('./api', () => ({
  // The login page asks for single sign-on buttons.
  ssoApi: { buttons: vi.fn().mockResolvedValue([]) },
  projectsApi: { list: vi.fn().mockResolvedValue([]) },
}))

const ENV = {
  id: 'env-1',
  name: 'Development',
  slug: 'development',
  color: '#4f46e5',
  is_default: true,
  created_at: '2026-01-01T00:00:00Z',
  require_approval: false,
  protected: false,
}

const project = {
  id: 'proj-1',
  name: 'Bookspine',
  slug: 'bookspine',
  created_at: '2026-01-01T00:00:00Z',
  environment_count: 1,
  member_count: 2,
  permissions: [] as string[],
}

vi.mock('./context/EnvironmentContext', () => ({
  EnvironmentProvider: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  useEnvironment: () => ({
    environments: [ENV],
    activeEnv: ENV,
    setActiveEnv: vi.fn(),
    loading: false,
    error: null,
    reload: vi.fn(),
  }),
}))

const reloadProjects = vi.fn().mockResolvedValue(undefined)

vi.mock('./context/ProjectContext', () => ({
  ProjectProvider: ({ children }: { children: React.ReactNode }) => <div>{children}</div>,
  useProject: () => ({
    projects: [project],
    activeProject: project,
    setActiveProject: vi.fn(),
    loading: false,
    error: null,
    reload: reloadProjects,
  }),
}))

const mockUseAuth = vi.mocked(useAuth)

// Pages are lazy chunks: the first import can be slow on a busy machine.
const LAZY = { timeout: 10_000 }
vi.setConfig({ testTimeout: 20_000 })

function signedIn(role: 'admin' | 'member') {
  mockUseAuth.mockReturnValue({
    session: { user: { name: 'testuser', email: 'test@example.com', role }, workspaceName: 'Acme' },
    sessionLoading: false,
    isSetupComplete: true,
    setupLoading: false,
    login: vi.fn(),
    logout: vi.fn(),
  } as unknown as ReturnType<typeof useAuth>)
}

function renderAt(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <FeedbackProvider>
        <App />
      </FeedbackProvider>
    </MemoryRouter>,
  )
}

describe('App Router Integration', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    project.permissions = []
  })

  it('redirects to setup when setup is not complete', async () => {
    mockUseAuth.mockReturnValue({
      session: null,
      sessionLoading: false,
      isSetupComplete: false,
      setupLoading: false,
      login: vi.fn(),
      logout: vi.fn(),
    } as unknown as ReturnType<typeof useAuth>)

    renderAt('/')

    expect(await screen.findByRole('heading', { level: 1, name: /Welcome to Checkgate/i }, LAZY)).toBeInTheDocument()
  })

  it('redirects to login when no session is present', async () => {
    mockUseAuth.mockReturnValue({
      session: null,
      sessionLoading: false,
      isSetupComplete: true,
      setupLoading: false,
      login: vi.fn(),
      logout: vi.fn(),
    } as unknown as ReturnType<typeof useAuth>)

    renderAt('/')

    expect(await screen.findByRole('heading', { level: 1, name: /Welcome back/i }, LAZY)).toBeInTheDocument()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByLabelText('Email address')).toBeInTheDocument()
    expect(screen.getByLabelText('Password')).toBeInTheDocument()
  })

  it.each([
    ['/projects', 'Projects'],
    ['/settings', 'Workspace settings'],
    ['/environments', 'Environments'],
  ])('renders exactly one h1 inside the layout at %s', async (path, title) => {
    signedIn('admin')
    renderAt(path)

    expect(await screen.findByRole('heading', { level: 1, name: title }, LAZY)).toBeInTheDocument()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    // The frame around the page.
    expect(screen.getByRole('navigation', { name: 'Main' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Skip to main content' })).toBeInTheDocument()
  })

  it('tells a member opening an administrator page that they have no access', async () => {
    signedIn('member')
    project.permissions = [P.read]
    renderAt('/users')

    expect(await screen.findByText('You do not have access to this page', {}, LAZY)).toBeInTheDocument()
    expect(screen.getByText(/Only workspace administrators can open it/)).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Users' })).not.toBeInTheDocument()
  })

  it('tells a member without the project permission that SDK keys are not for them', async () => {
    signedIn('member')
    project.permissions = [P.read]
    renderAt('/sdk-keys')

    expect(await screen.findByText('You do not have access to this page', {}, LAZY)).toBeInTheDocument()
    expect(screen.getByText(/Your role in this project does not include it/)).toBeInTheDocument()
  })
})
