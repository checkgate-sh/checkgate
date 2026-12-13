import {
  Activity,
  Bot,
  CalendarClock,
  FlaskConical,
  FlaskRound,
  FolderCog,
  FolderKanban,
  Globe,
  GitPullRequest,
  History,
  KeyRound,
  LayoutDashboard,
  ListChecks,
  MessageSquare,
  PieChart,
  ScrollText,
  Settings,
  ShieldCheck,
  Tags,
  ToggleLeft,
  UserCog,
  Users,
  UsersRound,
  Webhook,
  Wifi,
  type LucideIcon,
} from 'lucide-react'
import { can, P } from './permissions'
import type { Project } from './types'

/**
 * What a page's data belongs to, so the top bar shows the right selectors:
 * `environment` pages show project and environment, `project` pages the
 * project only, `workspace` pages neither.
 */
export type Scope = 'workspace' | 'project' | 'environment'

export interface NavItem {
  readonly to: string
  readonly label: string
  readonly icon: LucideIcon
  readonly scope: Scope
  /** Exact match only (the overview). */
  readonly end?: boolean
  /** Workspace administrators only. */
  readonly adminOnly?: boolean
  /** Shown when the active project grants any of these (administrators always). */
  readonly anyPermission?: readonly string[]
  /** Other paths that belong to this page (for the active state and the title). */
  readonly aliases?: readonly string[]
}

export interface NavSection {
  readonly id: string
  /** Shown above the items; the overview section has none. */
  readonly label?: string
  readonly items: readonly NavItem[]
}

/**
 * The dashboard's information architecture (v0.3.0 M7). Every routed page
 * appears here once; Sidebar, TopBar and the document title all read it.
 * Visibility only decides what the dashboard shows: the server authorizes
 * every request.
 */
export const NAV: readonly NavSection[] = [
  {
    id: 'home',
    items: [{ to: '/', label: 'Overview', icon: LayoutDashboard, scope: 'environment', end: true }],
  },
  {
    id: 'release',
    label: 'Release',
    items: [
      { to: '/flags', label: 'Flags', icon: ToggleLeft, scope: 'environment', aliases: ['/flags/new'] },
      { to: '/segments', label: 'Segments', icon: Tags, scope: 'environment' },
      { to: '/experiments', label: 'Experiments', icon: FlaskConical, scope: 'environment' },
      { to: '/change-requests', label: 'Change requests', icon: GitPullRequest, scope: 'environment' },
      { to: '/schedule', label: 'Scheduled changes', icon: CalendarClock, scope: 'environment' },
      { to: '/audit', label: 'Flag history', icon: History, scope: 'environment', anyPermission: [P.auditRead] },
    ],
  },
  {
    id: 'insights',
    label: 'Insights',
    items: [
      { to: '/exposure', label: 'Exposure', icon: PieChart, scope: 'environment' },
      { to: '/impressions', label: 'Impressions', icon: Activity, scope: 'environment' },
      { to: '/playground', label: 'Playground', icon: FlaskRound, scope: 'environment' },
      { to: '/sdk-health', label: 'SDK health', icon: Wifi, scope: 'project' },
    ],
  },
  {
    id: 'project',
    label: 'Project settings',
    items: [
      { to: '/environments', label: 'Environments', icon: Globe, scope: 'project', anyPermission: [P.environmentManage], aliases: ['/environments/diff'] },
      { to: '/members', label: 'Members', icon: UsersRound, scope: 'project', anyPermission: [P.membersManage] },
      { to: '/sdk-keys', label: 'SDK keys', icon: KeyRound, scope: 'project', anyPermission: [P.sdkKeyManage] },
      { to: '/project-settings', label: 'General', icon: FolderCog, scope: 'project', anyPermission: [P.projectManage] },
    ],
  },
  {
    id: 'integrations',
    label: 'Integrations',
    items: [
      { to: '/webhooks', label: 'Webhooks', icon: Webhook, scope: 'environment', adminOnly: true },
      { to: '/integrations', label: 'Chat alerts', icon: MessageSquare, scope: 'environment', adminOnly: true },
    ],
  },
  {
    id: 'access',
    label: 'Access',
    items: [
      { to: '/users', label: 'Users', icon: Users, scope: 'workspace', adminOnly: true },
      { to: '/groups', label: 'Groups', icon: UsersRound, scope: 'workspace', adminOnly: true },
      { to: '/roles', label: 'Roles', icon: UserCog, scope: 'workspace', adminOnly: true },
      { to: '/service-accounts', label: 'Service accounts', icon: Bot, scope: 'workspace', adminOnly: true },
      { to: '/sso', label: 'Single sign-on', icon: ShieldCheck, scope: 'workspace', adminOnly: true, aliases: ['/settings/sso'] },
      { to: '/approvals', label: 'Approvals', icon: ListChecks, scope: 'workspace', adminOnly: true },
    ],
  },
  {
    id: 'workspace',
    label: 'Workspace',
    items: [
      { to: '/projects', label: 'Projects', icon: FolderKanban, scope: 'workspace', adminOnly: true },
      { to: '/audit-log', label: 'Audit log', icon: ScrollText, scope: 'workspace', anyPermission: [P.auditRead] },
      { to: '/settings', label: 'Workspace settings', icon: Settings, scope: 'workspace', adminOnly: true, end: true },
    ],
  },
]

/** Pages reached from elsewhere (not in the sidebar). */
const EXTRA: readonly { match: (p: string) => boolean; label: string; section?: string; scope: Scope }[] = [
  { match: p => p === '/account', label: 'My account', scope: 'workspace' },
  { match: p => p.startsWith('/projects/') && p.length > '/projects/'.length, label: 'Project', section: 'Workspace', scope: 'workspace' },
  { match: p => p === '/environments/diff', label: 'Compare environments', section: 'Project settings', scope: 'project' },
]

/** Whether the signed-in person sees `item` (the server still decides). */
export function isVisible(item: NavItem, role: string | undefined, project: Project | null | undefined): boolean {
  if (item.adminOnly && role !== 'admin') return false
  if (item.anyPermission && !item.anyPermission.some(p => can(role, project, p))) return false
  return true
}

/**
 * The sections with only the items this person may see (empty sections
 * dropped). With `noProject` (the person is in no project), project and
 * environment pages are left out: they would all say the same thing.
 */
export function visibleNav(role: string | undefined, project: Project | null | undefined, noProject = false): NavSection[] {
  return NAV.map(s => ({
    ...s,
    items: s.items.filter(i => isVisible(i, role, project) && (!noProject || i.scope === 'workspace' || i.end)),
  })).filter(s => s.items.length > 0)
}

/** Sections collapsed on a first visit, so the workspace sections fit on screen. */
export const DEFAULT_CLOSED_SECTIONS = ['insights', 'project', 'integrations']

function matches(item: NavItem, pathname: string): boolean {
  if (item.end) return pathname === item.to
  if (pathname === item.to || pathname.startsWith(`${item.to}/`)) return true
  return (item.aliases ?? []).some(a => (a.endsWith('/') ? pathname.startsWith(a) && pathname !== a : pathname === a))
}

/** The page at `pathname`: label, section and scope (for the top bar and title). */
export function pageFor(pathname: string): { label: string; section?: string; scope: Scope; item?: NavItem } {
  const extra = EXTRA.find(e => e.match(pathname))
  if (extra) return { label: extra.label, section: extra.section, scope: extra.scope }
  for (const s of NAV) {
    const item = s.items.find(i => matches(i, pathname))
    if (item) return { label: item.label, section: s.label, scope: item.scope, item }
  }
  return { label: 'Checkgate', scope: 'workspace' }
}
