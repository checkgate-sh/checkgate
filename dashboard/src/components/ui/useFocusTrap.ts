import { useEffect, useRef, type RefObject } from 'react'

const FOCUSABLE = [
  'a[href]',
  'area[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  'iframe',
  '[tabindex]:not([tabindex="-1"])',
  '[contenteditable="true"]',
].join(',')

/** Focusable descendants of `root`, in tab order (visible ones only). */
export function focusableIn(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
    el => !el.hasAttribute('inert') && el.getAttribute('aria-hidden') !== 'true',
  )
}

/**
 * While `active`: moves focus into `ref` (the element marked
 * `data-autofocus`, else the first field, else the container), keeps Tab and
 * Shift+Tab inside it, calls `onEscape` on Escape, and gives focus back to
 * the element that had it when the trap ends.
 */
export function useFocusTrap(
  ref: RefObject<HTMLElement | null>,
  active: boolean,
  onEscape?: () => void,
) {
  const escapeRef = useRef(onEscape)
  escapeRef.current = onEscape
  useEffect(() => {
    if (!active) return
    const root = ref.current
    if (!root) return
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null

    const preferred =
      root.querySelector<HTMLElement>('[data-autofocus]') ??
      focusableIn(root).find(el => el.matches('input, select, textarea')) ??
      focusableIn(root)[0]
    ;(preferred ?? root).focus({ preventScroll: true })

    function onKeyDown(e: KeyboardEvent) {
      if (!root) return
      if (e.key === 'Escape' && escapeRef.current) {
        e.stopPropagation()
        escapeRef.current()
        return
      }
      if (e.key !== 'Tab') return
      const items = focusableIn(root)
      if (items.length === 0) {
        e.preventDefault()
        root.focus()
        return
      }
      const first = items[0]
      const last = items[items.length - 1]
      const current = document.activeElement
      if (e.shiftKey && (current === first || !root.contains(current))) {
        e.preventDefault()
        last.focus()
      } else if (!e.shiftKey && (current === last || !root.contains(current))) {
        e.preventDefault()
        first.focus()
      }
    }
    root.addEventListener('keydown', onKeyDown)
    return () => {
      root.removeEventListener('keydown', onKeyDown)
      // Return focus only if it is still inside the closing dialog (or lost),
      // so a dialog that opens another dialog does not steal it back.
      const lost = !document.activeElement || document.activeElement === document.body || root.contains(document.activeElement)
      if (!lost) return
      if (previous && previous.isConnected) previous.focus({ preventScroll: true })
      // The control that opened it is gone (its row was deleted): the page
      // heading is the next best place (WCAG 2.4.3).
      else focusPageHeading()
    }
  }, [active, ref])
}

/** Locks page scroll while `active` (nested locks are counted). */
let scrollLocks = 0
export function useScrollLock(active: boolean) {
  useEffect(() => {
    if (!active) return
    scrollLocks += 1
    const prev = document.body.style.overflow
    document.body.style.overflow = 'hidden'
    return () => {
      scrollLocks -= 1
      if (scrollLocks === 0) document.body.style.overflow = prev
    }
  }, [active])
}

/** Moves focus to the page's heading (after a removal or a navigation). */
export function focusPageHeading() {
  const h = document.querySelector<HTMLElement>('[data-page-heading]')
  h?.focus({ preventScroll: true })
}
