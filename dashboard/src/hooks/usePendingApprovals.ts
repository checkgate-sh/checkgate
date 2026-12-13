import { useEffect, useState } from 'react'
import { adminGrantsApi, ssoApi } from '../api'

/**
 * How many changes wait for a second administrator (administrator grants,
 * retention requests, sign-in recovery). One shared, short-lived answer for
 * the sidebar badge and the Overview, so neither adds requests to every
 * page. Only call it for workspace administrators.
 */
let cache: { at: number; value: Promise<number> } | null = null
const TTL_MS = 30_000
const listeners = new Set<() => void>()

function load(): Promise<number> {
  if (cache && Date.now() - cache.at < TTL_MS) return cache.value
  const value = Promise.allSettled([
    Promise.resolve().then(() => adminGrantsApi.list()),
    Promise.resolve().then(() => ssoApi.recoveryRequests()),
  ]).then(([g, r]) => {
    const grants = g.status === 'fulfilled' ? g.value.filter(x => x.status === 'pending').length : 0
    const recoveries = r.status === 'fulfilled' ? r.value.filter(x => x.status === 'pending').length : 0
    return grants + recoveries
  })
  cache = { at: Date.now(), value }
  return value
}

/** Forget the cached count (after approving, rejecting or asking). */
export function invalidatePendingApprovals() {
  cache = null
  for (const l of listeners) l()
}

export function usePendingApprovals(enabled: boolean): number | null {
  const [count, setCount] = useState<number | null>(null)
  const [tick, setTick] = useState(0)
  useEffect(() => {
    const l = () => setTick(t => t + 1)
    listeners.add(l)
    return () => {
      listeners.delete(l)
    }
  }, [])
  useEffect(() => {
    if (!enabled) return
    let cancelled = false
    load().then(n => {
      if (!cancelled) setCount(n)
    }, () => undefined)
    return () => {
      cancelled = true
    }
  }, [enabled, tick])
  return enabled ? count : null
}
