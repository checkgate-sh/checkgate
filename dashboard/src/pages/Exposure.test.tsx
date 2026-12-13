import { screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import Exposure from './Exposure'
import { api } from '../api'
import { renderWithProviders as render } from '../test/render'

vi.mock('../api', () => ({ api: { impressionStats: vi.fn(), exposure: vi.fn() } }))
const ENV = { id: 'env-1', name: 'Development', color: '#000' }
const ENV_CTX = { environments: [ENV], activeEnv: ENV, setActiveEnv: vi.fn() }
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => ENV_CTX }))

beforeEach(() => {
  vi.clearAllMocks()
})

describe('Exposure', () => {
  it('guides to Impressions when there is no data yet', async () => {
    vi.mocked(api.impressionStats).mockResolvedValue([])
    render(<Exposure />)
    expect(await screen.findByText('No exposure data yet')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Open Impressions' })).toHaveAttribute('href', '/impressions')
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
  })

  it('shows the variant split for the flag picked in a labelled select', async () => {
    vi.mocked(api.impressionStats).mockResolvedValue([
      { flag_key: 'checkout', total: 10, true_count: 6, false_count: 4, unique_users: 3, last_seen: null },
    ])
    vi.mocked(api.exposure).mockResolvedValue({
      flag_key: 'checkout',
      total_impressions: 10,
      total_users: 3,
      variants: [
        { value: 'true', impressions: 6, unique_users: 2 },
        { value: 'false', impressions: 4, unique_users: 1 },
      ],
      timeline: [{ day: '2026-12-12', value: 'true', count: 6 }],
    } as never)
    render(<Exposure />)
    expect(await screen.findByText('60.0%')).toBeInTheDocument()
    expect(screen.getByLabelText('Flag')).toHaveValue('checkout')
    expect(api.exposure).toHaveBeenCalledWith('env-1', 'checkout')
    expect(screen.getByRole('img', { name: /Evaluations per day by variant/ })).toBeInTheDocument()
  })
})
