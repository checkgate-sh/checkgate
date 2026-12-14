import { useEffect, useState } from 'react'
import { rolesApi, type GroupMember, type PermissionInfo } from '../api'
import { Badge, formatDateTime, Timestamp } from './ui'

/**
 * Plain-language labels for access administration (v0.3.0 M7): workspace
 * roles, token scopes, permissions and group membership provenance. Shared
 * by Users, Groups, Roles, Service accounts, My account and the project
 * access lists, so the same thing is always called the same.
 */

// ---------------------------------------------------------------------------
// Workspace role
// ---------------------------------------------------------------------------

/** "Workspace administrator" or "Member" (`editor` and `viewer` both mean member). */
export function workspaceRoleLabel(role: string | null | undefined): string {
  return role === 'admin' ? 'Workspace administrator' : 'Member'
}

export const WORKSPACE_ROLE_HELP =
  'Workspace administrators can do everything in every project and manage users, groups, roles and sign-in. ' +
  'Members get only what their project roles and groups give them in each project.'

// ---------------------------------------------------------------------------
// Token scopes
// ---------------------------------------------------------------------------

export const TOKEN_SCOPES = [
  { value: 'read_only', label: 'Read only', hint: 'Reads flags and settings. Changes nothing.' },
  {
    value: 'propose',
    label: 'Propose changes',
    hint: 'Reads, and proposes flag changes that someone else must approve. It can never apply, approve or reject a change itself.',
  },
  { value: 'read_write', label: 'Read and write', hint: 'Everything its roles allow in each project.' },
] as const

export type ScopeValue = (typeof TOKEN_SCOPES)[number]['value']

/** "Read only", "Propose changes", "Read and write". */
export function scopeText(scope: string): string {
  return TOKEN_SCOPES.find(s => s.value === scope)?.label ?? 'Limited access'
}

// ---------------------------------------------------------------------------
// Permissions
// ---------------------------------------------------------------------------

/** Short names, used when the catalog is not loaded and to group the role editor. */
const PERMISSION_LABELS: Record<string, string> = {
  'project.read': 'View the project',
  'audit.read': 'View flag history',
  'flag.write': 'Change flags',
  'flag.write_protected': 'Change protected environments',
  'change.approve': 'Approve changes',
  'segment.write': 'Manage segments',
  'experiment.write': 'Manage experiments',
  'analytics.ingest': 'Send impressions and events',
  'project.members.manage': 'Manage project members',
  'environment.manage': 'Manage environments',
  'sdk_key.manage': 'Manage SDK keys',
  'project.manage': 'Rename and delete the project',
  'workspace.users.manage': 'Manage users',
  'workspace.roles.manage': 'Manage roles',
  'workspace.projects.create': 'Create projects',
  'workspace.sso.manage': 'Manage single sign-on',
  'workspace.groups.manage': 'Manage groups',
  'webhook.manage': 'Manage webhooks',
  'integration.manage': 'Manage chat alerts',
}

/** Groups for the role editor, in display order. */
export const PERMISSION_GROUPS: readonly { title: string; ids: readonly string[] }[] = [
  { title: 'Viewing', ids: ['project.read', 'audit.read'] },
  { title: 'Flags and changes', ids: ['flag.write', 'flag.write_protected', 'change.approve'] },
  { title: 'Segments, experiments and analytics', ids: ['segment.write', 'experiment.write', 'analytics.ingest'] },
  { title: 'Project administration', ids: ['project.members.manage', 'environment.manage', 'sdk_key.manage', 'project.manage'] },
]

/** A permission's short name; never the raw identifier. */
export function permissionLabel(id: string): string {
  return PERMISSION_LABELS[id] ?? 'Another permission'
}

/** id → description, from the server's catalog. */
export type PermissionCatalog = ReadonlyMap<string, string>

export function catalogOf(list: readonly PermissionInfo[]): PermissionCatalog {
  return new Map(list.map(p => [p.id, p.description]))
}

/** The catalog's description, or the short name; never the raw identifier. */
export function permissionText(id: string, catalog?: PermissionCatalog | null): string {
  return catalog?.get(id) ?? permissionLabel(id)
}

