import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { MoreHorizontal } from 'lucide-react'

export interface MenuAction {
  /** The item's text (its accessible name). */
  readonly label: string
  readonly onSelect: () => void
  readonly icon?: ReactNode
  readonly tone?: 'default' | 'danger'
  /** Shown but not selectable (`aria-disabled`); say why in `label`. */
  readonly disabled?: boolean
}

/** A divider between groups of items. */
export const MENU_SEPARATOR = 'separator' as const

export type MenuEntry = MenuAction | typeof MENU_SEPARATOR | false | null | undefined

/**
 * A row's "More" menu: an icon button (`aria-haspopup="menu"`,
 * `aria-expanded`) that opens a `role="menu"` of `menuitem`s.
 *
 * Keyboard (WAI-ARIA menu button): Enter, Space or ArrowDown opens on the
 * first item, ArrowUp on the last; arrows move (wrapping), Home and End jump;
 * Enter or Space chooses; Escape closes and returns focus to the button; Tab
 * closes. Choosing an item puts focus back on the button before the action
 * runs, so a confirmation opened by it returns focus there too.
 *
 * The list is `position: fixed` under the button, so a table's sideways
 * scroll container does not clip it; it closes when the page scrolls or
 * resizes. False, null and undefined entries are skipped (for conditional
 * items); empty menus render nothing.
 */
export function RowMenu({ label, items, size = 'sm' }: { readonly label: string; readonly items: readonly MenuEntry[]; readonly size?: 'sm' | 'md' }) {
  // Skipped entries dropped; no separator first, last or twice in a row.
  const entries = items
    .filter((e): e is MenuAction | typeof MENU_SEPARATOR => Boolean(e))
    .filter((e, i, all) => e !== MENU_SEPARATOR || (i > 0 && i < all.length - 1 && all[i - 1] !== MENU_SEPARATOR))
  const actions = entries.filter((e): e is MenuAction => e !== MENU_SEPARATOR)
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(0)
  const [pos, setPos] = useState<{ top?: number; bottom?: number; right: number } | null>(null)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const menuRef = useRef<HTMLDivElement>(null)
  const buttonId = useId()
  const menuId = useId()

  // Place the list under the button (above it when there is no room below).
  useLayoutEffect(() => {
    if (!open) {
      setPos(null)
      return
    }
    const b = buttonRef.current?.getBoundingClientRect()
    const m = menuRef.current?.getBoundingClientRect()
    if (!b) return
    const right = Math.max(8, window.innerWidth - b.right)
    const below = b.bottom + 4
    if (m && below + m.height > window.innerHeight - 8 && b.top - 4 - m.height >= 8) {
      setPos({ bottom: window.innerHeight - b.top + 4, right })
    } else {
      setPos({ top: below, right })
    }
  }, [open])

  // Move focus to the active item.
  useEffect(() => {
    if (!open) return
    menuRef.current?.querySelectorAll<HTMLElement>('[role="menuitem"]')[active]?.focus({ preventScroll: true })
  }, [open, active])

  // Close on a click outside, and when the page moves under the list.
  useEffect(() => {
    if (!open) return
    function onDown(e: MouseEvent) {
      const t = e.target as Node
      if (menuRef.current?.contains(t) || buttonRef.current?.contains(t)) return
      setOpen(false)
    }
    function onMove(e: Event) {
      if (e.target instanceof Node && menuRef.current?.contains(e.target)) return
      setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    window.addEventListener('scroll', onMove, true)
    window.addEventListener('resize', onMove)
    return () => {
      document.removeEventListener('mousedown', onDown)
      window.removeEventListener('scroll', onMove, true)
      window.removeEventListener('resize', onMove)
    }
  }, [open])

  if (actions.length === 0) return null

  function openAt(index: number) {
    setActive(index)
    setOpen(true)
  }

  function close() {
    setOpen(false)
    buttonRef.current?.focus({ preventScroll: true })
  }

  function choose(a: MenuAction) {
    if (a.disabled) return
    close()
    a.onSelect()
  }

  function onButtonKey(e: React.KeyboardEvent) {
    if (e.key === 'ArrowDown') {
      e.preventDefault()
      openAt(0)
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      openAt(actions.length - 1)
    }
  }

  function onMenuKey(e: React.KeyboardEvent) {
    const last = actions.length - 1
    switch (e.key) {
      case 'ArrowDown': e.preventDefault(); setActive(i => (i >= last ? 0 : i + 1)); break
      case 'ArrowUp': e.preventDefault(); setActive(i => (i <= 0 ? last : i - 1)); break
      case 'Home': e.preventDefault(); setActive(0); break
      case 'End': e.preventDefault(); setActive(last); break
      case 'Escape': e.preventDefault(); e.stopPropagation(); close(); break
      case 'Tab': setOpen(false); break
      default: {
        // Typing a letter jumps to the next item starting with it.
        if (e.key.length !== 1 || e.ctrlKey || e.metaKey || e.altKey) return
        const k = e.key.toLowerCase()
        const order = actions.map((_, i) => (active + 1 + i) % actions.length)
        const hit = order.find(i => actions[i].label.toLowerCase().startsWith(k))
        if (hit !== undefined) setActive(hit)
      }
    }
  }

  const box = size === 'sm' ? 'h-7 w-7' : 'h-8 w-8'
  let index = -1
  return (
    <>
      <button
        ref={buttonRef}
        id={buttonId}
        type="button"
        aria-label={label}
        title={label}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        onClick={() => (open ? setOpen(false) : openAt(0))}
        onKeyDown={onButtonKey}
        className={`inline-flex ${box} shrink-0 items-center justify-center rounded-md text-gray-600 transition-colors hover:bg-gray-100 hover:text-gray-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 aria-expanded:bg-gray-100 aria-expanded:text-gray-900`}
      >
        <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
      </button>
      {open && (
        <div
          ref={menuRef}
          id={menuId}
          role="menu"
          aria-labelledby={buttonId}
          aria-orientation="vertical"
          onKeyDown={onMenuKey}
          style={pos ? { top: pos.top, bottom: pos.bottom, right: pos.right } : undefined}
          className="fixed z-50 min-w-[12rem] max-w-[min(20rem,calc(100vw-1rem))] rounded-lg border border-gray-200 bg-white py-1 text-left shadow-lg focus:outline-none"
        >
          {entries.map((e, i) => {
            if (e === MENU_SEPARATOR) return <div key={`sep-${i}`} role="separator" className="my-1 border-t border-gray-100" />
            index += 1
            const mine = index
            const danger = e.tone === 'danger'
            return (
              <button
                key={`${e.label}-${i}`}
                type="button"
                role="menuitem"
                tabIndex={mine === active ? 0 : -1}
                aria-disabled={e.disabled || undefined}
                onClick={() => choose(e)}
                onMouseEnter={() => setActive(mine)}
                className={`flex min-h-[2.25rem] w-full items-center gap-2 px-3 py-1.5 text-left text-sm focus:outline-none aria-disabled:cursor-not-allowed aria-disabled:text-gray-500 ${
                  danger ? 'text-red-700 focus:bg-red-50' : 'text-gray-800 focus:bg-gray-100'
                }`}
              >
                {e.icon && <span aria-hidden="true" className="inline-flex shrink-0 [&>svg]:h-4 [&>svg]:w-4">{e.icon}</span>}
                <span className="min-w-0">{e.label}</span>
              </button>
            )
          })}
        </div>
      )}
    </>
  )
}
