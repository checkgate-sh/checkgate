import { act, fireEvent, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import Impressions from './Impressions'
import { api } from '../api'
import type { Impression } from '../types'

vi.mock('../api', () => ({ api: { impressionStats: vi.fn(), listImpressions: vi.fn() } }))
const ENV = { id: 'env-1', name: 'Development', color: '#000' }
const ENV_CTX = { environments: [ENV], activeEnv: ENV, setActiveEnv: vi.fn() }
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => ENV_CTX }))

const IMP: Impression = { id: 7, flag_key: 'checkout', user_id: 'u1', value: 'true', context: { plan: 'pro' }, evaluated_at: new Date().toISOString() }

function setVisibility(state: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state })
}

const flush = () => act(async () => { await vi.advanceTimersByTimeAsync(0) })

beforeEach(() => {
  vi.clearAllMocks()
  setVisibility('visible')
  vi.mocked(api.impressionStats).mockResolvedValue([
    { flag_key: 'checkout', total: 10, true_count: 6, false_count: 4, unique_users: 3, last_seen: null },
  ])
  vi.mocked(api.listImpressions).mockResolvedValue({ items: [IMP], total: 1 })
})
afterEach(() => {
  vi.useRealTimers()
  setVisibility('visible')
})

describe('Impressions', () => {
  it('uses real tabs and labelled filters', async () => {
    const user = userEvent.setup()
    render(<Impressions />)
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByRole('tab', { name: 'Analytics' })).toHaveAttribute('aria-selected', 'true')
    expect(await screen.findByText('6 true / 4 false')).toBeInTheDocument()
    expect(screen.getByLabelText('Flag key')).toBeInTheDocument()
    await user.click(screen.getByRole('tab', { name: 'Live stream' }))
    expect(screen.getByRole('tabpanel')).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: 'Live updates' })).toHaveAttribute('aria-checked', 'true')
    expect(screen.getByLabelText('User ID')).toBeInTheDocument()
    expect(screen.getByLabelText('Value')).toBeInTheDocument()
    const expand = await screen.findByRole('button', { name: /Show context for checkout at/ })
    expect(expand).toHaveAttribute('aria-expanded', 'false')
    await user.click(expand)
    expect(screen.getByRole('button', { name: /Hide context for checkout/ })).toHaveAttribute('aria-expanded', 'true')
  })

  it('debounces the stream text filters instead of reloading per keystroke', async () => {
    vi.useFakeTimers()
    render(<Impressions />)
    await flush()
    fireEvent.click(screen.getByRole('tab', { name: 'Live stream' }))
    await flush()
    vi.mocked(api.listImpressions).mockClear()
    const input = screen.getByLabelText('Flag key')
    for (const v of ['c', 'ch', 'che', 'chec']) fireEvent.change(input, { target: { value: v } })
    await act(async () => { await vi.advanceTimersByTimeAsync(299) })
    expect(api.listImpressions).not.toHaveBeenCalled()
    await act(async () => { await vi.advanceTimersByTimeAsync(1) })
    expect(api.listImpressions).toHaveBeenCalledTimes(1)
    expect(api.listImpressions).toHaveBeenLastCalledWith('env-1', expect.objectContaining({ flagKey: 'chec' }))
  })

  it('pauses live polling while the browser tab is hidden and never overlaps polls', async () => {
    vi.useFakeTimers()
    render(<Impressions />)
    await flush()
    fireEvent.click(screen.getByRole('tab', { name: 'Live stream' }))
    await flush()
    vi.mocked(api.listImpressions).mockClear()

    await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
    expect(api.listImpressions).toHaveBeenCalledTimes(1)
    expect(api.listImpressions).toHaveBeenLastCalledWith('env-1', expect.objectContaining({ sinceId: 7 }))

    setVisibility('hidden')
    await act(async () => { await vi.advanceTimersByTimeAsync(9000) })
    expect(api.listImpressions).toHaveBeenCalledTimes(1)

    setVisibility('visible')
    vi.mocked(api.listImpressions).mockReturnValue(new Promise(() => {}))
    await act(async () => { await vi.advanceTimersByTimeAsync(9000) })
    expect(api.listImpressions).toHaveBeenCalledTimes(2)
  })
})
