import { act, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import SdkHealth, { agoText } from './SdkHealth'
import { healthApi } from '../api'

vi.mock('../api', () => ({ healthApi: { connections: vi.fn(), environments: vi.fn() } }))
const ENVS = [{ id: 'env-prod', name: 'Production', color: '#000' }]
const ENV_CTX = { environments: ENVS, activeEnv: ENVS[0], setActiveEnv: vi.fn() }
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => ENV_CTX }))

function setVisibility(state: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
}

describe('SdkHealth', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    setVisibility('visible')
    const now = Math.floor(Date.now() / 1000)
    vi.mocked(healthApi.connections).mockResolvedValue([
      { connection_id: 'c1', environment_id: 'env-prod', sdk_key_name: 'api', client_ip: '10.0.0.0/24', connected_at: now - 30, last_delivered_revision: 41 },
      { connection_id: 'c2', environment_id: '7f3c9a21-0000-4000-8000-000000000000', sdk_key_name: 'api', client_ip: '10.0.0.0/24', connected_at: now - 5, last_delivered_revision: 42 },
    ])
    vi.mocked(healthApi.environments).mockResolvedValue([
      { environment_id: 'env-prod', connections: 2, latest_revision: 42, connections_behind: 1, oldest_connected_at: now - 30 },
    ])
  })
  afterEach(() => {
    vi.useRealTimers()
    setVisibility('visible')
  })

  it('shows per-environment convergence and delivered revisions, labelled as server-observed', async () => {
    render(<SdkHealth />)
    expect(await screen.findByText('1 behind')).toBeInTheDocument()
    expect(screen.getByTestId('env-health')).toHaveTextContent('Production')
    expect(screen.getByTestId('env-health')).toHaveTextContent('latest revision 42')
    expect(screen.getByText('41')).toBeInTheDocument()
    expect(screen.getByText(/server observes/)).toBeInTheDocument()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
  })

  it('names environments instead of showing id prefixes', async () => {
    render(<SdkHealth />)
    expect(await screen.findByText('Another project’s environment')).toBeInTheDocument()
    expect(screen.queryByText('7f3c9a21')).not.toBeInTheDocument()
    expect(screen.getByRole('table')).toHaveTextContent('Production')
  })

  it('shows a plain error message, not "Error: …"', async () => {
    vi.mocked(healthApi.connections).mockRejectedValue(new Error('Server unavailable'))
    render(<SdkHealth />)
    expect(await screen.findByRole('alert')).toHaveTextContent('Server unavailable')
    expect(screen.getByRole('alert')).not.toHaveTextContent('Error:')
  })

  it('does not poll while the tab is hidden and catches up when it is visible', async () => {
    vi.useFakeTimers()
    render(<SdkHealth />)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(healthApi.connections).toHaveBeenCalledTimes(1)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000)
    })
    expect(healthApi.connections).toHaveBeenCalledTimes(2)
    setVisibility('hidden')
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000)
    })
    expect(healthApi.connections).toHaveBeenCalledTimes(2)
    setVisibility('visible')
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await vi.advanceTimersByTimeAsync(0)
    })
    expect(healthApi.connections).toHaveBeenCalledTimes(3)
  })

  it('never starts a poll while one is still running', async () => {
    vi.useFakeTimers()
    vi.mocked(healthApi.connections).mockReturnValue(new Promise(() => {}))
    render(<SdkHealth />)
    await act(async () => {
      await vi.advanceTimersByTimeAsync(35_000)
    })
    expect(healthApi.connections).toHaveBeenCalledTimes(1)
  })
})

describe('agoText', () => {
  it('formats seconds, minutes and hours', () => {
    expect(agoText(100, 130)).toBe('30s ago')
    expect(agoText(100, 100 + 125)).toBe('2m ago')
    expect(agoText(0, 7200)).toBe('2h ago')
  })
})
