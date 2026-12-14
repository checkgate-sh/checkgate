import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { RefreshCw, Wifi } from 'lucide-react'
import { healthApi } from '../api'
import type { ConnectedClient, EnvironmentHealth } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import { Badge, Button, Card, EmptyState, ErrorBanner, Loading, PageHeader, SectionCard, Table, Td, Th, codeClass, formatDateTime } from '../components/ui'

const REFRESH_MS = 10_000

// ---------------------------------------------------------------------------
// "30s ago" labels tick once a second. Only the labels re-render: a shared
// one-second clock that runs while at least one label is on screen.
// ---------------------------------------------------------------------------

const clockListeners = new Set<() => void>()
let clockTimer: ReturnType<typeof setInterval> | undefined
let clockNow = Math.floor(Date.now() / 1000)

function subscribeClock(listener: () => void) {
  clockListeners.add(listener)
  if (!clockTimer) {
    clockNow = Math.floor(Date.now() / 1000)
    clockTimer = setInterval(() => {
      clockNow = Math.floor(Date.now() / 1000)
      clockListeners.forEach(l => l())
    }, 1_000)
  }
  return () => {
    clockListeners.delete(listener)
    if (clockListeners.size === 0 && clockTimer) {
      clearInterval(clockTimer)
      clockTimer = undefined
    }
  }
}

export function agoText(unixSecs: number, nowSecs: number): string {
  const diff = Math.max(0, nowSecs - unixSecs)
  if (diff < 60) return `${diff}s ago`
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`
  return `${Math.floor(diff / 3600)}h ago`
}

function Ago({ unixSecs }: { readonly unixSecs: number }) {
  const now = useSyncExternalStore(subscribeClock, () => clockNow)
  const iso = new Date(unixSecs * 1000).toISOString()
  return <time dateTime={iso} title={`${formatDateTime(iso, { seconds: true })} (${iso})`}>{agoText(unixSecs, now)}</time>
}

export default function SdkHealth() {
  const [clients, setClients] = useState<ConnectedClient[]>([])
  const [envHealth, setEnvHealth] = useState<EnvironmentHealth[]>([])
  const { environments } = useEnvironment()
  const envName = (id: string | null) => {
    if (!id) return '—'
    return environments.find(e => e.id === id)?.name ?? 'Another project’s environment'
  }
  const [loading, setLoading] = useState(true)
  const [refreshing, setRefreshing] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const inFlight = useRef(false)
  const alive = useRef(true)

  // Never overlaps: a poll that comes due while one is running is skipped.
  const load = useCallback(async () => {
    if (inFlight.current) return
    inFlight.current = true
    try {
      const [data, envs] = await Promise.all([healthApi.connections(), healthApi.environments()])
      if (!alive.current) return
      setClients(data)
      setEnvHealth(envs)
      setError(null)
    } catch (err) {
      if (alive.current) setError(err instanceof Error ? err.message : 'Could not read the connection list.')
    } finally {
      inFlight.current = false
      if (alive.current) {
        setLoading(false)
        setRefreshing(false)
      }
    }
  }, [])

  useEffect(() => {
    alive.current = true
    void load()
    // Polls only while the tab is visible; catches up when it becomes visible again.
    const timer = setInterval(() => {
      if (document.visibilityState !== 'hidden') void load()
    }, REFRESH_MS)
    const onVisibility = () => {
      if (document.visibilityState === 'visible') void load()
    }
    document.addEventListener('visibilitychange', onVisibility)
    return () => {
      alive.current = false
      clearInterval(timer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [load])

  return (
    <div className="space-y-6">
      <PageHeader
        icon={Wifi}
        title="SDK health"
        description="Live streaming connections from SDKs to this server, for the projects you can access. Refreshes every 10 seconds while this tab is open."
        actions={
          <Button
            onClick={() => {
              setRefreshing(true)
              void load()
            }}
            loading={refreshing}
            icon={<RefreshCw className="h-4 w-4" aria-hidden="true" />}
          >
            Refresh
          </Button>
        }
      />

      <p className="max-w-3xl text-sm text-gray-600">
        This is what the <strong>server observes</strong>: which streams are open and which revision each has been
        sent. It does not prove an SDK applied it, and SDKs that poll or serve their offline cache do not appear here.
        For an SDK’s own state use <code className={codeClass}>getHealth()</code> in the application. Each server
        instance tracks its own connections; client addresses are shown as a network prefix unless you are a
        workspace administrator.
      </p>

      <ErrorBanner message={error} onRetry={() => void load()} />

      {envHealth.length > 0 && (
        <ul className="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3" data-testid="env-health" aria-label="Environments">
          {envHealth.map(e => (
            <li key={e.environment_id}>
              <Card className="px-5 py-4">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-sm font-semibold text-gray-900">{envName(e.environment_id)}</span>
                  <Badge tone={e.connections_behind === 0 ? 'success' : 'warning'}>
                    {e.connections_behind === 0 ? 'All streams current' : `${e.connections_behind} behind`}
                  </Badge>
                </div>
                <p className="mt-1 text-xs text-gray-600">
                  {e.connections} stream{e.connections !== 1 ? 's' : ''} · latest revision{' '}
                  <span className="font-mono">{e.latest_revision ?? '—'}</span>
                  {e.oldest_connected_at !== null && (
                    <>
                      {' '}
                      · oldest <Ago unixSecs={e.oldest_connected_at} />
                    </>
                  )}
                </p>
              </Card>
            </li>
          ))}
        </ul>
      )}

      <SectionCard
        title={loading ? 'Connections' : `${clients.length} connection${clients.length !== 1 ? 's' : ''}`}
        description="Open streams on this server instance."
        icon={Wifi}
        bodyClassName=""
      >
        {loading ? (
          <Loading label="Loading connections…" />
        ) : clients.length === 0 ? (
          <EmptyState
            title="No SDKs are connected to this instance"
            description="When an application starts a Checkgate SDK with an SDK key, its stream shows up here within 10 seconds. SDK keys are created on the SDK keys page."
          />
        ) : (
          <Table
            caption="Connected SDK streams"
            head={
              <>
                <Th>Connection</Th>
                <Th>SDK key</Th>
                <Th>Environment</Th>
                <Th>Client address</Th>
                <Th>Connected</Th>
                <Th>
                  <span title="Highest revision written to this stream">Delivered revision</span>
                </Th>
              </>
            }
          >
            {clients.map(c => (
              <tr key={c.connection_id}>
                <Td className="font-mono text-xs text-gray-600">{c.connection_id}</Td>
                <Td>{c.sdk_key_name ?? <span className="text-gray-600">Dashboard</span>}</Td>
                <Td>{envName(c.environment_id)}</Td>
                <Td className="font-mono text-xs">{c.client_ip}</Td>
                <Td className="text-gray-600">
                  <Ago unixSecs={c.connected_at} />
                </Td>
                <Td className="font-mono text-xs">{c.last_delivered_revision ?? '—'}</Td>
              </tr>
            ))}
          </Table>
        )}
      </SectionCard>
    </div>
  )
}
