import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Projects from './Projects'
import { projectsApi } from '../api'
import { renderWithProviders } from '../test/render'

vi.mock('../api', () => ({ projectsApi: { create: vi.fn(), delete: vi.fn() } }))

const ctx = {
  projects: [
    { id: 'p1', name: 'Web shop', slug: 'web-shop', created_at: '2026-01-01', environment_count: 2, member_count: 3 },
    { id: 'p2', name: 'Mobile', slug: 'mobile', created_at: '2026-01-01', environment_count: 1, member_count: 1 },
  ],
  loading: false,
  error: null as string | null,
  reload: vi.fn().mockResolvedValue(undefined),
}
vi.mock('../context/ProjectContext', () => ({ useProject: () => ctx }))

beforeEach(() => {
  vi.clearAllMocks()
})

describe('Projects page', () => {
  it('lists the projects from the shared list in a table, refreshing it once', () => {
    renderWithProviders(<Projects />)
    expect(screen.getByRole('heading', { level: 1, name: 'Projects' })).toBeInTheDocument()
    expect(screen.getByRole('table', { name: 'Projects' })).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Web shop' })).toHaveAttribute('href', '/projects/p1')
    expect(screen.getByRole('button', { name: 'Delete project Mobile' })).toBeEnabled()
    expect(ctx.reload).toHaveBeenCalledTimes(1)
  })

  it('creates a project in an accessible dialog', async () => {
    const user = userEvent.setup()
    vi.mocked(projectsApi.create).mockResolvedValue({ id: 'p3', name: 'Back office', slug: 'back-office', environment_count: 0, member_count: 1, created_at: '' })
    renderWithProviders(<Projects />)

    await user.click(screen.getByRole('button', { name: 'New project' }))
    const dialog = await screen.findByRole('dialog', { name: 'New project' })
    await user.type(within(dialog).getByLabelText('Project name'), 'Back office')
    expect(within(dialog).getByText('back-office')).toBeInTheDocument()
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }))

    await waitFor(() => expect(projectsApi.create).toHaveBeenCalledWith('Back office'))
    await waitFor(() => expect(screen.queryByRole('dialog', { name: 'New project' })).not.toBeInTheDocument())
  })

  it('deletes after a danger confirmation and reports a failure', async () => {
    const user = userEvent.setup()
    vi.mocked(projectsApi.delete).mockRejectedValue(new Error('Project has active SDK clients.'))
    renderWithProviders(<Projects />)

    await user.click(screen.getByRole('button', { name: 'Delete project Mobile' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Delete project' }))

    await waitFor(() => expect(projectsApi.delete).toHaveBeenCalledWith('p2'))
    expect(await screen.findByRole('alert')).toHaveTextContent('Project has active SDK clients.')
  })
})
