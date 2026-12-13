import { useId } from 'react'
import { Trash2, Plus, Tags } from 'lucide-react'
import type { FlagType, FlagValue, Segment, TargetingRule, Operator } from '../types'
import { Button, IconButton, inputClass, labelClass, selectClass } from './ui'

const OPERATORS: { value: Operator; label: string }[] = [
  { value: 'equals',                label: 'equals' },
  { value: 'not_equals',            label: 'does not equal' },
  { value: 'contains',              label: 'contains' },
  { value: 'starts_with',           label: 'starts with' },
  { value: 'ends_with',             label: 'ends with' },
  { value: 'greater_than',          label: '> (greater than)' },
  { value: 'greater_than_or_equal', label: '≥ (greater than or equal)' },
  { value: 'less_than',             label: '< (less than)' },
  { value: 'less_than_or_equal',    label: '≤ (less than or equal)' },
]

interface RuleEditorProps {
  rules: TargetingRule[]
  onChange: (rules: TargetingRule[]) => void
  flagType?: FlagType
  /** Available segments for this environment — enables the "Use segment" option. */
  segments?: Segment[]
}

function parseVariant(raw: string, flagType: FlagType): FlagValue {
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

function variantToString(v: FlagValue): string {
  if (v == null) return ''
  if (typeof v === 'object') return JSON.stringify(v)
  return String(v)
}

const fieldLabel = `${labelClass} mb-1.5`
const optionalMark = <span className="ml-1 font-normal text-gray-600">(optional)</span>

export default function RuleEditor({
  rules,
  onChange,
  flagType = 'boolean',
  segments = [],
}: RuleEditorProps) {
  const isVariant = flagType !== 'boolean'
  const baseId = useId()

  function addRule() {
    onChange([...rules, { attribute: '', operator: 'equals', values: [''] }])
  }

  function addSegmentRule(segKey: string) {
    onChange([...rules, { attribute: '', operator: 'equals', values: [], segment_key: segKey }])
  }

  function removeRule(i: number) {
    onChange(rules.filter((_, idx) => idx !== i))
  }

  function updateRule(i: number, partial: Partial<TargetingRule>) {
    onChange(rules.map((r, idx) => (idx === i ? { ...r, ...partial } : r)))
  }

  function updateValues(i: number, raw: string) {
    const values = raw.split(',').map(v => v.trim()).filter(Boolean)
    updateRule(i, { values: values.length ? values : [''] })
  }

  function updateVariant(i: number, raw: string) {
    const variant = raw.trim() === '' ? undefined : parseVariant(raw, flagType)
    updateRule(i, { variant })
  }

  function returnValueInput(i: number, rule: TargetingRule, id: string) {
    if (flagType === 'json') {
      return (
        <textarea
          id={id}
          rows={1}
          value={variantToString(rule.variant ?? null)}
          onChange={e => updateVariant(i, e.target.value)}
          placeholder='{"key":"val"}'
          className={`${inputClass} resize-none font-mono text-xs`}
        />
      )
    }
    return (
      <input
        id={id}
        type={flagType === 'integer' ? 'number' : 'text'}
        value={variantToString(rule.variant ?? null)}
        onChange={e => updateVariant(i, e.target.value)}
        placeholder={flagType === 'integer' ? '0' : 'value'}
        className={`${inputClass} ${flagType === 'string' ? '' : 'font-mono'}`}
      />
    )
  }

  return (
    <div className="space-y-3">
      {rules.map((rule, i) => {
        const isSegmentRule = !!rule.segment_key
        const id = `${baseId}-rule-${i}`
        return (
          <fieldset
            key={i}
            className={`flex flex-wrap items-end gap-3 rounded-lg border p-4 ${
              isSegmentRule ? 'border-brand-200 bg-brand-50/50' : 'border-gray-200 bg-gray-50'
            }`}
          >
            <legend className="sr-only">Rule {i + 1}</legend>
            {isSegmentRule ? (
              <>
                <div className="flex min-w-0 flex-1 items-end gap-2">
                  <Tags className="mb-2.5 h-4 w-4 shrink-0 text-brand-700" aria-hidden="true" />
                  <div className="min-w-0 flex-1">
                    <label htmlFor={`${id}-segment`} className={fieldLabel}>Segment</label>
                    <select
                      id={`${id}-segment`}
                      value={rule.segment_key}
                      onChange={e =>
                        updateRule(i, {
                          segment_key: e.target.value || undefined,
                          attribute: '',
                          values: [],
                        })
                      }
                      className={selectClass}
                    >
                      {segments.map(s => (
                        <option key={s.key} value={s.key}>
                          {s.name} ({s.key})
                        </option>
                      ))}
                      {!segments.some(s => s.key === rule.segment_key) && (
                        <option value={rule.segment_key}>{rule.segment_key}</option>
                      )}
                    </select>
                  </div>
                </div>
                {isVariant && (
                  <div className="min-w-32 flex-1">
                    <label htmlFor={`${id}-variant`} className={fieldLabel}>Return value{optionalMark}</label>
                    {returnValueInput(i, rule, `${id}-variant`)}
                  </div>
                )}
              </>
            ) : (
              <>
                <div className="min-w-32 flex-1">
                  <label htmlFor={`${id}-attr`} className={fieldLabel}>Attribute</label>
                  <input
                    id={`${id}-attr`}
                    type="text"
                    value={rule.attribute}
                    onChange={e => updateRule(i, { attribute: e.target.value })}
                    placeholder="e.g. email"
                    className={inputClass}
                  />
                </div>

                <div className="w-full sm:w-44">
                  <label htmlFor={`${id}-op`} className={fieldLabel}>Operator</label>
                  <select
                    id={`${id}-op`}
                    value={rule.operator}
                    onChange={e => updateRule(i, { operator: e.target.value as Operator })}
                    className={selectClass}
                  >
                    {OPERATORS.map(op => (
                      <option key={op.value} value={op.value}>{op.label}</option>
                    ))}
                  </select>
                </div>

                <div className="min-w-40 flex-1">
                  <label htmlFor={`${id}-values`} className={fieldLabel}>
                    Values <span className="font-normal text-gray-600">(separate with commas)</span>
                  </label>
                  <input
                    id={`${id}-values`}
                    type="text"
                    value={rule.values.join(', ')}
                    onChange={e => updateValues(i, e.target.value)}
                    placeholder="e.g. @acme.com, @example.com"
                    className={inputClass}
                  />
                </div>

                {isVariant && (
                  <div className="min-w-32 flex-1">
                    <label htmlFor={`${id}-variant`} className={fieldLabel}>Return value{optionalMark}</label>
                    {returnValueInput(i, rule, `${id}-variant`)}
                  </div>
                )}
              </>
            )}

            <IconButton
              label={`Remove rule ${i + 1}`}
              tone="danger"
              icon={<Trash2 />}
              onClick={() => removeRule(i)}
              className="mb-0.5"
            />
          </fieldset>
        )
      })}

      <div className="flex flex-wrap items-center gap-3">
        <Button size="sm" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={addRule}>
          Add rule
        </Button>

        {segments.length > 0 && (
          <div className="flex items-center gap-2">
            <label htmlFor={`${baseId}-add-segment`} className="sr-only">Add a rule that targets a segment</label>
            <select
              id={`${baseId}-add-segment`}
              value=""
              onChange={e => {
                if (e.target.value) addSegmentRule(e.target.value)
              }}
              className={`${selectClass} h-8 w-auto py-1 text-xs`}
            >
              <option value="">Add segment rule…</option>
              {segments.map(s => (
                <option key={s.key} value={s.key}>
                  {s.name} ({s.key})
                </option>
              ))}
            </select>
          </div>
        )}
      </div>
    </div>
  )
}
