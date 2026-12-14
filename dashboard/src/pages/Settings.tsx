import { Link } from 'react-router-dom'
import { Building2, ChevronRight, Code2, KeyRound, Link2, ShieldCheck } from 'lucide-react'
import { useAuth } from '../context/AuthContext'
import {
  CopyButton,
  CredentialKinds,
  DescriptionList,
  PageHeader,
  SectionCard,
  codeClass,
} from '../components/ui'

// Compatibility for pages that still import these from here (v0.3.0 M7):
// personal access tokens moved to My account, the section card to the kit.
export { PersonalAccessTokensSection, scopeLabel } from '../components/PersonalAccessTokens'
export { SectionCard } from '../components/ui'

// ---------------------------------------------------------------------------
// Code snippet block
// ---------------------------------------------------------------------------

function CodeBlock({ code, label }: { code: string; label: string }) {
  return (
    <div className="relative">
      <pre className="overflow-x-auto rounded-lg bg-gray-950 p-4 pr-24 font-mono text-xs leading-relaxed text-gray-100">
        {code}
      </pre>
      <div className="absolute right-2.5 top-2.5">
        <CopyButton text={code} label={`Copy the ${label} snippet`} />
      </div>
    </div>
  )
}

/** A link to another page, as one row of a list. */
function LinkRow({ to, title, description }: { to: string; title: string; description: string }) {
  return (
    <li>
      <Link
        to={to}
        className="flex items-center justify-between gap-4 rounded-lg px-3 py-3 hover:bg-gray-50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
      >
        <span className="min-w-0">
          <span className="block text-sm font-medium text-brand-700">{title}</span>
          <span className="block text-sm text-gray-600">{description}</span>
        </span>
        <ChevronRight className="h-4 w-4 shrink-0 text-gray-500" aria-hidden="true" />
      </Link>
    </li>
  )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

/** Workspace settings (administrators): the workspace, credentials, and where the rest lives. */
export default function Settings() {
  const { session } = useAuth()
  const apiOrigin = import.meta.env.VITE_API_URL || window.location.origin

  const jsSnippet = `// npm install @checkgate/web
import { createClient } from '@checkgate/web'

const client = createClient({
  sdkKey: 'sk_live_…',
  serverUrl: '${apiOrigin}',
})

await client.connect()

const darkMode = client.getBool('dark_mode', false)
console.log('dark_mode →', darkMode)`

  const nodeSnippet = `// npm install @checkgate/node
import Checkgate from '@checkgate/node'

const client = new Checkgate({
  sdkKey: process.env.CHECKGATE_SDK_KEY,
  serverUrl: '${apiOrigin}',
})

await client.connect()

const enabled = client.getBool('feature_x', false, { userId: req.user.id })`

  return (
    <div>
      <PageHeader
        title="Workspace settings"
        description="Your workspace, the kinds of credentials, and where to manage sign-in and approvals."
      />

      <div className="grid grid-cols-1 items-start gap-6 lg:grid-cols-3">
        <div className="space-y-6 lg:col-span-2">
          <SectionCard icon={Building2} title="Workspace">
            <DescriptionList
              items={[
                { term: 'Name', detail: session?.workspaceName || '—' },
                { term: 'Server address', detail: <code className={codeClass}>{apiOrigin}</code> },
                {
                  term: 'Dashboard sessions',
                  detail: 'Your sign-in is kept in a secure browser cookie that page scripts cannot read. How long a session lasts is set by the server operator.',
                },
              ]}
            />
          </SectionCard>

          <SectionCard
            icon={KeyRound}
            title="Credentials"
            description="Three kinds of credentials reach Checkgate. Use the one that matches who, or what, is acting."
          >
            <CredentialKinds collapsible={false} />
            <ul className="mt-4 divide-y divide-gray-100 rounded-lg border border-gray-200">
              <LinkRow to="/account#tokens" title="My account: personal access tokens" description="Create and revoke your own tokens." />
              <LinkRow to="/service-accounts" title="Service accounts" description="Identities and tokens for CI and other automation." />
              <LinkRow to="/sdk-keys" title="SDK keys" description="Keys for your applications, per environment of the active project." />
            </ul>
          </SectionCard>

          <SectionCard
            icon={Code2}
            title="SDK quick start"
            description="Connect an application to this Checkgate server."
          >
            <div className="space-y-4">
              <div>
                <p className="mb-2 text-sm font-medium text-gray-800">Browser or Node (ES modules)</p>
                <CodeBlock code={jsSnippet} label="browser" />
              </div>
              <div>
                <p className="mb-2 text-sm font-medium text-gray-800">Node.js (server-side evaluation)</p>
                <CodeBlock code={nodeSnippet} label="Node.js" />
              </div>
              <p className="text-sm text-gray-600">
                Replace <code className={codeClass}>sk_live_…</code> with a key from{' '}
                <Link to="/sdk-keys" className="font-medium text-brand-700 underline underline-offset-2 hover:no-underline">SDK keys</Link>{' '}
                (or the key shown during setup).
              </p>
            </div>
          </SectionCard>
        </div>

        <div className="space-y-6">
          <SectionCard icon={ShieldCheck} title="Sign-in and oversight">
            <ul className="-mx-3 -my-2">
              <LinkRow to="/sso" title="Single sign-on" description="Identity providers and whether sign-in requires them." />
              <LinkRow to="/approvals" title="Approvals" description="Administrator grants, sign-in recovery and retention requests." />
              <LinkRow to="/audit-log" title="Audit log" description="Who changed what, across the workspace." />
            </ul>
          </SectionCard>

          <SectionCard icon={Link2} title="Your account">
            <p className="text-sm text-gray-700">
              Your password, linked identities, sessions and personal access tokens are on{' '}
              <Link to="/account" className="font-medium text-brand-700 underline underline-offset-2 hover:no-underline">My account</Link>.
            </p>
          </SectionCard>
        </div>
      </div>
    </div>
  )
}
