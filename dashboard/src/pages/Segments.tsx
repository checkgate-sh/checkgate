import { useCallback, useEffect, useState } from 'react'
import { Plus, Pencil, Trash2, Tags } from 'lucide-react'
import { segmentsApi } from '../api'
import type { Segment, TargetingRule } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import { P, useCan } from '../permissions'
import RuleEditor from '../components/RuleEditor'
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
  Notice,
  PageHeader,
  Table,
  Td,
  Th,
  inputClass,
  labelClass,
  useConfirm,
  useToast,
} from '../components/ui'

// ---------------------------------------------------------------------------
// Segment form (create & edit)
// ---------------------------------------------------------------------------

interface SegmentFormProps {
  readonly envId: string
  readonly initial?: Segment
  readonly onSave: (seg: Segment) => void
  readonly onClose: () => void
}

function deriveKey(v: string) {
  return v.toLowerCase().replace(/\s+/g, '-').replace(/[^a-z0-9-_]/g, '')
}

function SegmentForm({ envId, initial, onSave, onClose }: SegmentFormProps) {
  const [name, setName] = useState(initial?.name ?? '')
  const [key, setKey] = useState(initial?.key ?? '')
  const [description, setDesc] = useState(initial?.description ?? '')
  const [rules, setRules] = useState<TargetingRule[]>(initial?.rules ?? [])
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState('')
  const isEdit = !!initial

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault()
    setSaving(true)
    setError('')
    try {
      const seg = isEdit
        ? await segmentsApi.patch(envId, initial.key, { name, description, rules })
        : await segmentsApi.create(envId, { name, key, description, rules })
      onSave(seg)
    } catch (err) {
      setError(err instanceof Error ? err.message : 'The segment could not be saved.')
    } finally {
      setSaving(false)
    }
  }

  return (
    <Dialog
      open
      size="lg"
      onClose={onClose}
      dismissible={!saving}
      title={isEdit ? `Edit segment ${initial.name}` : 'New segment'}
      description="A segment is a reusable group of users. Flags can target it in their rules."
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={saving}>Cancel</Button>
          <Button type="submit" form="segment-form" variant="primary" loading={saving}>
            {isEdit ? 'Save changes' : 'Create segment'}
          </Button>
        </>
      }
    >
      <form id="segment-form" onSubmit={e => void handleSubmit(e)} className="space-y-4">
        <ErrorBanner message={error} />
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field label="Name">
            {props => (
              <input
                {...props}
                required
                value={name}
                onChange={e => {
                  setName(e.target.value)
                  if (!isEdit) setKey(deriveKey(e.target.value))
                }}
                placeholder="Beta users"
                className={inputClass}
              />
            )}
          </Field>
          <Field label="Key" hint={isEdit ? 'The key cannot be changed after creation.' : 'Used by flag rules and SDKs.'}>
            {props => (
              <input
                {...props}
                required
                readOnly={isEdit}
                value={key}
                onChange={e => setKey(e.target.value)}
                placeholder="beta-users"
                className={`${inputClass} font-mono ${isEdit ? 'bg-gray-50 text-gray-600' : ''}`}
              />
            )}
          </Field>
        </div>
        <Field label="Description" optional>
          {props => (
            <input
              {...props}
              value={description}
              onChange={e => setDesc(e.target.value)}
              placeholder="Users enrolled in the beta program"
              className={inputClass}
            />
          )}
        </Field>
        <fieldset>
          <legend className={`${labelClass} mb-2`}>Targeting rules</legend>
          <RuleEditor rules={rules} onChange={setRules} />
        </fieldset>
      </form>
    </Dialog>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

