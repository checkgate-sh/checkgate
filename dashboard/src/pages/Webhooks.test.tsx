import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Webhooks, { maskUrl, eventName } from './Webhooks'
import { webhooksApi } from '../api'
import type { Webhook } from '../types'
import { renderWithProviders } from '../test/render'

vi.mock('../api', () => ({
  webhooksApi: { list: vi.fn(), create: vi.fn(), patch: vi.fn(), delete: vi.fn(), listDeliveries: vi.fn() },
}))

const ENV = { id: 'env-1', name: 'Production' }
vi.mock('../context/EnvironmentContext', () => ({
  useEnvironment: () => ({ environments: [ENV], activeEnv: ENV, loading: false, error: null }),
}))

const HOOK: Webhook = {
  id: 'wh-1',
  environment_id: 'env-1',
  name: 'Deploy bot',
  url: 'https://hooks.example.com/services/T000/SECRET-TOKEN?x=1',
  has_secret: true,
  enabled: true,
  created_at: '2026-01-01T00:00:00Z',
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(webhooksApi.list).mockResolvedValue([HOOK])
})

describe('helpers', () => {
  it('keeps only the scheme and host of a URL', () => {
    expect(maskUrl('https://hooks.example.com/services/T000/SECRET')).toBe('https://hooks.example.com/…')
    expect(maskUrl('https://example.com')).toBe('https://example.com')
    expect(maskUrl('not a url at all')).toBe('not a url at…')
  })

  it('turns event codes into words', () => {
    expect(eventName('flag.updated')).toBe('Flag updated')
    expect(eventName('change_request.opened')).toBe('Change request opened')
  })
})

describe('Webhooks page', () => {
  it('never shows the full URL in the list', async () => {
    renderWithProviders(<Webhooks />)
    expect(await screen.findByText('Deploy bot')).toBeInTheDocument()
    expect(screen.getByText('https://hooks.example.com/…')).toBeInTheDocument()
    expect(screen.queryByText(/SECRET-TOKEN/)).not.toBeInTheDocument()
    expect(screen.getByText('Active')).toBeInTheDocument()
    expect(screen.getByText('Signed')).toBeInTheDocument()
  })

  it('says when the list cannot be loaded, and retries', async () => {
    const user = userEvent.setup()
    vi.mocked(webhooksApi.list).mockRejectedValueOnce(new Error('Forbidden'))
    renderWithProviders(<Webhooks />)

    expect(await screen.findByRole('alert')).toHaveTextContent(/could not be loaded.*Forbidden/)
    await user.click(screen.getByRole('button', { name: /try again/i }))
    expect(await screen.findByText('Deploy bot')).toBeInTheDocument()
  })

  it('reports a failed toggle', async () => {
    const user = userEvent.setup()
    vi.mocked(webhooksApi.patch).mockRejectedValue(new Error('Server error'))
    renderWithProviders(<Webhooks />)
    await screen.findByText('Deploy bot')

    await user.click(screen.getByRole('switch', { name: 'Send events to Deploy bot' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/not turned off.*Server error/)
  })

  it('deletes only after a danger confirmation', async () => {
    const user = userEvent.setup()
    vi.mocked(webhooksApi.delete).mockResolvedValue(undefined)
    renderWithProviders(<Webhooks />)
    await screen.findByText('Deploy bot')

    await user.click(screen.getByRole('button', { name: 'Delete webhook Deploy bot' }))
    const dialog = await screen.findByRole('dialog')
    await user.click(within(dialog).getByRole('button', { name: 'Delete webhook' }))
    await waitFor(() => expect(webhooksApi.delete).toHaveBeenCalledWith('env-1', 'wh-1'))
    await waitFor(() => expect(screen.queryByText('Deploy bot')).not.toBeInTheDocument())
  })

  it('hides the signing secret unless asked', async () => {
    const user = userEvent.setup()
    renderWithProviders(<Webhooks />)
    await screen.findByText('Deploy bot')

    await user.click(screen.getByRole('button', { name: 'New webhook' }))
    const dialog = await screen.findByRole('dialog', { name: 'New webhook' })
    const secret = within(dialog).getByLabelText(/^signing secret/i)
    expect(secret).toHaveAttribute('type', 'password')
    await user.click(within(dialog).getByRole('button', { name: 'Show signing secret' }))
    expect(secret).toHaveAttribute('type', 'text')
  })

  it('shows deliveries in words', async () => {
    const user = userEvent.setup()
    vi.mocked(webhooksApi.listDeliveries).mockResolvedValue([
      { id: 1, webhook_id: 'wh-1', event: 'flag.updated', status_code: null, response_body: null, error: 'connection refused', delivered_at: '1765000000' },
      { id: 2, webhook_id: 'wh-1', event: 'flag.created', status_code: 200, response_body: 'ok', error: null, delivered_at: '1765000000' },
    ])
    renderWithProviders(<Webhooks />)
    await screen.findByText('Deploy bot')

    await user.click(screen.getByRole('button', { name: /deliveries of deploy bot/i }))
    const dialog = await screen.findByRole('dialog', { name: 'Recent deliveries' })
    expect(await within(dialog).findByText('Failed')).toBeInTheDocument()
    expect(within(dialog).getByText('Delivered (200)')).toBeInTheDocument()
    expect(within(dialog).getByText('Flag updated')).toBeInTheDocument()
    expect(within(dialog).queryByText('error')).not.toBeInTheDocument()
  })
})
