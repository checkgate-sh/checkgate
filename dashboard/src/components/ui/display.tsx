import { useContext, useEffect, useId, useRef, useState, type ElementType, type ReactNode } from 'react'
import { UNSAFE_LocationContext } from 'react-router-dom'
import { AlertTriangle, Check, CheckCircle2, ChevronLeft, ChevronRight, Copy, Info, Loader2, XCircle } from 'lucide-react'
import { cardClass, hintClass, labelClass, tdClass, thClass } from './styles'
import { pageFor } from '../../navigation'

// ---------------------------------------------------------------------------
// Page structure
// ---------------------------------------------------------------------------

/**
 * The page's title (the only `<h1>`), a one-line description and the page
 * actions. Every routed page renders exactly one.
 */
export function PageHeader({
  title,
  description,
  actions,
  icon: Icon,
  meta,
}: {
  readonly title: ReactNode
  readonly description?: ReactNode
  readonly actions?: ReactNode
  readonly icon?: ElementType
  /** Small context under the title (e.g. the environment). */
  readonly meta?: ReactNode
}) {
  const Shown = Icon ?? useNavIcon()
  return (
    <header className="mb-6 flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between">
      <div className="flex min-w-0 items-start gap-3">
        {Shown && (
          <span className="mt-0.5 hidden h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-brand-50 text-brand-700 sm:flex" aria-hidden="true">
            <Shown className="h-5 w-5" />
          </span>
        )}
        <div className="min-w-0">
          <h1 tabIndex={-1} data-page-heading className="font-display text-xl font-semibold tracking-tight text-gray-900 focus:outline-none sm:text-2xl">{title}</h1>
          {description && <p className="mt-1 max-w-3xl text-sm text-gray-600">{description}</p>}
          {meta && <div className="mt-2 flex flex-wrap items-center gap-2 text-xs text-gray-600">{meta}</div>}
        </div>
      </div>
      {actions && <div className="flex shrink-0 flex-wrap items-center gap-2">{actions}</div>}
    </header>
  )
}

/** The navigation icon of the current page (so every header shows the sidebar's icon). */
function useNavIcon(): ElementType | undefined {
  // The location context is absent outside a router (some unit tests).
  const location = useContext(UNSAFE_LocationContext)?.location
  return location ? pageFor(location.pathname).item?.icon : undefined
}

/** A white surface. */
export function Card({ children, className = '', as: As = 'div' }: { readonly children: ReactNode; readonly className?: string; readonly as?: ElementType }) {
  return <As className={`${cardClass} ${className}`}>{children}</As>
}

