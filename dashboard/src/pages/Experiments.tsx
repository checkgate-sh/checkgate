import { useEffect, useState, useCallback } from 'react'
import { FlaskConical, Plus, Trash2, ChevronDown, ChevronRight, Trophy, Play, Pause, CheckCircle2 } from 'lucide-react'
import { api, experimentsApi, eventsApi } from '../api'
import type { Experiment, ExperimentResults, ExperimentStatus, EventKeyInfo, Flag, VariantResult } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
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
  Notice,
  PageHeader,
  Table,
  Td,
  Th,
  formatCount,
  inputClass,
  selectClass,
  useConfirm,
  useToast,
  type Tone,
} from '../components/ui'

function pct(x: number) {
  return `${(x * 100).toFixed(2)}%`
}

const STATUS: Record<ExperimentStatus, { label: string; tone: Tone }> = {
  running: { label: 'Running', tone: 'success' },
  paused: { label: 'Paused', tone: 'warning' },
  completed: { label: 'Completed', tone: 'neutral' },
}

// ---------------------------------------------------------------------------
// Results panel
// ---------------------------------------------------------------------------

function UpliftCell({ r }: { readonly r: VariantResult }) {
  if (r.is_control) return <span className="text-gray-600">Baseline</span>
  if (r.uplift == null) return <span className="text-gray-600">—</span>
  const positive = r.uplift >= 0
  return (
    <span className={`font-semibold tabular-nums ${positive ? 'text-green-800' : 'text-red-700'}`}>
      {positive ? '+' : ''}
      {(r.uplift * 100).toFixed(1)}%
    </span>
  )
}

function SignificanceCell({ r }: { readonly r: VariantResult }) {
  if (r.is_control || r.p_value == null) return <span className="text-gray-600">—</span>
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-xs tabular-nums text-gray-600">p = {r.p_value < 0.001 ? '<0.001' : r.p_value.toFixed(3)}</span>
      {r.significant ? (
        <Badge tone="success" icon={<CheckCircle2 />}>Significant</Badge>
      ) : (
        <Badge>Not significant</Badge>
      )}
    </div>
  )
}

function ResultsPanel({ results }: { readonly results: ExperimentResults }) {
  const maxRate = Math.max(...results.variants.map(v => v.conversion_rate), 0.0001)
  // A "winner" is the best non-control variant that is statistically significant.
  const winner = results.variants
    .filter(v => !v.is_control && v.significant && (v.uplift ?? 0) > 0)
    .sort((a, b) => b.conversion_rate - a.conversion_rate)[0]

  if (results.total_exposed === 0) {
    return (
      <p className="px-5 py-8 text-center text-sm text-gray-600">
        No one has been exposed yet. Results appear once the flag{' '}
        <span className="font-mono text-gray-800">{results.experiment.flag_key}</span> is evaluated and the goal event{' '}
        <span className="font-mono text-gray-800">{results.experiment.goal_event_key}</span> is tracked.
      </p>
    )
  }

  return (
    <div className="space-y-4 px-5 py-5">
      <dl className="flex flex-wrap items-start gap-6 text-sm">
        <div>
          <dt className="text-xs font-medium text-gray-600">Exposed</dt>
          <dd className="font-display text-lg font-semibold text-gray-900">{formatCount(results.total_exposed)}</dd>
        </div>
        <div>
          <dt className="text-xs font-medium text-gray-600">Converted</dt>
          <dd className="font-display text-lg font-semibold text-gray-900">{formatCount(results.total_converted)}</dd>
        </div>
        <div>
          <dt className="text-xs font-medium text-gray-600">Control</dt>
          <dd className="mt-1 font-mono text-sm font-semibold text-gray-800">{results.control_variant ?? '—'}</dd>
        </div>
        {winner && (
          <div className="ml-auto flex items-center gap-2 rounded-lg bg-brand-50 px-3 py-1.5 ring-1 ring-brand-200">
            <Trophy className="h-4 w-4 text-brand-700" aria-hidden="true" />
            <span className="text-sm font-semibold text-brand-800">
              Winner: <span className="font-mono">{winner.variant}</span>
            </span>
          </div>
        )}
      </dl>

      <Table
        caption={`Results by variant for ${results.experiment.name}`}
        head={
          <>
            <Th>Variant</Th>
            <Th>Conversion rate</Th>
            <Th className="hidden sm:table-cell">Converted / exposed</Th>
            <Th>Uplift</Th>
            <Th>Significance</Th>
          </>
        }
      >
        {results.variants.map(v => (
          <tr key={v.variant}>
            <Td>
              <div className="flex items-center gap-2">
                <span className="font-mono font-semibold text-gray-800">{v.variant}</span>
                {v.is_control && <Badge>Control</Badge>}
              </div>
            </Td>
            <Td>
              <div className="flex items-center gap-3">
                <span className="w-16 font-semibold tabular-nums text-gray-900">{pct(v.conversion_rate)}</span>
                <div className="h-2 max-w-[140px] flex-1 overflow-hidden rounded-full bg-gray-100" aria-hidden="true">
                  <div
                    className={`h-full rounded-full ${v.is_control ? 'bg-gray-500' : 'bg-brand-600'}`}
                    style={{ width: `${(v.conversion_rate / maxRate) * 100}%` }}
                  />
                </div>
              </div>
            </Td>
            <Td className="hidden tabular-nums text-gray-600 sm:table-cell">
              {formatCount(v.converted)} / {formatCount(v.exposed)}
            </Td>
            <Td><UpliftCell r={v} /></Td>
            <Td><SignificanceCell r={v} /></Td>
          </tr>
        ))}
      </Table>
      <p className="text-xs text-gray-600">
        Each user enters the experiment at their first exposure to the flag and is counted in the variant they saw then;
        they count as converted only if they sent the goal event at or after that exposure. Significance is a
        two-proportion z-test against the control (95%).
      </p>
    </div>
  )
}

