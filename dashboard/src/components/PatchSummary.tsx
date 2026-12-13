import { Badge } from './ui'

/**
 * Plain-language description of a flag patch (scheduled changes, change
 * requests, the Overview). Never prints raw field names such as
 * `is_enabled` or `rollout_percentage`.
 */

function plural(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`
}

function valueText(v: unknown): string {
  if (v === null || v === undefined) return 'nothing'
  if (typeof v === 'string') return `"${v}"`
  if (typeof v === 'number' || typeof v === 'boolean') return String(v)
  return 'a JSON value'
}

const MAX_INLINE = 40

/** One sentence per changed field, in a stable order. */
export function describePatch(patch: Record<string, unknown>, action: 'update' | 'create' = 'update'): string[] {
  const out: string[] = []
  if (action === 'create') out.push('Creates the flag')
  const seen = new Set<string>()
  const take = (k: string) => {
    seen.add(k)
    return patch[k]
  }
  if ('is_enabled' in patch) {
    const v = take('is_enabled')
    out.push(v === true ? 'Turned on' : v === false ? 'Turned off' : 'On/off state changed')
  }
  if ('rollout_percentage' in patch) {
    const v = take('rollout_percentage')
    out.push(typeof v === 'number' ? `Rollout set to ${v}%` : 'Rollout removed (everyone who matches)')
  }
  if ('rules' in patch) {
    const v = take('rules')
    out.push(Array.isArray(v) ? (v.length === 0 ? 'Targeting rules removed' : `Rules changed (${plural(v.length, 'rule', 'rules')})`) : 'Rules changed')
  }
  if ('default_value' in patch) {
    const v = take('default_value')
    const t = valueText(v)
    out.push(t.length <= MAX_INLINE ? `Default value set to ${t}` : 'Default value changed')
  }
  if ('disabled_value' in patch) {
    const v = take('disabled_value')
    const t = valueText(v)
    out.push(t.length <= MAX_INLINE ? `Value when off set to ${t}` : 'Value when off changed')
  }
  if ('variants' in patch) {
    const v = take('variants')
    out.push(Array.isArray(v) && v.length > 0 ? `Split changed (${plural(v.length, 'variant', 'variants')})` : 'Split removed')
  }
  if ('prerequisites' in patch) {
    const v = take('prerequisites')
    out.push(Array.isArray(v) && v.length > 0 ? `Prerequisites changed (${plural(v.length, 'flag', 'flags')})` : 'Prerequisites removed')
  }
  if ('description' in patch) {
    take('description')
    out.push('Description changed')
  }
  if ('tags' in patch) {
    take('tags')
    out.push('Tags changed')
  }
  if ('owner_email' in patch) {
    const v = take('owner_email')
    out.push(typeof v === 'string' && v ? `Owner set to ${v}` : 'Owner removed')
  }
  if ('flag_type' in patch) {
    take('flag_type')
    out.push('Flag type changed')
  }
  if ('archived_at' in patch) {
    const v = take('archived_at')
    out.push(v ? 'Archived' : 'Restored from archive')
  }
  if ('key' in patch) take('key')
  const other = Object.keys(patch).filter(k => !seen.has(k)).length
  if (other > 0) out.push(`${plural(other, 'other setting', 'other settings')} changed`)
  if (out.length === 0) out.push('No changes')
  return out
}

/** The change as small badges ("Turned on", "Rollout set to 50%"). */
export function PatchSummary({
  patch,
  action = 'update',
  className = '',
}: {
  readonly patch: Record<string, unknown>
  readonly action?: 'update' | 'create'
  readonly className?: string
}) {
  const lines = describePatch(patch, action)
  return (
    <ul className={`flex flex-wrap gap-1 ${className}`} aria-label="Changes">
      {lines.map(line => (
        <li key={line}>
          <Badge>{line}</Badge>
        </li>
      ))}
    </ul>
  )
}

/** One line of text, for compact rows. */
export function patchSummaryText(patch: Record<string, unknown>, action: 'update' | 'create' = 'update'): string {
  return describePatch(patch, action).join(' · ')
}
