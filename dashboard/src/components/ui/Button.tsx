import { forwardRef, type ButtonHTMLAttributes, type ReactNode } from 'react'
import { Loader2 } from 'lucide-react'

type Variant = 'primary' | 'secondary' | 'danger' | 'ghost' | 'link'
type Size = 'sm' | 'md'

// Unavailable buttons use aria-disabled, not the disabled attribute: a
// focused button that becomes unavailable while busy keeps focus (with
// `disabled` the browser drops it to <body> and screen readers hear nothing;
// WCAG 2.4.3). Activation is ignored while aria-disabled.
const VARIANTS: Record<Variant, string> = {
  primary: 'bg-brand-600 text-white shadow-sm hover:bg-brand-700 aria-disabled:bg-brand-600/60 aria-disabled:hover:bg-brand-600/60',
  secondary: 'border border-gray-300 bg-white text-gray-800 shadow-sm hover:bg-gray-50 aria-disabled:text-gray-500 aria-disabled:hover:bg-white',
  danger: 'bg-red-600 text-white shadow-sm hover:bg-red-700 aria-disabled:bg-red-600/60 aria-disabled:hover:bg-red-600/60',
  ghost: 'text-gray-700 hover:bg-gray-100 aria-disabled:text-gray-500 aria-disabled:hover:bg-transparent',
  link: 'text-brand-700 underline-offset-2 hover:underline aria-disabled:text-gray-500 aria-disabled:no-underline',
}

/** Props that make a button unavailable but still focusable. */
export function unavailableProps(unavailable: boolean, onClick?: React.MouseEventHandler<HTMLButtonElement>) {
  return {
    'aria-disabled': unavailable || undefined,
    onClick: (e: React.MouseEvent<HTMLButtonElement>) => {
      if (unavailable) {
        e.preventDefault()
        e.stopPropagation()
        return
      }
      onClick?.(e)
    },
  }
}

const SIZES: Record<Size, string> = {
  sm: 'h-8 gap-1.5 px-3 text-xs',
  md: 'h-9 gap-2 px-3.5 text-sm',
}

export function buttonClass(variant: Variant = 'secondary', size: Size = 'md', extra = ''): string {
  const pad = variant === 'link' ? 'px-0 h-auto' : SIZES[size]
  return (
    `inline-flex items-center justify-center rounded-lg font-medium whitespace-nowrap transition-colors ` +
    `focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 focus-visible:ring-offset-2 ` +
    `aria-disabled:cursor-not-allowed ${VARIANTS[variant]} ${variant === 'link' ? 'text-sm gap-1' : pad} ${extra}`
  )
}

export interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  readonly variant?: Variant
  readonly size?: Size
  /** Shows a spinner, disables the button and sets `aria-busy`. */
  readonly loading?: boolean
  readonly icon?: ReactNode
}

export const Button = forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { variant = 'secondary', size = 'md', loading = false, icon, className = '', children, disabled, type = 'button', onClick, ...rest },
  ref,
) {
  return (
    <button
      ref={ref}
      type={type}
      aria-busy={loading || undefined}
      className={buttonClass(variant, size, className)}
      {...rest}
      {...unavailableProps(Boolean(disabled || loading), onClick)}
    >
      {loading ? <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" /> : icon}
      {children}
    </button>
  )
})

/**
 * A button with only an icon. `label` is required: it is the accessible name
 * and the tooltip, so the purpose is never conveyed by the icon alone.
 */
export const IconButton = forwardRef<
  HTMLButtonElement,
  Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'children'> & {
    readonly label: string
    readonly icon: ReactNode
    readonly tone?: 'default' | 'danger'
    readonly size?: Size
  }
>(function IconButton({ label, icon, tone = 'default', size = 'md', className = '', type = 'button', disabled, onClick, ...rest }, ref) {
  const box = size === 'sm' ? 'h-7 w-7' : 'h-8 w-8'
  const colors =
    tone === 'danger'
      ? 'text-gray-600 hover:bg-red-50 hover:text-red-700'
      : 'text-gray-600 hover:bg-gray-100 hover:text-gray-900'
  return (
    <button
      ref={ref}
      type={type}
      aria-label={label}
      title={label}
      className={`inline-flex ${box} shrink-0 items-center justify-center rounded-md transition-colors ${colors} focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 aria-disabled:cursor-not-allowed aria-disabled:opacity-50 ${className}`}
      {...rest}
      {...unavailableProps(Boolean(disabled), onClick)}
    >
      <span aria-hidden="true" className="inline-flex [&>svg]:h-4 [&>svg]:w-4">{icon}</span>
    </button>
  )
})
