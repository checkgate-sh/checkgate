import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { Check, ChevronsUpDown } from 'lucide-react'

export interface SwitcherOption {
  readonly id: string
  readonly label: string
  /** Shown before the label (e.g. the environment's colour dot). */
  readonly marker?: ReactNode
  /** Extra words after the label ("default", "protected"). */
  readonly note?: string
}

/**
 * A select-like popover for the project or environment: a button with
 * `aria-haspopup="listbox"` and a listbox of options. Keyboard: Enter, Space
 * or ArrowDown opens; arrows, Home and End move; Enter selects; Escape and
 * Tab close; typing a letter jumps to the next option starting with it.
 */
export function ContextSwitcher({
  label,
  value,
  options,
  onChange,
  footer,
  icon,
}: {
  /** What is being chosen ("Project", "Environment"): the accessible name. */
  readonly label: string
  readonly value: string | null
  readonly options: readonly SwitcherOption[]
  readonly onChange: (id: string) => void
  /** An action under the list (e.g. "New project"). */
  readonly footer?: ReactNode
  readonly icon?: ReactNode
}) {
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(0)
  const rootRef = useRef<HTMLDivElement>(null)
  const buttonRef = useRef<HTMLButtonElement>(null)
  const listRef = useRef<HTMLUListElement>(null)
  const listId = useId()
  const labelId = useId()
  const current = options.find(o => o.id === value) ?? null

  useEffect(() => {
    if (!open) return
    const i = Math.max(0, options.findIndex(o => o.id === value))
    setActive(i)
    listRef.current?.focus()
    function onDown(e: MouseEvent) {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    return () => document.removeEventListener('mousedown', onDown)
  }, [open, options, value])

  useEffect(() => {
    if (!open) return
    listRef.current?.querySelector<HTMLElement>(`[data-index="${active}"]`)?.scrollIntoView?.({ block: "nearest" })
  }, [active, open])

  function close(focusButton = true) {
    setOpen(false)
    if (focusButton) buttonRef.current?.focus()
  }

  function choose(i: number) {
    const o = options[i]
    if (o) onChange(o.id)
    close()
  }

  function onListKey(e: React.KeyboardEvent) {
    const last = options.length - 1
    switch (e.key) {
      case 'ArrowDown': e.preventDefault(); setActive(a => Math.min(last, a + 1)); break
      case 'ArrowUp': e.preventDefault(); setActive(a => Math.max(0, a - 1)); break
      case 'Home': e.preventDefault(); setActive(0); break
      case 'End': e.preventDefault(); setActive(last); break
      case 'Enter':
      case ' ': e.preventDefault(); choose(active); break
      case 'Escape': e.preventDefault(); e.stopPropagation(); close(); break
      case 'Tab': setOpen(false); break
      default:
        if (e.key.length === 1 && /\S/.test(e.key)) {
          const k = e.key.toLowerCase()
          const order = [...options.slice(active + 1), ...options.slice(0, active + 1)]
          const hit = order.find(o => o.label.toLowerCase().startsWith(k))
          if (hit) setActive(options.indexOf(hit))
        }
    }
  }

  return (
    <div ref={rootRef} className="relative min-w-0">
      <span id={labelId} className="sr-only">{label}</span>
      <button
        ref={buttonRef}
        type="button"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        aria-labelledby={`${labelId} ${labelId}-value`}
        disabled={options.length === 0}
        onClick={() => setOpen(o => !o)}
        onKeyDown={e => {
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault()
            setOpen(true)
          }
        }}
        className="flex h-9 w-full min-w-0 items-center gap-2 rounded-lg border border-gray-300 bg-white px-2.5 text-left text-sm shadow-sm hover:bg-gray-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 disabled:cursor-not-allowed disabled:opacity-60"
      >
        {icon && <span aria-hidden="true" className="shrink-0 text-gray-500 [&>svg]:h-4 [&>svg]:w-4">{icon}</span>}
        {current?.marker}
        <span className="min-w-0 flex-1">
          <span className="block text-[11px] font-medium leading-none text-gray-600">{label}</span>
          <span id={`${labelId}-value`} className="block truncate font-medium leading-tight text-gray-900">
            {current?.label ?? 'None'}
          </span>
        </span>
        <ChevronsUpDown className="h-4 w-4 shrink-0 text-gray-500" aria-hidden="true" />
      </button>

      {open && (
        <div className="absolute left-0 z-50 mt-1 w-full min-w-[14rem] overflow-hidden rounded-lg border border-gray-200 bg-white shadow-lg">
          <ul
            ref={listRef}
            id={listId}
            role="listbox"
            aria-labelledby={labelId}
            aria-activedescendant={`${listId}-opt-${active}`}
            tabIndex={-1}
            onKeyDown={onListKey}
            className="max-h-72 overflow-y-auto py-1 focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-brand-600"
          >
            {options.map((o, i) => {
              const selected = o.id === value
              return (
                <li
                  key={o.id}
                  id={`${listId}-opt-${i}`}
                  data-index={i}
                  role="option"
                  aria-selected={selected}
                  onMouseEnter={() => setActive(i)}
                  onClick={() => choose(i)}
                  className={`flex cursor-pointer items-center gap-2 px-3 py-2 text-sm ${
                    i === active ? 'bg-brand-100 text-brand-900 shadow-[inset_3px_0_0_theme(colors.brand.600)]' : 'text-gray-800'
                  }`}
                >
                  {o.marker}
                  <span className="min-w-0 flex-1 truncate">{o.label}</span>
                  {o.note && <span className="text-xs text-gray-600">{o.note}</span>}
                  {selected && <Check className="h-4 w-4 shrink-0 text-brand-700" aria-hidden="true" />}
                </li>
              )
            })}
          </ul>
          {footer && <div className="border-t border-gray-200 p-1">{footer}</div>}
        </div>
      )}
    </div>
  )
}

/** The environment's colour as a dot (decorative: the name carries the meaning). */
export function EnvDot({ color }: { readonly color: string }) {
  return <span aria-hidden="true" className="h-2.5 w-2.5 shrink-0 rounded-full ring-1 ring-black/10" style={{ backgroundColor: color }} />
}
