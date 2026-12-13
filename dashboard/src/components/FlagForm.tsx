import { useEffect, useId, useState } from 'react'
import { Link } from 'react-router-dom'
import { Archive, ArchiveRestore, CalendarClock, Plus, Save, Trash2, X } from 'lucide-react'
import { api, scheduledApi, segmentsApi } from '../api'
import type { Flag, FlagType, FlagValue, Prerequisite, ScheduledChange, Segment, TargetingRule, WeightedVariant } from '../types'
import RuleEditor from './RuleEditor'
import { patchSummaryText } from './PatchSummary'
import { useEnvironment } from '../context/EnvironmentContext'
import { P, useCan } from '../permissions'
import {
  Button,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  Notice,
  SectionCard,
  Toggle,
  buttonClass,
  codeClass,
  formatDateTime,
  hintClass,
  inputClass,
  selectClass,
  textareaClass,
  useConfirm,
  useToast,
  Timestamp,
} from './ui'

const EMPTY_FLAG: Flag = {
  key: '',
  is_enabled: true,
  rollout_percentage: null,
  description: null,
  rules: [],
  flag_type: 'boolean',
  default_value: null,
  disabled_value: null,
  variants: [],
  prerequisites: [],
  tags: [],
  owner_email: null,
}

const FLAG_TYPES: { value: FlagType; label: string; description: string }[] = [
  { value: 'boolean', label: 'On / off', description: 'returns true or false' },
  { value: 'string', label: 'Text', description: 'e.g. "variant-a", "dark"' },
  { value: 'integer', label: 'Whole number', description: 'e.g. 42, 100' },
  { value: 'json', label: 'JSON', description: 'any object or array' },
]

function parseValue(raw: string, flagType: FlagType): FlagValue {
  if (flagType === 'boolean') return raw === 'true'
  if (raw.trim() === '') return null
  if (flagType === 'integer') {
    const n = parseInt(raw, 10)
    return isNaN(n) ? null : n
  }
  if (flagType === 'json') {
    try { return JSON.parse(raw) } catch { return null }
  }
  return raw
}

function valueToString(v: FlagValue): string {
  if (v == null) return ''
  if (typeof v === 'object') return JSON.stringify(v, null, 2)
  return String(v)
}

/**
 * A sensible non-null starting value per type. Used when a field transitions from
 * "unset" to "set" (e.g. checking "require a specific value") — `null` would be
 * indistinguishable from "unset" once round-tripped through the server, since a
 * JSON `null` deserializes to `Option::None` there, same as an absent field.
 */
function defaultValueForType(flagType: FlagType): FlagValue {
  switch (flagType) {
    case 'boolean': return true
    case 'integer': return 0
    case 'json': return {}
    default: return ''
  }
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : 'That did not work.'
}

function ValueInput({
  label,
  hint,
  value,
  flagType,
  onChange,
}: {
  label: string
  hint?: string
  value: FlagValue
  flagType: FlagType
  onChange: (v: FlagValue) => void
}) {
  const raw = valueToString(value)
  return (
    <Field label={label} hint={hint}>
      {props =>
        flagType === 'boolean' ? (
          <select
            {...props}
            value={raw === 'false' ? 'false' : 'true'}
            onChange={e => onChange(parseValue(e.target.value, flagType))}
            className={selectClass}
          >
            <option value="true">true</option>
            <option value="false">false</option>
          </select>
        ) : flagType === 'json' ? (
          <textarea
            {...props}
            rows={3}
            value={raw}
            onChange={e => onChange(parseValue(e.target.value, flagType))}
            placeholder='{"key": "value"}'
            className={`${textareaClass} resize-none text-xs`}
          />
        ) : (
          <input
            {...props}
            type={flagType === 'integer' ? 'number' : 'text'}
            value={raw}
            onChange={e => onChange(parseValue(e.target.value, flagType))}
            placeholder={flagType === 'integer' ? '0' : 'value'}
            className={inputClass}
          />
        )
      }
    </Field>
  )
}

