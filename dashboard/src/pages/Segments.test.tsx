import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Segments from './Segments'
import { segmentsApi } from '../api'
import type { Segment } from '../types'
import { renderWithProviders } from '../test/render'

vi.mock('../api', () => ({
  segmentsApi: { list: vi.fn(), create: vi.fn(), patch: vi.fn(), delete: vi.fn() },
}))

const ENV: { id: string; name: string; color: string; protected?: boolean } = { id: 'env-1', name: 'Development', color: '#4f46e5' }
const ENV_CTX = { environments: [ENV], activeEnv: ENV, setActiveEnv: vi.fn() }
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => ENV_CTX }))

const granted = new Set<string>()
vi.mock('../permissions', async importOriginal => {
  const actual = await importOriginal<typeof import('../permissions')>()
  return { ...actual, useCan: () => (p: string) => granted.has(p) }
})

const SEG: Segment = {
  id: 's1',
  environment_id: 'env-1',
  name: 'Beta users',
  key: 'beta-users',
  description: null,
  rules: [],
  created_at: '2026-12-01T10:00:00Z',
}

beforeEach(() => {
  vi.clearAllMocks()
  granted.clear()
  ENV.protected = false
  vi.mocked(segmentsApi.list).mockResolvedValue([SEG])
})

describe('Segments', () => {
  it('is read-only for people who cannot change segments', async () => {
    renderWithProviders(<Segments />)
    await screen.findByText('Beta users')
    expect(screen.getByRole('heading', { level: 1, name: 'Segments' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /new segment/i })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /edit segment/i })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /delete segment/i })).not.toBeInTheDocument()
    expect(screen.getByText(/needs permission to change segments/i)).toBeInTheDocument()
  })

  it('needs the protected-environment permission in a protected environment', async () => {
    granted.add('segment.write')
    ENV.protected = true
    renderWithProviders(<Segments />)
    await screen.findByText('Beta users')
    expect(screen.queryByRole('button', { name: /new segment/i })).not.toBeInTheDocument()
    expect(screen.getByText(/in this protected environment/i)).toBeInTheDocument()
  })

  it('shows always-visible, specific row actions to writers', async () => {
    granted.add('segment.write')
    renderWithProviders(<Segments />)
    expect(await screen.findByRole('button', { name: 'Edit segment Beta users' })).toBeVisible()
    expect(screen.getByRole('button', { name: 'Delete segment Beta users' })).toBeVisible()
    expect(screen.getByRole('button', { name: /new segment/i })).toBeInTheDocument()
  })

  it('confirms in a dialog before deleting', async () => {
    granted.add('segment.write')
    const user = userEvent.setup()
    vi.mocked(segmentsApi.delete).mockResolvedValue(undefined)
    renderWithProviders(<Segments />)

    await user.click(await screen.findByRole('button', { name: 'Delete segment Beta users' }))
    const dialog = await screen.findByRole('dialog', { name: /delete segment beta users/i })
    expect(segmentsApi.delete).not.toHaveBeenCalled()
    await user.click(within(dialog).getByRole('button', { name: 'Delete segment' }))

    await waitFor(() => expect(segmentsApi.delete).toHaveBeenCalledWith('env-1', 'beta-users'))
    await waitFor(() => expect(screen.queryByText('Beta users')).not.toBeInTheDocument())
  })

  it('opens the segment form as a labelled dialog', async () => {
    granted.add('segment.write')
    const user = userEvent.setup()
    renderWithProviders(<Segments />)
    await screen.findByText('Beta users')
    await user.click(screen.getByRole('button', { name: /new segment/i }))
    const dialog = await screen.findByRole('dialog', { name: 'New segment' })
    expect(within(dialog).getByLabelText('Name')).toBeInTheDocument()
    expect(within(dialog).getByLabelText(/^Key/)).toBeInTheDocument()
  })
})
