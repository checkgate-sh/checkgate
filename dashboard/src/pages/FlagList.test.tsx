import { screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import FlagList from './FlagList'
import { api, scheduledApi, segmentsApi } from '../api'
import type { Flag } from '../types'
import { renderWithProviders } from '../test/render'

const FLAG: Flag = {
  key: 'dark_mode',
  is_enabled: true,
  rollout_percentage: null,
  description: 'Dark theme',
  rules: [],
  flag_type: 'boolean',
  tags: [],
}

vi.mock('../api', () => ({
  api: {
    listFlags: vi.fn(),
    getFlag: vi.fn(),
    createFlag: vi.fn(),
    patchFlag: vi.fn(),
    deleteFlag: vi.fn(),
    archiveFlag: vi.fn(),
    unarchiveFlag: vi.fn(),
    promoteFlag: vi.fn(),
  },
  segmentsApi: { list: vi.fn() },
  scheduledApi: { listForFlag: vi.fn(), create: vi.fn(), delete: vi.fn() },
}))

// The context value must keep a stable identity across renders — the form's
// load effects key off `activeEnv`, so a fresh object each render would
// re-trigger them forever.
const ENV: { id: string; name: string; color: string; protected?: boolean } = { id: 'env-1', name: 'Development', color: '#4f46e5' }
const PROD = { id: 'env-2', name: 'Production', color: '#dc2626', protected: true }
const ENV_CTX = {
  environments: [ENV, PROD],
  activeEnv: ENV,
  setActiveEnv: vi.fn(),
}

vi.mock('../context/EnvironmentContext', () => ({
  useEnvironment: () => ENV_CTX,
}))

const granted = new Set<string>()
vi.mock('../permissions', async importOriginal => {
  const actual = await importOriginal<typeof import('../permissions')>()
  return { ...actual, useCan: () => (p: string) => granted.has(p) }
})

function renderList(initialEntry = '/flags') {
  return renderWithProviders(<FlagList />, { route: initialEntry })
}

beforeEach(() => {
  vi.clearAllMocks()
  granted.clear()
  granted.add('flag.write')
  ENV.protected = false
  vi.mocked(api.listFlags).mockResolvedValue([FLAG])
  vi.mocked(api.getFlag).mockResolvedValue(FLAG)
  vi.mocked(segmentsApi.list).mockResolvedValue([])
  vi.mocked(scheduledApi.listForFlag).mockResolvedValue([])
})

describe('FlagList flag panel', () => {
  it('has one page heading and labelled filters', async () => {
    renderList()
    await screen.findByText('dark_mode')
    expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
    expect(screen.getByRole('heading', { level: 1, name: 'Flags' })).toBeInTheDocument()
    expect(screen.getByLabelText('Search')).toBeInTheDocument()
    expect(screen.getByLabelText('Show')).toBeInTheDocument()
    expect(screen.getByRole('switch', { name: 'Show archived' })).toBeInTheDocument()
  })

  it('opens the create panel in a drawer instead of navigating away', async () => {
    const user = userEvent.setup()
    renderList()
    await screen.findByText('dark_mode')

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /new flag/i }))

    const dialog = await screen.findByRole('dialog', { name: 'New flag' })
    // The key field is editable when creating — this is the create form, not edit.
    expect(within(dialog).getByLabelText('Key')).toBeEnabled()
  })

  it('opens the edit panel prefilled and with an immutable key', async () => {
    const user = userEvent.setup()
    renderList()
    await screen.findByText('dark_mode')

    await user.click(screen.getByRole('button', { name: 'Edit flag dark_mode' }))

    const dialog = await screen.findByRole('dialog', { name: 'Edit flag' })
    await waitFor(() => {
      expect(within(dialog).getByLabelText('Key')).toHaveValue('dark_mode')
    })
    // Key is immutable after creation.
    expect(within(dialog).getByLabelText('Key')).toBeDisabled()
    expect(api.getFlag).toHaveBeenCalledWith('env-1', 'dark_mode')
  })

  it('does not download the flag list again when the panel opens', async () => {
    const user = userEvent.setup()
    renderList()
    await screen.findByText('dark_mode')
    await user.click(screen.getByRole('button', { name: 'Edit flag dark_mode' }))
    await screen.findByRole('dialog', { name: 'Edit flag' })
    await waitFor(() => expect(api.getFlag).toHaveBeenCalled())
    expect(api.listFlags).toHaveBeenCalledTimes(1)
  })

  it('opens the panel straight from a ?edit= deep link', async () => {
    renderList('/flags?edit=dark_mode')
    expect(await screen.findByRole('dialog', { name: 'Edit flag' })).toBeInTheDocument()
  })

  it('closes the panel on Escape', async () => {
    const user = userEvent.setup()
    renderList('/flags?new=1')
    await screen.findByRole('dialog', { name: 'New flag' })

    await user.keyboard('{Escape}')

    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })
  })

  it('adds the created flag to the list and closes the panel', async () => {
    const user = userEvent.setup()
    vi.mocked(api.createFlag).mockResolvedValue({ applied: true, flag: { ...FLAG, key: 'new_flag' } })
    renderList('/flags?new=1')

    const dialog = await screen.findByRole('dialog', { name: 'New flag' })
    await user.type(within(dialog).getByLabelText('Key'), 'new_flag')
    await user.click(within(dialog).getByRole('button', { name: /create flag/i }))

    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })
    expect(api.createFlag).toHaveBeenCalledWith('env-1', expect.objectContaining({ key: 'new_flag' }))
    // Merged into the list rather than requiring a manual refresh.
    expect(await screen.findByText('new_flag')).toBeInTheDocument()
  })
})

