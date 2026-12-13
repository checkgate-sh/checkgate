import { render, screen } from '@testing-library/react'
import { describe, it, expect } from 'vitest'
import { Timestamp, formatDateTime } from '.'

describe('Timestamp', () => {
  it('shows one unambiguous format with the exact ISO time as dateTime and tooltip', () => {
    render(<Timestamp value="2026-12-13T14:05:09Z" />)
    const time = screen.getByText(formatDateTime('2026-12-13T14:05:09Z'))
    expect(time.tagName).toBe('TIME')
    expect(time).toHaveAttribute('dateTime', '2026-12-13T14:05:09.000Z')
    expect(time).toHaveAttribute('title', '2026-12-13T14:05:09.000Z')
    // Month spelled out, 24-hour clock, no AM/PM.
    expect(time.textContent).toMatch(/Dec/)
    expect(time.textContent).not.toMatch(/AM|PM/)
  })

  it('falls back for missing or invalid values', () => {
    render(<><Timestamp value={null} fallback="Never" /><Timestamp value="not a date" /></>)
    expect(screen.getByText('Never')).toBeInTheDocument()
    expect(screen.getByText('—')).toBeInTheDocument()
    expect(formatDateTime(undefined)).toBe('—')
  })

  it('keeps relative times, naming the exact time in the tooltip', () => {
    const iso = new Date(Date.now() - 5 * 60_000).toISOString()
    render(<Timestamp value={iso} format="relative" />)
    const time = screen.getByText(/minutes ago/)
    expect(time).toHaveAttribute('dateTime', iso)
    expect(time.getAttribute('title')).toContain(iso)
  })
})