// ---------------------------------------------------------------------------
// Create form
// ---------------------------------------------------------------------------

type CreateData = Parameters<typeof experimentsApi.create>[1]

function CreateDialog({
  envId,
  onCreate,
  onClose,
}: {
  readonly envId: string
  readonly onCreate: (data: CreateData) => Promise<void>
  readonly onClose: () => void
}) {
  const [flags, setFlags] = useState<Flag[] | null>(null)
  const [eventKeys, setEventKeys] = useState<EventKeyInfo[]>([])
  const [name, setName] = useState('')
  const [key, setKey] = useState('')
  const [flagKey, setFlagKey] = useState('')
  const [goal, setGoal] = useState('')
  const [control, setControl] = useState('')
  const [description, setDescription] = useState('')
  const [saving, setSaving] = useState(false)
  const [err, setErr] = useState<string | null>(null)

  // The flag list and event names are only needed here, so they are read
  // when the form opens rather than on every visit to the page.
  useEffect(() => {
    let cancelled = false
    void Promise.all([
      api.listFlags(envId).catch(() => [] as Flag[]),
      eventsApi.keys(envId).catch(() => [] as EventKeyInfo[]),
    ]).then(([f, k]) => {
      if (cancelled) return
      setFlags(f)
      setEventKeys(k)
      setFlagKey(prev => prev || f[0]?.key || '')
    })
    return () => {
      cancelled = true
    }
  }, [envId])

  // Suggest a key derived from the name until the user edits it themselves.
  const [keyTouched, setKeyTouched] = useState(false)
  function updateName(v: string) {
    setName(v)
    if (!keyTouched) setKey(v.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, ''))
  }

  async function submit(e: React.FormEvent) {
    e.preventDefault()
    setErr(null)
    if (!name.trim() || !key.trim() || !flagKey || !goal.trim()) {
      setErr('Name, key, flag and goal event are required.')
      return
    }
    setSaving(true)
    try {
      await onCreate({
        key: key.trim(),
        name: name.trim(),
        description: description.trim() || undefined,
        flag_key: flagKey,
        goal_event_key: goal.trim(),
        control_variant: control.trim() || null,
      })
    } catch (e2) {
      setErr(e2 instanceof Error ? e2.message : 'The experiment could not be created.')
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
      title="New experiment"
      description="Compare a flag's variants against a goal event, such as a completed checkout."
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={saving}>Cancel</Button>
          <Button type="submit" form="experiment-form" variant="primary" loading={saving}>Create experiment</Button>
        </>
      }
    >
      <form id="experiment-form" onSubmit={e => void submit(e)} className="space-y-4">
        <ErrorBanner message={err} />
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Field label="Name">
            {p => <input {...p} className={inputClass} value={name} onChange={e => updateName(e.target.value)} placeholder="Checkout button colour" />}
          </Field>
          <Field label="Key">
            {p => (
              <input
                {...p}
                className={`${inputClass} font-mono`}
                value={key}
                onChange={e => {
                  setKeyTouched(true)
                  setKey(e.target.value)
                }}
                placeholder="checkout-button-colour"
              />
            )}
          </Field>
          <Field label="Flag" hint="The variants of this flag are compared.">
            {p =>
              flags === null ? (
                <select {...p} className={selectClass} disabled>
                  <option>Loading flags…</option>
                </select>
              ) : (
                <select {...p} className={`${selectClass} font-mono`} value={flagKey} onChange={e => setFlagKey(e.target.value)}>
                  {flags.length === 0 && <option value="">No flags in this environment</option>}
                  {flags.map(f => <option key={f.key} value={f.key}>{f.key}</option>)}
                </select>
              )
            }
          </Field>
          <Field label="Goal event" hint="The event your app sends when someone converts.">
            {p => (
              <>
                <input
                  {...p}
                  className={`${inputClass} font-mono`}
                  value={goal}
                  onChange={e => setGoal(e.target.value)}
                  placeholder="checkout_complete"
                  list="event-keys"
                />
                <datalist id="event-keys">
                  {eventKeys.map(k => <option key={k.event_key} value={k.event_key} />)}
                </datalist>
              </>
            )}
          </Field>
          <Field label="Control variant" optional hint="Leave empty to use the variant most people saw.">
            {p => <input {...p} className={`${inputClass} font-mono`} value={control} onChange={e => setControl(e.target.value)} />}
          </Field>
          <Field label="Description" optional>
            {p => <input {...p} className={inputClass} value={description} onChange={e => setDescription(e.target.value)} placeholder="What are we testing?" />}
          </Field>
        </div>
      </form>
    </Dialog>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

type ResultState = ExperimentResults | { error: string }

export default function Experiments() {
  const { activeEnv } = useEnvironment()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const canEdit = can(P.experimentWrite)
  const envId = activeEnv?.id

  const [experiments, setExperiments] = useState<Experiment[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [busyKey, setBusyKey] = useState<string | null>(null)

  const [expanded, setExpanded] = useState<string | null>(null)
  const [resultsByKey, setResultsByKey] = useState<Record<string, ResultState>>({})

  const load = useCallback(async () => {
    if (!envId) return
    setError(null)
    try {
      setExperiments(await experimentsApi.list(envId))
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The experiments could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId])

  useEffect(() => { void load() }, [load])

  async function loadResults(key: string) {
    if (!envId) return
    try {
      const r = await experimentsApi.results(envId, key)
      setResultsByKey(prev => ({ ...prev, [key]: r }))
    } catch (e) {
      setResultsByKey(prev => ({ ...prev, [key]: { error: e instanceof Error ? e.message : 'The results could not be loaded.' } }))
    }
  }

  function toggle(key: string) {
    if (expanded === key) {
      setExpanded(null)
      return
    }
    setExpanded(key)
    if (!resultsByKey[key] || 'error' in resultsByKey[key]) {
      setResultsByKey(prev => {
        const n = { ...prev }
        delete n[key]
        return n
      })
      void loadResults(key)
    }
  }

  async function create(data: CreateData) {
    if (!envId) return
    await experimentsApi.create(envId, data)
    setCreating(false)
    toast.success(`Experiment ${data.name} created.`)
    await load()
  }

  async function setStatus(exp: Experiment, status: ExperimentStatus) {
    if (!envId) return
    setBusyKey(exp.key)
    try {
      await experimentsApi.patch(envId, exp.key, { status })
      toast.success(`${exp.name} is now ${STATUS[status].label.toLowerCase()}.`)
      await load()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : 'The experiment could not be updated.')
    } finally {
      setBusyKey(null)
    }
  }

  async function remove(exp: Experiment) {
    if (!envId) return
    const ok = await confirm({
      title: `Delete experiment ${exp.name}?`,
      message: 'The flag and the events it collected are not touched. Only this experiment and its results view are removed.',
      confirmLabel: 'Delete experiment',
      tone: 'danger',
    })
    if (!ok) return
    setBusyKey(exp.key)
    try {
      await experimentsApi.delete(envId, exp.key)
      setResultsByKey(prev => {
        const n = { ...prev }
        delete n[exp.key]
        return n
      })
      toast.success(`Experiment ${exp.name} deleted.`)
      await load()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : 'The experiment could not be deleted.')
    } finally {
      setBusyKey(null)
    }
  }

  const newButton = canEdit ? (
    <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setCreating(true)}>
      New experiment
    </Button>
  ) : undefined

  return (
    <div className="space-y-4">
      <PageHeader
        title="Experiments"
        icon={FlaskConical}
        description="A/B test a flag's variants against a conversion goal."
        actions={newButton}
      />

      {!canEdit && (
        <Notice tone="info">
          You can view experiments and their results. Creating, pausing and deleting them needs permission to manage experiments in this project.
        </Notice>
      )}

      {creating && envId && <CreateDialog envId={envId} onCreate={create} onClose={() => setCreating(false)} />}

      {loading ? (
        <Loading label="Loading experiments…" />
      ) : error ? (
        <ErrorBanner message={error} onRetry={() => void load()} />
      ) : experiments.length === 0 ? (
        <Card>
          <EmptyState
            icon={FlaskConical}
            title="No experiments yet"
            description="Pick a flag with several variants and the event that counts as success. Checkgate then shows which variant converts better."
            action={newButton}
          />
        </Card>
      ) : (
        <ul className="space-y-3">
          {experiments.map(exp => {
            const isOpen = expanded === exp.key
            const result = resultsByKey[exp.key]
            const panelId = `experiment-${exp.id}-results`
            const busy = busyKey === exp.key
            return (
              <li key={exp.id}>
                <Card>
                  <div className="flex flex-col gap-2 px-5 py-4 sm:flex-row sm:items-center sm:gap-4">
                    <button
                      type="button"
                      onClick={() => toggle(exp.key)}
                      aria-expanded={isOpen}
                      aria-controls={panelId}
                      className="flex min-w-0 flex-1 items-center gap-3 rounded-md text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                    >
                      {isOpen ? (
                        <ChevronDown className="h-4 w-4 shrink-0 text-gray-600" aria-hidden="true" />
                      ) : (
                        <ChevronRight className="h-4 w-4 shrink-0 text-gray-600" aria-hidden="true" />
                      )}
                      <span className="min-w-0">
                        <span className="flex flex-wrap items-center gap-2">
                          <span className="truncate font-semibold text-gray-900">{exp.name}</span>
                          <Badge tone={STATUS[exp.status].tone}>{STATUS[exp.status].label}</Badge>
                        </span>
                        <span className="mt-0.5 block truncate text-xs text-gray-600">
                          Flag <span className="font-mono text-gray-800">{exp.flag_key}</span>, goal{' '}
                          <span className="font-mono text-gray-800">{exp.goal_event_key}</span>
                        </span>
                      </span>
                    </button>
                    {canEdit && (
                      <div className="flex shrink-0 items-center gap-1">
                        {exp.status !== 'running' && (
                          <IconButton label={`Resume experiment ${exp.name}`} icon={<Play />} disabled={busy} onClick={() => void setStatus(exp, 'running')} />
                        )}
                        {exp.status === 'running' && (
                          <IconButton label={`Pause experiment ${exp.name}`} icon={<Pause />} disabled={busy} onClick={() => void setStatus(exp, 'paused')} />
                        )}
                        {exp.status !== 'completed' && (
                          <IconButton label={`Mark experiment ${exp.name} completed`} icon={<CheckCircle2 />} disabled={busy} onClick={() => void setStatus(exp, 'completed')} />
                        )}
                        <IconButton label={`Delete experiment ${exp.name}`} icon={<Trash2 />} tone="danger" disabled={busy} onClick={() => void remove(exp)} />
                      </div>
                    )}
                  </div>
                  {isOpen && (
                    <div id={panelId} className="border-t border-gray-200">
                      {!result ? (
                        <Loading label="Loading results…" />
                      ) : 'error' in result ? (
                        <div className="p-4">
                          <ErrorBanner message={result.error} onRetry={() => void loadResults(exp.key)} />
                        </div>
                      ) : (
                        <ResultsPanel results={result} />
                      )}
                    </div>
                  )}
                </Card>
              </li>
            )
          })}
        </ul>
      )}
    </div>
  )
}
