import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { Link } from 'react-router-dom'
import { ArrowLeftRight, ArrowRight, CheckCircle2, GitCompare, RotateCcw } from 'lucide-react'
import { api } from '../api'
import type { Flag } from '../types'
import { useEnvironment, type Environment } from '../context/EnvironmentContext'
import { P, useCan } from '../permissions'
import {
  Badge,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  Notice,
  PageHeader,
  SectionCard,
  buttonClass,
  labelClass,
  selectClass,
  useConfirm,
  useToast,
} from '../components/ui'

// ---------------------------------------------------------------------------
// Diffing — compares only the fields that affect evaluation. Tags, owner,
// and archival state are dashboard-only metadata (see FlagForm.tsx) and
// deliberately excluded so they don't show up as noisy "differences" between
// otherwise-identical flags.
// ---------------------------------------------------------------------------

const EVAL_FIELDS = [
  'is_enabled',
  'rollout_percentage',
  'rules',
  'flag_type',
  'default_value',
  'disabled_value',
  'variants',
  'prerequisites',
] as const

/** What each compared field means, in words. */
export const FIELD_LABEL: Record<(typeof EVAL_FIELDS)[number], string> = {
  is_enabled: 'On/off',
  rollout_percentage: 'Rollout',
  rules: 'Targeting rules',
  flag_type: 'Flag type',
  default_value: 'Default value',
  disabled_value: 'Value when off',
  variants: 'Split',
  prerequisites: 'Prerequisites',
}

function diffFields(a: Flag, b: Flag): (typeof EVAL_FIELDS)[number][] {
  const changed: (typeof EVAL_FIELDS)[number][] = []
  for (const k of EVAL_FIELDS) {
    if (JSON.stringify(a[k]) !== JSON.stringify(b[k])) changed.push(k)
  }
  return changed
}

interface DiffResult {
  onlyInA: Flag[]
  onlyInB: Flag[]
  different: { a: Flag; b: Flag; fields: (typeof EVAL_FIELDS)[number][] }[]
  identicalCount: number
}

