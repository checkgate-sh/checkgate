import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { AlertTriangle, CheckCircle2, Info, X, XCircle } from 'lucide-react'
import { Dialog } from './Dialog'
import { Button } from './Button'
import { inputClass, labelClass } from './styles'

// ---------------------------------------------------------------------------
// Confirmation and text prompts (replace window.confirm / window.prompt)
// ---------------------------------------------------------------------------

export interface ConfirmOptions {
  readonly title: string
  /** What will happen, in plain words. */
  readonly message?: ReactNode
  readonly confirmLabel?: string
  readonly cancelLabel?: string
  /** `danger` for anything that deletes, revokes or cannot be undone. */
  readonly tone?: 'default' | 'danger'
}

export interface PromptOptions extends ConfirmOptions {
  readonly inputLabel: string
  readonly placeholder?: string
  readonly initialValue?: string
  /** The value may be empty (default true). */
  readonly optional?: boolean
  readonly multiline?: boolean
  readonly maxLength?: number
}

type Request =
  | { kind: 'confirm'; options: ConfirmOptions; resolve: (ok: boolean) => void }
  | { kind: 'prompt'; options: PromptOptions; resolve: (value: string | null) => void }

interface FeedbackApi {
  confirm(options: ConfirmOptions): Promise<boolean>
  prompt(options: PromptOptions): Promise<string | null>
  notify(message: ReactNode, tone?: ToastTone): void
}

type ToastTone = 'success' | 'error' | 'info' | 'warning'
interface Toast { id: number; tone: ToastTone; message: ReactNode }

const FeedbackContext = createContext<FeedbackApi | null>(null)

/** Provides {@link useConfirm}, {@link usePrompt} and {@link useToast}. Mounted once, in `main.tsx`. */
export function FeedbackProvider({ children }: { readonly children: ReactNode }) {
  const [queue, setQueue] = useState<Request[]>([])
  const [toasts, setToasts] = useState<Toast[]>([])
  const nextId = useRef(1)

  const confirm = useCallback(
    (options: ConfirmOptions) => new Promise<boolean>(resolve => setQueue(q => [...q, { kind: 'confirm', options, resolve }])),
    [],
  )
  const prompt = useCallback(
    (options: PromptOptions) => new Promise<string | null>(resolve => setQueue(q => [...q, { kind: 'prompt', options, resolve }])),
    [],
  )
  const dismiss = useCallback((id: number) => setToasts(t => t.filter(x => x.id !== id)), [])
  const notify = useCallback((message: ReactNode, tone: ToastTone = 'success') => {
    const id = nextId.current++
    setToasts(t => [...t.slice(-3), { id, tone, message }])
  }, [])

  const api = useMemo(() => ({ confirm, prompt, notify }), [confirm, prompt, notify])
  const current = queue[0]
  const finish = (value: boolean | string | null) => {
    if (!current) return
    if (current.kind === 'confirm') current.resolve(value === true)
    else current.resolve(typeof value === 'string' ? value : null)
    setQueue(q => q.slice(1))
  }

  return (
    <FeedbackContext.Provider value={api}>
      {children}
      {current?.kind === 'confirm' && (
        <ConfirmDialog key={queue.length} options={current.options} onDone={finish} />
      )}
      {current?.kind === 'prompt' && (
        <PromptDialog key={queue.length} options={current.options} onDone={finish} />
      )}
      <ToastRegion toasts={toasts} onDismiss={dismiss} />
    </FeedbackContext.Provider>
  )
}

function useFeedback(): FeedbackApi {
  const ctx = useContext(FeedbackContext)
  if (!ctx) throw new Error('FeedbackProvider is missing')
  return ctx
}

/** `const confirm = useConfirm(); if (!(await confirm({ title, tone: 'danger' }))) return` */
export function useConfirm() {
  return useFeedback().confirm
}

/** Asks for a line of text; resolves `null` when cancelled. */
export function usePrompt() {
  return useFeedback().prompt
}

/** `toast.success('Saved')`, `toast.error(message)`: a polite live-region notice. */
export function useToast() {
  const { notify } = useFeedback()
  return useMemo(
    () => ({
      success: (m: ReactNode) => notify(m, 'success'),
      error: (m: ReactNode) => notify(m, 'error'),
      info: (m: ReactNode) => notify(m, 'info'),
      warning: (m: ReactNode) => notify(m, 'warning'),
    }),
    [notify],
  )
}

