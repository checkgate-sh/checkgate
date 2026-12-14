import { useId, useRef, type ReactNode } from 'react'
import { X } from 'lucide-react'
import { useFocusTrap, useScrollLock } from './useFocusTrap'

const SIZES = {
  sm: 'max-w-md',
  md: 'max-w-lg',
  lg: 'max-w-2xl',
  xl: 'max-w-4xl',
} as const

/**
 * A modal dialog: `role="dialog"`, `aria-modal`, labelled by its title,
 * focus moved in and kept inside, Escape and the backdrop close it, focus
 * returns to where it was. On small screens it becomes a bottom sheet.
 *
 * Every modal in the dashboard uses this (or {@link Drawer}); never build a
 * dialog shell in a page.
 */
export function Dialog({
  open,
  onClose,
  title,
  description,
  children,
  footer,
  size = 'md',
  dismissible = true,
}: {
  readonly open: boolean
  readonly onClose: () => void
  readonly title: ReactNode
  readonly description?: ReactNode
  readonly children?: ReactNode
  /** Buttons, right-aligned (primary last). */
  readonly footer?: ReactNode
  readonly size?: keyof typeof SIZES
  /** False while a required step runs (no Escape, no backdrop close). */
  readonly dismissible?: boolean
}) {
  const ref = useRef<HTMLDivElement>(null)
  const titleId = useId()
  const descId = useId()
  useFocusTrap(ref, open, dismissible ? onClose : undefined)
  useScrollLock(open)
  if (!open) return null
  return (
    <div className="fixed inset-0 z-[60] flex items-end justify-center sm:items-center sm:p-4 !m-0">
      <div
        aria-hidden="true"
        className="absolute inset-0 bg-gray-900/50"
        onClick={dismissible ? onClose : undefined}
      />
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={description ? descId : undefined}
        tabIndex={-1}
        className={`relative flex max-h-[92vh] w-full ${SIZES[size]} flex-col rounded-t-2xl bg-white shadow-xl outline-none sm:rounded-xl`}
      >
        <div className="flex items-start justify-between gap-4 border-b border-gray-200 px-5 py-4">
          <div className="min-w-0">
            <h2 id={titleId} className="text-base font-semibold text-gray-900">{title}</h2>
            {description && <p id={descId} className="mt-1 text-sm text-gray-600">{description}</p>}
          </div>
          {dismissible && (
            <button
              type="button"
              onClick={onClose}
              aria-label="Close"
              className="-mr-1 shrink-0 rounded-md p-1.5 text-gray-500 hover:bg-gray-100 hover:text-gray-800 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
            >
              <X className="h-4 w-4" aria-hidden="true" />
            </button>
          )}
        </div>
        {children !== undefined && <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>}
        {footer && (
          <div className="flex flex-wrap items-center justify-end gap-2 border-t border-gray-200 bg-gray-50 px-5 py-3 sm:rounded-b-xl">
            {footer}
          </div>
        )}
      </div>
    </div>
  )
}
