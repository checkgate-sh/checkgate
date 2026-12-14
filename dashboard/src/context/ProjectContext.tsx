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
import type { Project } from '../types'
import { useAuth } from './AuthContext'

const KEY_ACTIVE_PROJECT = 'lg_active_project'

interface ProjectContextValue {
  projects: Project[]
  activeProject: Project | null
  setActiveProject: (p: Project) => void
  /** True until the first answer (or failure). */
  loading: boolean
  /** Why the project list could not be read, in plain words. */
  error: string | null
  reload: () => Promise<void>
}

const ProjectContext = createContext<ProjectContextValue | null>(null)

export function ProjectProvider({ children }: { children: ReactNode }) {
  const { session } = useAuth()
  const [projects, setProjects] = useState<Project[]>([])
  const [activeProject, setActiveProjectState] = useState<Project | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  // Only the latest request may write state (a slow earlier answer must not
  // replace a newer one).
  const seq = useRef(0)

  const reload = useCallback(async () => {
    if (!session) {
      setLoading(false)
      return
    }
    const mine = ++seq.current
    try {
      const res = await fetch('/api/projects', {
        credentials: 'same-origin',
        headers: { 'X-Checkgate-Request': '1' },
      })
      if (mine !== seq.current) return
      if (!res.ok) {
        setError(`The project list could not be loaded (the server answered ${res.status}).`)
        return
      }
      const data = (await res.json()) as Project[]
      if (mine !== seq.current) return
      setError(null)
      setProjects(data)
      setActiveProjectState(prev => {
        const keep = prev ? data.find(p => p.id === prev.id) : undefined
        const savedId = localStorage.getItem(KEY_ACTIVE_PROJECT)
        return keep ?? data.find(p => p.id === savedId) ?? data[0] ?? null
      })
    } catch {
      if (mine === seq.current) setError('The project list could not be loaded. Check your connection and try again.')
    } finally {
      if (mine === seq.current) setLoading(false)
    }
  }, [session])

  useEffect(() => {
    void reload()
  }, [reload])

  const setActiveProject = useCallback((p: Project) => {
    setActiveProjectState(p)
    localStorage.setItem(KEY_ACTIVE_PROJECT, p.id)
  }, [])

  const value = useMemo(
    () => ({ projects, activeProject, setActiveProject, loading, error, reload }),
    [projects, activeProject, setActiveProject, loading, error, reload],
  )
  return <ProjectContext.Provider value={value}>{children}</ProjectContext.Provider>
}

export function useProject() {
  const ctx = useContext(ProjectContext)
  if (!ctx) throw new Error('useProject must be used inside ProjectProvider')
  return ctx
}