describe('FlagList permissions', () => {
  it('is read-only for people who cannot change flags', async () => {
    granted.clear()
    renderList()
    await screen.findByText('dark_mode')
    expect(screen.queryByRole('button', { name: /new flag/i })).not.toBeInTheDocument()
    expect(screen.queryByRole('switch', { name: 'Flag dark_mode' })).not.toBeInTheDocument()
    // The More menu offers only copying the key.
    await userEvent.click(screen.getByRole('button', { name: 'More actions for dark_mode' }))
    expect(screen.getAllByRole('menuitem').map(i => i.textContent)).toEqual(['Copy key'])
    expect(screen.getByText('On')).toBeInTheDocument()
    expect(screen.getByText(/you can view flags here/i)).toBeInTheDocument()
  })

  it('needs the protected-environment permission in a protected environment', async () => {
    ENV.protected = true
    renderList()
    await screen.findByText('dark_mode')
    expect(screen.queryByRole('button', { name: /new flag/i })).not.toBeInTheDocument()
    expect(screen.getByText(/in this protected environment/i)).toBeInTheDocument()
  })

  it('does not open the create panel from ?new=1 for viewers', async () => {
    granted.clear()
    renderList('/flags?new=1')
    await screen.findByText('dark_mode')
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
  })

  it('shows the flag read-only in the panel for viewers', async () => {
    granted.clear()
    const user = userEvent.setup()
    renderList()
    await screen.findByText('dark_mode')
    await user.click(screen.getByRole('button', { name: 'View flag dark_mode' }))
    const dialog = await screen.findByRole('dialog', { name: 'Flag details' })
    await waitFor(() => expect(within(dialog).getByLabelText(/^Description/)).toBeDisabled())
    expect(within(dialog).queryByRole('button', { name: /save changes/i })).not.toBeInTheDocument()
  })
})

