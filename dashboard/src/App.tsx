import { Suspense, useEffect } from 'react'
import { Routes, Route, Navigate, useParams } from 'react-router-dom'
import { useAuth } from './context/AuthContext'
import { ProjectProvider } from './context/ProjectContext'
import { EnvironmentProvider } from './context/EnvironmentContext'
import Layout from './components/Layout'
import { Loading } from './components/ui'
import { lazyPage, whenIdle } from './lazyPage'

// Every page is its own chunk (v0.3.0 M7): the first load fetches only the
// frame and the page opened, not all thirty. See lazyPage for why the page
// being opened is preloaded at startup.
const Login = lazyPage(() => import('./pages/Login'))
const Setup = lazyPage(() => import('./pages/Setup'))
const AuditLog = lazyPage(() => import('./pages/AuditLog'))
const EnterpriseAudit = lazyPage(() => import('./pages/EnterpriseAudit'))
const Playground = lazyPage(() => import('./pages/Playground'))
const Dashboard = lazyPage(() => import('./pages/Dashboard'))
const FlagList = lazyPage(() => import('./pages/FlagList'))
const Scheduled = lazyPage(() => import('./pages/Scheduled'))
const SdkHealth = lazyPage(() => import('./pages/SdkHealth'))
const Segments = lazyPage(() => import('./pages/Segments'))
const Users = lazyPage(() => import('./pages/Users'))
const Account = lazyPage(() => import('./pages/Account'))
const Settings = lazyPage(() => import('./pages/Settings'))
const SsoSettings = lazyPage(() => import('./pages/SsoSettings'))
const Approvals = lazyPage(() => import('./pages/Approvals'))
const InviteRedeem = lazyPage<object>(() => import('./pages/SsoAdmin').then(m => ({ default: m.InviteRedeem as React.ComponentType<object> })))
const Environments = lazyPage(() => import('./pages/Environments'))
const EnvironmentDiff = lazyPage(() => import('./pages/EnvironmentDiff'))
const ChangeRequests = lazyPage(() => import('./pages/ChangeRequests'))
const Impressions = lazyPage(() => import('./pages/Impressions'))
const Exposure = lazyPage(() => import('./pages/Exposure'))
const Experiments = lazyPage(() => import('./pages/Experiments'))
const Projects = lazyPage(() => import('./pages/Projects'))
const ProjectSettings = lazyPage<{ readonly section?: 'members' | 'keys' | 'settings' }>(() => import('./pages/ProjectSettings'))
const Roles = lazyPage(() => import('./pages/Roles'))
const Groups = lazyPage(() => import('./pages/Groups'))
const ServiceAccounts = lazyPage(() => import('./pages/ServiceAccounts'))
const Webhooks = lazyPage(() => import('./pages/Webhooks'))
const Integrations = lazyPage(() => import('./pages/Integrations'))

/** The page each path opens, to start loading its code at startup. */
const PAGE_FOR_PATH: [prefix: string, page: { preload(): Promise<void> }][] = [
  ['/login', Login], ['/setup', Setup], ['/sso-invite', InviteRedeem],
  ['/flags', FlagList], ['/segments', Segments], ['/change-requests', ChangeRequests], ['/schedule', Scheduled],
  ['/impressions', Impressions], ['/exposure', Exposure], ['/experiments', Experiments], ['/audit-log', EnterpriseAudit],
  ['/audit', AuditLog], ['/playground', Playground], ['/sdk-health', SdkHealth], ['/webhooks', Webhooks],
  ['/integrations', Integrations], ['/environments/diff', EnvironmentDiff], ['/environments', Environments],
  ['/projects/', ProjectSettings], ['/projects', Projects], ['/members', ProjectSettings], ['/sdk-keys', ProjectSettings],
  ['/project-settings', ProjectSettings], ['/users', Users], ['/roles', Roles], ['/groups', Groups],
  ['/service-accounts', ServiceAccounts], ['/approvals', Approvals], ['/settings/sso', SsoSettings], ['/sso', SsoSettings],
  ['/settings', Settings], ['/account', Account],
]
const ALL_PAGES = [...new Set(PAGE_FOR_PATH.map(([, page]) => page)), Dashboard]

function pageForPath(path: string) {
  if (path === '/') return Dashboard
  return PAGE_FOR_PATH.find(([prefix]) => path === prefix || path.startsWith(prefix.endsWith('/') ? prefix : `${prefix}/`))?.[1]
}

// Start loading the opened page's code now, in parallel with the session,
// project and environment requests (not after them).
if (typeof window !== 'undefined') void pageForPath(window.location.pathname)?.preload().catch(() => undefined)

/**
 * Once someone is signed in and the first page is up, fetch the other pages'
 * code when the browser is idle. Not before sign-in (a visitor of the sign-in
 * page may never use them), and not on a data-saving or 2G connection (M8).
 */
function usePreloadPagesWhenIdle(signedIn: boolean) {
  useEffect(() => {
    if (!signedIn || slowOrMetered()) return
    whenIdle(() => {
      for (const page of ALL_PAGES) void page.preload().catch(() => undefined)
    }, 2000)
  }, [signedIn])
}

function slowOrMetered(): boolean {
  const c = (navigator as Navigator & { connection?: { saveData?: boolean; effectiveType?: string } }).connection
  return Boolean(c?.saveData) || c?.effectiveType === '2g' || c?.effectiveType === 'slow-2g'
}