/** A titled section of a page, with optional description and actions. */
export function SectionCard({
  title,
  description,
  actions,
  icon: Icon,
  children,
  bodyClassName = 'p-5',
  id,
}: {
  readonly title: ReactNode
  readonly description?: ReactNode
  readonly actions?: ReactNode
  readonly icon?: ElementType
  readonly children?: ReactNode
  readonly bodyClassName?: string
  readonly id?: string
}) {
  const headingId = useId()
  return (
    <section aria-labelledby={headingId} id={id} className={cardClass}>
      <div className="flex flex-col gap-3 border-b border-gray-200 px-5 py-4 sm:flex-row sm:items-start sm:justify-between">
        <div className="flex min-w-0 items-start gap-3">
          {Icon && <Icon className="mt-0.5 h-5 w-5 shrink-0 text-brand-700" aria-hidden="true" />}
          <div className="min-w-0">
            <h2 id={headingId} className="text-base font-semibold text-gray-900">{title}</h2>
            {description && <p className="mt-0.5 text-sm text-gray-600">{description}</p>}
          </div>
        </div>
        {actions && <div className="flex shrink-0 flex-wrap items-center gap-2">{actions}</div>}
      </div>
      {children !== undefined && <div className={bodyClassName}>{children}</div>}
    </section>
  )
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

export type Tone = 'neutral' | 'brand' | 'success' | 'warning' | 'danger' | 'info'

const BADGE: Record<Tone, string> = {
  neutral: 'bg-gray-100 text-gray-700 ring-gray-200',
  brand: 'bg-brand-50 text-brand-800 ring-brand-200',
  success: 'bg-green-50 text-green-800 ring-green-200',
  warning: 'bg-amber-50 text-amber-900 ring-amber-200',
  danger: 'bg-red-50 text-red-800 ring-red-200',
  info: 'bg-sky-50 text-sky-900 ring-sky-200',
}

/** A short status or category label. The text carries the meaning; colour only repeats it. */
export function Badge({ tone = 'neutral', children, icon, title }: { readonly tone?: Tone; readonly children: ReactNode; readonly icon?: ReactNode; readonly title?: string }) {
  return (
    <span title={title} className={`inline-flex items-center gap-1 whitespace-nowrap rounded-md px-1.5 py-0.5 text-xs font-medium ring-1 ring-inset ${BADGE[tone]}`}>
      {icon && <span aria-hidden="true" className="inline-flex [&>svg]:h-3 [&>svg]:w-3">{icon}</span>}
      {children}
    </span>
  )
}

const NOTICE: Record<'info' | 'success' | 'warning' | 'danger', { icon: typeof Info; cls: string }> = {
  info: { icon: Info, cls: 'border-sky-200 bg-sky-50 text-sky-950' },
  success: { icon: CheckCircle2, cls: 'border-green-200 bg-green-50 text-green-950' },
  warning: { icon: AlertTriangle, cls: 'border-amber-200 bg-amber-50 text-amber-950' },
  danger: { icon: XCircle, cls: 'border-red-200 bg-red-50 text-red-950' },
}

/** An inline message. `danger` is announced (`role="alert"`). */
export function Notice({
  tone = 'info',
  title,
  children,
  action,
  className = '',
}: {
  readonly tone?: 'info' | 'success' | 'warning' | 'danger'
  readonly title?: ReactNode
  readonly children?: ReactNode
  readonly action?: ReactNode
  readonly className?: string
}) {
  const { icon: Icon, cls } = NOTICE[tone]
  return (
    <div role={tone === 'danger' ? 'alert' : undefined} className={`flex items-start gap-3 rounded-lg border px-4 py-3 text-sm ${cls} ${className}`}>
      <Icon className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
      <div className="min-w-0 flex-1">
        {title && <p className="font-semibold">{title}</p>}
        {children && <div className={title ? 'mt-0.5' : ''}>{children}</div>}
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </div>
  )
}

/** A failed load or action, with an optional retry. */
export function ErrorBanner({ message, onRetry, className = '' }: { readonly message: ReactNode; readonly onRetry?: () => void; readonly className?: string }) {
  if (!message) return null
  return (
    <Notice
      tone="danger"
      className={className}
      action={onRetry && (
        <button type="button" onClick={onRetry} className="text-sm font-semibold text-red-900 underline underline-offset-2 hover:no-underline">
          Try again
        </button>
      )}
    >
      {message}
    </Notice>
  )
}

/** A loading placeholder that screen readers announce once. */
export function Loading({ label = 'Loading…', className = '' }: { readonly label?: string; readonly className?: string }) {
  return (
    <div role="status" className={`flex items-center justify-center gap-2 py-10 text-sm text-gray-600 ${className}`}>
      <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
      {label}
    </div>
  )
}

/** What to do when a list is empty: what it is for and the first step. */
export function EmptyState({
  icon: Icon,
  title,
  description,
  action,
  className = '',
}: {
  readonly icon?: ElementType
  readonly title: ReactNode
  readonly description?: ReactNode
  readonly action?: ReactNode
  readonly className?: string
}) {
  return (
    <div className={`flex flex-col items-center px-6 py-12 text-center ${className}`}>
      {Icon && (
        <span className="mb-3 flex h-10 w-10 items-center justify-center rounded-full bg-gray-100 text-gray-600" aria-hidden="true">
          <Icon className="h-5 w-5" />
        </span>
      )}
      <p className="text-sm font-semibold text-gray-900">{title}</p>
      {description && <div className="mt-1 max-w-md text-sm text-gray-600">{description}</div>}
      {action && <div className="mt-4 flex flex-wrap justify-center gap-2">{action}</div>}
    </div>
  )
}

// ---------------------------------------------------------------------------
// Tables
// ---------------------------------------------------------------------------

/**
 * A table that scrolls sideways on narrow screens instead of cutting off
 * columns. `caption` names it for screen readers (visually hidden unless
 * `showCaption`).
 */
export function Table({
  caption,
  showCaption = false,
  head,
  children,
  className = '',
}: {
  readonly caption: string
  readonly showCaption?: boolean
  /** `<th>` cells (use {@link Th}). */
  readonly head: ReactNode
  /** `<tr>` rows. */
  readonly children: ReactNode
  readonly className?: string
}) {
  // When the table is wider than the screen, its scroll container must be
  // reachable from the keyboard (WCAG 2.1.1; axe scrollable-region-focusable):
  // it becomes a focusable, labelled region only while it overflows.
  const scrollRef = useRef<HTMLDivElement>(null)
  const [overflows, setOverflows] = useState(false)
  useEffect(() => {
    const el = scrollRef.current
    if (!el) return
    const measure = () => setOverflows(el.scrollWidth > el.clientWidth + 1)
    measure()
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(measure)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])
  return (
    <div
      ref={scrollRef}
      className={`relative overflow-x-auto focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-brand-600 ${className}`}
      tabIndex={overflows ? 0 : undefined}
      role={overflows ? 'region' : undefined}
      aria-label={overflows ? `${caption} (scrolls sideways)` : undefined}
    >
      <table className="min-w-full divide-y divide-gray-200">
        <caption className={showCaption ? 'px-4 py-2 text-left text-sm font-semibold text-gray-900' : 'sr-only'}>{caption}</caption>
        <thead className="bg-gray-50">
          <tr>{head}</tr>
        </thead>
        <tbody className="divide-y divide-gray-100 bg-white">{children}</tbody>
      </table>
    </div>
  )
}

export function Th({ children, className = '', srOnly = false }: { readonly children?: ReactNode; readonly className?: string; readonly srOnly?: boolean }) {
  return (
    <th scope="col" className={`${thClass} ${className}`}>
      {srOnly ? <span className="sr-only">{children}</span> : children}
    </th>
  )
}

export function Td({ children, className = '', colSpan }: { readonly children?: ReactNode; readonly className?: string; readonly colSpan?: number }) {
  return <td colSpan={colSpan} className={`${tdClass} ${className}`}>{children}</td>
}

/**
 * "Showing 51–100 of 230" with Previous / Next. With `total` unknown it says
 * how many are shown. `truncatedAt` adds an explicit notice that the server
 * stopped at its limit.
 */
export function Pagination({
  offset,
  pageSize,
  count,
  total,
  onChange,
  noun = 'items',
  truncatedAt,
}: {
  readonly offset: number
  readonly pageSize: number
  /** Rows on this page. */
  readonly count: number
  readonly total?: number | null
  readonly onChange: (offset: number) => void
  readonly noun?: string
  readonly truncatedAt?: number | null
}) {
  const from = count === 0 ? 0 : offset + 1
  const to = offset + count
  const hasNext = total != null ? to < total : count === pageSize
  const fmt = (n: number) => n.toLocaleString()
  // "1 project", not "1–1 of 1 projects".
  const one = noun.endsWith('s') ? noun.slice(0, -1) : noun
  const whole = offset === 0 && total != null && total === count
  return (
    <div className="flex flex-col gap-2 border-t border-gray-200 px-4 py-3 text-sm text-gray-700 sm:flex-row sm:items-center sm:justify-between">
      <p aria-live="polite">
        {count === 0
          ? `No ${noun}`
          : whole
            ? `${fmt(count)} ${count === 1 ? one : noun}`
            : total != null
            ? `Showing ${fmt(from)}–${fmt(to)} of ${fmt(total)} ${noun}`
            : `Showing ${fmt(from)}–${fmt(to)} ${noun}`}
        {truncatedAt != null && (
          <span className="ml-2 font-medium text-amber-900">
            (the server stopped at {fmt(truncatedAt)}; narrow the search to see the rest)
          </span>
        )}
      </p>
      {(offset > 0 || hasNext) && (
        <nav aria-label={`${noun} pages`} className="flex gap-2">
          <button
            type="button"
            aria-disabled={offset === 0 || undefined}
            onClick={() => offset > 0 && onChange(Math.max(0, offset - pageSize))}
            className="inline-flex h-8 items-center gap-1 rounded-lg border border-gray-300 bg-white px-2.5 text-sm font-medium text-gray-800 hover:bg-gray-50 aria-disabled:cursor-not-allowed aria-disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
          >
            <ChevronLeft className="h-4 w-4" aria-hidden="true" /> Previous
          </button>
          <button
            type="button"
            aria-disabled={!hasNext || undefined}
            onClick={() => hasNext && onChange(offset + pageSize)}
            className="inline-flex h-8 items-center gap-1 rounded-lg border border-gray-300 bg-white px-2.5 text-sm font-medium text-gray-800 hover:bg-gray-50 aria-disabled:cursor-not-allowed aria-disabled:opacity-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
          >
            Next <ChevronRight className="h-4 w-4" aria-hidden="true" />
          </button>
        </nav>
      )}
    </div>
  )
}

/** Client-side page of `items` (for lists the server returns whole but may be long). */
export function pageOf<T>(items: readonly T[], offset: number, pageSize: number): T[] {
  return items.slice(offset, offset + pageSize)
}

// ---------------------------------------------------------------------------
// Forms
// ---------------------------------------------------------------------------

/**
 * A labelled form control. `children` receives the ids to put on the control
 * (`id`, `aria-describedby`, `aria-invalid`), so label, hint and error are
 * always wired up.
 */
export function Field({
  label,
  hint,
  error,
  optional,
  children,
  className = '',
}: {
  readonly label: ReactNode
  readonly hint?: ReactNode
  readonly error?: ReactNode
  readonly optional?: boolean
  readonly children: (props: { id: string; 'aria-describedby'?: string; 'aria-invalid'?: boolean }) => ReactNode
  readonly className?: string
}) {
  const id = useId()
  const hintId = `${id}-hint`
  const errId = `${id}-error`
  const describedBy = [hint ? hintId : null, error ? errId : null].filter(Boolean).join(' ') || undefined
  return (
    <div className={className}>
      <label htmlFor={id} className={labelClass}>
        {label}
        {optional && <span className="ml-1 font-normal text-gray-600">(optional)</span>}
      </label>
      <div className="mt-1.5">{children({ id, 'aria-describedby': describedBy, 'aria-invalid': error ? true : undefined })}</div>
      {hint && <p id={hintId} className={hintClass}>{hint}</p>}
      {error && <p id={errId} role="alert" className="mt-1 text-xs font-medium text-red-700">{error}</p>}
    </div>
  )
}

/** An on/off switch (`role="switch"`). Its label is required. */
export function Toggle({
  checked,
  onChange,
  label,
  disabled,
  showLabel = false,
  size = 'md',
}: {
  readonly checked: boolean
  readonly onChange: (next: boolean) => void
  readonly label: string
  readonly disabled?: boolean
  readonly showLabel?: boolean
  readonly size?: 'sm' | 'md'
}) {
  const track = size === 'sm' ? 'h-5 w-9' : 'h-6 w-11'
  const knob = size === 'sm' ? 'h-4 w-4' : 'h-5 w-5'
  const shift = size === 'sm' ? 'translate-x-4' : 'translate-x-5'
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={showLabel ? undefined : label}
      // aria-disabled keeps focus on a switch that is busy (WCAG 2.4.3).
      aria-disabled={disabled || undefined}
      onClick={() => {
        if (!disabled) onChange(!checked)
      }}
      className="group inline-flex items-center gap-2 rounded-full focus-visible:outline-none aria-disabled:cursor-not-allowed aria-disabled:opacity-50"
    >
      <span
        className={`relative inline-flex ${track} shrink-0 items-center rounded-full p-0.5 transition-colors group-focus-visible:ring-2 group-focus-visible:ring-brand-600 group-focus-visible:ring-offset-2 ${
          checked ? 'bg-brand-600' : 'bg-gray-500'
        }`}
      >
        <span className={`${knob} rounded-full bg-white shadow transition-transform ${checked ? shift : 'translate-x-0'}`} />
      </span>
      {showLabel && <span className="text-sm text-gray-800">{label}</span>}
    </button>
  )
}

