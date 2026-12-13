import { lazy, type ComponentType } from 'react'

type Loader<P> = () => Promise<{ default: ComponentType<P> }>

export interface LazyPage<P> {
  (props: P): React.ReactElement
  /** Starts loading the page's code (idempotent). */
  preload(): Promise<void>
}

/**
 * A code-split page that does not suspend once its code is loaded (v0.3.0
 * M7). `React.lazy` alone suspends on first render even when the chunk has
 * arrived, and React then holds the fallback for its reveal throttle
 * (~300 ms). With `preload()` started early (at startup for the page being
 * opened, on idle for the rest), the page renders synchronously.
 */
export function lazyPage<P extends object>(load: Loader<P>): LazyPage<P> {
  let Loaded: ComponentType<P> | null = null
  let pending: Promise<void> | null = null
  const preload = () =>
    (pending ??= load().then(m => {
      Loaded = m.default
    }).catch(err => {
      // A failed chunk (deploy in between, network) may be retried.
      pending = null
      throw err
    }))
  const Suspending = lazy(() => preload().then(() => ({ default: Loaded as ComponentType<P> })))
  const Page = ((props: P) => (Loaded ? <Loaded {...props} /> : <Suspending {...props} />)) as LazyPage<P>
  Page.preload = preload
  return Page
}

/** Runs `fn` when the browser is idle (or after `ms` where idle callbacks are missing). */
export function whenIdle(fn: () => void, ms = 1500): void {
  const w = window as Window & { requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => number }
  if (typeof w.requestIdleCallback === 'function') w.requestIdleCallback(fn, { timeout: ms * 2 })
  else window.setTimeout(fn, ms)
}