export default function Segments() {
  const { activeEnv } = useEnvironment()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const [segments, setSegments] = useState<Segment[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [editing, setEditing] = useState<Segment | null | 'new'>(null)

  const envId = activeEnv?.id
  const canWrite = can(P.segmentWrite) && (!activeEnv?.protected || can(P.flagWriteProtected))

  const load = useCallback(async () => {
    if (!envId) return
    setLoading(true)
    setError(null)
    try {
      setSegments(await segmentsApi.list(envId))
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The segments could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId])

  useEffect(() => {
    void load()
  }, [load])

  async function handleDelete(seg: Segment) {
    if (!envId) return
    const ok = await confirm({
      title: `Delete segment ${seg.name}?`,
      message: 'Flag rules that use this segment will stop matching anyone. This cannot be undone.',
      confirmLabel: 'Delete segment',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await segmentsApi.delete(envId, seg.key)
      setSegments(prev => prev.filter(s => s.key !== seg.key))
      toast.success(`Segment ${seg.name} deleted.`)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : 'The segment could not be deleted.')
    }
  }

  function handleSaved(seg: Segment) {
    const isNew = editing === 'new'
    setSegments(prev => {
      const idx = prev.findIndex(s => s.key === seg.key)
      return idx >= 0 ? prev.map((s, i) => (i === idx ? seg : s)) : [...prev, seg]
    })
    setEditing(null)
    toast.success(isNew ? `Segment ${seg.name} created.` : `Segment ${seg.name} saved.`)
  }

  const newButton = canWrite ? (
    <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setEditing('new')}>
      New segment
    </Button>
  ) : undefined

  return (
    <div className="space-y-4">
      <PageHeader
        title="Segments"
        description="Reusable groups of users that flag rules can target."
        icon={Tags}
        meta={activeEnv ? <span>Environment: {activeEnv.name}</span> : undefined}
        actions={newButton}
      />

      {!canWrite && (
        <Notice tone="info">
          You can view segments here. Creating, editing and deleting them needs permission to change segments
          {activeEnv?.protected ? ' in this protected environment' : ''}. Ask a project administrator if you need it.
        </Notice>
      )}

      {editing !== null && envId && canWrite && (
        <SegmentForm
          envId={envId}
          initial={editing === 'new' ? undefined : editing}
          onSave={handleSaved}
          onClose={() => setEditing(null)}
        />
      )}

      <Card>
        {loading ? (
          <Loading label="Loading segments…" />
        ) : error ? (
          <div className="p-4">
            <ErrorBanner message={error} onRetry={() => void load()} />
          </div>
        ) : segments.length === 0 ? (
          <EmptyState
            icon={Tags}
            title={`No segments in ${activeEnv?.name ?? 'this environment'} yet`}
            description="Group users once (for example beta testers or staff) and reuse the group in any flag's targeting rules."
            action={newButton}
          />
        ) : (
          <>
            <Table
              caption={`Segments in ${activeEnv?.name ?? 'this environment'}`}
              head={
                <>
                  <Th>Name</Th>
                  <Th>Key</Th>
                  <Th className="hidden md:table-cell">Description</Th>
                  <Th>Rules</Th>
                  {canWrite && <Th srOnly>Actions</Th>}
                </>
              }
            >
              {segments.map(seg => (
                <tr key={seg.key}>
                  <Td className="font-semibold text-gray-900">{seg.name}</Td>
                  <Td>
                    <span className="font-mono text-brand-700">{seg.key}</span>
                  </Td>
                  <Td className="hidden md:table-cell">
                    <span className="block max-w-xs truncate text-gray-600">{seg.description || '—'}</span>
                  </Td>
                  <Td>
                    {seg.rules.length > 0 ? (
                      <Badge tone="warning">
                        {seg.rules.length} rule{seg.rules.length !== 1 ? 's' : ''}
                      </Badge>
                    ) : (
                      <span className="text-gray-600">No rules</span>
                    )}
                  </Td>
                  {canWrite && (
                    <Td>
                      <div className="flex items-center justify-end gap-1">
                        <IconButton
                          label={`Edit segment ${seg.name}`}
                          icon={<Pencil />}
                          onClick={() => setEditing(seg)}
                        />
                        <IconButton
                          label={`Delete segment ${seg.name}`}
                          icon={<Trash2 />}
                          tone="danger"
                          onClick={() => void handleDelete(seg)}
                        />
                      </div>
                    </Td>
                  )}
                </tr>
              ))}
            </Table>
            <p className="border-t border-gray-200 bg-gray-50 px-4 py-3 text-xs text-gray-600">
              {segments.length} segment{segments.length !== 1 ? 's' : ''}
              {activeEnv && ` in ${activeEnv.name}`}
            </p>
          </>
        )}
      </Card>
    </div>
  )
}
