import { useEffect, useMemo, useState, type ReactNode } from 'react'
import { Link } from 'react-router-dom'
import { Flag as FlagIcon, FlaskRound, Play, RotateCcw } from 'lucide-react'
import { api } from '../api'
import type { EvaluationReason, Flag, FlagValue, PlaygroundEvaluation, TargetingRule } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  Field,
  Loading,
  PageHeader,
  buttonClass,
  inputClass,
  selectClass,
  textareaClass,
} from '../components/ui'

// ---------------------------------------------------------------------------
// Evaluation playground: "what would an SDK answer for this user?"
//
// The evaluation runs on the server with the SDK engine and the configuration
// revision SDKs are served. Nothing here re-implements targeting: this page
// only collects a context and displays the explanation. Nothing is stored.
// ---------------------------------------------------------------------------

const MAX_ATTRIBUTES = 100

const REASON_TEXT: Record<EvaluationReason, string> = {
  DISABLED: 'The flag is switched off.',
  PREREQUISITE_FAILED: 'A prerequisite flag is not satisfied, so the flag resolves as off.',
  TARGETING_MATCH: 'A targeting rule matched.',
  ROLLOUT_EXCLUDED: 'The user is outside the percentage rollout.',
  SPLIT: 'Hashing the user key decided: inside a partial rollout, or a weighted variant.',
  DEFAULT: 'The flag has rules, none matched: the default value.',
  STATIC: 'No rules, partial rollout or variants: every user gets this value.',
}

const REASON_LABEL: Record<EvaluationReason, string> = {
  DISABLED: 'Flag is off',
  PREREQUISITE_FAILED: 'Prerequisite not met',
  TARGETING_MATCH: 'Targeting rule matched',
  ROLLOUT_EXCLUDED: 'Outside the rollout',
  SPLIT: 'Decided by percentage split',
  DEFAULT: 'No rule matched (default value)',
  STATIC: 'Same value for everyone',
}

type Attributes = Record<string, string | number | boolean>

/** Parses the attributes editor; returns an error message instead of throwing. */
export function parseAttributes(text: string): { attributes?: Attributes; error?: string } {
  if (text.trim() === '') return { attributes: {} }
  let parsed: unknown
  try {
    parsed = JSON.parse(text)
  } catch {
    return { error: 'Attributes must be valid JSON, e.g. {"plan": "pro"}.' }
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    return { error: 'Attributes must be a JSON object.' }
  }
  const entries = Object.entries(parsed as Record<string, unknown>)
  if (entries.length > MAX_ATTRIBUTES) return { error: `At most ${MAX_ATTRIBUTES} attributes.` }
  const attributes: Attributes = {}
  for (const [name, value] of entries) {
    if (typeof value !== 'string' && typeof value !== 'number' && typeof value !== 'boolean') {
      return { error: `"${name}" must be a string, number or boolean.` }
    }
    attributes[name] = value
  }
  return { attributes }
}

/** An example context that exercises each of the flag's own rules. */
export function exampleContext(flag: Flag | undefined): Attributes {
  const out: Attributes = {}
  for (const rule of flag?.rules ?? []) {
    if (rule.attribute && rule.values?.length && !(rule.attribute in out)) {
      out[rule.attribute] = rule.values[0]
    }
  }
  return out
}

function describeRule(rule: TargetingRule): string {
  if (rule.segment_key) return `in segment “${rule.segment_key}”`
  return `${rule.attribute} ${rule.operator.replace(/_/g, ' ')} ${rule.values.join(', ')}`
}

function formatValue(value: FlagValue | undefined): string {
  if (value === undefined) return '—'
  return typeof value === 'string' ? JSON.stringify(value) : JSON.stringify(value, null, 2)
}

function valueType(value: FlagValue): string {
  if (value === null) return 'null'
  if (Array.isArray(value)) return 'array'
  return typeof value
}

function Row({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex items-start justify-between gap-4 border-b border-gray-100 py-2.5 last:border-none">
      <dt className="shrink-0 pt-0.5 text-sm font-medium text-gray-600">{label}</dt>
      <dd className="min-w-0 break-words text-right text-sm text-gray-900">{children}</dd>
    </div>
  )
}