function WeightedVariantsEditor({
  variants,
  flagType,
  onChange,
}: {
  variants: WeightedVariant[]
  flagType: FlagType
  onChange: (variants: WeightedVariant[]) => void
}) {
  const totalWeight = variants.reduce((sum, v) => sum + (v.weight || 0), 0)

  function updateVariant(i: number, patch: Partial<WeightedVariant>) {
    onChange(variants.map((v, idx) => (idx === i ? { ...v, ...patch } : v)))
  }

  function removeVariant(i: number) {
    onChange(variants.filter((_, idx) => idx !== i))
  }

  function addVariant() {
    onChange([...variants, { value: null, weight: variants.length === 0 ? 100 : 0 }])
  }

  return (
    <div className="space-y-3">
      {variants.length === 0 && (
        <p className="text-sm text-gray-600">
          No split yet: the default value above is always returned.
        </p>
      )}
      {variants.map((v, i) => {
        const pct = totalWeight > 0 ? Math.round((v.weight / totalWeight) * 1000) / 10 : 0
        return (
          <div key={i} className="flex items-start gap-2">
            <div className="flex-1">
              <ValueInput
                label={`Variant ${i + 1}`}
                value={v.value}
                flagType={flagType}
                onChange={val => updateVariant(i, { value: val })}
              />
            </div>
            <Field label="Weight" hint={`${pct}% of traffic`} className="w-28 shrink-0">
              {props => (
                <input
                  {...props}
                  type="number"
                  min={0}
                  value={v.weight}
                  onChange={e => updateVariant(i, { weight: parseInt(e.target.value, 10) || 0 })}
                  className={inputClass}
                />
              )}
            </Field>
            <IconButton
              label={`Remove variant ${i + 1}`}
              tone="danger"
              icon={<Trash2 />}
              onClick={() => removeVariant(i)}
              className="mt-7"
            />
          </div>
        )
      })}
      <Button size="sm" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={addVariant}>
        Add variant
      </Button>
    </div>
  )
}

function PrerequisitesEditor({
  prerequisites,
  candidates,
  onChange,
}: {
  prerequisites: Prerequisite[]
  /** Other flags in this environment that could be used as a prerequisite. */
  candidates: readonly Flag[]
  onChange: (prerequisites: Prerequisite[]) => void
}) {
  function updatePrereq(i: number, patch: Partial<Prerequisite>) {
    onChange(prerequisites.map((p, idx) => (idx === i ? { ...p, ...patch } : p)))
  }

  function removePrereq(i: number) {
    onChange(prerequisites.filter((_, idx) => idx !== i))
  }

  function addPrereq() {
    if (candidates.length === 0) return
    onChange([...prerequisites, { flag_key: candidates[0].key }])
  }

  return (
    <div className="space-y-3">
      {candidates.length === 0 && prerequisites.length === 0 && (
        <p className="text-sm text-gray-600">
          There are no other flags in this environment to depend on yet.
        </p>
      )}
      {prerequisites.length === 0 && candidates.length > 0 && (
        <p className="text-sm text-gray-600">
          No prerequisites: this flag is evaluated on its own.
        </p>
      )}
      {prerequisites.map((p, i) => {
        const candidate = candidates.find(c => c.key === p.flag_key)
        const candidateType = candidate?.flag_type ?? 'boolean'
        const requiresValue = p.required_value !== undefined
        return (
          <div key={i} className="flex items-start gap-2">
            <div className="flex-1 space-y-2">
              <Field label="Requires flag">
                {props => (
                  <select
                    {...props}
                    value={p.flag_key}
                    onChange={e => updatePrereq(i, { flag_key: e.target.value })}
                    className={selectClass}
                  >
                    {!candidates.some(c => c.key === p.flag_key) && (
                      <option value={p.flag_key}>{p.flag_key} (not found)</option>
                    )}
                    {candidates.map(c => (
                      <option key={c.key} value={c.key}>{c.key}</option>
                    ))}
                  </select>
                )}
              </Field>
              <label className="flex items-center gap-2 text-sm text-gray-700">
                <input
                  type="checkbox"
                  className="h-4 w-4 rounded border-gray-300 text-brand-600 focus:ring-brand-600"
                  checked={requiresValue}
                  onChange={e => updatePrereq(i, {
                    required_value: e.target.checked ? defaultValueForType(candidateType) : undefined,
                  })}
                />
                Require a specific value (not just "on")
              </label>
              {requiresValue && (
                <ValueInput
                  label="Required value"
                  value={p.required_value ?? null}
                  flagType={candidateType}
                  onChange={v => updatePrereq(i, { required_value: v })}
                />
              )}
            </div>
            <IconButton
              label={`Remove prerequisite ${p.flag_key}`}
              tone="danger"
              icon={<Trash2 />}
              onClick={() => removePrereq(i)}
              className="mt-7"
            />
          </div>
        )
      })}
      {candidates.length > 0 && (
        <Button size="sm" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={addPrereq}>
          Add prerequisite
        </Button>
      )}
    </div>
  )
}

