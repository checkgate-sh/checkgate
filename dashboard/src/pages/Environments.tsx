import { useState } from 'react'
import { Link } from 'react-router-dom'
import { Globe, GitCompare, Lock, Plus, ShieldCheck, ShieldOff, Star, Trash2, Unlock } from 'lucide-react'
import { useEnvironment, type Environment } from '../context/EnvironmentContext'
import { useProject } from '../context/ProjectContext'
import { projectsApi } from '../api'
import { P, useCan } from '../permissions'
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
  buttonClass,
  inputClass,
  labelClass,
  useConfirm,
  useToast,
} from '../components/ui'

// ---------------------------------------------------------------------------
// Colour options
// ---------------------------------------------------------------------------

const COLORS = [
  { label: 'Red', value: '#ef4444' },
  { label: 'Amber', value: '#f59e0b' },
  { label: 'Cyan', value: '#06b6d4' },
  { label: 'Blue', value: '#3b82f6' },
  { label: 'Purple', value: '#8b5cf6' },
  { label: 'Indigo', value: '#4f46e5' },
  { label: 'Pink', value: '#ec4899' },
  { label: 'Gray', value: '#6b7280' },
]

const HEADERS = { 'X-Checkgate-Request': '1' }

/** A failed environment request, in plain words. */
function answered(status: number, what: string): string {
  return `${what} (the server answered ${status}).`
}

// ---------------------------------------------------------------------------
// Create dialog
// ---------------------------------------------------------------------------

function CreateEnvironmentDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const { reload } = useEnvironment()
  const { activeProject } = useProject()
  const toast = useToast()
  const [name, setName] = useState('')
  const [slug, setSlug] = useState('')
  const [slugTouched, setSlugTouched] = useState(false)
  const [color, setColor] = useState('#4f46e5')
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)

  function reset() {
    setName('')
    setSlug('')
    setSlugTouched(false)
    setColor('#4f46e5')
    setError('')
  }

  function close() {
    reset()
    onClose()
  }

  function deriveSlug(n: string) {
    return n.toLowerCase().replace(/\s+/g, '-').replace(/[^a-z0-9-]/g, '')
  }

  function handleNameChange(val: string) {
    setName(val)
    if (!slugTouched) setSlug(deriveSlug(val))
  }

  async function handleCreate(e: React.FormEvent) {
    e.preventDefault()
    setError('')
    if (!name.trim() || !slug.trim() || !activeProject) return
    setSaving(true)
    try {
      const res = await fetch(`/api/projects/${activeProject.id}/environments`, {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json', ...HEADERS },
        body: JSON.stringify({ name: name.trim(), slug: slug.trim(), color }),
      })
      if (res.status === 409) {
        setError('An environment with that identifier already exists in this project.')
        return
      }
      if (res.status === 422) {
        setError('The identifier may contain only lowercase letters, numbers and hyphens.')
        return
      }
      if (!res.ok) {
        setError(answered(res.status, 'The environment was not created'))
        return
      }
      toast.success(`Environment "${name.trim()}" created.`)
      await reload()
      close()
    } catch {
      setError('The environment was not created. Check your connection and try again.')
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog
      open={open}
      onClose={close}
      title="New environment"
      description="For example Staging or Canary. Flags are configured separately in each environment."
      footer={
        <>
          <Button onClick={close}>Cancel</Button>
          <Button type="submit" form="new-environment-form" variant="primary" loading={saving} disabled={!name.trim() || !slug.trim()}>
            Create environment
          </Button>
        </>
      }
    >
      <form id="new-environment-form" onSubmit={e => void handleCreate(e)} className="space-y-4">
        {error && <ErrorBanner message={error} />}
        <Field label="Name">
          {props => (
            <input {...props} data-autofocus type="text" value={name} onChange={e => handleNameChange(e.target.value)} className={inputClass} />
          )}
        </Field>
        <Field label="Identifier" hint="Lowercase letters, numbers and hyphens. Used in URLs and by the API.">
          {props => (
            <input
              {...props}
              type="text"
              value={slug}
              onChange={e => { setSlug(e.target.value); setSlugTouched(true) }}
              className={`${inputClass} font-mono`}
            />
          )}
        </Field>
        <fieldset>
          <legend className={labelClass}>Colour</legend>
          <div role="radiogroup" aria-label="Colour" className="mt-2 flex flex-wrap gap-2">
            {COLORS.map(c => {
              const selected = color === c.value
              return (
                <button
                  key={c.value}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  aria-label={c.label}
                  title={c.label}
                  onClick={() => setColor(c.value)}
                  className={`h-7 w-7 rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 focus-visible:ring-offset-2 ${
                    selected ? 'ring-2 ring-gray-700 ring-offset-2' : ''
                  }`}
                  style={{ backgroundColor: c.value }}
                />
              )
            })}
          </div>
        </fieldset>
      </form>
    </Dialog>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

export default function Environments() {
  const { environments, loading, error, reload } = useEnvironment()
  const { activeProject } = useProject()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const canManage = can(P.environmentManage)
  const [showCreate, setShowCreate] = useState(false)
  const [busy, setBusy] = useState<string | null>(null)

  async function post(path: string, body?: unknown): Promise<Response> {
    return fetch(`/api/projects/${activeProject!.id}/environments/${path}`, {
      method: 'POST',
      credentials: 'same-origin',
      headers: body === undefined ? HEADERS : { 'Content-Type': 'application/json', ...HEADERS },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
  }

  /** Runs `action` for one environment, turning a network failure into a message. */
  async function act(env: Environment, action: () => Promise<void>) {
    setBusy(env.id)
    try {
      await action()
    } catch (err) {
      toast.error(err instanceof Error && err.message ? err.message : 'That did not work. Check your connection and try again.')
    } finally {
      setBusy(null)
    }
  }

  async function handleDelete(env: Environment) {
    if (!activeProject) return
    const ok = await confirm({
      title: `Delete environment "${env.name}"?`,
      message: 'Every flag setting in this environment is deleted with it. This cannot be undone.',
      confirmLabel: 'Delete environment',
      tone: 'danger',
    })
    if (!ok) return
    await act(env, async () => {
      const res = await fetch(`/api/projects/${activeProject.id}/environments/${env.id}`, {
        method: 'DELETE',
        credentials: 'same-origin',
        headers: HEADERS,
      })
      if (res.status === 422) {
        toast.error('The default environment and the last environment cannot be deleted.')
        return
      }
      if (!res.ok) {
        toast.error(answered(res.status, `"${env.name}" was not deleted`))
        return
      }
      toast.success(`Environment "${env.name}" deleted.`)
      await reload()
    })
  }

  async function handleSetDefault(env: Environment) {
    await act(env, async () => {
      const res = await post(`${env.id}/default`)
      if (!res.ok) {
        toast.error(answered(res.status, `"${env.name}" was not made the default`))
        return
      }
      toast.success(`"${env.name}" is now the default environment.`)
      await reload()
    })
  }

  async function handleToggleApproval(env: Environment) {
    const next = !env.require_approval
    if (!next) {
      const ok = await confirm({
        title: `Stop requiring approval in "${env.name}"?`,
        message: 'Flag changes there will apply at once, without a second person reviewing them.',
        confirmLabel: 'Stop requiring approval',
        tone: 'danger',
      })
      if (!ok) return
    }
    await act(env, async () => {
      const res = await post(`${env.id}/require-approval`, { require_approval: next })
      if (res.status === 403) {
        toast.error('Turning approval off, or changing it in a protected environment, needs the permissions it guards (approving changes, and changing protected environments).')
        return
      }
      if (!res.ok) {
        toast.error(answered(res.status, 'The approval setting was not changed'))
        return
      }
      toast.success(next ? `Flag changes in "${env.name}" now need approval.` : `Flag changes in "${env.name}" no longer need approval.`)
      await reload()
    })
  }

  async function handleToggleProtected(env: Environment) {
    if (!activeProject) return
    const next = !env.protected
    if (!next) {
      const ok = await confirm({
        title: `Remove protection from "${env.name}"?`,
        message: 'Anyone who may change flags could then change them in this environment.',
        confirmLabel: 'Remove protection',
        tone: 'danger',
      })
      if (!ok) return
    }
    setBusy(env.id)
    try {
      await projectsApi.setProtected(activeProject.id, env.id, next)
      toast.success(next ? `"${env.name}" is now protected.` : `"${env.name}" is no longer protected.`)
      await reload()
    } catch (err) {
      const forbidden = err instanceof Error && 'status' in err && (err as { status: number }).status === 403
      toast.error(forbidden ? 'Changing protection needs the permission to change protected environments.' : 'The protection setting was not changed.')
    } finally {
      setBusy(null)
    }
  }

  return (
    <div>
      <PageHeader
        title="Environments"
        description={`Flag settings are kept separately in each environment of ${activeProject?.name ?? 'this project'} (for example Development, Staging and Production).`}
        actions={
          <>
            {environments.length >= 2 && (
              <Link to="/environments/diff" className={buttonClass('secondary')}>
                <GitCompare className="h-4 w-4" aria-hidden="true" /> Compare environments
              </Link>
            )}
            {canManage && (
              <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setShowCreate(true)}>
                New environment
              </Button>
            )}
          </>
        }
      />

      <Card>
        {loading ? (
          <Loading label="Loading environments…" />
        ) : error ? (
          <ErrorBanner className="m-5" message={error} onRetry={() => void reload()} />
        ) : environments.length === 0 ? (
          <EmptyState
            icon={Globe}
            title="No environments yet"
            description={canManage ? 'Add one (for example Development or Production) to start creating flags.' : 'Ask a project administrator to add an environment.'}
            action={
              canManage && (
                <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setShowCreate(true)}>
                  New environment
                </Button>
              )
            }
          />
        ) : (
          <Table
            caption={`Environments of ${activeProject?.name ?? 'this project'}`}
            head={
              <>
                <Th>Environment</Th>
                <Th>Status</Th>
                {canManage && <Th srOnly>Actions</Th>}
              </>
            }
          >
            {environments.map(env => (
              <tr key={env.id}>
                <Td>
                  <div className="flex items-center gap-3">
                    <span className="h-3 w-3 shrink-0 rounded-full" style={{ backgroundColor: env.color }} aria-hidden="true" />
                    <div className="min-w-0">
                      <p className="font-medium text-gray-900">{env.name}</p>
                      <p className="font-mono text-xs text-gray-600">{env.slug}</p>
                    </div>
                  </div>
                </Td>
                <Td>
                  <div className="flex flex-wrap gap-1.5">
                    {env.is_default && <Badge tone="brand" icon={<Star />}>Default</Badge>}
                    {env.protected && <Badge tone="neutral" icon={<Lock />}>Protected</Badge>}
                    {env.require_approval && <Badge tone="warning" icon={<ShieldCheck />}>Needs approval</Badge>}
                    {!env.is_default && !env.protected && !env.require_approval && <span className="text-gray-600">—</span>}
                  </div>
                </Td>
                {canManage && (
                  <Td>
                    <div className="flex items-center justify-end gap-1">
                      <IconButton
                        label={env.protected ? `Remove protection from ${env.name}` : `Protect ${env.name} (flag and segment changes need the protected-environments permission)`}
                        icon={env.protected ? <Unlock /> : <Lock />}
                        disabled={busy === env.id}
                        onClick={() => void handleToggleProtected(env)}
                      />
                      <IconButton
                        label={env.require_approval ? `Stop requiring approval in ${env.name}` : `Require approval for flag changes in ${env.name}`}
                        icon={env.require_approval ? <ShieldOff /> : <ShieldCheck />}
                        disabled={busy === env.id}
                        onClick={() => void handleToggleApproval(env)}
                      />
                      {!env.is_default && (
                        <IconButton
                          label={`Make ${env.name} the default environment`}
                          icon={<Star />}
                          disabled={busy === env.id}
                          onClick={() => void handleSetDefault(env)}
                        />
                      )}
                      <IconButton
                        label={`Delete environment ${env.name}`}
                        icon={<Trash2 />}
                        tone="danger"
                        disabled={env.is_default || busy === env.id}
                        onClick={() => void handleDelete(env)}
                        {...(env.is_default ? { title: 'The default environment cannot be deleted.' } : {})}
                      />
                    </div>
                  </Td>
                )}
              </tr>
            ))}
          </Table>
        )}
      </Card>

      <CreateEnvironmentDialog open={showCreate} onClose={() => setShowCreate(false)} />
    </div>
  )
}
