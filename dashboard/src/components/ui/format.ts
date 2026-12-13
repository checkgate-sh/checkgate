/**
 * Dates and durations in the reader's locale (v0.3.0 M7: one helper for every
 * page). Month names are spelled out and times use a 24-hour clock, so a
 * date never reads two ways ("Dec 13, 2026, 14:05" — not "12/13/26" vs
 * "13/12/26"). In JSX use {@link Timestamp}: it adds the exact ISO time as
 * `<time dateTime>` and a tooltip.
 */

type DateInput = string | number | Date | null | undefined

function toDate(value: DateInput): Date | null {
  if (value == null || value === '') return null
  const d = value instanceof Date ? value : new Date(value)
  return Number.isNaN(d.getTime()) ? null : d
}

/** The exact instant as ISO 8601 UTC ("2026-12-13T14:05:00.000Z"), or undefined. */
export function isoTime(value: DateInput): string | undefined {
  return toDate(value)?.toISOString()
}

/** "Dec 13, 2026, 14:05" (with `seconds`, "Dec 13, 2026, 14:05:09"); "—" when absent or invalid. */
export function formatDateTime(value: DateInput, { seconds = false }: { readonly seconds?: boolean } = {}): string {
  const d = toDate(value)
  if (!d) return '—'
  return d.toLocaleString(undefined, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
    second: seconds ? '2-digit' : undefined,
    hourCycle: 'h23',
  })
}

/** "Dec 13, 2026". */
export function formatDate(value: DateInput): string {
  const d = toDate(value)
  if (!d) return '—'
  return d.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })
}

/** "5 minutes ago", "in 3 days"; falls back to the date beyond 30 days. */
export function relativeTime(value: DateInput, now: number = Date.now()): string {
  const d = toDate(value)
  if (!d) return '—'
  const t = d.getTime()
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