/**
 * Tabs with `role="tablist"`, arrow-key movement and `aria-selected`. The
 * caller renders the panel for `value`, wrapped in {@link TabPanel}.
 */
export function Tabs<T extends string>({
  label,
  value,
  onChange,
  tabs,
  idPrefix,
}: {
  readonly label: string
  readonly value: T
  readonly onChange: (v: T) => void
  readonly tabs: readonly { id: T; label: ReactNode; count?: number }[]
  readonly idPrefix: string
}) {
  function onKeyDown(e: React.KeyboardEvent, index: number) {
    const keys: Record<string, number> = { ArrowRight: 1, ArrowLeft: -1 }
    let next: number | null = null
    if (e.key in keys) next = (index + keys[e.key] + tabs.length) % tabs.length
    if (e.key === 'Home') next = 0
    if (e.key === 'End') next = tabs.length - 1
    if (next === null) return
    e.preventDefault()
    onChange(tabs[next].id)
    document.getElementById(`${idPrefix}-tab-${tabs[next].id}`)?.focus()
  }
  return (
    <div role="tablist" aria-label={label} className="-mb-px flex gap-1 overflow-x-auto border-b border-gray-200">
      {tabs.map((t, i) => {
        const selected = t.id === value
        return (
          <button
            key={t.id}
            id={`${idPrefix}-tab-${t.id}`}
            type="button"
            role="tab"
            aria-selected={selected}
            aria-controls={`${idPrefix}-panel`}
            tabIndex={selected ? 0 : -1}
            onClick={() => onChange(t.id)}
            onKeyDown={e => onKeyDown(e, i)}
            className={`inline-flex items-center gap-2 whitespace-nowrap border-b-2 px-3 py-2.5 text-sm font-medium focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-brand-600 ${
              selected ? 'border-brand-600 text-brand-800' : 'border-transparent text-gray-600 hover:border-gray-300 hover:text-gray-900'
            }`}
          >
            {t.label}
            {t.count != null && <span className="rounded-full bg-gray-100 px-1.5 text-xs text-gray-700">{t.count}</span>}
          </button>
        )
      })}
    </div>
  )
}

