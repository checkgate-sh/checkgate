import { ShieldCheck } from 'lucide-react'
import { PageHeader } from '../components/ui'
import { SingleSignOnSection } from './SingleSignOn'
import { SsoEnforcementSection } from './SsoAdmin'

/**
 * Access → Single sign-on (v0.3.0 M7: its own page; it used to be part of
 * Settings). Identity providers with their verification status, then
 * enforcement and emergency access.
 */
export default function SsoSettings() {
  return (
    <div className="space-y-6">
      <PageHeader
        icon={ShieldCheck}
        title="Single sign-on"
        description="Let people sign in with your identity provider (OpenID Connect), then decide whether everyone must. Test each provider with a real sign-in before requiring it."
      />
      <SingleSignOnSection />
      <SsoEnforcementSection />
    </div>
  )
}
