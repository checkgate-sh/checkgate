import { NavLink, useLocation } from 'react-router-dom'
import { ChevronRight, LogOut, PanelLeftClose, PanelLeftOpen } from 'lucide-react'
import { useId, useState } from 'react'
import { useAuth } from '../context/AuthContext'
import { useProject } from '../context/ProjectContext'
import { DEFAULT_CLOSED_SECTIONS, visibleNav, type NavItem } from '../navigation'
import { usePendingApprovals } from '../hooks/usePendingApprovals'

const KEY_SIDEBAR_COLLAPSED = 'lg_sidebar_collapsed'
const KEY_CLOSED_GROUPS = 'lg_sidebar_closed_groups'

/** Plain words for the workspace role (never the raw value). */
export function roleLabel(role: string | undefined): string {
  if (role === 'admin') return 'Workspace administrator'
  return 'Member'
}

function NavItemLink({ item, collapsed, onNavigate, badge }: { item: NavItem; collapsed: boolean; onNavigate?: () => void; badge?: number | null }) {
  const { to, icon: Icon, label, end } = item
  const count = badge && badge > 0 ? badge : null
  const name = count ? `${label}, ${count} waiting` : label
  return (
    <NavLink
      to={to}
      end={end}
      onClick={onNavigate}
      aria-label={collapsed || count ? name : undefined}
      title={collapsed ? name : undefined}
      className={({ isActive }) =>
        `flex items-center rounded-md text-sm font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 ${
          collapsed ? 'h-9 w-9 justify-center' : 'gap-2.5 px-2.5 py-1.5'
        } ${isActive ? 'bg-brand-50 text-brand-800' : 'text-gray-700 hover:bg-gray-100 hover:text-gray-900'}`
      }
    >
      {({ isActive }) => (
        <>
          <span className="relative shrink-0">
            <Icon className={`h-4 w-4 ${isActive ? 'text-brand-700' : 'text-gray-500'}`} aria-hidden="true" />
            {collapsed && count && <span aria-hidden="true" className="absolute -right-1.5 -top-1.5 h-2.5 w-2.5 rounded-full bg-amber-500 ring-2 ring-white" />}
          </span>
          {!collapsed && <span className="flex-1 truncate">{label}</span>}
          {!collapsed && count && (
            <span aria-hidden="true" className="rounded-full bg-amber-100 px-1.5 text-xs font-semibold text-amber-900">{count}</span>
          )}
        </>
      )}
    </NavLink>
  )
}

/**
 * The navigation, grouped by what the pages manage. Desktop: a static column
 * that can collapse to icons. Mobile: rendered inside the off-canvas panel
 * of {@link Layout} (`variant="drawer"`).
 */
