import { screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import EnvironmentDiff, { FIELD_LABEL } from './EnvironmentDiff'
import { api } from '../api'
import type { Flag } from '../types'
import { renderWithProviders as render } from '../test/render'

vi.mock('../api', () => ({ api: { listFlags: vi.fn(), promoteFlag: vi.fn() } }))

const auth = { session: { user: { role: 'member' } } }
vi.mock('../context/AuthContext', () => ({ useAuth: () => auth }))
const project = { id: 'p1', name: 'Web', permissions: [] as string[] }
vi.mock('../context/ProjectContext', () => ({ useProject: () => ({ activeProject: project }) }))

const DEV = { id: 'dev', name: 'Development', slug: 'dev', color: '#000', is_default: true, created_at: '', require_approval: false }
const PROD = { ...DEV, id: 'prod', name: 'Production', slug: 'prod', is_default: false, protected: true }
const ENV_CTX = { environments: [DEV, PROD], activeEnv: DEV, setActiveEnv: vi.fn() }
vi.mock('../context/EnvironmentContext', () => ({ useEnvironment: () => ENV_CTX }))

const flag = (key: string, extra: Partial<Flag> = {}): Flag => ({ key, is_enabled: false, rollout_percentage: null, description: null, rules: [], ...extra })

beforeEach(() => {
  vi.clearAllMocks()
  project.permissions = []
  vi.mocked(api.listFlags).mockImplementation(async env =>
    env === 'dev' ? [flag('checkout', { is_enabled: true, rollout_percentage: 50 }), flag('only-dev')] : [flag('checkout')],
  )
  vi.mocked(api.promoteFlag).mockResolvedValue(flag('only-dev'))
})

describe('EnvironmentDiff', () => {
  it('labels the environment pickers and describes differences in words', async () => {
    render(<EnvironmentDiff />)
    expect(screen.getByRole('heading', { level: 1, name: 'Compare environments' })).toBeInTheDocument()
    expect(screen.getByLabelText('Compare')).toHaveValue('dev')
    expect(screen.getByLabelText('With')).toHaveValue('prod')
    expect(await screen.findByText('On/off')).toBeInTheDocument()
    expect(screen.getByText('Rollout')).toBeInTheDocument()
    expect(screen.queryByText('is_enabled')).not.toBeInTheDocument()
    for (const label of Object.values(FIELD_LABEL)) expect(label).not.toMatch(/[._]/)
  })

  it('offers no copy to people who cannot change flags in the target', async () => {
    project.permissions = ['flag.write'] // but Production is protected
    render(<EnvironmentDiff />)
    await screen.findByText('only-dev')
    expect(screen.queryByRole('button', { name: /Copy to Production/ })).not.toBeInTheDocument()
    expect(screen.getByText(/do not have permission to change flags in Production/)).toBeInTheDocument()
  })

  it('copies a flag and confirms before overwriting a different one', async () => {
    project.permissions = ['flag.write', 'flag.write_protected']
    const user = userEvent.setup()
    render(<EnvironmentDiff />)
    await screen.findByText('only-dev')
    const [newCopy, overwrite] = screen.getAllByRole('button', { name: 'Copy to Production' })
    await user.click(newCopy)
    expect(api.promoteFlag).toHaveBeenCalledWith('dev', 'only-dev', 'prod')
    expect(await screen.findByText('Copied only-dev to Production.')).toBeInTheDocument()

    await user.click(overwrite)
    const dialog = await screen.findByRole('dialog')
    expect(dialog).toHaveTextContent('Copy checkout to Production?')
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }))
    expect(api.promoteFlag).toHaveBeenCalledTimes(1)
  })

  it('reports a failed copy as a message, not an alert', async () => {
    project.permissions = ['flag.write', 'flag.write_protected']
    vi.mocked(api.promoteFlag).mockRejectedValue(new Error('Flag already exists'))
    const alertSpy = vi.spyOn(window, 'alert').mockImplementation(() => {})
    const user = userEvent.setup()
    render(<EnvironmentDiff />)
    await screen.findByText('only-dev')
    await user.click(screen.getAllByRole('button', { name: 'Copy to Production' })[0])
    expect(await screen.findByRole('alert')).toHaveTextContent('Flag already exists')
    expect(alertSpy).not.toHaveBeenCalled()
  })
})
