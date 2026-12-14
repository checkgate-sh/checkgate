import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react'
import { useProject } from './ProjectContext'

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

export interface Environment {
  id: string
  name: string
  slug: string
  color: string
  is_default: boolean
  created_at: string
  require_approval: boolean
  /** Flag and segment changes need the protected-environment permission (v0.3.0). */
  protected?: boolean
}

interface EnvironmentContextValue {
  environments: Environment[]
  activeEnv: Environment | null
  /** True while the active project's environments are being read. */
  loading: boolean
  /** Why they could not be read, in plain words. */
  error: string | null
  setActiveEnv: (env: Environment) => void
  reload: () => Promise<void>
}

const KEY_ACTIVE_ENV = 'lg_active_env_id'

const EnvironmentContext = createContext<EnvironmentContextValue | null>(null)

export function EnvironmentProvider({ children }: { children: ReactNode }) {
  const { activeProject, loading: projectsLoading } = useProject()
  const [environments, setEnvironments] = useState<Environment[]>([])
  const [activeEnv, setActiveEnvState] = useState<Environment | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const seq = useRef(0)
  const projectId = activeProject?.id ?? null

  const reload = useCallback(async () => {
    const mine = ++seq.current
    if (!projectId) {
      // No project (none yet, or no access to any): nothing to load.
      setEnvironments([])
      setActiveEnvState(null)
      setLoading(projectsLoading)
      return
    }
    try {
      const res = await fetch(`/api/projects/${projectId}/environments`, {
        credentials: 'same-origin',
        headers: { 'X-Checkgate-Request': '1' },
      })
      if (mine !== seq.current) return
      if (!res.ok) {
        setError(`The environments could not be loaded (the server answered ${res.status}).`)
        return
      }
      const envs = (await res.json()) as Environment[]
      if (mine !== seq.current) return
      setError(null)
      setEnvironments(envs)
      setActiveEnvState(prev => {
        const keep = prev ? envs.find(e => e.id === prev.id) : undefined
        const savedId = localStorage.getItem(KEY_ACTIVE_ENV)
        return keep ?? envs.find(e => e.id === savedId) ?? envs.find(e => e.is_default) ?? envs[0] ?? null
      })
    } catch {
      if (mine === seq.current) setError('The environments could not be loaded. Check your connection and try again.')
    } finally {
      if (mine === seq.current) setLoading(false)
    }
  }, [projectId, projectsLoading])

  // A different project: forget the previous one's environments first.
  useEffect(() => {
    setLoading(true)
    setError(null)
    setEnvironments([])
    setActiveEnvState(null)
    void reload()
  }, [reload])

  const setActiveEnv = useCallback((env: Environment) => {
    setActiveEnvState(env)
    localStorage.setItem(KEY_ACTIVE_ENV, env.id)
  }, [])

  const value = useMemo(
    () => ({ environments, activeEnv, loading, error, setActiveEnv, reload }),
    [environments, activeEnv, loading, error, setActiveEnv, reload],
  )
  return <EnvironmentContext.Provider value={value}>{children}</EnvironmentContext.Provider>
}

export function useEnvironment() {
  const ctx = useContext(EnvironmentContext)
  if (!ctx) throw new Error('useEnvironment must be used inside EnvironmentProvider')
  return ctx
}
