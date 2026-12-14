import type { Project } from './types'
import { useAuth } from './context/AuthContext'
import { useProject } from './context/ProjectContext'

/** Project permission identifiers (server: `authz::Permission`). */
export const P = {
  read: 'project.read',
  auditRead: 'audit.read',
  flagWrite: 'flag.write',
  flagWriteProtected: 'flag.write_protected',
  changeApprove: 'change.approve',
  segmentWrite: 'segment.write',
  experimentWrite: 'experiment.write',
  analyticsIngest: 'analytics.ingest',
  membersManage: 'project.members.manage',
  environmentManage: 'environment.manage',
  sdkKeyManage: 'sdk_key.manage',
  projectManage: 'project.manage',
} as const

/**
 * Whether the signed-in person holds `permission` in `project`. Workspace
 * administrators hold every permission. Only decides what the dashboard
 * shows: the server checks every request.
 */
export function can(role: string | undefined, project: Project | null | undefined, permission: string): boolean {
  if (role === 'admin') return true
  return project?.permissions?.includes(permission) ?? false
}

/** Any of the project administration permissions (members, environments, keys, the project). */
export function canAdministerProject(role: string | undefined, project: Project | null | undefined): boolean {
  return [P.membersManage, P.environmentManage, P.sdkKeyManage, P.projectManage].some(p => can(role, project, p))
}

/**
 * `can(permission)` for the active project and the signed-in person. Only
 * decides what the dashboard shows: the server checks every request.
 */
export function useCan(): (permission: string) => boolean {
  const { session } = useAuth()
  const { activeProject } = useProject()
  const role = session?.user.role
  return (permission: string) => can(role, activeProject, permission)
}

/** Whether the signed-in person is a workspace administrator. */
export function useIsAdmin(): boolean {
  return useAuth().session?.user.role === 'admin'
}
