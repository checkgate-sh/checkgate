import { useCallback, useEffect, useId, useState } from 'react'
import { useLocation } from 'react-router-dom'
import { errorCode, ssoApi, type SsoButton } from '../api'
import { Button, Dialog, inputClass, labelClass } from './ui'

/**
 * Asks the administrator to confirm it is them (password, or a linked
 * provider), then calls `onConfirmed`. Shown when the server answers
 * `reauthentication_required` (sensitive changes need a sign-in from the last
 * 15 minutes). A modal dialog: focus moves in and returns afterwards.
 */
export function ConfirmIdentity({
  onConfirmed,
  onCancel,
  returnTo,
  subject = 'This change',
}: {
  readonly onConfirmed: () => void
  readonly onCancel: () => void
  /** Where a provider sign-in comes back to. */
  readonly returnTo: string
  /** What needs the recent sign-in, for the explanation line. */
  readonly subject?: string
}) {
  const [password, setPassword] = useState('')
  const [buttons, setButtons] = useState<SsoButton[]>([])
  const [linked, setLinked] = useState<Set<string>>(new Set())
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const fieldId = useId()
  useEffect(() => {
    Promise.all([ssoApi.buttons(), ssoApi.identities()])
      .then(([b, ids]) => {
        setButtons(b)
        setLinked(new Set(ids.map(i => i.provider)))
      })
      .catch(() => undefined)
  }, [])
  const providers = buttons.filter(b => linked.has(b.slug))
  return (
    <Dialog
      open
      size="sm"
      onClose={onCancel}
      title="Confirm it is you"
      description={`${subject} needs a sign-in from the last 15 minutes.`}
      footer={
        <>
          <Button variant="secondary" onClick={onCancel}>Cancel</Button>
          <Button variant="primary" type="submit" form={`${fieldId}-form`} disabled={!password} loading={busy}>
            Confirm
          </Button>
        </>
      }
    >
      <form
        id={`${fieldId}-form`}
        onSubmit={e => {
          e.preventDefault()
          setBusy(true)
          setError('')
          ssoApi
            .reauthenticate(password)
            .then(onConfirmed)
            .catch(err => setError(err instanceof Error ? err.message : 'That did not work.'))
            .finally(() => setBusy(false))
        }}
      >
        <label htmlFor={fieldId} className={labelClass}>Your password</label>
        <input
          id={fieldId}
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={e => setPassword(e.target.value)}
          className={`${inputClass} mt-1.5`}
          aria-invalid={error ? true : undefined}
        />
      </form>
      {providers.length > 0 && (
        <div className="mt-4">
          <p className="text-sm text-gray-700">Or confirm with your identity provider:</p>
          <div className="mt-2 flex flex-wrap gap-2">
            {providers.map(p => (
              <Button
                key={p.slug}
                size="sm"
                onClick={() => {
                  ssoApi
                    .reauthenticateSso(p.slug, returnTo)
                    .then(r => window.location.assign(r.authorize_url))
                    .catch(err => setError(err instanceof Error ? err.message : 'That did not work.'))
                }}
              >
                Confirm with {p.name}
              </Button>
            ))}
          </div>
        </div>
      )}
      <div aria-live="polite">{error && <p role="alert" className="mt-3 text-sm font-medium text-red-700">{error}</p>}</div>
    </Dialog>
  )
}

/**
 * Runs `action`; if the server asks for a recent sign-in, shows
 * {@link ConfirmIdentity} first and then runs it again. An error of the
 * second run goes to `onError` (it used to be lost). A provider sign-in
 * returns to the current page unless `returnTo` says otherwise.
 */
export function useConfirmed(returnTo?: string, subject?: string, onError?: (err: unknown) => void) {
  const location = useLocation()
  const back = returnTo ?? `${location.pathname}${location.search}`
  const [pending, setPending] = useState<(() => Promise<void>) | null>(null)
  const run = useCallback(async (action: () => Promise<void>) => {
    try {
      await action()
    } catch (err) {
      if (errorCode(err) === 'reauthentication_required') {
        setPending(() => action)
        return
      }
      throw err
    }
  }, [])
  const prompt = pending ? (
    <ConfirmIdentity
      returnTo={back}
      subject={subject}
      onCancel={() => setPending(null)}
      onConfirmed={() => {
        const action = pending
        setPending(null)
        void action().catch(err => {
          if (onError) onError(err)
          else console.error(err)
        })
      }}
    />
  ) : null
  return { run, prompt }
}