/** Loads the permission catalog once per mount (falls back to short names). */
export function usePermissionCatalog(enabled = true): PermissionCatalog | null {
  const [catalog, setCatalog] = useState<PermissionCatalog | null>(null)
  useEffect(() => {
    if (!enabled) return
    let live = true
    rolesApi
      .permissions()
      .then(list => {
        if (live) setCatalog(catalogOf(list))
      })
      .catch(() => undefined)
    return () => {
      live = false
    }
  }, [enabled])
  return catalog
}

/** "5 permissions", expandable to their descriptions. */
export function PermissionSummary({ ids, catalog, noun = 'permission' }: {
  readonly ids: readonly string[]
  readonly catalog?: PermissionCatalog | null
  readonly noun?: string
}) {
  if (ids.length === 0) return <span className="text-gray-600">None</span>
  return (
    <details className="group">
      <summary className="cursor-pointer text-sm text-brand-700 underline-offset-2 hover:underline">
        {ids.length} {noun}{ids.length === 1 ? '' : 's'}
      </summary>
      <ul className="mt-1.5 list-disc space-y-0.5 pl-5 text-sm text-gray-700">
        {ids.map(id => <li key={id}>{permissionText(id, catalog)}</li>)}
      </ul>
    </details>
  )
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

/** "Chrome on macOS" from a User-Agent; "Unknown device" when it says nothing useful. */
export function describeDevice(userAgent: string | null): string {
  if (!userAgent) return 'Unknown device'
  const ua = userAgent
  const browser = /Edg\//.test(ua)
    ? 'Edge'
    : /Firefox\//.test(ua)
      ? 'Firefox'
      : /Chrome\//.test(ua)
        ? 'Chrome'
        : /Safari\//.test(ua)
          ? 'Safari'
          : /curl\//.test(ua)
            ? 'curl'
            : null
  const os = /Windows/.test(ua)
    ? 'Windows'
    : /iPhone|iPad/.test(ua)
      ? 'iOS'
      : /Mac OS X|Macintosh/.test(ua)
        ? 'macOS'
        : /Android/.test(ua)
          ? 'Android'
          : /Linux/.test(ua)
            ? 'Linux'
            : null
  if (browser && os) return `${browser} on ${os}`
  return browser ?? os ?? 'Unknown device'
}

export const SIGN_IN_METHOD: Record<string, string> = {
  password: 'Password',
  setup: 'First-run setup',
  legacy: 'Signed in before the upgrade',
  oidc: 'Single sign-on',
  break_glass: 'Emergency sign-in',
}

// ---------------------------------------------------------------------------
// Group membership provenance
// ---------------------------------------------------------------------------

type Provenance = Pick<GroupMember, 'source' | 'provider' | 'expires_at' | 'expired'>

/** Where a membership comes from, in plain words. */
export function memberSource(m: Provenance): string {
  if (m.source === 'manual') return 'Manual: added by an administrator'
  const from = `From ${m.provider ?? 'the identity provider'}`
  if (m.expired) return `${from}: expired (no sign-in since)`
  return m.expires_at ? `${from}: expires ${formatDateTime(m.expires_at)}` : from
}

/** The same as badges: "Manual", or "From kanidm" with its expiry. */
export function MembershipSource({ m }: { readonly m: Provenance }) {
  if (m.source === 'manual') return <Badge tone="neutral">Manual</Badge>
  return (
    <span className="inline-flex flex-wrap items-center gap-1.5">
      <Badge tone="info">From {m.provider ?? 'the identity provider'}</Badge>
      {m.expired ? (
        <Badge tone="warning">Expired: no sign-in since</Badge>
      ) : m.expires_at ? (
        <span className="text-xs text-gray-600">expires <Timestamp value={m.expires_at} /></span>
      ) : null}
    </span>
  )
}

// ---------------------------------------------------------------------------
// Search boxes
// ---------------------------------------------------------------------------

/** `value`, trimmed, once it has not changed for `ms` (for search-as-you-type requests). */
export function useDebounced(value: string, ms = 300): string {
  const [settled, setSettled] = useState(value.trim())
  useEffect(() => {
    const next = value.trim()
    if (next === settled) return
    const t = setTimeout(() => setSettled(next), ms)
    return () => clearTimeout(t)
  }, [value, settled, ms])
  return settled
}
