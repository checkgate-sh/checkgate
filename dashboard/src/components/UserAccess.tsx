import { useCallback, useEffect, useState, type ReactNode } from 'react'
import { KeyRound, Layers, Trash2, UsersRound } from 'lucide-react'
import { groupsApi, userApi, type ApiUser, type PersonalToken, type UserAccess } from '../api'
import {
  Badge,
  Button,
  Dialog,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  Notice,
  Pagination,
  Table,
  Td,
  Th,
  pageOf,
  useConfirm,
  useToast,
  Timestamp,
} from './ui'
import { MembershipSource, PermissionSummary, scopeText, usePermissionCatalog, workspaceRoleLabel } from './accessLabels'

const PAGE = 50
/** The server's cap on effective-access rows (groups.rs ACCESS_ROWS_MAX). */
const ACCESS_ROWS_MAX = 10_000

function SubHeading({ icon: Icon, children }: { icon: typeof Layers; children: ReactNode }) {
  return (
    <h3 className="mb-2 flex items-center gap-2 text-sm font-semibold text-gray-900">
      <Icon className="h-4 w-4 text-brand-700" aria-hidden="true" />
      {children}
    </h3>
  )
}

/**
 * A person's effective access (Users → Access): their projects (own role and
 * groups), group memberships with where they come from, and their personal
 * access tokens, which an administrator can revoke.
 */