export default function Playground() {
  const { activeEnv } = useEnvironment()
  const [flags, setFlags] = useState<Flag[] | null>(null)
  const [flagKey, setFlagKey] = useState('')
  const [targetingKey, setTargetingKey] = useState('user-123')
  const [attributesText, setAttributesText] = useState('{}')
  const [result, setResult] = useState<PlaygroundEvaluation | null>(null)
  const [loadError, setLoadError] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [reloadKey, setReloadKey] = useState(0)

  useEffect(() => {
    setFlags(null)
    setFlagKey('')
    setResult(null)
    setLoadError(null)
    if (!activeEnv) return
    let cancelled = false
    api
      .listFlags(activeEnv.id)
      .then(list => {
        if (cancelled) return
        setFlags(list)
        setFlagKey(list[0]?.key ?? '')
      })
      .catch(e => {
        if (cancelled) return
        setFlags([])
        setLoadError(e instanceof Error ? e.message : 'Could not load the flags.')
      })
    return () => {
      cancelled = true
    }
  }, [activeEnv, reloadKey])

  const flag = useMemo(() => flags?.find(f => f.key === flagKey), [flags, flagKey])
  const parsed = useMemo(() => parseAttributes(attributesText), [attributesText])

  const reset = () => {
    setTargetingKey('user-123')
    setAttributesText('{}')
    setResult(null)
    setError(null)
  }

  const evaluate = async () => {
    if (!activeEnv || !flagKey || parsed.error || !parsed.attributes) return
    setLoading(true)
    setError(null)
    try {
      setResult(await api.evaluateFlag(activeEnv.id, flagKey, targetingKey, parsed.attributes))
    } catch (e) {
      setResult(null)
      setError(e instanceof Error ? e.message : 'The evaluation did not work.')
    } finally {
      setLoading(false)
    }
  }

  const header = (
    <PageHeader
      icon={FlaskRound}
      title="Playground"
      description={
        <>
          See what an SDK would answer for a user in <strong>{activeEnv?.name}</strong>, and why. It runs on the
          server with the SDK engine; nothing is changed or stored.
        </>
      }
    />
  )

  if (flags === null) {
    return (
      <div>
        {header}
        <Loading label="Loading flags…" />
      </div>
    )
  }

  if (loadError) {
    return (
      <div>
        {header}
        <ErrorBanner message={loadError} onRetry={() => setReloadKey(k => k + 1)} />
      </div>
    )
  }

  if (flags.length === 0) {
    return (
      <div>
        {header}
        <Card>
          <EmptyState
            icon={FlagIcon}
            title="No flags in this environment yet"
            description="The playground evaluates a flag for a test user. Create a flag first, then come back to try it."
            action={
              <Link to="/flags?new=1" className={buttonClass('primary')}>
                Create a flag
              </Link>
            }
          />
        </Card>
      </div>
    )
  }

  return (
    <div>
      {header}

      <div className="grid grid-cols-1 gap-5 lg:grid-cols-2">
        {/* Left: context */}
        <Card className="space-y-4 p-5">
          <Field label="Flag">
            {props => (
              <select
                {...props}
                className={`${selectClass} font-mono`}
                value={flagKey}
                onChange={e => {
                  setFlagKey(e.target.value)
                  setResult(null)
                }}
              >
                {flags.map(f => (
                  <option key={f.key} value={f.key}>
                    {f.key}
                  </option>
                ))}
              </select>
            )}
          </Field>

          <Field label="Targeting key" hint="The user ID your application passes to the SDK.">
            {props => (
              <input
                {...props}
                className={`${inputClass} font-mono`}
                value={targetingKey}
                maxLength={512}
                onChange={e => setTargetingKey(e.target.value)}
              />
            )}
          </Field>

          <Field
            label="Attributes"
            hint='A JSON object of strings, numbers or booleans, for example {"plan": "pro"}.'
            error={parsed.error}
          >
            {props => (
              <textarea
                {...props}
                className={`${textareaClass} h-40 resize-y`}
                spellCheck={false}
                value={attributesText}
                onChange={e => setAttributesText(e.target.value)}
              />
            )}
          </Field>

          <div className="flex flex-wrap gap-2">
            <Button
              size="sm"
              onClick={() => setAttributesText(JSON.stringify(exampleContext(flag), null, 2))}
              disabled={!flag}
            >
              Example from this flag’s rules
            </Button>
            <Button size="sm" onClick={() => setAttributesText('{}')}>
              No attributes
            </Button>
          </div>

          <div className="flex gap-2 pt-2">
            <Button
              variant="primary"
              onClick={evaluate}
              loading={loading}
              disabled={!flagKey || !!parsed.error}
              icon={<Play className="h-4 w-4" aria-hidden="true" />}
            >
              Evaluate
            </Button>
            <Button variant="ghost" onClick={reset} icon={<RotateCcw className="h-4 w-4" aria-hidden="true" />}>
              Reset
            </Button>
          </div>
        </Card>

        {/* Right: result */}
        <Card className="p-5">
          <h2 className="mb-3 text-base font-semibold text-gray-900">Result</h2>
          <div aria-live="polite">
            {error && <ErrorBanner message={error} className="mb-4" />}
            {!result && !error && (
              <p className="text-sm text-gray-600">Choose a flag, enter a user, and press Evaluate.</p>
            )}
            {result && (
              <div>
                <div className="mb-4 flex items-center gap-3">
                  <span data-testid="result-state">
                    <Badge tone={result.enabled ? 'success' : 'neutral'}>{result.enabled ? 'On' : 'Off'}</Badge>
                  </span>
                  <span className="font-mono text-sm text-gray-900">{result.flag_key}</span>
                </div>
                <dl>
                  <Row label="Value">
                    <pre data-testid="result-value" className="whitespace-pre-wrap text-right font-mono text-sm">
                      {formatValue(result.value)}
                    </pre>
                  </Row>
                  <Row label="Type">
                    {valueType(result.value)} <span className="text-gray-600">({result.flag_type})</span>
                  </Row>
                  <Row label="Reason">
                    <span data-testid="result-reason" className="font-semibold" title={result.reason}>
                      {REASON_LABEL[result.reason] ?? result.reason}
                    </span>
                    <p className="mt-0.5 text-xs text-gray-600">{REASON_TEXT[result.reason]}</p>
                  </Row>
                  {result.matched_rule && (
                    <Row label="Matched rule">
                      <span className="font-mono">
                        #{result.matched_rule.source_index + 1}: {describeRule(result.matched_rule.rule)}
                      </span>
                      {result.matched_rule.segment_key && (
                        <p className="mt-0.5 text-xs text-gray-600">
                          via segment “{result.matched_rule.segment_key}”, its rule #
                          {(result.matched_rule.segment_rule_index ?? 0) + 1}
                        </p>
                      )}
                    </Row>
                  )}
                  {result.rollout && (
                    <Row label="Rollout">
                      bucket <span className="font-mono">{result.rollout.bucket}</span> of 0–99; inside when below{' '}
                      <span className="font-mono">{result.rollout.percentage}</span>%
                    </Row>
                  )}
                  {result.variant && (
                    <Row label="Variant">
                      #{result.variant.index + 1} (weight {result.variant.weight} of {result.variant.total_weight})
                    </Row>
                  )}
                  {result.prerequisites.length > 0 && (
                    <Row label="Prerequisites">
                      <ul className="space-y-1">
                        {result.prerequisites.map(p => (
                          <li key={p.flag_key} className="text-xs">
                            <span className="font-mono">{p.flag_key}</span>: <strong>{p.outcome.replace(/_/g, ' ')}</strong>
                            {p.result && ` → ${formatValue(p.result.value)}`}
                            {p.revision !== undefined && <span className="text-gray-600"> (revision {p.revision})</span>}
                          </li>
                        ))}
                      </ul>
                    </Row>
                  )}
                  {result.missing_attributes.length > 0 && (
                    <Row label="Not provided">
                      <span className="font-mono text-xs text-amber-800">{result.missing_attributes.join(', ')}</span>
                      <p className="mt-0.5 text-xs text-gray-600">Attributes the rules read that this context lacks.</p>
                    </Row>
                  )}
                  <Row label="Revision">
                    <span className="font-mono">{result.revision}</span>
                  </Row>
                </dl>
              </div>
            )}
          </div>
        </Card>
      </div>
    </div>
  )
}