export default function Sidebar({ variant = 'static', onNavigate }: { readonly variant?: 'static' | 'drawer'; readonly onNavigate?: () => void }) {
  const { session, logout } = useAuth()
  const { activeProject, projects, loading: projectsLoading } = useProject()
  const { pathname } = useLocation()
  const [collapsedPref, setCollapsed] = useState(() => localStorage.getItem(KEY_SIDEBAR_COLLAPSED) === 'true')
  const collapsed = variant === 'static' && collapsedPref
  const [closedGroups, setClosedGroups] = useState<string[]>(() => {
    try {
      const raw = localStorage.getItem(KEY_CLOSED_GROUPS)
      return raw ? (JSON.parse(raw) as string[]) : DEFAULT_CLOSED_SECTIONS
    } catch {
      return DEFAULT_CLOSED_SECTIONS
    }
  })

  const isAdmin = session?.user.role === 'admin'
  const idBase = useId()
  const sections = visibleNav(session?.user.role, activeProject, !projectsLoading && projects.length === 0)
  const pending = usePendingApprovals(isAdmin)

  function toggleGroup(id: string) {
    setClosedGroups(prev => {
      const next = prev.includes(id) ? prev.filter(g => g !== id) : [...prev, id]
      localStorage.setItem(KEY_CLOSED_GROUPS, JSON.stringify(next))
      return next
    })
  }

  function toggleCollapsed() {
    setCollapsed(c => {
      localStorage.setItem(KEY_SIDEBAR_COLLAPSED, String(!c))
      return !c
    })
  }

  return (
    <div className={`flex h-full flex-col bg-white ${variant === 'static' ? (collapsed ? 'w-16' : 'w-64') : 'w-full'}`}>
      <div className={`flex h-14 shrink-0 items-center border-b border-gray-200 ${collapsed ? 'justify-center px-2' : 'gap-2.5 px-4'}`}>
        <img src="/logo.svg" alt="" className="h-7 w-7 shrink-0 object-contain" />
        {!collapsed && (
          <div className="min-w-0">
            <p className="font-display text-base font-semibold leading-tight tracking-tight text-gray-900">Checkgate</p>
            {session?.workspaceName && <p className="truncate text-xs leading-tight text-gray-600">{session.workspaceName}</p>}
          </div>
        )}
      </div>

      <nav aria-label="Main" className={`flex-1 overflow-y-auto py-3 ${collapsed ? 'px-3.5' : 'px-3'}`}>
        {sections.map(section => {
          const hasActive = section.items.some(i => (i.end ? pathname === i.to : pathname === i.to || pathname.startsWith(`${i.to}/`)))
          const open = collapsed || !section.label || hasActive || !closedGroups.includes(section.id)
          // Unique per sidebar instance (the static one and the mobile one can coexist).
          const listId = `${idBase}-nav-${section.id}`
          return (
            <div key={section.id} className={section.label ? (collapsed ? 'mt-2 border-t border-gray-200 pt-2' : 'mt-4') : ''}>
              {section.label && !collapsed && (
                <button
                  type="button"
                  onClick={() => toggleGroup(section.id)}
                  aria-expanded={open}
                  aria-controls={listId}
                  className="mb-1 flex w-full items-center gap-1 rounded px-2.5 py-1 text-xs font-semibold text-gray-600 hover:text-gray-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                >
                  <ChevronRight className={`h-3 w-3 shrink-0 transition-transform motion-reduce:transition-none ${open ? 'rotate-90' : ''}`} aria-hidden="true" />
                  {section.label}
                </button>
              )}
              {open && (
                <ul id={listId} className="space-y-0.5">
                  {section.items.map(item => (
                    <li key={item.to}>
                      <NavItemLink item={item} collapsed={collapsed} onNavigate={onNavigate} badge={item.to === '/approvals' ? pending : null} />
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )
        })}
      </nav>

      {variant === 'static' && (
        <div className={`border-t border-gray-200 py-2 ${collapsed ? 'flex justify-center' : 'px-3'}`}>
          <button
            type="button"
            onClick={toggleCollapsed}
            aria-label={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
            title={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
            className={`flex items-center gap-2.5 rounded-md py-1.5 text-sm text-gray-600 hover:bg-gray-100 hover:text-gray-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 ${
              collapsed ? 'h-9 w-9 justify-center' : 'w-full px-2.5'
            }`}
          >
            {collapsed ? <PanelLeftOpen className="h-4 w-4" aria-hidden="true" /> : <PanelLeftClose className="h-4 w-4" aria-hidden="true" />}
            {!collapsed && <span>Collapse</span>}
          </button>
        </div>
      )}

      <div className={`border-t border-gray-200 p-3 ${collapsed ? 'flex flex-col items-center gap-1' : ''}`}>
        <NavLink
          to="/account"
          onClick={onNavigate}
          aria-label={collapsed ? `My account (${session?.user.name ?? ''})` : undefined}
          title={collapsed ? 'My account' : undefined}
          className={({ isActive }) =>
            `flex items-center rounded-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 ${
              isActive ? 'bg-brand-50' : 'hover:bg-gray-100'
            } ${collapsed ? 'h-9 w-9 justify-center' : 'gap-2.5 px-2 py-1.5'}`
          }
        >
          <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-brand-600 text-sm font-semibold text-white" aria-hidden="true">
            {session?.user.name.charAt(0).toUpperCase() ?? '?'}
          </span>
          {!collapsed && (
            <span className="min-w-0 flex-1">
              <span className="block truncate text-sm font-medium text-gray-900">{session?.user.name}</span>
              <span className="block truncate text-xs text-gray-600">{roleLabel(session?.user.role)} · My account</span>
            </span>
          )}
        </NavLink>
        <button
          type="button"
          onClick={() => {
            onNavigate?.()
            void logout()
          }}
          aria-label={collapsed ? 'Sign out' : undefined}
          title={collapsed ? 'Sign out' : undefined}
          className={`mt-1 flex items-center rounded-md text-sm text-gray-700 hover:bg-red-50 hover:text-red-800 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 ${
            collapsed ? 'h-9 w-9 justify-center' : 'w-full gap-2.5 px-2.5 py-1.5'
          }`}
        >
          <LogOut className="h-4 w-4 shrink-0" aria-hidden="true" />
          {!collapsed && <span>Sign out</span>}
        </button>
      </div>
    </div>
  )
}
