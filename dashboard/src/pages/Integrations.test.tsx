import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import Integrations, { describeTestError, describeTestResult, eventLabel } from './Integrations'
import { integrationsApi } from '../api'
import type { Integration } from '../types'
import { renderWithProviders } from '../test/render'

const render = renderWithProviders

const SLACK: Integration = {
  id: 'int-1',
  environment_id: 'env-1',
  kind: 'slack',
  name: '#engineering',
  webhook_url_preview: '…bXXXX',
  events: [],
  enabled: true,
  created_at: '2026-07-18T00:00:00Z',
}

vi.mock('../api', () => ({
  integrationsApi: {
    list: vi.fn(),
    create: vi.fn(),
    patch: vi.fn(),
    delete: vi.fn(),
    test: vi.fn(),
    listDeliveries: vi.fn(),
  },
}))

const ENV = { id: 'env-1', name: 'Production', color: '#ef4444' }
const ENV_CTX = { environments: [ENV], activeEnv: ENV, setActiveEnv: vi.fn() }

vi.mock('../context/EnvironmentContext', () => ({
  useEnvironment: () => ENV_CTX,
}))

beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(integrationsApi.list).mockResolvedValue([SLACK])
})

describe('eventLabel', () => {
  it('renders dotted event names as readable text', () => {
    expect(eventLabel('flag.created')).toBe('Flag created')
    expect(eventLabel('change_request.opened')).toBe('Change request opened')
  })
})

describe('test message feedback', () => {
  it('describes every server outcome', () => {
    expect(describeTestResult({ delivered: true, status_code: 200, error: null })).toEqual({
      state: 'delivered',
      text: 'Test message delivered (HTTP 200)',
    })
    expect(describeTestResult({ delivered: false, status_code: 500, error: null }).state).toBe('failed')
    expect(describeTestResult({ delivered: false, status_code: null, error: null })).toEqual({
      state: 'failed',
      text: 'Test message not delivered: unknown error',
    })
  })

  it('describes network errors and timeouts', () => {
    expect(describeTestError(new TypeError('Failed to fetch')).text).toBe('Test message failed: Failed to fetch')
    expect(describeTestError(new DOMException('aborted', 'AbortError')).text).toMatch(/no answer/)
    expect(describeTestError('weird').text).toBe('Test message failed: request failed')
  })
})