function ConfirmDialog({ options, onDone }: { options: ConfirmOptions; onDone: (ok: boolean) => void }) {
  const danger = options.tone === 'danger'
  return (
    <Dialog
      open
      size="sm"
      onClose={() => onDone(false)}
      title={options.title}
      description={typeof options.message === 'string' ? options.message : undefined}
      footer={
        <>
          <Button variant="secondary" onClick={() => onDone(false)} data-autofocus={danger ? true : undefined}>
            {options.cancelLabel ?? 'Cancel'}
          </Button>
          <Button variant={danger ? 'danger' : 'primary'} onClick={() => onDone(true)} data-autofocus={danger ? undefined : true}>
            {options.confirmLabel ?? 'Confirm'}
          </Button>
        </>
      }
    >
      {typeof options.message === 'string' || options.message === undefined ? undefined : options.message}
    </Dialog>
  )
}

function PromptDialog({ options, onDone }: { options: PromptOptions; onDone: (v: string | null) => void }) {
  const [value, setValue] = useState(options.initialValue ?? '')
  const optional = options.optional ?? true
  const invalid = !optional && value.trim() === ''
  const Field = options.multiline ? 'textarea' : 'input'
  return (
    <Dialog
      open
      size="sm"
      onClose={() => onDone(null)}
      title={options.title}
      description={typeof options.message === 'string' ? options.message : undefined}
      footer={
        <>
          <Button variant="secondary" onClick={() => onDone(null)}>{options.cancelLabel ?? 'Cancel'}</Button>
          <Button
            type="submit"
            form="cg-prompt-form"
            variant={options.tone === 'danger' ? 'danger' : 'primary'}
            disabled={invalid}
          >
            {options.confirmLabel ?? 'OK'}
          </Button>
        </>
      }
    >
      <form
        id="cg-prompt-form"
        onSubmit={e => {
          e.preventDefault()
          if (!invalid) onDone(value.trim())
        }}
      >
        <label htmlFor="cg-prompt-input" className={labelClass}>
          {options.inputLabel}
          {optional && <span className="ml-1 font-normal text-gray-600">(optional)</span>}
        </label>
        <Field
          id="cg-prompt-input"
          className={`${inputClass} mt-1.5 ${options.multiline ? 'min-h-[5rem]' : ''}`}
          value={value}
          placeholder={options.placeholder}
          maxLength={options.maxLength}
          onChange={e => setValue(e.target.value)}
        />
      </form>
    </Dialog>
  )
}

const TOAST_STYLE: Record<ToastTone, { icon: typeof Info; cls: string }> = {
  success: { icon: CheckCircle2, cls: 'border-green-200 bg-white text-gray-900 [&_svg.lead]:text-green-700' },
  error: { icon: XCircle, cls: 'border-red-200 bg-white text-gray-900 [&_svg.lead]:text-red-700' },
  warning: { icon: AlertTriangle, cls: 'border-amber-200 bg-white text-gray-900 [&_svg.lead]:text-amber-700' },
  info: { icon: Info, cls: 'border-gray-200 bg-white text-gray-900 [&_svg.lead]:text-brand-700' },
}

function ToastRegion({ toasts, onDismiss }: { toasts: Toast[]; onDismiss: (id: number) => void }) {
  return (
    // Each toast is its own status/alert region (one live region each, no
    // nesting). At the top on small screens, so it never covers a dialog's
    // bottom sheet; bottom right from `sm` up.
    <div className="pointer-events-none fixed inset-x-0 top-0 z-[70] flex flex-col items-center gap-2 p-4 sm:bottom-0 sm:top-auto sm:items-end">
      {toasts.map(t => (
        <ToastItem key={t.id} toast={t} onDismiss={onDismiss} />
      ))}
    </div>
  )
}

function ToastItem({ toast, onDismiss }: { toast: Toast; onDismiss: (id: number) => void }) {
  const { icon: Icon, cls } = TOAST_STYLE[toast.tone]
  // Errors stay until dismissed; other notices leave after a time that grows
  // with their length, paused while pointed at or focused (WCAG 2.2.1).
  const [paused, setPaused] = useState(false)
  const text = typeof toast.message === 'string' ? toast.message : ''
  useEffect(() => {
    if (toast.tone === 'error' || paused) return
    const t = setTimeout(() => onDismiss(toast.id), Math.max(6000, text.length * 80))
    return () => clearTimeout(t)
  }, [toast, onDismiss, paused, text.length])
  return (
    <div
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onFocus={() => setPaused(true)}
      onBlur={() => setPaused(false)}
      role={toast.tone === 'error' ? 'alert' : 'status'}
      className={`pointer-events-auto flex w-full max-w-sm items-start gap-3 rounded-lg border p-3 text-sm shadow-lg ${cls}`}
    >
      <Icon className="lead mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
      <div className="min-w-0 flex-1 break-words">{toast.message}</div>
      <button
        type="button"
        onClick={() => onDismiss(toast.id)}
        aria-label="Dismiss notification"
        className="-m-1 rounded p-1 text-gray-500 hover:bg-gray-100 hover:text-gray-800 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
      >
        <X className="h-3.5 w-3.5" aria-hidden="true" />
      </button>
    </div>
  )
}