export function UserAccessModal({ user, onClose }: { readonly user: ApiUser; readonly onClose: () => void }) {
  const [access, setAccess] = useState<UserAccess | null>(null)
  const [tokens, setTokens] = useState<PersonalToken[] | null>(null)
  const [error, setError] = useState('')
  const [projectOffset, setProjectOffset] = useState(0)
  const [groupOffset, setGroupOffset] = useState(0)
  const [tokenOffset, setTokenOffset] = useState(0)
  const catalog = usePermissionCatalog()
  const confirm = useConfirm()
  const toast = useToast()

  const load = useCallback(async () => {
    setError('')
    // Independent: load both at once.
    const [a, t] = await Promise.allSettled([groupsApi.userAccess(user.id), userApi.tokens(user.id)])
    if (a.status === 'fulfilled') setAccess(a.value)
    if (t.status === 'fulfilled') setTokens(t.value)
    else setTokens([])
    if (a.status === 'rejected' || t.status === 'rejected') {
      const reason = a.status === 'rejected' ? a.reason : (t as PromiseRejectedResult).reason
      setError(reason instanceof Error ? reason.message : 'Could not load this access.')
    }
  }, [user.id])

  useEffect(() => {
    void load()
  }, [load])

  async function revoke(token: PersonalToken | null) {
    const ok = await confirm(
      token
        ? {
            title: `Revoke ${user.name}'s token "${token.name}"?`,
            message: 'Anything using it stops working at once, and so do tokens it created. This cannot be undone.',
            confirmLabel: 'Revoke token',
            tone: 'danger',
          }
        : {
            title: `Revoke all of ${user.name}'s personal access tokens?`,
            message: 'Everything using them stops working at once. This cannot be undone.',
            confirmLabel: 'Revoke all tokens',
            tone: 'danger',
          },
    )
    if (!ok) return
    try {
      await (token ? userApi.revokeToken(user.id, token.id) : userApi.revokeTokens(user.id))
      toast.success(token ? `Token "${token.name}" revoked.` : 'All tokens revoked.')
      await load()
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  async function clearExternal() {
    const ok = await confirm({
      title: `Remove ${user.name}'s group access from sign-in?`,
      message: 'They get it back only at their next sign-in, and only if the identity provider still says so.',
      confirmLabel: 'Remove group access',
      tone: 'danger',
    })
    if (!ok) return
    try {
      const r = await groupsApi.clearExternal(user.id)
      toast.success(`Removed ${r.memberships_removed} membership${r.memberships_removed === 1 ? '' : 's'}.`)
      await load()
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'That did not work.')
    }
  }

  const external = access?.groups.filter(g => g.source === 'provider' && !g.expired).length ?? 0

  return (
    <Dialog
      open
      size="xl"
      onClose={onClose}
      title={`Access of ${user.name}`}
      description={user.email}
      footer={<Button onClick={onClose}>Close</Button>}
    >
      <div className="space-y-6">
        <ErrorBanner message={error} onRetry={() => void load()} />
        {!access ? (
          !error && <Loading label="Loading access…" />
        ) : (
          <>
            <Notice tone={access.workspace_role === 'admin' ? 'warning' : 'info'} title={workspaceRoleLabel(access.workspace_role)}>
              {access.workspace_role === 'admin'
                ? 'May do everything in every project, whatever is listed below.'
                : 'Has only the project access listed below: their own project roles plus their groups.'}
            </Notice>

            <section aria-label="Projects">
              <SubHeading icon={Layers}>Projects</SubHeading>
              {access.truncated && (
                <Notice tone="warning" className="mb-3" title={`Showing the first ${ACCESS_ROWS_MAX.toLocaleString()} grants`}>
                  This person has more access than the server lists at once. Check single projects under Projects → Members.
                </Notice>
              )}
              {access.projects.length === 0 ? (
                <EmptyState
                  title="No project access"
                  description="Give them a role on a project's Members page, or add them to a group that has one."
                  className="py-6"
                />
              ) : (
                <div className="rounded-lg border border-gray-200">
                  <Table
                    caption={`Projects ${user.name} can open`}
                    head={
                      <>
                        <Th>Project</Th>
                        <Th>Own role</Th>
                        <Th>Through groups</Th>
                        <Th>May</Th>
                      </>
                    }
                  >
                    {pageOf(access.projects, projectOffset, PAGE).map(p => (
                      <tr key={p.project_id} className="align-top">
                        <Td className="font-medium text-gray-900">{p.project_name}</Td>
                        <Td>{p.direct?.role_name ?? '—'}</Td>
                        <Td>{p.groups.length === 0 ? '—' : p.groups.map(g => `${g.group_name}: ${g.role_name}`).join(', ')}</Td>
                        <Td className="min-w-[12rem]"><PermissionSummary ids={p.permissions} catalog={catalog} /></Td>
                      </tr>
                    ))}
                  </Table>
                  {access.projects.length > PAGE && (
                    <Pagination
                      offset={projectOffset}
                      pageSize={PAGE}
                      count={pageOf(access.projects, projectOffset, PAGE).length}
                      total={access.projects.length}
                      onChange={setProjectOffset}
                      noun="projects"
                    />
                  )}
                </div>
              )}
            </section>

            <section aria-label="Groups">
              <SubHeading icon={UsersRound}>Groups</SubHeading>
              {access.groups.length === 0 ? (
                <p className="text-sm text-gray-600">Not in any group.</p>
              ) : (
                <>
                  <ul className="divide-y divide-gray-100 rounded-lg border border-gray-200">
                    {pageOf(access.groups, groupOffset, PAGE).map(g => (
                      <li key={`${g.group_id}-${g.provider_id ?? 'manual'}`} className="flex flex-wrap items-center gap-2 px-4 py-2.5 text-sm">
                        <span className="min-w-0 flex-1 font-medium text-gray-900">{g.group_name}</span>
                        <MembershipSource m={g} />
                      </li>
                    ))}
                  </ul>
                  {access.groups.length > PAGE && (
                    <Pagination
                      offset={groupOffset}
                      pageSize={PAGE}
                      count={pageOf(access.groups, groupOffset, PAGE).length}
                      total={access.groups.length}
                      onChange={setGroupOffset}
                      noun="groups"
                    />
                  )}
                </>
              )}
              {external > 0 && (
                <Button variant="secondary" size="sm" className="mt-3" onClick={() => void clearExternal()}>
                  Remove group access from sign-in
                </Button>
              )}
            </section>
          </>
        )}

        <section aria-label="Personal access tokens">
          <SubHeading icon={KeyRound}>Personal access tokens</SubHeading>
          <p className="mb-2 text-sm text-gray-600">
            Tokens that act as {user.name} (they start with <code className="font-mono">pat_</code>). Service account tokens
            and SDK keys are listed elsewhere.
          </p>
          {tokens === null ? (
            <Loading label="Loading tokens…" className="py-4" />
          ) : tokens.length === 0 ? (
            <p className="text-sm text-gray-600">No personal access tokens.</p>
          ) : (
            <div className="rounded-lg border border-gray-200">
              <Table
                caption={`Personal access tokens of ${user.name}`}
                head={
                  <>
                    <Th>Name</Th>
                    <Th>Access</Th>
                    <Th>Last used</Th>
                    <Th>Expires</Th>
                    <Th srOnly>Actions</Th>
                  </>
                }
              >
                {pageOf(tokens, tokenOffset, PAGE).map(t => (
                  <tr key={t.id}>
                    <Td>
                      <span className="font-medium text-gray-900">{t.name}</span>
                      <span className="block font-mono text-xs text-gray-600">{t.prefix}</span>
                      {t.parent_token_id && <span className="block text-xs text-gray-600">Created by another of their tokens</span>}
                    </Td>
                    <Td><Badge tone={t.scope === 'read_write' ? 'warning' : 'neutral'}>{scopeText(t.scope)}</Badge></Td>
                    <Td className="whitespace-nowrap"><Timestamp value={t.last_used_at} format="date" fallback="Never" /></Td>
                    <Td className="whitespace-nowrap"><Timestamp value={t.expires_at} format="date" fallback="Never" /></Td>
                    <Td className="text-right">
                      <IconButton
                        label={`Revoke token ${t.name}`}
                        icon={<Trash2 />}
                        tone="danger"
                        onClick={() => void revoke(t)}
                      />
                    </Td>
                  </tr>
                ))}
              </Table>
              {tokens.length > PAGE && (
                <Pagination
                  offset={tokenOffset}
                  pageSize={PAGE}
                  count={pageOf(tokens, tokenOffset, PAGE).length}
                  total={tokens.length}
                  onChange={setTokenOffset}
                  noun="tokens"
                />
              )}
            </div>
          )}
          {tokens && tokens.length > 0 && (
            <Button variant="danger" size="sm" className="mt-3" onClick={() => void revoke(null)}>
              Revoke all tokens
            </Button>
          )}
          <p className="mt-2 text-xs text-gray-600">
            Revoking is permanent: reactivating the account or changing sign-in settings never brings a token back.
            Turning someone off at your identity provider does not stop their tokens at once: revoke them here or disable
            the account.
          </p>
        </section>
      </div>
    </Dialog>
  )
}