export function TabPanel({ idPrefix, value, children }: { readonly idPrefix: string; readonly value: string; readonly children: ReactNode }) {
  return (
    <div role="tabpanel" id={`${idPrefix}-panel`} aria-labelledby={`${idPrefix}-tab-${value}`} className="pt-5">
      {children}
    </div>
  )
}

// ---------------------------------------------------------------------------
// Copying and secrets
// ---------------------------------------------------------------------------

/** Copies `text`; says "Copied" (announced) or that copying failed. */
export function CopyButton({ text, label = 'Copy', className = '' }: { readonly text: string; readonly label?: string; readonly className?: string }) {
  const [state, setState] = useState<'idle' | 'done' | 'failed'>('idle')
  return (
    <button
      type="button"
      onClick={() => {
        const write = navigator.clipboard?.writeText(text)
        if (!write) {
          setState('failed')
          return
        }
        write.then(
          () => setState('done'),
          () => setState('failed'),
        ).finally(() => setTimeout(() => setState('idle'), 2000))
      }}
      aria-label={label}
      className={`inline-flex h-8 items-center gap-1.5 rounded-md border border-gray-300 bg-white px-2.5 text-xs font-medium text-gray-800 hover:bg-gray-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 ${className}`}
    >
      {state === 'done' ? <Check className="h-3.5 w-3.5 text-green-700" aria-hidden="true" /> : <Copy className="h-3.5 w-3.5" aria-hidden="true" />}
      <span aria-live="polite">{state === 'done' ? 'Copied' : state === 'failed' ? 'Copy failed: select and copy it' : 'Copy'}</span>
    </button>
  )
}

