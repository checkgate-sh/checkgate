import { useCallback, useEffect, useRef, useState } from 'react'
import { Check, MessageSquare, Plus, Send, Unplug } from 'lucide-react'
import { integrationsApi } from '../api'
import { INTEGRATION_EVENTS, type Integration, type IntegrationKind, type IntegrationTestResult } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  PageHeader,
  SectionCard,
  Table,
  Td,
  Th,
  Toggle,
  hintClass,
  inputClass,
  labelClass,
  useConfirm,
  useToast,
} from '../components/ui'

const KIND_LABEL: Record<IntegrationKind, string> = {
  slack: 'Slack',
  teams: 'Microsoft Teams',
}

const KIND_HINT: Record<IntegrationKind, string> = {
  slack: 'In Slack: Apps → Incoming Webhooks → Add to Workspace, then copy the webhook URL.',
  teams: 'In the Teams channel: Connectors → Incoming Webhook → Create, then copy the URL.',
}

/** Friendly label for an event name, e.g. `flag.created` → "Flag created". */
function eventLabel(event: string): string {
  const [group, action] = event.split('.')
  const subject = group === 'change_request' ? 'Change request' : 'Flag'
  return `${subject} ${action}`
}

/** A chip-shaped choice backed by a real form control (radio or checkbox). */
function ChoiceChip({
  type,
  name,
  checked,
  onChange,
  children,
}: {
  type: 'radio' | 'checkbox'
  name: string
  checked: boolean
  onChange: () => void
  children: React.ReactNode
}) {
  return (
    <label className="cursor-pointer">
      <input type={type} name={name} checked={checked} onChange={onChange} className="peer sr-only" />
      <span
        className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-sm font-medium transition-colors peer-focus-visible:ring-2 peer-focus-visible:ring-brand-600 peer-focus-visible:ring-offset-2 ${
          checked ? 'border-brand-300 bg-brand-50 text-brand-800' : 'border-gray-300 bg-white text-gray-700 hover:bg-gray-50'
        }`}
      >
        {checked && <Check className="h-3.5 w-3.5" aria-hidden="true" />}
        {children}
      </span>
    </label>
  )
}

function CreateForm({ envId, onCreated }: { envId: string; onCreated: (i: Integration) => void }) {
  const toast = useToast()
  const [kind, setKind] = useState<IntegrationKind>('slack')
  const [name, setName] = useState('')
  const [url, setUrl] = useState('')
  const [events, setEvents] = useState<string[]>([])
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  function toggleEvent(event: string) {
    setEvents(prev => (prev.includes(event) ? prev.filter(e => e !== event) : [...prev, event]))
  }

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    setSaving(true)
    setError(null)
    try {
      const created = await integrationsApi.create(envId, {
        kind,
        name,
        webhook_url: url,
        events,
      })
      onCreated(created)
      toast.success(`${created.name} connected.`)
      setName('')
      setUrl('')
      setEvents([])
    } catch (err) {
      setError(err instanceof Error && err.message ? err.message : 'The channel was not connected.')
    } finally {
      setSaving(false)
    }
  }

  return (
    <SectionCard title="Connect a channel" description="Messages are posted through the channel's incoming webhook.">
      <form onSubmit={e => void submit(e)} className="space-y-5" aria-label="Connect a channel">
        {error && <ErrorBanner message={error} />}

        <div className="grid grid-cols-1 gap-5 sm:grid-cols-2">
          <fieldset>
            <legend className={labelClass}>Provider</legend>
            <div className="mt-1.5 flex flex-wrap gap-2">
              {(Object.keys(KIND_LABEL) as IntegrationKind[]).map(k => (
                <ChoiceChip key={k} type="radio" name="integration-kind" checked={kind === k} onChange={() => setKind(k)}>
                  {KIND_LABEL[k]}
                </ChoiceChip>
              ))}
            </div>
          </fieldset>

          <Field label="Name" hint="How this channel appears in the list.">
            {props => (
              <input {...props} required value={name} onChange={e => setName(e.target.value)} placeholder="e.g. #engineering" className={inputClass} />
            )}
          </Field>
        </div>

        <Field
          label="Incoming webhook URL"
          hint={
            <>
              {KIND_HINT[kind]} Anyone with this URL can post to the channel, so Checkgate stores it write-only and never shows it again.
            </>
          }
        >
          {props => (
            <input
              {...props}
              required
              type="url"
              autoComplete="off"
              value={url}
              onChange={e => setUrl(e.target.value)}
              placeholder="https://hooks.slack.com/services/…"
              className={`${inputClass} font-mono`}
            />
          )}
        </Field>

        <fieldset>
          <legend className={labelClass}>Events</legend>
          <div className="mt-1.5 flex flex-wrap gap-2">
            {INTEGRATION_EVENTS.map(event => (
              <ChoiceChip key={event} type="checkbox" name="integration-events" checked={events.includes(event)} onChange={() => toggleEvent(event)}>
                {eventLabel(event)}
              </ChoiceChip>
            ))}
          </div>
          <p className={hintClass}>
            {events.length === 0 ? 'Nothing selected — every event will be sent.' : `${events.length} selected.`}
          </p>
        </fieldset>

        <Button type="submit" variant="primary" loading={saving} icon={<Plus className="h-4 w-4" aria-hidden="true" />}>
          Connect
        </Button>
      </form>
    </SectionCard>
  )
}

/** What the last test message did, as shown on the row. */
type TestState =
  | { state: 'idle' }
  | { state: 'sending' }
  | { state: 'delivered'; text: string }
  | { state: 'failed'; text: string }

/** A finished test: what the row shows until the next one. */
type SettledTest = Extract<TestState, { text: string }>

/** One line for a test result the server returned. */
export function describeTestResult(r: IntegrationTestResult): SettledTest {
  if (r.delivered) return { state: 'delivered', text: `Test message delivered (HTTP ${r.status_code})` }
  if (r.status_code !== null) {
    return { state: 'failed', text: `Test message not delivered: the channel answered HTTP ${r.status_code}` }
  }
  return { state: 'failed', text: `Test message not delivered: ${r.error ?? 'unknown error'}` }
}

/** One line for a test request that failed before the server answered. */
export function describeTestError(e: unknown): SettledTest {
  if (e instanceof DOMException && (e.name === 'TimeoutError' || e.name === 'AbortError')) {
    return { state: 'failed', text: 'Test message: no answer from the server within 20 seconds.' }
  }
  const reason = e instanceof Error && e.message ? e.message : 'request failed'
  return { state: 'failed', text: `Test message failed: ${reason}` }
}

function IntegrationRow({
  integration,
  envId,
  onChanged,
  onDeleted,
}: {
  integration: Integration
  envId: string
  onChanged: (i: Integration) => void
  onDeleted: (id: string) => void
}) {
  const confirm = useConfirm()
  const toast = useToast()
  const [busy, setBusy] = useState(false)
  const [test, setTest] = useState<TestState>({ state: 'idle' })
  // A ref, not state: two clicks in one frame must not send two messages.
  const testing = useRef(false)

  async function toggleEnabled() {
    setBusy(true)
    try {
      onChanged(await integrationsApi.patch(envId, integration.id, { enabled: !integration.enabled }))
    } catch (e) {
      toast.error(`${integration.name} was not ${integration.enabled ? 'paused' : 'turned on'}. ${e instanceof Error && e.message ? e.message : ''}`.trim())
    } finally {
      setBusy(false)
    }
  }

  async function sendTest() {
    if (testing.current) return
    testing.current = true
    setBusy(true)
    setTest({ state: 'sending' })
    try {
      setTest(describeTestResult(await integrationsApi.test(envId, integration.id)))
    } catch (e) {
      setTest(describeTestError(e))
    } finally {
      testing.current = false
      setBusy(false)
    }
  }

  async function remove() {
    const ok = await confirm({
      title: `Disconnect ${integration.name}?`,
      message: 'Events stop being sent to this channel. To connect it again you need its webhook URL.',
      confirmLabel: 'Disconnect',
      tone: 'danger',
    })
    if (!ok) return
    setBusy(true)
    try {
      await integrationsApi.delete(envId, integration.id)
      toast.success(`${integration.name} disconnected.`)
      onDeleted(integration.id)
    } catch (e) {
      toast.error(`${integration.name} was not disconnected. ${e instanceof Error && e.message ? e.message : ''}`.trim())
      setBusy(false)
    }
  }

  return (
    <tr>
      <Td>
        <p className="font-medium text-gray-900">{integration.name}</p>
        <p className="text-xs text-gray-600">
          {KIND_LABEL[integration.kind]} · <span className="font-mono">{integration.webhook_url_preview}</span>
        </p>
        <div role="status" aria-live="polite" className="mt-1 text-xs">
          {test.state === 'sending' && <span className="text-gray-600">Sending test message…</span>}
          {test.state === 'delivered' && <span className="text-green-800">{test.text}</span>}
          {test.state === 'failed' && <span className="text-red-700">{test.text}</span>}
        </div>
      </Td>
      <Td>
        {integration.events.length === 0 ? (
          <span className="text-gray-700">All events</span>
        ) : (
          <div className="flex flex-wrap gap-1">
            {integration.events.map(e => (
              <Badge key={e}>{eventLabel(e)}</Badge>
            ))}
          </div>
        )}
      </Td>
      <Td>
        <div className="flex items-center gap-2">
          <Toggle
            size="sm"
            checked={integration.enabled}
            disabled={busy}
            onChange={() => void toggleEnabled()}
            label={`Send alerts to ${integration.name}`}
          />
          <span className="text-sm text-gray-700" aria-hidden="true">{integration.enabled ? 'On' : 'Paused'}</span>
        </div>
      </Td>
      <Td>
        <div className="flex items-center justify-end gap-1">
          <IconButton
            label={`Send a test message to ${integration.name}`}
            icon={test.state === 'delivered' ? <Check /> : <Send />}
            onClick={() => void sendTest()}
            disabled={busy}
          />
          <IconButton
            label={`Disconnect ${integration.name}`}
            icon={<Unplug />}
            tone="danger"
            onClick={() => void remove()}
            disabled={busy}
          />
        </div>
      </Td>
    </tr>
  )
}

export default function Integrations() {
  const { activeEnv } = useEnvironment()
  const envId = activeEnv?.id ?? ''
  const [integrations, setIntegrations] = useState<Integration[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  const load = useCallback(async () => {
    if (!envId) return
    setLoading(true)
    try {
      setError(null)
      setIntegrations(await integrationsApi.list(envId))
    } catch (e) {
      setError(e instanceof Error && e.message ? e.message : 'The connected channels could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId])

  useEffect(() => {
    void load()
  }, [load])

  return (
    <div>
      <PageHeader
        title="Chat alerts"
        description={
          <>
            Post flag and change request activity to Slack or Microsoft Teams. Set up per environment: these apply to{' '}
            <span className="font-medium text-gray-900">{activeEnv?.name ?? 'this environment'}</span>.
          </>
        }
      />

      <div className="space-y-6">
        <CreateForm envId={envId} onCreated={i => setIntegrations(prev => [...prev, i])} />

        <Card>
          {loading ? (
            <Loading label="Loading channels…" />
          ) : error ? (
            <ErrorBanner className="m-5" message={error} onRetry={() => void load()} />
          ) : integrations.length === 0 ? (
            <EmptyState
              icon={MessageSquare}
              title="No channels connected yet."
              description="Connect a Slack or Teams channel above to hear about flag changes and change requests there."
            />
          ) : (
            <Table
              caption={`Chat channels for ${activeEnv?.name ?? 'this environment'}`}
              head={
                <>
                  <Th>Channel</Th>
                  <Th>Events</Th>
                  <Th>Sending</Th>
                  <Th srOnly>Actions</Th>
                </>
              }
            >
              {integrations.map(i => (
                <IntegrationRow
                  key={i.id}
                  integration={i}
                  envId={envId}
                  onChanged={updated => setIntegrations(prev => prev.map(x => (x.id === updated.id ? updated : x)))}
                  onDeleted={id => setIntegrations(prev => prev.filter(x => x.id !== id))}
                />
              ))}
            </Table>
          )}
        </Card>
      </div>
    </div>
  )
}

export { eventLabel }