describe('FlagList row actions', () => {
  it('keeps Edit on the row and puts the other actions in one More menu', async () => {
    const user = userEvent.setup()
    renderList()
    await screen.findByText('dark_mode')
    expect(screen.getByRole('button', { name: 'Edit flag dark_mode' })).toBeVisible()
    const more = screen.getByRole('button', { name: 'More actions for dark_mode' })
    expect(more).toHaveAttribute('aria-haspopup', 'menu')
    expect(more).toHaveAttribute('aria-expanded', 'false')
    await user.click(more)
    const menu = screen.getByRole('menu', { name: 'More actions for dark_mode' })
    expect(within(menu).getAllByRole('menuitem').map(i => i.textContent)).toEqual([
      'Copy key',
      'Copy to another environment',
      'Archive flag',
      'Delete flag',
    ])
    expect(within(menu).getByRole('menuitem', { name: 'Copy key' })).toHaveFocus()
    await user.keyboard('{Escape}')
    expect(screen.queryByRole('menu')).not.toBeInTheDocument()
    expect(more).toHaveFocus()
    expect(screen.getByRole('switch', { name: 'Flag dark_mode' })).toHaveAttribute('aria-checked', 'true')
  })

  it('asks in a dialog before deleting, and does nothing when cancelled', async () => {
    const user = userEvent.setup()
    vi.mocked(api.deleteFlag).mockResolvedValue(undefined as never)
    renderList()
    await screen.findByText('dark_mode')

    const more = screen.getByRole('button', { name: 'More actions for dark_mode' })
    await user.click(more)
    await user.click(screen.getByRole('menuitem', { name: 'Delete flag' }))
    let dialog = await screen.findByRole('dialog', { name: 'Delete flag dark_mode?' })
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(api.deleteFlag).not.toHaveBeenCalled()
    expect(screen.getByText('dark_mode')).toBeInTheDocument()
    // Focus is back on the menu button that started it.
    expect(more).toHaveFocus()

    await user.click(more)
    await user.click(screen.getByRole('menuitem', { name: 'Delete flag' }))
    dialog = await screen.findByRole('dialog', { name: 'Delete flag dark_mode?' })
    await user.click(within(dialog).getByRole('button', { name: 'Delete flag' }))
    await waitFor(() => expect(api.deleteFlag).toHaveBeenCalledWith('env-1', 'dark_mode'))
    await waitFor(() => expect(screen.queryByText('dark_mode')).not.toBeInTheDocument())
    expect(await screen.findByText('Flag dark_mode deleted.')).toBeInTheDocument()
  })

  it('says a queued toggle is waiting for approval in a notice, not an alert', async () => {
    const user = userEvent.setup()
    const alertSpy = vi.spyOn(window, 'alert').mockImplementation(() => undefined)
    vi.mocked(api.patchFlag).mockResolvedValue({ applied: false, changeRequest: {} as never })
    renderList()
    await screen.findByText('dark_mode')

    await user.click(screen.getByRole('switch', { name: 'Flag dark_mode' }))
    expect(await screen.findByText(/waiting in change requests/i)).toBeInTheDocument()
    expect(alertSpy).not.toHaveBeenCalled()
    // Still on: nothing was applied.
    expect(screen.getByRole('switch', { name: 'Flag dark_mode' })).toHaveAttribute('aria-checked', 'true')
    alertSpy.mockRestore()
  })

  it('asks before switching a flag in a protected environment', async () => {
    const user = userEvent.setup()
    granted.add('flag.write_protected')
    ENV_CTX.activeEnv = PROD as typeof ENV
    try {
      vi.mocked(api.patchFlag).mockResolvedValue({ applied: false, changeRequest: {} as never })
      renderList()
      await screen.findByText('dark_mode')
      await user.click(screen.getByRole('switch', { name: 'Flag dark_mode' }))
      const dialog = await screen.findByRole('dialog', { name: 'Turn dark_mode off in Production?' })
      await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
      expect(api.patchFlag).not.toHaveBeenCalled()
      await user.click(screen.getByRole('switch', { name: 'Flag dark_mode' }))
      await user.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Turn off' }))
      await waitFor(() => expect(api.patchFlag).toHaveBeenCalledWith('env-2', 'dark_mode', { is_enabled: false }))
    } finally {
      ENV_CTX.activeEnv = ENV
    }
  })

  it('copies a flag to another environment in a dialog', async () => {
    const user = userEvent.setup()
    granted.add('flag.write_protected')
    vi.mocked(api.promoteFlag).mockResolvedValue(FLAG)
    renderList()
    await screen.findByText('dark_mode')

    await user.click(screen.getByRole('button', { name: 'More actions for dark_mode' }))
    await user.click(screen.getByRole('menuitem', { name: 'Copy to another environment' }))
    const dialog = await screen.findByRole('dialog', { name: 'Copy dark_mode to another environment' })
    await user.selectOptions(within(dialog).getByLabelText('Environment'), 'env-2')
    await user.click(within(dialog).getByRole('button', { name: 'Copy to Production' }))

    await waitFor(() => expect(api.promoteFlag).toHaveBeenCalledWith('env-1', 'dark_mode', 'env-2'))
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
    expect(await screen.findByText('Copied dark_mode to Production.')).toBeInTheDocument()
  })

  it('does not offer a protected target without the protected-environment permission', async () => {
    const user = userEvent.setup()
    renderList()
    await screen.findByText('dark_mode')
    await user.click(screen.getByRole('button', { name: 'More actions for dark_mode' }))
    await user.click(screen.getByRole('menuitem', { name: 'Copy to another environment' }))
    const dialog = await screen.findByRole('dialog', { name: 'Copy dark_mode to another environment' })
    const option = within(dialog).getByRole('option', { name: /production/i })
    expect(option).toBeDisabled()
  })

  it('pages long lists 50 at a time', async () => {
    const many = Array.from({ length: 60 }, (_, i) => ({ ...FLAG, key: `flag_${String(i).padStart(2, '0')}` }))
    vi.mocked(api.listFlags).mockResolvedValue(many)
    const user = userEvent.setup()
    renderList()
    await screen.findByText('flag_00')
    expect(screen.queryByText('flag_55')).not.toBeInTheDocument()
    expect(screen.getByText(/showing 1–50 of 60 flags/i)).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: /next/i }))
    expect(await screen.findByText('flag_55')).toBeInTheDocument()
  })
})