export function computeDiff(flagsA: Flag[], flagsB: Flag[]): DiffResult {
  const mapB = new Map(flagsB.map(f => [f.key, f]))
  const seenInA = new Set(flagsA.map(f => f.key))
  const onlyInA: Flag[] = []
  const different: DiffResult['different'] = []
  let identicalCount = 0

  for (const a of flagsA) {
    const b = mapB.get(a.key)
    if (!b) {
      onlyInA.push(a)
      continue
    }
    const fields = diffFields(a, b)
    if (fields.length > 0) different.push({ a, b, fields })
    else identicalCount++
  }
  const onlyInB = flagsB.filter(b => !seenInA.has(b.key))

  return { onlyInA, onlyInB, different, identicalCount }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

function EnvSelect({
  id,
  label,
  environments,
  value,
  onChange,
  exclude,
}: {
  id: string
  label: string
  environments: Environment[]
  value: string
  onChange: (id: string) => void
  exclude?: string
}) {
  return (
    <div className="min-w-[12rem]">
      <label htmlFor={id} className={labelClass}>
        {label}
      </label>
      <select id={id} value={value} onChange={e => onChange(e.target.value)} className={`${selectClass} mt-1.5`}>
        {environments
          .filter(e => e.id !== exclude)
          .map(e => (
            <option key={e.id} value={e.id}>
              {e.name}
              {e.protected ? ' (protected)' : ''}
            </option>
          ))}
      </select>
    </div>
  )
}

function FlagRow({
  flagKey,
  fields,
  action,
}: {
  flagKey: string
  fields?: (typeof EVAL_FIELDS)[number][]
  action?: { label: string; onClick: () => void; pending: boolean }
}) {
  return (
    <li className="flex flex-col gap-2 px-5 py-3 sm:flex-row sm:items-center sm:justify-between">
      <div className="min-w-0">
        <span className="font-mono text-sm font-medium text-gray-900">{flagKey}</span>
        {fields && fields.length > 0 && (
          <div className="mt-1.5 flex flex-wrap items-center gap-1">
            <span className="text-xs text-gray-600">Differs in:</span>
            {fields.map(f => (
              <Badge key={f} tone="warning">
                {FIELD_LABEL[f]}
              </Badge>
            ))}
          </div>
        )}
      </div>
      {action && (
        <Button
          size="sm"
          onClick={action.onClick}
          loading={action.pending}
          icon={<ArrowRight className="h-3.5 w-3.5" aria-hidden="true" />}
        >
          {action.pending ? 'Copying…' : action.label}
        </Button>
      )}
    </li>
  )
}

function Section({ title, description, count, children }: { title: string; description: string; count: number; children: ReactNode }) {
  if (count === 0) return null
  return (
    <SectionCard title={`${title} (${count})`} description={description} bodyClassName="">
      <ul className="divide-y divide-gray-100">{children}</ul>
    </SectionCard>
  )
}

export default function EnvironmentDiff() {
  const { environments, activeEnv } = useEnvironment()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const [envAId, setEnvAId] = useState('')
  const [envBId, setEnvBId] = useState('')
  const [flagsA, setFlagsA] = useState<Flag[]>([])
  const [flagsB, setFlagsB] = useState<Flag[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [syncingKey, setSyncingKey] = useState<string | null>(null)
  const requestId = useRef(0)

  // Default to the active environment vs. the first other environment.
  useEffect(() => {
    if (environments.length < 2) return
    if (!envAId) setEnvAId(activeEnv?.id ?? environments[0].id)
    if (!envBId) {
      const other = environments.find(e => e.id !== (activeEnv?.id ?? environments[0].id))
      if (other) setEnvBId(other.id)
    }
  }, [environments, activeEnv, envAId, envBId])

  const load = useCallback(async () => {
    if (!envAId || !envBId || envAId === envBId) return
    const id = ++requestId.current
    setLoading(true)
    setError(null)
    try {
      const [a, b] = await Promise.all([
        api.listFlags(envAId, { includeArchived: true }),
        api.listFlags(envBId, { includeArchived: true }),
      ])
      if (id !== requestId.current) return
      setFlagsA(a)
      setFlagsB(b)
    } catch (e) {
      if (id === requestId.current) setError(e instanceof Error ? e.message : 'Could not load the flags.')
    } finally {
      if (id === requestId.current) setLoading(false)
    }
  }, [envAId, envBId])

  useEffect(() => {
    void load()
  }, [load])

  /** Copying writes to the target, so it needs flag write there (and the protected permission if it is protected). */
  const canCopyTo = (env: Environment) => can(P.flagWrite) && (!env.protected || can(P.flagWriteProtected))

  async function sync(key: string, from: Environment, to: Environment, overwrites: boolean) {
    if (overwrites) {
      const ok = await confirm({
        title: `Copy ${key} to ${to.name}?`,
        message: `The flag in ${to.name} is replaced with its configuration from ${from.name}.`,
        confirmLabel: `Copy to ${to.name}`,
      })
      if (!ok) return
    }
    setSyncingKey(key)
    try {
      await api.promoteFlag(from.id, key, to.id)
      toast.success(`Copied ${key} to ${to.name}.`)
      await load()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : `Could not copy ${key} to ${to.name}.`)
    } finally {
      setSyncingKey(null)
    }
  }

  const envA = environments.find(e => e.id === envAId)
  const envB = environments.find(e => e.id === envBId)
  const diff = envAId && envBId && envAId !== envBId ? computeDiff(flagsA, flagsB) : null

  const header = (
    <PageHeader
      icon={GitCompare}
      title="Compare environments"
      description="See which flags differ between two environments and copy a flag across. Tags, owner and archive state are not compared because they do not affect evaluation."
      actions={
        environments.length >= 2 && (
          <Button onClick={() => void load()} icon={<RotateCcw className="h-4 w-4" aria-hidden="true" />}>
            Refresh
          </Button>
        )
      }
    />
  )

  if (environments.length < 2) {
    return (
      <div>
        {header}
        <Card>
          <EmptyState
            icon={GitCompare}
            title="You need two environments to compare"
            description="This project has only one environment. Add another (for example Staging) and you can compare and copy flags between them."
            action={
              <Link to="/environments" className={buttonClass('primary')}>
                Go to Environments
              </Link>
            }
          />
        </Card>
      </div>
    )
  }

  const readOnlyA = envA && !canCopyTo(envA)
  const readOnlyB = envB && !canCopyTo(envB)
  const copyAction = (key: string, from: Environment, to: Environment, overwrites: boolean) =>
    canCopyTo(to)
      ? {
          label: `Copy to ${to.name}`,
          onClick: () => void sync(key, from, to, overwrites),
          pending: syncingKey === key,
        }
      : undefined

  return (
    <div className="space-y-5">
      {header}

      <Card className="p-5">
        <div className="flex flex-wrap items-end gap-3">
          <EnvSelect id="diff-env-a" label="Compare" environments={environments} value={envAId} onChange={setEnvAId} />
          <IconButton
            label="Swap the two environments"
            icon={<ArrowLeftRight />}
            onClick={() => {
              setEnvAId(envBId)
              setEnvBId(envAId)
            }}
            className="mb-0.5"
          />
          <EnvSelect id="diff-env-b" label="With" environments={environments} value={envBId} onChange={setEnvBId} exclude={envAId} />
        </div>
      </Card>

      {(readOnlyA || readOnlyB) && envA && envB && (
        <Notice tone="info">
          {readOnlyA && readOnlyB
            ? `You can compare these environments, but you do not have permission to change flags in ${envA.name} or ${envB.name}, so copying is not offered.`
            : `You do not have permission to change flags in ${readOnlyA ? envA.name : envB.name}, so copying into it is not offered.`}
        </Notice>
      )}

      <ErrorBanner message={error} onRetry={() => void load()} />

      {envAId === envBId ? (
        <Card>
          <EmptyState title="Pick two different environments" description="Choose another environment in “With” to see what differs." />
        </Card>
      ) : loading ? (
        <Loading label="Comparing flags…" />
      ) : diff && envA && envB && !error ? (
        diff.onlyInA.length === 0 && diff.onlyInB.length === 0 && diff.different.length === 0 ? (
          <Card>
            <EmptyState
              icon={CheckCircle2}
              title={`${envA.name} and ${envB.name} are in sync`}
              description={`All ${diff.identicalCount} flag${diff.identicalCount !== 1 ? 's' : ''} evaluate the same way in both.`}
            />
          </Card>
        ) : (
          <div className="space-y-5">
            <Section
              title={`Only in ${envA.name}`}
              description={`These flags do not exist in ${envB.name} yet.`}
              count={diff.onlyInA.length}
            >
              {diff.onlyInA.map(f => (
                <FlagRow key={f.key} flagKey={f.key} action={copyAction(f.key, envA, envB, false)} />
              ))}
            </Section>

            <Section
              title={`Only in ${envB.name}`}
              description={`These flags do not exist in ${envA.name} yet.`}
              count={diff.onlyInB.length}
            >
              {diff.onlyInB.map(f => (
                <FlagRow key={f.key} flagKey={f.key} action={copyAction(f.key, envB, envA, false)} />
              ))}
            </Section>

            <Section
              title="Different"
              description={`Copying replaces the flag in ${envB.name} with its configuration from ${envA.name}.`}
              count={diff.different.length}
            >
              {diff.different.map(({ a, fields }) => (
                <FlagRow key={a.key} flagKey={a.key} fields={fields} action={copyAction(a.key, envA, envB, true)} />
              ))}
            </Section>

            {diff.identicalCount > 0 && (
              <p className="text-sm text-gray-600">
                {diff.identicalCount} other flag{diff.identicalCount !== 1 ? 's are' : ' is'} identical.
              </p>
            )}
          </div>
        )
      ) : null}
    </div>
  )
}
