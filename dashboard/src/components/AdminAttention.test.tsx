import { screen } from '@testing-library/react'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { AdminAttention } from './AdminAttention'
import { renderWithProviders } from '../test/render'

let admin = true
let pending: number | null = 0
vi.mock('../permissions', async importOriginal => ({ ...(await importOriginal<typeof import('../permissions')>()), useIsAdmin: () => admin }))
vi.mock('../hooks/usePendingApprovals', () => ({ usePendingApprovals: (on: boolean) => (on ? pending : null) }))

beforeEach(() => {
  admin = true
  pending = 0
})

describe('AdminAttention', () => {
  it('tells administrators what waits, with a link to Approvals', () => {
    pending = 3
    renderWithProviders(<AdminAttention />)
    expect(screen.getByText('3 changes wait for a second administrator')).toBeInTheDocument()
    expect(screen.getByRole('link', { name: 'Review in Approvals' })).toHaveAttribute('href', '/approvals')
  })

  it('stays out of the way when nothing waits, and for members', () => {
    const { rerender } = renderWithProviders(<AdminAttention />)
    expect(screen.queryByRole('link', { name: 'Review in Approvals' })).not.toBeInTheDocument()
    admin = false
    pending = 5
    rerender(<AdminAttention />)
    expect(screen.queryByText(/wait/)).not.toBeInTheDocument()
  })
})
