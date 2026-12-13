import { Link } from 'react-router-dom'
import { usePendingApprovals } from '../hooks/usePendingApprovals'
import { useIsAdmin } from '../permissions'
import { Notice } from './ui'

/**
 * Workspace administrators: what waits for them (changes that need a
 * second administrator). Uses the sidebar's shared count, so no extra
 * request; renders nothing when nothing waits.
 */
export function AdminAttention() {
  const isAdmin = useIsAdmin()
  const pending = usePendingApprovals(isAdmin)
  if (!isAdmin || !pending) return null
  return (
    <Notice
      tone="warning"
      className="mb-6"
      title={`${pending} ${pending === 1 ? 'change waits' : 'changes wait'} for a second administrator`}
      action={<Link to="/approvals" className="text-sm font-semibold underline underline-offset-2">Review in Approvals</Link>}
    >
      New administrators, emergency access, reactivations, shorter audit retention or sign-in recovery.
    </Notice>
  )
}