/**
 * Flag create/edit moved from standalone pages into a slide-over on the list.
 * These keep the old URLs working — bookmarks and links land on the list with
 * the panel already open on the right flag.
 */
function RedirectToFlagPanel({ mode }: { readonly mode: 'new' | 'edit' }) {
  const { key } = useParams<{ key?: string }>()
  if (mode === 'new') return <Navigate to="/flags?new=1" replace />
  if (!key) return <Navigate to="/flags" replace />
  return <Navigate to={`/flags?edit=${encodeURIComponent(key)}`} replace />
}

function RequireAuth({ children }: { readonly children: React.ReactNode }) {
  const { session, sessionLoading, isSetupComplete, setupLoading } = useAuth()
  // Must not act on isSetupComplete until the authoritative check resolves —
  // its pre-check value is only a localStorage guess, and routing to /setup
  // on a wrong guess is a one-way trip (nothing there re-checks and bounces
  // back once the real value arrives).
  if (setupLoading) return null
  if (!isSetupComplete) return <Navigate to="/setup" replace />
  if (sessionLoading) return null
  if (!session) return <Navigate to="/login" replace />
  return <>{children}</>
}

function PublicOnly({ children }: { readonly children: React.ReactNode }) {
  const { session, sessionLoading, isSetupComplete, setupLoading } = useAuth()
  if (setupLoading) return null
  if (!isSetupComplete) return <Navigate to="/setup" replace />
  if (sessionLoading) return null
  if (session) return <Navigate to="/" replace />
  return <>{children}</>
}

function SetupOnly({ children }: { readonly children: React.ReactNode }) {
  const { isSetupComplete, setupLoading } = useAuth()
  if (setupLoading) return null
  if (isSetupComplete) return <Navigate to="/login" replace />
  return <>{children}</>
}

export default function App() {
  const { session } = useAuth()
  usePreloadPagesWhenIdle(Boolean(session))
  return (
    <Routes>
      {/* Auth routes (no sidebar) */}
      <Route
        path="/setup"
        element={
          <SetupOnly>
            <Suspense fallback={<Loading />}>
              <Setup />
            </Suspense>
          </SetupOnly>
        }
      />
      <Route
        path="/login"
        element={
          <PublicOnly>
            <Suspense fallback={<Loading />}>
              <Login />
            </Suspense>
          </PublicOnly>
        }
      />

      {/* A single-use single sign-on invite (the code is in the fragment). */}
      <Route
        path="/sso-invite"
        element={
          <Suspense fallback={<Loading />}>
            <InviteRedeem />
          </Suspense>
        }
      />

      {/* Protected app routes */}
      <Route
        path="/*"
        element={
          <RequireAuth>
            <ProjectProvider>
              <EnvironmentProvider>
                <Layout>
                  <Suspense fallback={<Loading />}>
                  <Routes>
                    <Route path="/" element={<Dashboard />} />
                    <Route path="/flags" element={<FlagList />} />
                    <Route path="/flags/new" element={<RedirectToFlagPanel mode="new" />} />
                    <Route path="/flags/:key/edit" element={<RedirectToFlagPanel mode="edit" />} />
                    <Route path="/segments" element={<Segments />} />
                    <Route path="/change-requests" element={<ChangeRequests />} />
                    <Route path="/schedule" element={<Scheduled />} />
                    <Route path="/impressions" element={<Impressions />} />
                    <Route path="/exposure" element={<Exposure />} />
                    <Route path="/experiments" element={<Experiments />} />
                    <Route path="/audit" element={<AuditLog />} />
                    <Route path="/audit-log" element={<EnterpriseAudit />} />
                    <Route path="/playground" element={<Playground />} />
                    <Route path="/sdk-health" element={<SdkHealth />} />
                    <Route path="/webhooks" element={<Webhooks />} />
                    <Route path="/integrations" element={<Integrations />} />
                    <Route path="/environments" element={<Environments />} />
                    <Route path="/environments/diff" element={<EnvironmentDiff />} />
                    <Route path="/projects" element={<Projects />} />
                    <Route path="/projects/:projectId" element={<ProjectSettings />} />
                    <Route path="/members" element={<ProjectSettings section="members" />} />
                    <Route path="/sdk-keys" element={<ProjectSettings section="keys" />} />
                    <Route path="/project-settings" element={<ProjectSettings section="settings" />} />
                    <Route path="/users" element={<Users />} />
                    <Route path="/roles" element={<Roles />} />
                    <Route path="/groups" element={<Groups />} />
                    <Route path="/service-accounts" element={<ServiceAccounts />} />
                    <Route path="/approvals" element={<Approvals />} />
                    <Route path="/sso" element={<SsoSettings />} />
                    {/* Single sign-on flows return here (re-authentication, test sign-in). */}
                    <Route path="/settings/sso" element={<SsoSettings />} />
                    <Route path="/settings" element={<Settings />} />
                    <Route path="/account" element={<Account />} />
                    <Route path="*" element={<Navigate to="/" replace />} />
                  </Routes>
                  </Suspense>
                </Layout>
              </EnvironmentProvider>
            </ProjectProvider>
          </RequireAuth>
        }
      />
    </Routes>
  )
}
