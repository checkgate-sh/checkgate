/** Dates and durations in the reader's locale (v0.3.0 M7: one helper for every page). */

/** "13 Dec 2026, 14:05" (or "—" when absent / invalid). */
export function formatDateTime(value: string | number | Date | null | undefined): string {
  if (value == null || value === '') return '—'
  const d = value instanceof Date ? value : new Date(value)
  if (Number.isNaN(d.getTime())) return '—'
  return d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })
}

/** "13 Dec 2026". */
export function formatDate(value: string | number | Date | null | undefined): string {
  if (value == null || value === '') return '—'
  const d = value instanceof Date ? value : new Date(value)
  if (Number.isNaN(d.getTime())) return '—'
  return d.toLocaleDateString(undefined, { dateStyle: 'medium' })
}

/** "5 minutes ago", "in 3 days"; falls back to the date beyond 30 days. */
export function relativeTime(value: string | number | Date | null | undefined, now: number = Date.now()): string {
  if (value == null || value === '') return '—'
  const d = value instanceof Date ? value : new Date(value)
  const t = d.getTime()
  if (Number.isNaN(t)) return '—'
  const diff = t - now
  const abs = Math.abs(diff)
  const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' })
  const MIN = 60_000
  const HOUR = 60 * MIN
  const DAY = 24 * HOUR
  if (abs < MIN) return diff < 0 ? 'just now' : 'in a moment'
  if (abs < HOUR) return rtf.format(Math.round(diff / MIN), 'minute')
  if (abs < DAY) return rtf.format(Math.round(diff / HOUR), 'hour')
  if (abs < 30 * DAY) return rtf.format(Math.round(diff / DAY), 'day')
  return formatDate(d)
}

/** "1,234". */
export function formatCount(n: number): string {
  return n.toLocaleString()
}