/**
 * A secret shown once (token, key, invite link). The value itself is not in
 * a live region, so a screen reader announces only that it was created.
 */
export function SecretReveal({
  title,
  value,
  kind,
  onDismiss,
  children,
  dismissLabel = 'I have stored it',
  hashedOnServer = false,
}: {
  readonly title: ReactNode
  readonly value: string
  /** What it is, for the copy button ("token", "SDK key", "link"). */
  readonly kind: string
  readonly onDismiss: () => void
  readonly children?: ReactNode
  readonly dismissLabel?: string
  /**
   * The server keeps only a hash of it (personal access tokens, service
   * account tokens): say so. Leave unset for values stored as they are
   * (SDK keys), so the page never claims more than is true.
   */
  readonly hashedOnServer?: boolean
}) {
  const id = useId()
  return (
    <section aria-labelledby={id} className="rounded-lg border border-amber-300 bg-amber-50 p-4">
      <p id={id} className="text-sm font-semibold text-amber-950" role="status">{title}</p>
      <p className="mt-0.5 text-sm text-amber-950">
        {hashedOnServer
          ? 'Copy it now and keep it somewhere safe. Checkgate stores only a hash and cannot show it again.'
          : 'Copy it now and keep it somewhere safe. This page will not show it again.'}
      </p>
      <div className="mt-3 flex flex-col gap-2 sm:flex-row sm:items-center">
        <code className="block min-w-0 flex-1 select-all overflow-x-auto whitespace-nowrap rounded-md border border-amber-200 bg-white px-3 py-2 font-mono text-sm text-gray-900">
          {value}
        </code>
        <div className="flex gap-2">
          <CopyButton text={value} label={`Copy ${kind}`} />
          <button
            type="button"
            onClick={onDismiss}
            className="inline-flex h-8 items-center rounded-md px-2.5 text-xs font-medium text-amber-950 hover:bg-amber-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
          >
            {dismissLabel}
          </button>
        </div>
      </div>
      {children && <div className="mt-3">{children}</div>}
    </section>
  )
}

/** A field label and its value, for detail panels. */
export function DescriptionList({ items, className = '' }: { readonly items: readonly { term: ReactNode; detail: ReactNode }[]; readonly className?: string }) {
  return (
    <dl className={`grid grid-cols-1 gap-x-6 gap-y-3 sm:grid-cols-[minmax(8rem,auto)_1fr] ${className}`}>
      {items.map((it, i) => (
        <div key={i} className="contents">
          <dt className="text-sm font-medium text-gray-600">{it.term}</dt>
          <dd className="text-sm text-gray-900">{it.detail}</dd>
        </div>
      ))}
    </dl>
  )
}

/** Shared hint style re-export for callers composing their own labels. */
export { hintClass, labelClass }
