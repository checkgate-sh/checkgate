import { Bot, KeyRound, UserRound } from 'lucide-react'

/**
 * The three kinds of credentials, side by side, in plain words. Shown where
 * any of them is created so they are never confused (v0.3.0 M7).
 */
export const CREDENTIAL_KINDS = [
  {
    id: 'pat',
    icon: UserRound,
    name: 'Personal access token',
    prefix: 'pat_',
    who: 'Acts as you, with at most your own access.',
    use: 'Scripts and tools you run yourself (CLI, MCP, Terraform from your machine).',
    where: 'My account → Personal access tokens',
    to: '/account#tokens',
  },
  {
    id: 'service',
    icon: Bot,
    name: 'Service account token',
    prefix: 'cgs_',
    who: 'Acts as a service account, not a person, with only the project roles it is given.',
    use: 'CI pipelines, Terraform, the Kubernetes operator and other automation.',
    where: 'Workspace → Service accounts',
    to: '/service-accounts',
  },
  {
    id: 'sdk',
    icon: KeyRound,
    name: 'SDK key',
    prefix: 'sk_live_',
    who: 'Belongs to one environment. Reads flag values for your applications; cannot use the management API.',
    use: 'Your applications and SDKs.',
    where: 'Project → SDK keys',
    to: '/sdk-keys',
  },
] as const

export function CredentialKinds({
  highlight,
  collapsible = true,
}: {
  readonly highlight?: (typeof CREDENTIAL_KINDS)[number]['id']
  /** Shown as a closed disclosure ("About the three kinds of credentials"), so it does not push the task down. */
  readonly collapsible?: boolean
}) {
  const list = (
    <ul className="grid gap-3 md:grid-cols-3" aria-label="Kinds of credentials">
      {CREDENTIAL_KINDS.map(k => {
        const Icon = k.icon
        const on = highlight === k.id
        return (
          <li
            key={k.id}
            aria-current={on ? 'true' : undefined}
            className={`rounded-lg border p-3 text-sm ${on ? 'border-brand-300 bg-brand-50/60' : 'border-gray-200 bg-white'}`}
          >
            <p className="flex items-center gap-2 font-semibold text-gray-900">
              <Icon className="h-4 w-4 text-brand-700" aria-hidden="true" />
              {k.name}
            </p>
            <p className="mt-1 text-xs text-gray-600">
              Starts with <code className="font-mono text-gray-800">{k.prefix}</code>
            </p>
            <p className="mt-2 text-gray-700">{k.who}</p>
            <p className="mt-1 text-gray-700"><span className="font-medium">For:</span> {k.use}</p>
          </li>
        )
      })}
    </ul>
  )
  if (!collapsible) return list
  return (
    <details className="group rounded-lg border border-gray-200 bg-white">
      <summary className="cursor-pointer select-none rounded-lg px-4 py-2.5 text-sm font-medium text-gray-800 hover:bg-gray-50">
        About the three kinds of credentials
        {highlight && <span className="ml-1 font-normal text-gray-600">(this page: {CREDENTIAL_KINDS.find(k => k.id === highlight)?.name.toLowerCase()})</span>}
      </summary>
      <div className="px-4 pb-4 pt-1">{list}</div>
    </details>
  )
}
