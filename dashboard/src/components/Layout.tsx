import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Link, useLocation } from 'react-router-dom'
import { FolderKanban, Globe, Lock, X } from 'lucide-react'
import Sidebar from './Sidebar'
import TopBar from './TopBar'
import { useAuth } from '../context/AuthContext'
import { useProject } from '../context/ProjectContext'
import { useEnvironment } from '../context/EnvironmentContext'
import { isVisible, pageFor } from '../navigation'
import { can, P } from '../permissions'
import { EmptyState, ErrorBanner, Loading, buttonClass, focusPageHeading, useFocusTrap, useScrollLock } from './ui'

/**
 * The signed-in frame: skip link, sidebar (static on large screens, an
 * off-canvas panel below), top bar, and the page. Sets the document title
 * from the navigation, and shows a clear state instead of the page when the
 * page cannot work (no access, no project, no environment, load failure).
 */
export default function Layout({ children }: { readonly children: ReactNode }) {
  const { pathname } = useLocation()
  const [menuOpen, setMenuOpen] = useState(false)
  const page = pageFor(pathname)

  useEffect(() => {
    document.title = page.label === 'Checkgate' ? 'Checkgate' : `${page.label} · Checkgate`
  }, [page.label])

  // A new page closes the mobile menu, and (after the first page) moves focus
  // to the new page's heading so screen readers announce where they are.
  const firstPage = useRef(true)
  useEffect(() => {
    setMenuOpen(false)
    if (firstPage.current) {
      firstPage.current = false
      return
    }
    let tries = 0
    const timer = window.setInterval(() => {
      tries += 1
      if (document.querySelector('[data-page-heading]') || tries > 20) {
        window.clearInterval(timer)
        focusPageHeading()
      }
    }, 50)
    return () => window.clearInterval(timer)
  }, [pathname])

  return (
    <div className="flex h-screen overflow-hidden bg-gray-50">
      <a
        href="#main"
        className="sr-only focus:not-sr-only focus:fixed focus:left-3 focus:top-3 focus:z-[80] focus:rounded-md focus:bg-white focus:px-3 focus:py-2 focus:text-sm focus:font-medium focus:text-brand-800 focus:shadow-lg focus:ring-2 focus:ring-brand-600"
      >
        Skip to main content
      </a>

      <aside aria-label="Sidebar" className="hidden shrink-0 border-r border-gray-200 lg:flex">
        <Sidebar />
      </aside>

      <MobileNav open={menuOpen} onClose={() => setMenuOpen(false)} />

      <div className="flex min-w-0 flex-1 flex-col overflow-hidden">
        <TopBar onOpenMenu={() => setMenuOpen(true)} menuOpen={menuOpen} />
        <main id="main" tabIndex={-1} className="flex-1 overflow-y-auto focus:outline-none">
          <div className="mx-auto w-full max-w-7xl px-4 py-6 sm:px-6 lg:px-8 lg:py-8">
            <ScopeGate>{children}</ScopeGate>
          </div>
        </main>
      </div>
    </div>
  )
}

function MobileNav({ open, onClose }: { open: boolean; onClose: () => void }) {
  const ref = useRef<HTMLDivElement>(null)
  useFocusTrap(ref, open, onClose)
  useScrollLock(open)
  if (!open) return null
  return (
    <div className="fixed inset-0 z-50 lg:hidden">
      <div aria-hidden="true" className="absolute inset-0 bg-gray-900/50" onClick={onClose} />
      <div
        ref={ref}
        id="mobile-navigation"
        role="dialog"
        aria-modal="true"
        aria-label="Navigation"
        tabIndex={-1}
        className="absolute inset-y-0 left-0 flex w-72 max-w-[85vw] flex-col bg-white shadow-xl outline-none"
      >
        <button
          type="button"
          onClick={onClose}
          aria-label="Close navigation"
          data-autofocus
          className="absolute right-2 top-3 z-10 inline-flex h-8 w-8 items-center justify-center rounded-md text-gray-600 hover:bg-gray-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
        >
          <X className="h-4 w-4" aria-hidden="true" />
        </button>
        <Sidebar variant="drawer" onNavigate={onClose} />
      </div>
    </div>
  )
}

/**
 * Renders the page only when it can work. Environment pages need a project
 * and an environment, project pages a project; pages the person may not use
 * say so (the server would refuse anyway). The page is keyed by the project
 * and environment, so switching them starts it fresh: no answer for the
 * previous one can land in the new one.
 */
function ScopeGate({ children }: { readonly children: ReactNode }) {
  const { pathname } = useLocation()
  const { session } = useAuth()
  const role = session?.user.role
  const isAdmin = role === 'admin'
  const { projects, activeProject, loading: projectsLoading, error: projectsError, reload: reloadProjects } = useProject()
  const { environments, activeEnv, loading: envLoading, error: envError, reload: reloadEnvs } = useEnvironment()
  const page = pageFor(pathname)

  if (page.item && !isVisible(page.item, role, activeProject)) {
    if (projectsLoading) return <Loading />
    return (
      <EmptyState
        icon={Lock}
        title="You do not have access to this page"
        description={
          page.item.adminOnly
            ? 'Only workspace administrators can open it. Ask one if you need something changed here.'
            : 'Your role in this project does not include it. Ask a project or workspace administrator.'
        }
        action={<Link to="/" className={buttonClass('secondary')}>Go to the overview</Link>}
      />
    )
  }

  if (page.scope === 'workspace') return <>{children}</>

  if (projectsLoading) return <Loading label="Loading projects…" />
  if (projectsError) return <ErrorBanner message={projectsError} onRetry={() => void reloadProjects()} />
  if (!activeProject || projects.length === 0) {
    return (
      <EmptyState
        icon={FolderKanban}
        title={isAdmin ? 'Create your first project' : 'You are not in any project yet'}
        description={
          isAdmin
            ? 'Projects hold your flags, environments and SDK keys.'
            : 'A workspace administrator or a project administrator can add you, directly or through a group.'
        }
        action={isAdmin ? <Link to="/projects" className={buttonClass('primary')}>Create a project</Link> : undefined}
      />
    )
  }

  if (page.scope === 'project') return <div key={activeProject.id}>{children}</div>

  if (envLoading) return <Loading label="Loading environments…" />
  if (envError) return <ErrorBanner message={envError} onRetry={() => void reloadEnvs()} />
  if (!activeEnv || environments.length === 0) {
    const mayCreate = can(role, activeProject, P.environmentManage)
    return (
      <EmptyState
        icon={Globe}
        title="This project has no environments yet"
        description={mayCreate ? 'Add one (for example Development or Production) to start creating flags.' : 'Ask a project administrator to add an environment.'}
        action={mayCreate ? <Link to="/environments" className={buttonClass('primary')}>Add an environment</Link> : undefined}
      />
    )
  }
  return <div key={`${activeProject.id}:${activeEnv.id}`}>{children}</div>
}