describe('Integrations page', () => {
  it('lists connected channels without exposing the webhook URL', async () => {
    render(<Integrations />)

    expect(await screen.findByText('#engineering')).toBeInTheDocument()
    // Only the elided preview is ever rendered — the real URL is a credential
    // and the server never returns it.
    expect(screen.getByText(/…bXXXX/)).toBeInTheDocument()
    expect(screen.queryByText(/hooks\.slack\.com/)).not.toBeInTheDocument()
  })

  it('shows "All events" when no filter is set', async () => {
    render(<Integrations />)
    expect(await screen.findByText('All events')).toBeInTheDocument()
  })

  it('lists the selected events when a filter is set', async () => {
    vi.mocked(integrationsApi.list).mockResolvedValue([
      { ...SLACK, events: ['flag.deleted', 'change_request.opened'] },
    ])
    render(<Integrations />)
    await screen.findByText('#engineering')

    // Scoped to the table: these labels also exist as selectable chips in the
    // create form above.
    const row = screen.getByRole('row', { name: /#engineering/ })
    expect(within(row).getByText('Flag deleted')).toBeInTheDocument()
    expect(within(row).getByText('Change request opened')).toBeInTheDocument()
    expect(screen.queryByText('All events')).not.toBeInTheDocument()
  })

  it('creates an integration with the chosen provider and events', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.create).mockResolvedValue({
      ...SLACK,
      id: 'int-2',
      name: '#ops',
    })
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('radio', { name: 'Microsoft Teams' }))
    await user.type(screen.getByPlaceholderText('e.g. #engineering'), '#ops')
    await user.type(
      screen.getByPlaceholderText(/hooks\.slack\.com/),
      'https://outlook.office.com/webhook/abc',
    )
    // Pick a single event so the filter is exercised, not just the default.
    const form = screen.getByRole('form', { name: 'Connect a channel' })
    await user.click(within(form).getByRole('checkbox', { name: 'Flag deleted' }))
    await user.click(screen.getByRole('button', { name: 'Connect' }))

    await waitFor(() => {
      expect(integrationsApi.create).toHaveBeenCalledWith('env-1', {
        kind: 'teams',
        name: '#ops',
        webhook_url: 'https://outlook.office.com/webhook/abc',
        events: ['flag.deleted'],
      })
    })
  })

  it('surfaces a server rejection instead of failing silently', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.create).mockRejectedValue(new Error('422 Unprocessable Entity'))
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.type(screen.getByPlaceholderText('e.g. #engineering'), 'bad')
    await user.type(screen.getByPlaceholderText(/hooks\.slack\.com/), 'https://x.test/h')
    await user.click(screen.getByRole('button', { name: 'Connect' }))

    expect(await screen.findByRole('alert')).toHaveTextContent(/422 Unprocessable Entity/)
  })

  it('reports a failed toggle instead of failing silently', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.patch).mockRejectedValue(new Error('Forbidden'))
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('switch', { name: 'Send alerts to #engineering' }))

    expect(await screen.findByRole('alert')).toHaveTextContent(/#engineering was not paused\. Forbidden/)
  })

  it('keeps row actions visible and names them after the channel', async () => {
    render(<Integrations />)
    const row = await screen.findByRole('row', { name: /#engineering/ })
    for (const name of ['Send a test message to #engineering', 'Disconnect #engineering']) {
      const button = within(row).getByRole('button', { name })
      expect(button.closest('[class*="opacity-0"]')).toBeNull()
    }
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Chat alerts')
  })

  it('toggles enabled state through the API', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.patch).mockResolvedValue({ ...SLACK, enabled: false })
    render(<Integrations />)
    await screen.findByText('#engineering')

    const toggle = screen.getByRole('switch', { name: 'Send alerts to #engineering' })
    expect(toggle).toHaveAttribute('aria-checked', 'true')
    await user.click(toggle)

    await waitFor(() => {
      expect(integrationsApi.patch).toHaveBeenCalledWith('env-1', 'int-1', { enabled: false })
    })
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'false'))
    expect(screen.getByText('Paused')).toBeInTheDocument()
  })

  it('tests the selected integration and reports a delivery', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.test).mockResolvedValue({ delivered: true, status_code: 200, error: null })
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Send a test message to #engineering' }))

    expect(await screen.findByText('Test message delivered (HTTP 200)')).toBeInTheDocument()
    expect(integrationsApi.test).toHaveBeenCalledTimes(1)
    expect(integrationsApi.test).toHaveBeenCalledWith('env-1', 'int-1')
  })

  it('reports a channel that rejects the message as a failure', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.test).mockResolvedValue({ delivered: false, status_code: 404, error: null })
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Send a test message to #engineering' }))

    expect(
      await screen.findByText('Test message not delivered: the channel answered HTTP 404'),
    ).toBeInTheDocument()
    expect(screen.queryByText(/delivered \(HTTP/)).not.toBeInTheDocument()
  })

  it('reports a channel that cannot be reached, with the server\'s reason', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.test).mockResolvedValue({
      delivered: false,
      status_code: null,
      error: 'timed out after 10 s',
    })
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Send a test message to #engineering' }))

    expect(await screen.findByText('Test message not delivered: timed out after 10 s')).toBeInTheDocument()
  })

  it('reports a refused or failed request (not an admin, integration gone)', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.test).mockRejectedValue(new Error('Forbidden'))
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Send a test message to #engineering' }))

    expect(await screen.findByText('Test message failed: Forbidden')).toBeInTheDocument()
    // Usable again after a failure.
    expect(screen.getByRole('button', { name: 'Send a test message to #engineering' })).not.toHaveAttribute('aria-disabled')
  })

  it('reports a request that timed out', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.test).mockRejectedValue(
      new DOMException('signal timed out', 'TimeoutError'),
    )
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Send a test message to #engineering' }))

    expect(
      await screen.findByText('Test message: no answer from the server within 20 seconds.'),
    ).toBeInTheDocument()
  })

  it('sends one message for repeated clicks while a test is in flight', async () => {
    const user = userEvent.setup()
    let answer: (r: { delivered: boolean; status_code: number | null; error: string | null }) => void = () => {}
    vi.mocked(integrationsApi.test).mockReturnValue(new Promise(resolve => { answer = resolve }))
    render(<Integrations />)
    await screen.findByText('#engineering')
    const button = screen.getByRole('button', { name: 'Send a test message to #engineering' })

    await user.dblClick(button)
    await user.click(button)

    expect(await screen.findByText('Sending test message…')).toBeInTheDocument()
    expect(button).toHaveAttribute('aria-disabled', 'true')
    expect(integrationsApi.test).toHaveBeenCalledTimes(1)

    answer({ delivered: true, status_code: 204, error: null })
    expect(await screen.findByText('Test message delivered (HTTP 204)')).toBeInTheDocument()
    expect(button).not.toHaveAttribute('aria-disabled')
  })

  it('removes a row after a confirmed disconnect', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.delete).mockResolvedValue(undefined)
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Disconnect #engineering' }))
    const dialog = await screen.findByRole('dialog', { name: 'Disconnect #engineering?' })
    await user.click(within(dialog).getByRole('button', { name: 'Disconnect' }))

    await waitFor(() => {
      expect(screen.queryByRole('row', { name: /#engineering/ })).not.toBeInTheDocument()
    })
    expect(integrationsApi.delete).toHaveBeenCalledWith('env-1', 'int-1')
  })

  it('keeps the row when the disconnect is cancelled', async () => {
    const user = userEvent.setup()
    render(<Integrations />)
    await screen.findByText('#engineering')

    await user.click(screen.getByRole('button', { name: 'Disconnect #engineering' }))
    await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }))

    expect(integrationsApi.delete).not.toHaveBeenCalled()
    expect(screen.getByRole('row', { name: /#engineering/ })).toBeInTheDocument()
  })

  it('offers a retry when loading fails', async () => {
    const user = userEvent.setup()
    vi.mocked(integrationsApi.list).mockRejectedValueOnce(new Error('boom'))
    render(<Integrations />)

    expect(await screen.findByText('boom')).toBeInTheDocument()

    vi.mocked(integrationsApi.list).mockResolvedValue([SLACK])
    await user.click(screen.getByRole('button', { name: /try again/i }))

    expect(await screen.findByText('#engineering')).toBeInTheDocument()
  })

  it('shows an empty state when nothing is connected', async () => {
    vi.mocked(integrationsApi.list).mockResolvedValue([])
    render(<Integrations />)
    expect(await screen.findByText('No channels connected yet.')).toBeInTheDocument()
  })

  it('explains that an empty event selection means all events', async () => {
    render(<Integrations />)
    await screen.findByText('#engineering')
    const form = screen.getByRole('form', { name: 'Connect a channel' })
    expect(
      within(form).getByText('Nothing selected — every event will be sent.'),
    ).toBeInTheDocument()
  })
})
