import { useEffect, useId, useRef, useState } from 'react'
import { X } from 'lucide-react'
import { useFocusTrap, useScrollLock } from './ui/useFocusTrap'

/**
 * Right-hand slide-over panel: `role="dialog"`, `aria-modal`, labelled by its
 * title; focus moves in, stays inside (Tab wraps), Escape and the backdrop
 * close it, and focus returns to the control that opened it. Full width on
 * small screens.
 *
 * Rendered inline (not via a portal): staying in the tree keeps React context
 * (environment, auth) available to the contents without re-providing it.
 */
export default function Drawer({
  open,
  title,
  subtitle,
  onClose,
  children,
  width = 'max-w-3xl',
}: {
  readonly open: boolean
  readonly title: string
  readonly subtitle?: React.ReactNode
  readonly onClose: () => void
  /**
   * Fills the area below the header as a `min-h-0` flex column — the consumer
   * owns scrolling, so it can pin its own action bar below a scrolling body.
   */
  readonly children: React.ReactNode
  readonly width?: string
}) {
  const panelRef = useRef<HTMLDivElement>(null)
  const titleId = useId()
  // Drives the enter transition: the panel mounts translated off-screen, then
  // flips to `entered` on the next frame.
  const [entered, setEntered] = useState(false)

  useEffect(() => {
    if (!open) {
      setEntered(false)
      return
    }
    const raf = requestAnimationFrame(() => setEntered(true))
    return () => cancelAnimationFrame(raf)
  }, [open])

  useFocusTrap(panelRef, open, onClose)
  useScrollLock(open)

  if (!open) return null

  return (
    // !m-0: a parent with space-y-* would otherwise push the fixed overlay
    // down by its gap (it rendered 16 px below the top of the flags page).
    <div className="fixed inset-0 z-50 flex justify-end !m-0">
      <div
        aria-hidden="true"
        onClick={onClose}
        className={`absolute inset-0 bg-gray-900/50 transition-opacity duration-200 motion-reduce:transition-none ${
          entered ? 'opacity-100' : 'opacity-0'
        }`}
      />

      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className={`relative flex h-full w-full ${width} flex-col bg-gray-50 shadow-2xl outline-none transition-transform duration-200 ease-out motion-reduce:transition-none ${
          entered ? 'translate-x-0' : 'translate-x-full'
        }`}
      >
        <div className="flex items-start justify-between gap-4 border-b border-gray-200 bg-white px-5 py-4 sm:px-6">
          <div className="min-w-0">
            <h2 id={titleId} className="text-base font-semibold text-gray-900">{title}</h2>
            {subtitle && <div className="mt-0.5 text-sm text-gray-600">{subtitle}</div>}
          </div>
          <button
            type="button"
            onClick={onClose}
            className="-mr-1.5 shrink-0 rounded-md p-1.5 text-gray-500 transition-colors hover:bg-gray-100 hover:text-gray-800 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
            aria-label="Close"
          >
            <X className="h-4 w-4" aria-hidden="true" />
          </button>
        </div>

        <div className="flex min-h-0 flex-1 flex-col">{children}</div>
      </div>
    </div>
  )
}
