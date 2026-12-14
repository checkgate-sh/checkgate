import { useCallback, useEffect, useState } from 'react'
import { Eye, EyeOff, History, Pencil, Plus, Trash2, Webhook as WebhookIcon } from 'lucide-react'
import { webhooksApi } from '../api'
import { useEnvironment } from '../context/EnvironmentContext'
import type { Webhook, WebhookDelivery } from '../types'
import {
  Badge,
  Button,
  Card,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  PageHeader,
  Table,
  Td,
  Th,
  Toggle,
  codeClass,
  inputClass,
  useConfirm,
  useToast,
  Timestamp,
} from '../components/ui'

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function messageOf(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

/**
 * The scheme and host of a webhook URL, with the rest elided: paths and
 * query strings often carry tokens, so the full URL is not shown in lists.
 */
export function maskUrl(url: string): string {
  try {
    const u = new URL(url)
    const rest = `${u.pathname}${u.search}${u.hash}`
    return rest && rest !== '/' ? `${u.protocol}//${u.host}/…` : `${u.protocol}//${u.host}`
  } catch {
    return url.length > 12 ? `${url.slice(0, 12)}…` : url
  }
}

/** "flag.updated" → "Flag updated". */
export function eventName(event: string): string {
  const words = event.replace(/[._]+/g, ' ').trim()
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : event
}

/** One delivery's outcome, in words. */
export function DeliveryStatus({ code, error }: { code: number | null; error: string | null }) {
  if (code != null && code >= 200 && code < 300) return <Badge tone="success">Delivered ({code})</Badge>
  if (code != null) return <Badge tone="warning">Rejected ({code})</Badge>
  return <Badge tone="danger" title={error ?? undefined}>Failed</Badge>
}

// ---------------------------------------------------------------------------
// Delivery log
// ---------------------------------------------------------------------------

function DeliveryLog({ envId, webhook, onClose }: { envId: string; webhook: Webhook | null; onClose: () => void }) {
  const [rows, setRows] = useState<WebhookDelivery[] | null>(null)
  const [error, setError] = useState('')
  const id = webhook?.id

  const load = useCallback(async () => {
    if (!id) return
    setRows(null)
    setError('')
    try {
      setRows(await webhooksApi.listDeliveries(envId, id))
    } catch (err) {
      setError(`The deliveries could not be loaded. ${messageOf(err)}`)
    }
  }, [envId, id])

  useEffect(() => { void load() }, [load])

  return (
    <Dialog open={webhook !== null} onClose={onClose} size="xl" title="Recent deliveries" description={webhook?.name}>
      {error ? (
        <ErrorBanner message={error} onRetry={() => void load()} />
      ) : rows === null ? (
        <Loading label="Loading deliveries…" />
      ) : rows.length === 0 ? (
        <EmptyState icon={History} title="No deliveries yet" description="Each time a flag changes in this environment, the attempt to call this webhook appears here." />
      ) : (
        <Table
          caption={`Recent deliveries of ${webhook?.name ?? 'the webhook'}`}
          head={
            <>
              <Th>Time</Th>
              <Th>Event</Th>
              <Th>Result</Th>
              <Th>Response or error</Th>
            </>
          }
        >
          {rows.map(d => (
            <tr key={d.id}>
              <Td className="whitespace-nowrap text-gray-600"><Timestamp value={Number(d.delivered_at) * 1000} /></Td>
              <Td><span title={d.event}>{eventName(d.event)}</span></Td>
              <Td><DeliveryStatus code={d.status_code} error={d.error} /></Td>
              <Td className="max-w-xs truncate text-gray-700">{d.error ?? d.response_body ?? '—'}</Td>
            </tr>
          ))}
        </Table>
      )}
    </Dialog>
  )
}

// ---------------------------------------------------------------------------
// Create / edit dialog
// ---------------------------------------------------------------------------

interface FormState {
  name: string
  url: string
  secret: string
  enabled: boolean
}

function WebhookDialog({
  initial,
  onSave,
  onCancel,
}: {
  initial?: Webhook
  onSave: (f: FormState) => Promise<void>
  onCancel: () => void
}) {
  const [form, setForm] = useState<FormState>({
    name: initial?.name ?? '',
    url: initial?.url ?? '',
    secret: '',
    enabled: initial?.enabled ?? true,
  })
  const [showSecret, setShowSecret] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    setSaving(true)
    setError(null)
    try {
      await onSave(form)
    } catch (err) {
      setError(messageOf(err))
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog
      open
      onClose={onCancel}
      title={initial ? `Edit webhook ${initial.name}` : 'New webhook'}
      footer={
        <>
          <Button onClick={onCancel}>Cancel</Button>
          <Button type="submit" form="webhook-form" variant="primary" loading={saving}>Save</Button>
        </>
      }
    >
      <form id="webhook-form" onSubmit={e => void submit(e)} className="space-y-4">
        {error && <ErrorBanner message={error} />}

        <Field label="Name">
          {props => (
            <input {...props} data-autofocus required value={form.name} onChange={e => setForm(f => ({ ...f, name: e.target.value }))} className={inputClass} />
          )}
        </Field>

        <Field label="URL" hint="Checkgate sends a POST request here when a flag changes.">
          {props => (
            <input
              {...props}
              type="url"
              required
              value={form.url}
              onChange={e => setForm(f => ({ ...f, url: e.target.value }))}
              placeholder="https://example.com/hook"
              className={inputClass}
            />
          )}
        </Field>

        <Field
          label="Signing secret"
          optional={!initial?.has_secret}
          hint={
            <>
              {initial?.has_secret ? 'A secret is set. Leave this empty to keep it. ' : ''}
              Payloads are signed with HMAC-SHA256 in the <code className={codeClass}>X-Checkgate-Signature</code> header.
            </>
          }
        >
          {props => (
            <div className="flex gap-2">
              <input
                {...props}
                type={showSecret ? 'text' : 'password'}
                autoComplete="off"
                spellCheck={false}
                value={form.secret}
                onChange={e => setForm(f => ({ ...f, secret: e.target.value }))}
                className={`${inputClass} font-mono`}
              />
              <IconButton
                label={showSecret ? 'Hide signing secret' : 'Show signing secret'}
                icon={showSecret ? <EyeOff /> : <Eye />}
                aria-pressed={showSecret}
                onClick={() => setShowSecret(s => !s)}
                className="!h-auto min-h-9 !w-9 self-stretch border border-gray-300"
              />
            </div>
          )}
        </Field>

        <Toggle checked={form.enabled} onChange={v => setForm(f => ({ ...f, enabled: v }))} label="Send events to this webhook" showLabel />
      </form>
    </Dialog>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

export default function Webhooks() {
  const { activeEnv } = useEnvironment()
  const confirm = useConfirm()
  const toast = useToast()
  const envId = activeEnv?.id ?? ''
  const [hooks, setHooks] = useState<Webhook[] | null>(null)
  const [loadError, setLoadError] = useState('')
  const [modal, setModal] = useState<'create' | Webhook | null>(null)
  const [deliveryWebhook, setDeliveryWebhook] = useState<Webhook | null>(null)
  const [busy, setBusy] = useState<string | null>(null)

  const load = useCallback(async () => {
    if (!envId) return
    setLoadError('')
    try {
      setHooks(await webhooksApi.list(envId))
    } catch (err) {
      setLoadError(`The webhooks could not be loaded. ${messageOf(err)}`)
    }
  }, [envId])

  useEffect(() => { void load() }, [load])

  async function handleSave(form: FormState) {
    if (modal === 'create') {
      const created = await webhooksApi.create(envId, {
        name: form.name,
        url: form.url,
        secret: form.secret || undefined,
        enabled: form.enabled,
      })
      setHooks(h => [...(h ?? []), created])
      toast.success(`Webhook "${created.name}" created.`)
    } else if (modal && typeof modal === 'object') {
      const patch: Record<string, unknown> = {
        name: form.name,
        url: form.url,
        enabled: form.enabled,
      }
      if (form.secret) patch.secret = form.secret
      const updated = await webhooksApi.patch(envId, modal.id, patch)
      setHooks(h => (h ?? []).map(w => (w.id === updated.id ? updated : w)))
      toast.success(`Webhook "${updated.name}" saved.`)
    }
    setModal(null)
  }

  async function handleDelete(hook: Webhook) {
    const ok = await confirm({
      title: `Delete webhook "${hook.name}"?`,
      message: 'Checkgate stops calling it. This cannot be undone.',
      confirmLabel: 'Delete webhook',
      tone: 'danger',
    })
    if (!ok) return
    setBusy(hook.id)
    try {
      await webhooksApi.delete(envId, hook.id)
      setHooks(h => (h ?? []).filter(w => w.id !== hook.id))
      toast.success(`Webhook "${hook.name}" deleted.`)
    } catch (err) {
      toast.error(`The webhook was not deleted. ${messageOf(err)}`)
    } finally {
      setBusy(null)
    }
  }

  async function toggleEnabled(hook: Webhook) {
    setBusy(hook.id)
    try {
      const updated = await webhooksApi.patch(envId, hook.id, { enabled: !hook.enabled })
      setHooks(h => (h ?? []).map(w => (w.id === updated.id ? updated : w)))
    } catch (err) {
      toast.error(`The webhook was not ${hook.enabled ? 'turned off' : 'turned on'}. ${messageOf(err)}`)
    } finally {
      setBusy(null)
    }
  }

  const newButton = (
    <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setModal('create')}>
      New webhook
    </Button>
  )

  return (
    <div>
      <PageHeader
        title="Webhooks"
        description={<>Call your own systems when flags change in <span className="font-medium text-gray-900">{activeEnv?.name ?? 'this environment'}</span>.</>}
        actions={newButton}
      />

      <Card>
        {loadError ? (
          <ErrorBanner className="m-5" message={loadError} onRetry={() => void load()} />
        ) : hooks === null ? (
          <Loading label="Loading webhooks…" />
        ) : hooks.length === 0 ? (
          <EmptyState
            icon={WebhookIcon}
            title="No webhooks yet"
            description="A webhook sends a POST request to a URL of yours whenever a flag changes in this environment, for example to trigger a deploy or update a status page."
            action={newButton}
          />
        ) : (
          <Table
            caption={`Webhooks in ${activeEnv?.name ?? 'this environment'}`}
            head={
              <>
                <Th>Webhook</Th>
                <Th>Status</Th>
                <Th>On</Th>
                <Th srOnly>Actions</Th>
              </>
            }
          >
            {hooks.map(hook => (
              <tr key={hook.id}>
                <Td>
                  <p className="font-medium text-gray-900">{hook.name}</p>
                  <p className="font-mono text-xs text-gray-600" title="Only the start of the address is shown, because the rest may contain a token.">
                    {maskUrl(hook.url)}
                  </p>
                </Td>
                <Td>
                  <div className="flex flex-wrap gap-1.5">
                    {hook.enabled ? <Badge tone="success">Active</Badge> : <Badge tone="neutral">Off</Badge>}
                    {hook.has_secret ? <Badge tone="brand">Signed</Badge> : <Badge tone="neutral">Not signed</Badge>}
                  </div>
                </Td>
                <Td>
                  <Toggle
                    size="sm"
                    checked={hook.enabled}
                    disabled={busy === hook.id}
                    onChange={() => void toggleEnabled(hook)}
                    label={`Send events to ${hook.name}`}
                  />
                </Td>
                <Td>
                  <div className="flex items-center justify-end gap-1">
                    <Button
                      size="sm"
                      variant="ghost"
                      aria-label={`Deliveries of ${hook.name}`}
                      icon={<History className="h-4 w-4" aria-hidden="true" />}
                      onClick={() => setDeliveryWebhook(hook)}
                    >
                      Deliveries
                    </Button>
                    <IconButton label={`Edit webhook ${hook.name}`} icon={<Pencil />} onClick={() => setModal(hook)} />
                    <IconButton
                      label={`Delete webhook ${hook.name}`}
                      icon={<Trash2 />}
                      tone="danger"
                      disabled={busy === hook.id}
                      onClick={() => void handleDelete(hook)}
                    />
                  </div>
                </Td>
              </tr>
            ))}
          </Table>
        )}
      </Card>

      {modal !== null && (
        <WebhookDialog
          initial={modal === 'create' ? undefined : modal}
          onSave={handleSave}
          onCancel={() => setModal(null)}
        />
      )}

      <DeliveryLog envId={envId} webhook={deliveryWebhook} onClose={() => setDeliveryWebhook(null)} />
    </div>
  )
}
