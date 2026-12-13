import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { MemoryRouter } from 'react-router-dom'
import Sidebar from './Sidebar'
import { P } from '../permissions'

const auth = {
  logout: vi.fn(),
  session: {
    user: { name: 'testuser', role: 'admin' },
    workspaceName: 'Acme',
  },
}

const project: { id: string; name: string; permissions: string[] } = { id: 'proj-1', name: 'Bookspine', permissions: [] }

vi.mock('../context/AuthContext', () => ({
  useAuth: () => auth,
}))

vi.mock('../context/ProjectContext', () => ({
  useProject: () => ({
    projects: [project],
    activeProject: project,
    setActiveProject: vi.fn(),
    loading: false,
    error: null,
    reload: vi.fn(),
  }),
}))

function renderSidebar(initialEntry = '/') {
  return render(
    <MemoryRouter initialEntries={[initialEntry]}>
      <Sidebar />
    </MemoryRouter>,
  )
}

function link(name: string) {
  return screen.queryByRole('link', { name })
}

const ADMIN_ONLY = ['Webhooks', 'Chat alerts', 'Users', 'Groups', 'Roles', 'Service accounts', 'Single sign-on', 'Approvals', 'Projects', 'Settings']
const PERMISSION_BASED = ['Environments', 'Members', 'SDK keys', 'General', 'Audit log', 'Flag history']

beforeEach(() => {
  localStorage.clear()
  auth.session.user.role = 'admin'
  project.permissions = []
})

describe('Sidebar', () => {
  it('shows the navigation labels and the signed-in person', () => {
    renderSidebar()

    expect(screen.getByText('Checkgate')).toBeInTheDocument()
    expect(screen.getByText('Acme')).toBeInTheDocument()
    for (const name of ['Overview', 'Flags', 'Change requests', 'Scheduled changes', 'SDK health', 'Members', 'SDK keys', 'General', 'Approvals', 'Single sign-on', 'Audit log']) {
      expect(link(name)).toBeInTheDocument()
    }
    expect(screen.getByText('testuser')).toBeInTheDocument()
    expect(screen.getByText(/Workspace administrator/)).toBeInTheDocument()
    // Old labels are gone.
    expect(screen.queryByText('Feature Flags')).not.toBeInTheDocument()
    expect(screen.queryByText('Dashboard')).not.toBeInTheDocument()
  })

  it('marks the current page', () => {
    renderSidebar('/sdk-keys')
    expect(link('SDK keys')).toHaveAttribute('aria-current', 'page')
    expect(link('Flags')).not.toHaveAttribute('aria-current')
  })

  it('hides administrator pages and unpermitted project pages from members', () => {
    auth.session.user.role = 'member'
    project.permissions = [P.read, P.flagWrite]
    renderSidebar()

    expect(link('Flags')).toBeInTheDocument()
    expect(link('Overview')).toBeInTheDocument()
    for (const name of [...ADMIN_ONLY, ...PERMISSION_BASED]) {
      expect(link(name), name).not.toBeInTheDocument()
    }
    expect(screen.getByText(/^Member/)).toBeInTheDocument()
  })

  it("follows the active project's permissions", () => {
    auth.session.user.role = 'member'
    project.permissions = [P.read, P.membersManage, P.auditRead, P.environmentManage]
    renderSidebar()

    expect(link('Members')).toBeInTheDocument()
    expect(link('Environments')).toBeInTheDocument()
    expect(link('Audit log')).toBeInTheDocument()
    expect(link('Flag history')).toBeInTheDocument()
    expect(link('SDK keys')).not.toBeInTheDocument()
    expect(link('General')).not.toBeInTheDocument()
    expect(link('Users')).not.toBeInTheDocument()
  })

  it('opens and closes a section, and remembers it', async () => {
    const user = userEvent.setup()
    const { unmount } = renderSidebar()

    const access = screen.getByRole('button', { name: 'Access' })
    expect(access).toHaveAttribute('aria-expanded', 'true')
    expect(link('Users')).toBeInTheDocument()

    await user.click(access)
    expect(access).toHaveAttribute('aria-expanded', 'false')
    expect(link('Users')).not.toBeInTheDocument()
    unmount()

    renderSidebar()
    expect(screen.getByRole('button', { name: 'Access' })).toHaveAttribute('aria-expanded', 'false')
    expect(link('Users')).not.toBeInTheDocument()
  }, 15_000)

  it('keeps a closed section open when it holds the current page', () => {
    localStorage.setItem('lg_sidebar_closed_groups', JSON.stringify(['access']))
    renderSidebar('/users')

    expect(link('Users')).toBeInTheDocument()
  })
})