function TagsInput({ tags, onChange }: { tags: string[]; onChange: (tags: string[]) => void }) {
  const [draft, setDraft] = useState('')

  function addTag() {
    const t = draft.trim()
    if (t && !tags.includes(t)) onChange([...tags, t])
    setDraft('')
  }

  return (
    <Field label="Tags" optional hint="Press Enter or type a comma to add a tag.">
      {props => (
        <>
          {tags.length > 0 && (
            <ul className="mb-2 flex flex-wrap gap-1.5" aria-label="Tags on this flag">
              {tags.map(t => (
                <li
                  key={t}
                  className="inline-flex items-center gap-1 rounded bg-brand-50 py-0.5 pl-2 pr-1 text-xs font-medium text-brand-800"
                >
                  {t}
                  <button
                    type="button"
                    onClick={() => onChange(tags.filter(x => x !== t))}
                    className="rounded hover:text-brand-950 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                    aria-label={`Remove tag ${t}`}
                  >
                    <X className="h-3 w-3" aria-hidden="true" />
                  </button>
                </li>
              ))}
            </ul>
          )}
          <input
            {...props}
            type="text"
            value={draft}
            onChange={e => setDraft(e.target.value)}
            onKeyDown={e => {
              if (e.key === 'Enter' || e.key === ',') {
                e.preventDefault()
                addTag()
              }
            }}
            onBlur={addTag}
            placeholder="Add a tag"
            className={inputClass}
          />
        </>
      )}
    </Field>
  )
}

/**
 * Create/edit form for a single flag, laid out as one scrolling column with a
 * pinned action bar — sized for the slide-over panel rather than a full page.
 *
 * Fills its parent as a flex column, so it expects a `min-h-0` flex container.
 *
 * People who cannot change flags in the active environment see the flag
 * read-only (every control disabled, no Save).
 */
