import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { MemoryRouter } from 'react-router-dom'
import Setup from './Setup'

const completeSetup = vi.fn()

vi.mock('../context/AuthContext', () => ({
  useAuth: () => ({ completeSetup }),
}))

const fetchMock = vi.fn()

function renderSetup() {
  return render(
    <MemoryRouter>
      <Setup />
    </MemoryRouter>,
  )
}

function jsonResponse(status: number, body: unknown = {}) {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

beforeEach(() => {
  vi.clearAllMocks()
  vi.stubGlobal('fetch', fetchMock)
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('Setup token step', () => {
  it('sends the token in a header, never the URL, and advances when it is valid', async () => {
    fetchMock.mockResolvedValue(jsonResponse(200, { key: 'sk_live_abc' }))
    const user = userEvent.setup()
    renderSetup()

    const start = screen.getByRole('button', { name: /get started/i })
    expect(start).toHaveAttribute('aria-disabled', 'true')
    await user.type(screen.getByLabelText(/setup token/i), 'tok-0123456789abcdef')
    await user.click(start)

    expect(await screen.findByText(/name your workspace/i)).toBeInTheDocument()
    expect(fetchMock).toHaveBeenCalledTimes(1)
    const [url, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(url).toBe('/api/setup/key')
    expect(url).not.toContain('tok-')
    expect(init.headers).toEqual({ 'X-Checkgate-Setup-Token': 'tok-0123456789abcdef' })
  })

  it('stays on the first step and explains an invalid token', async () => {
    fetchMock.mockResolvedValue(jsonResponse(401))
    const user = userEvent.setup()
    renderSetup()

    await user.type(screen.getByLabelText(/setup token/i), 'wrong')
    await user.click(screen.getByRole('button', { name: /get started/i }))

    expect(await screen.findByRole('alert')).toHaveTextContent(/not valid/i)
    expect(screen.queryByText(/name your workspace/i)).not.toBeInTheDocument()
  })

  it('points to sign-in when setup is already complete', async () => {
    fetchMock.mockResolvedValue(jsonResponse(404))
    const user = userEvent.setup()
    renderSetup()

    await user.type(screen.getByLabelText(/setup token/i), 'whatever')
    await user.click(screen.getByRole('button', { name: /get started/i }))

    expect(await screen.findByRole('alert')).toHaveTextContent(/already complete/i)
  })
})

describe('Setup wizard', () => {
  it('labels every field, has one heading per step and shows the SDK key once', async () => {
    fetchMock.mockResolvedValue(jsonResponse(200, { key: 'sk_live_abc', environment_name: 'Development' }))
    completeSetup.mockResolvedValue({ ok: true })
    const user = userEvent.setup()
    renderSetup()

    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    await user.type(screen.getByLabelText(/setup token/i), 'tok')
    await user.click(screen.getByRole('button', { name: /get started/i }))

    expect(await screen.findByRole('heading', { level: 1, name: /name your workspace/i })).toBeInTheDocument()
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    await user.type(screen.getByLabelText(/company or workspace name/i), 'Acme')
    expect(screen.getByLabelText(/first project name/i)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /continue/i }))

    await user.type(screen.getByLabelText('Full name'), 'Jane')
    await user.type(screen.getByLabelText('Work email'), 'jane@acme.test')
    await user.type(screen.getByLabelText('Password'), 'correct horse')
    await user.type(screen.getByLabelText('Confirm password'), 'correct hors')
    expect(screen.getByText("Passwords don't match.")).toBeInTheDocument()
    expect(screen.getByLabelText('Confirm password')).toHaveAttribute('aria-invalid', 'true')

    // The show/hide buttons have names and say whether the value is shown.
    const show = screen.getByRole('button', { name: 'Show password' })
    expect(show).toHaveAttribute('aria-pressed', 'false')
    await user.click(show)
    expect(show).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByLabelText('Password')).toHaveAttribute('type', 'text')

    await user.type(screen.getByLabelText('Confirm password'), 'e')
    await user.click(screen.getByRole('button', { name: /continue/i }))

    expect(await screen.findByRole('heading', { level: 1, name: 'Your SDK key' })).toBeInTheDocument()
    const key = screen.getAllByText('sk_live_abc').find(el => el.tagName === 'CODE' && el.closest('section'))!
    expect(key.closest('[aria-live],[role="status"]')).toBeNull()
    expect(within(key.closest('section')!).getByRole('button', { name: 'Copy SDK key' })).toBeInTheDocument()

    const finish = screen.getByRole('button', { name: /finish setup/i })
    expect(finish).toHaveAttribute('aria-disabled', 'true')
    await user.click(screen.getByRole('checkbox', { name: /copied and saved my sdk key/i }))
    await user.click(finish)
    expect(completeSetup).toHaveBeenCalledWith('Acme', 'My App', 'Jane', 'jane@acme.test', 'correct horse', 'tok')
  }, 20_000) // a long typed flow
})
