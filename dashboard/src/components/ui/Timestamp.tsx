import { formatDate, formatDateTime, isoTime, relativeTime } from './format'

/**
 * A point in time on screen: `<time dateTime>` with the exact ISO 8601 time
 * as its tooltip, showing "Dec 13, 2026, 14:05" (`format="datetime"`, the
 * default), the date only, or a relative time ("5 minutes ago", where a page
 * already showed one). Every user-visible timestamp goes through this or
 * {@link formatDateTime}; absent or invalid values show "—" (or `fallback`).
 */
export function Timestamp({
  value,
  format = 'datetime',
  seconds = false,
  fallback = '—',
  className,
}: {
  readonly value: string | number | Date | null | undefined
  readonly format?: 'datetime' | 'date' | 'relative'
  /** Show seconds (audit trails). */
  readonly seconds?: boolean
  readonly fallback?: string
  readonly className?: string
}) {
  const iso = isoTime(value)
  if (!iso) return <span className={className}>{fallback}</span>
  const text = format === 'date' ? formatDate(value) : format === 'relative' ? relativeTime(value) : formatDateTime(value, { seconds })
  // A relative time names the exact one in its tooltip; the others give the ISO form.
  const title = format === 'relative' ? `${formatDateTime(value, { seconds: true })} (${iso})` : iso
  return (
    <time dateTime={iso} title={title} className={className}>
      {text}
    </time>
  )
}