export default function FlagForm({
  flagKey,
  flags,
  onSaved,
  onFlagChanged,
  onCancel,
}: {
  /** Key of the flag to edit; omit to create a new one. */
  readonly flagKey?: string
  /**
   * The environment's flags, when the caller already has them (prerequisite
   * picker). Omit to have the form download them itself.
   */
  readonly flags?: readonly Flag[]
  /** The save landed and the panel is done — not called for queued approvals. */
  readonly onSaved: (flag: Flag, mode: 'created' | 'updated') => void
  /** A side-channel write (archive/unarchive) landed; the panel stays open. */
  readonly onFlagChanged?: (flag: Flag) => void
  readonly onCancel: () => void
}) {
  const isEdit = Boolean(flagKey)
  const { activeEnv } = useEnvironment()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const canWrite = can(P.flagWrite) && (!activeEnv?.protected || can(P.flagWriteProtected))
  const scheduleIds = useId()

  const [flag, setFlag] = useState<Flag>(EMPTY_FLAG)
  const [rolloutInput, setRolloutInput] = useState('')
  const [loading, setLoading] = useState(isEdit)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [rolloutError, setRolloutError] = useState<string | null>(null)
  const [pendingApproval, setPendingApproval] = useState(false)
  const [segments, setSegments] = useState<Segment[]>([])
  const [fetchedFlags, setFetchedFlags] = useState<Flag[]>([])
  const [scheduledChanges, setScheduledChanges] = useState<ScheduledChange[]>([])
  const [scheduleAt, setScheduleAt] = useState('')
  const [scheduleAction, setScheduleAction] = useState<'enable' | 'disable'>('enable')
  const [scheduleSaving, setScheduleSaving] = useState(false)
  const [archiving, setArchiving] = useState(false)

  // The panel is reused across flags without unmounting, so every piece of
  // per-flag state has to be reset when the target changes — otherwise the
  // previous flag's values bleed into the next one.
  useEffect(() => {
    setFlag(EMPTY_FLAG)
    setRolloutInput('')
    setError(null)
    setRolloutError(null)
    setPendingApproval(false)
    setScheduledChanges([])
    setScheduleAt('')
    setLoading(Boolean(flagKey))
  }, [flagKey, activeEnv])

  const haveFlags = flags !== undefined
  useEffect(() => {
    if (!activeEnv) return
    let cancelled = false
    segmentsApi.list(activeEnv.id)
      .then(list => { if (!cancelled) setSegments(list) })
      .catch(() => {/* non-fatal */})
    // Prerequisite candidates: use the caller's list when it has one, so
    // opening the panel does not download every flag again.
    if (!haveFlags) {
      api.listFlags(activeEnv.id)
        .then(list => { if (!cancelled) setFetchedFlags(list) })
        .catch(() => {/* non-fatal */})
    }
    return () => { cancelled = true }
  }, [activeEnv, haveFlags])

  // Exclude the flag being edited (a self-referencing prerequisite is a
  // trivial cycle) and archived flags (the list the form used to fetch never
  // had them; FlagList's may, with "Show archived" on).
  const otherFlags = (flags ?? fetchedFlags).filter(f => f.key !== flagKey && !f.archived_at)

  useEffect(() => {
    if (!flagKey || !activeEnv) return
    let cancelled = false
    api.getFlag(activeEnv.id, flagKey)
      .then(f => {
        if (cancelled) return
        setFlag(f)
        setRolloutInput(f.rollout_percentage != null ? String(f.rollout_percentage) : '')
      })
      .catch(e => {
        if (!cancelled) setError(e instanceof Error ? e.message : 'The flag could not be loaded.')
      })
      .finally(() => { if (!cancelled) setLoading(false) })
    scheduledApi.listForFlag(activeEnv.id, flagKey)
      .then(cs => { if (!cancelled) setScheduledChanges(cs) })
      .catch(() => {/* non-fatal */})
    return () => { cancelled = true }
  }, [flagKey, activeEnv])

  async function handleSchedule() {
    if (!activeEnv || !flagKey) return
    setScheduleSaving(true)
    try {
      const patch: Record<string, unknown> = { is_enabled: scheduleAction === 'enable' }
      const created = await scheduledApi.create(activeEnv.id, flagKey, {
        scheduled_at: new Date(scheduleAt).toISOString(),
        patch,
      })
      setScheduledChanges(prev => [...prev, created])
      setScheduleAt('')
      toast.success(`Scheduled: ${patchSummaryText(patch).toLowerCase()} on ${formatDateTime(created.scheduled_at)}.`)
    } catch (err) {
      toast.error(errorText(err))
    } finally {
      setScheduleSaving(false)
    }
  }

  async function cancelScheduledChange(sc: ScheduledChange) {
    if (!activeEnv) return
    const ok = await confirm({
      title: 'Cancel this scheduled change?',
      message: `"${patchSummaryText(sc.patch)}" on ${formatDateTime(sc.scheduled_at)} will not happen.`,
      confirmLabel: 'Cancel change',
      cancelLabel: 'Keep it',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await scheduledApi.delete(activeEnv.id, sc.id)
      setScheduledChanges(prev => prev.filter(c => c.id !== sc.id))
      toast.success('Scheduled change canceled.')
    } catch (err) {
      toast.error(errorText(err))
    }
  }

  async function handleArchiveToggle() {
    if (!activeEnv || !flagKey) return
    const archiving_ = !flag.archived_at
    if (archiving_) {
      const ok = await confirm({
        title: `Archive flag ${flagKey}?`,
        message: 'It is hidden from the flag list but keeps working exactly as before. You can restore it at any time.',
        confirmLabel: 'Archive flag',
      })
      if (!ok) return
    }
    setArchiving(true)
    try {
      const updated = archiving_
        ? await api.archiveFlag(activeEnv.id, flagKey)
        : await api.unarchiveFlag(activeEnv.id, flagKey)
      setFlag(updated)
      // Surface the archive/unarchive to the list behind the panel, which
      // filters on exactly this field. The panel stays open — archiving is not
      // "done editing".
      onFlagChanged?.(updated)
      toast.success(archiving_ ? `Flag ${flagKey} archived.` : `Flag ${flagKey} restored.`)
    } catch (err) {
      toast.error(errorText(err))
    } finally {
      setArchiving(false)
    }
  }

  function setField<K extends keyof Flag>(field: K, value: Flag[K]) {
    setFlag(prev => ({ ...prev, [field]: value }))
  }

  function handleTypeChange(newType: FlagType) {
    setFlag(prev => ({
      ...prev,
      flag_type: newType,
      default_value: null,
      disabled_value: null,
      variants: [],
      rules: prev.rules.map(r => ({ ...r, variant: undefined })),
    }))
  }

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault()
    if (!canWrite) return
    setError(null)
    setRolloutError(null)
    setPendingApproval(false)

    const rollout = rolloutInput.trim() === '' ? null : parseInt(rolloutInput, 10)
    if (rollout !== null && (isNaN(rollout) || rollout < 0 || rollout > 100)) {
      setRolloutError('Enter a number from 0 to 100, or leave it empty for everyone.')
      return
    }

    const payload: Flag = { ...flag, rollout_percentage: rollout }
    if (!activeEnv) return

    setSaving(true)
    try {
      if (isEdit && flagKey) {
        const result = await api.patchFlag(activeEnv.id, flagKey, {
          is_enabled: payload.is_enabled,
          rollout_percentage: payload.rollout_percentage,
          description: payload.description,
          rules: payload.rules,
          flag_type: payload.flag_type,
          default_value: payload.default_value,
          disabled_value: payload.disabled_value,
          variants: payload.variants,
          prerequisites: payload.prerequisites,
          tags: payload.tags,
          owner_email: payload.owner_email,
        })
        if (!result.applied) {
          // Environment requires approval — the patch was queued, not applied.
          // Keep the panel open rather than closing it as if it took effect.
          setPendingApproval(true)
          return
        }
        onSaved(result.flag, 'updated')
      } else {
        const result = await api.createFlag(activeEnv.id, payload)
        if (!result.applied) {
          // Environment requires approval — the flag was not created; a
          // reviewer must approve the creation first.
          setPendingApproval(true)
          return
        }
        onSaved(result.flag, 'created')
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The flag could not be saved.')
    } finally {
      setSaving(false)
    }
  }

  const flagType = flag.flag_type ?? 'boolean'
  const isVariant = flagType !== 'boolean'
  const pendingSchedules = scheduledChanges.filter(c => !c.executed_at)

  if (loading) {
    return <Loading label="Loading flag…" className="flex-1" />
  }

  return (
    <form onSubmit={e => void handleSubmit(e)} className="flex min-h-0 flex-1 flex-col">
      <div className="flex-1 space-y-4 overflow-y-auto px-6 py-5">
        <ErrorBanner message={error} />

        {!canWrite && (
          <Notice tone="info">
            You can view this flag. Changing flags{activeEnv?.protected ? ' in this protected environment' : ''} needs
            more permissions; ask a project administrator if you need them.
          </Notice>
        )}

        {pendingApproval && (
          <Notice tone="warning" title="Waiting for approval">
            {activeEnv?.name ?? 'This environment'} needs approval for changes, so your{' '}
            {isEdit ? 'change was' : 'new flag was'} sent for review instead of being applied.{' '}
            <Link to="/change-requests" className="font-semibold underline underline-offset-2">
              Open change requests
            </Link>
          </Notice>
        )}

        {/* A disabled fieldset makes every control read-only for viewers. */}
        <fieldset disabled={!canWrite} className="min-w-0 space-y-4">
          <legend className="sr-only">{isEdit ? `Settings for flag ${flagKey}` : 'New flag settings'}</legend>
          <SectionCard title="Basic info">
            <div className="space-y-4">
              <Field
                label="Key"
                hint={isEdit ? 'The key cannot be changed after the flag is created.' : 'Your code uses this name. It cannot be changed later. Use lowercase words joined by underscores.'}
              >
                {props => (
                  <input
                    {...props}
                    type="text"
                    required
                    disabled={isEdit}
                    value={flag.key}
                    onChange={e => setField('key', e.target.value)}
                    placeholder="e.g. dark_mode"
                    className={`${inputClass} font-mono`}
                  />
                )}
              </Field>

              <Field label="Description" optional>
                {props => (
                  <input
                    {...props}
                    type="text"
                    value={flag.description ?? ''}
                    onChange={e => setField('description', e.target.value || null)}
                    placeholder="What does this flag control?"
                    className={inputClass}
                  />
                )}
              </Field>

              <Field label="Type" hint={isEdit ? 'The type cannot be changed after the flag is created.' : undefined}>
                {props => (
                  <select
                    {...props}
                    value={flagType}
                    onChange={e => handleTypeChange(e.target.value as FlagType)}
                    disabled={isEdit}
                    className={selectClass}
                  >
                    {FLAG_TYPES.map(t => (
                      <option key={t.value} value={t.value}>{t.label}: {t.description}</option>
                    ))}
                  </select>
                )}
              </Field>

              {isVariant && (
                <>
                  <ValueInput
                    label="Default value"
                    hint="Returned when the flag is on and no targeting rule gives another value."
                    value={flag.default_value ?? null}
                    flagType={flagType}
                    onChange={v => setField('default_value', v)}
                  />
                  <ValueInput
                    label="Value when off"
                    hint="Returned when the flag is off or the user is outside the rollout."
                    value={flag.disabled_value ?? null}
                    flagType={flagType}
                    onChange={v => setField('disabled_value', v)}
                  />
                </>
              )}
            </div>
          </SectionCard>

          <SectionCard title="Rollout">
            <div className="space-y-4">
              <div className="flex items-center justify-between gap-4">
                <div>
                  <p className="text-sm font-medium text-gray-800">{flag.is_enabled ? 'Flag is on' : 'Flag is off'}</p>
                  <p className="mt-0.5 text-sm text-gray-600">
                    {isVariant
                      ? 'When off, everyone gets the value when off.'
                      : <>When off, it always evaluates to <code className={codeClass}>false</code>.</>}
                  </p>
                </div>
                <Toggle
                  label={isEdit ? `Flag ${flagKey}` : "Flag enabled"}
                  checked={flag.is_enabled}
                  onChange={next => setField('is_enabled', next)}
                  disabled={!canWrite}
                />
              </div>

              <div className="border-t border-gray-200 pt-4">
                <Field
                  label="Rollout percentage"
                  optional
                  hint="Leave empty for everyone (100%). Each user always lands in the same bucket."
                  error={rolloutError}
                >
                  {props => (
                    <div className="flex items-center gap-2">
                      <input
                        {...props}
                        type="number"
                        min={0}
                        max={100}
                        value={rolloutInput}
                        onChange={e => setRolloutInput(e.target.value)}
                        placeholder="100"
                        className={`${inputClass} w-28`}
                      />
                      <span className="text-sm text-gray-600" aria-hidden="true">%</span>
                    </div>
                  )}
                </Field>
              </div>
            </div>
          </SectionCard>

          {isVariant && (
            <SectionCard
              title="Split between values (A/B testing)"
              description="Share traffic between several values by weight (e.g. 60/30/10). Applies to users who are inside the rollout and match no targeting rule. Only the proportions of the weights matter."
            >
              <WeightedVariantsEditor
                variants={flag.variants ?? []}
                flagType={flagType}
                onChange={variants => setField('variants', variants)}
              />
            </SectionCard>
          )}

          <SectionCard
            title="Targeting rules"
            description={
              isVariant
                ? "Users who match a rule get that rule's value (or the default value), whatever the rollout percentage."
                : 'Users who match any rule always get the flag on, whatever the rollout percentage.'
            }
          >
            <RuleEditor
              rules={flag.rules as TargetingRule[]}
              onChange={rules => setField('rules', rules)}
              flagType={flagType}
              segments={segments}
            />
          </SectionCard>

          <SectionCard title="Tags and owner">
            <div className="space-y-4">
              <TagsInput tags={flag.tags ?? []} onChange={tags => setField('tags', tags)} />
              <Field label="Owner" optional hint="Who is responsible for this flag. Helps when deciding what is safe to clean up.">
                {props => (
                  <input
                    {...props}
                    type="email"
                    value={flag.owner_email ?? ''}
                    onChange={e => setField('owner_email', e.target.value || null)}
                    placeholder="owner@example.com"
                    className={inputClass}
                  />
                )}
              </Field>
            </div>
          </SectionCard>

          <SectionCard
            title="Prerequisites"
            description="Other flags that must be on (or return a given value) first. They are checked before anything else: if one fails, this flag is off."
          >
            <PrerequisitesEditor
              prerequisites={flag.prerequisites ?? []}
              candidates={otherFlags}
              onChange={prerequisites => setField('prerequisites', prerequisites)}
            />
          </SectionCard>
        </fieldset>

        {isEdit && flagKey && (
          <SectionCard
            title="Scheduled changes"
            icon={CalendarClock}
            description="Turn this flag on or off automatically at a set time. All upcoming changes are also listed on the Scheduled changes page."
          >
            <div className="space-y-4">
              {pendingSchedules.length > 0 ? (
                <div>
                  <h3 className="text-sm font-medium text-gray-800">Upcoming</h3>
                  <ul className="mt-2 space-y-2">
                    {pendingSchedules.map(sc => (
                      <li
                        key={sc.id}
                        className="flex items-center justify-between gap-3 rounded-lg border border-gray-200 bg-gray-50 px-3 py-2 text-sm text-gray-800"
                      >
                        <span>
                          <strong className="font-semibold">{patchSummaryText(sc.patch)}</strong>
                          {' on '}
                          <Timestamp value={sc.scheduled_at} />
                        </span>
                        {canWrite && (
                          <IconButton
                            label={`Cancel scheduled change on ${formatDateTime(sc.scheduled_at)}`}
                            tone="danger"
                            size="sm"
                            icon={<Trash2 />}
                            onClick={() => void cancelScheduledChange(sc)}
                          />
                        )}
                      </li>
                    ))}
                  </ul>
                </div>
              ) : (
                <p className="text-sm text-gray-600">Nothing scheduled for this flag.</p>
              )}

              {/* Scheduling posts on its own — nesting a <form> inside the flag
                  form is invalid HTML, so this is a plain div and the button
                  calls the handler directly. */}
              {canWrite && (
                <div className="flex flex-wrap items-end gap-3">
                  <div>
                    <label htmlFor={`${scheduleIds}-action`} className="block text-sm font-medium text-gray-800">Change</label>
                    <select
                      id={`${scheduleIds}-action`}
                      value={scheduleAction}
                      onChange={e => setScheduleAction(e.target.value as 'enable' | 'disable')}
                      className={`${selectClass} mt-1.5 w-auto`}
                    >
                      <option value="enable">Turn on</option>
                      <option value="disable">Turn off</option>
                    </select>
                  </div>
                  <div>
                    <label htmlFor={`${scheduleIds}-at`} className="block text-sm font-medium text-gray-800">When (your local time)</label>
                    <input
                      id={`${scheduleIds}-at`}
                      type="datetime-local"
                      value={scheduleAt}
                      onChange={e => setScheduleAt(e.target.value)}
                      className={`${inputClass} mt-1.5 w-auto`}
                    />
                  </div>
                  <Button
                    onClick={() => void handleSchedule()}
                    loading={scheduleSaving}
                    disabled={!scheduleAt}
                    icon={<CalendarClock className="h-4 w-4" aria-hidden="true" />}
                  >
                    Schedule
                  </Button>
                </div>
              )}
              {!canWrite && pendingSchedules.length === 0 && (
                <p className={hintClass}>Scheduling changes needs permission to change flags.</p>
              )}
            </div>
          </SectionCard>
        )}
      </div>

      {/* Pinned action bar — stays reachable however long the form scrolls. */}
      <div className="flex flex-wrap items-center gap-3 border-t border-gray-200 bg-white px-6 py-4">
        {canWrite && (
          <Button type="submit" variant="primary" loading={saving} icon={<Save className="h-4 w-4" aria-hidden="true" />}>
            {saving ? 'Saving…' : isEdit ? 'Save changes' : 'Create flag'}
          </Button>
        )}
        <button type="button" onClick={onCancel} className={buttonClass(canWrite ? 'ghost' : 'secondary')}>
          {canWrite ? 'Cancel' : 'Close'}
        </button>
        {isEdit && flagKey && canWrite && (
          <Button
            variant="ghost"
            onClick={() => void handleArchiveToggle()}
            loading={archiving}
            className="ml-auto"
            icon={flag.archived_at ? <ArchiveRestore className="h-4 w-4" aria-hidden="true" /> : <Archive className="h-4 w-4" aria-hidden="true" />}
          >
            {flag.archived_at ? 'Restore from archive' : 'Archive'}
          </Button>
        )}
      </div>
    </form>
  )
}
