import { useLocation, useNavigate } from 'react-router-dom'
import { FolderKanban, Menu, Plus } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import { useProject } from '../context/ProjectContext'
import { useEnvironment } from '../context/EnvironmentContext'
import { pageFor } from '../navigation'
import { ContextSwitcher, EnvDot } from './ContextSwitcher'

/**
 * The bar above every page: the mobile menu button, where you are (section
 * and page, not a heading: the page's `<h1>` is its PageHeader) and the
 * project and environment selectors for pages whose data belongs to them.
 */
export default function TopBar({ onOpenMenu, menuOpen }: { readonly onOpenMenu: () => void; readonly menuOpen: boolean }) {
  const { pathname } = useLocation()
  const navigate = useNavigate()
  const { session } = useAuth()
  const { projects, activeProject, setActiveProject } = useProject()
  const { environments, activeEnv, setActiveEnv } = useEnvironment()
  const page = pageFor(pathname)
  const showProject = page.scope !== 'workspace' && projects.length > 0
  const showEnv = page.scope === 'environment' && environments.length > 0

  return (
    <header className="sticky top-0 z-30 border-b border-gray-200 bg-white/95 backdrop-blur supports-[backdrop-filter]:bg-white/80">
      <div className="flex min-h-14 flex-wrap items-center gap-x-3 gap-y-2 px-4 py-2 sm:px-6">
        <button
          type="button"
          onClick={onOpenMenu}
          aria-label="Open navigation"
          aria-expanded={menuOpen}
          aria-controls="mobile-navigation"
          className="-ml-1 inline-flex h-9 w-9 items-center justify-center rounded-md text-gray-700 hover:bg-gray-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600 lg:hidden"
        >
          <Menu className="h-5 w-5" aria-hidden="true" />
        </button>

        <nav aria-label="Breadcrumb" className="min-w-0 flex-1">
          <ol className="flex min-w-0 items-center gap-1.5 text-sm">
            {page.section && (
              <li className="hidden shrink-0 text-gray-600 sm:block">
                {page.section}
                <span aria-hidden="true" className="ml-1.5 text-gray-400">/</span>
              </li>
            )}
            <li aria-current="page" className="truncate font-medium text-gray-900">{page.label}</li>
          </ol>
        </nav>

        {(showProject || showEnv) && (
          <div className="flex w-full min-w-0 gap-2 sm:w-auto">
            {showProject && (
              <div className="min-w-0 flex-1 sm:w-52 sm:flex-none">
                <ContextSwitcher
                  label="Project"
                  icon={<FolderKanban />}
                  value={activeProject?.id ?? null}
                  options={projects.map(p => ({ id: p.id, label: p.name }))}
                  onChange={id => {
                    const p = projects.find(x => x.id === id)
                    if (p) setActiveProject(p)
                  }}
                  footer={
                    session?.user.role === 'admin' ? (
                      <button
                        type="button"
                        onClick={() => navigate('/projects')}
                        className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-sm font-medium text-brand-700 hover:bg-brand-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                      >
                        <Plus className="h-4 w-4" aria-hidden="true" /> Manage projects
                      </button>
                    ) : undefined
                  }
                />
              </div>
            )}
            {showEnv && (
              <div className="min-w-0 flex-1 sm:w-48 sm:flex-none">
                <ContextSwitcher
                  label="Environment"
                  value={activeEnv?.id ?? null}
                  options={environments.map(e => ({
                    id: e.id,
                    label: e.name,
                    marker: <EnvDot color={e.color} />,
                    note: [e.is_default ? 'default' : null, e.protected ? 'protected' : null].filter(Boolean).join(', ') || undefined,
                  }))}
                  onChange={id => {
                    const e = environments.find(x => x.id === id)
                    if (e) setActiveEnv(e)
                  }}
                />
              </div>
            )}
          </div>
        )}
      </div>
    </header>
  )
}
