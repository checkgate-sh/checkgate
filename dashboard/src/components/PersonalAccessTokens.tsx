import { TOKEN_SCOPES, scopeText } from './accessLabels'
import { useCallback, useEffect, useState } from 'react'
import { KeyRound, Plus, Trash2 } from 'lucide-react'
import { tokensApi, type NewTokenResponse, type TokenInfo, type TokenScope } from '../api'
import {
  Button,
  CredentialKinds,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  SecretReveal,
  SectionCard,
  Table,
  Td,
  Th,
  codeClass,
  inputClass,
  selectClass,
  useConfirm,
  useToast,
  Timestamp,
} from './ui'

/** Plain words for a token scope (never the raw id). */
export function scopeLabel(scope: TokenScope): string {
  return scopeText(scope)
}

function messageOf(err: unknown): string {
  return err instanceof Error && err.message ? err.message : 'That did not work.'
}

/**
 * The signed-in person's personal access tokens (create, list, revoke). Shown
 * on My account only (v0.3.0 M7). Renders a section with `id` (default
 * `tokens`) so `/account#tokens` lands on it.
 */
export function PersonalAccessTokensSection({ id = 'tokens' }: { readonly id?: string } = {}) {
  const confirm = useConfirm()
  const toast = useToast()
  const [tokens, setTokens] = useState<TokenInfo[] | null>(null)
  const [loadError, setLoadError] = useState('')
  const [showCreateForm, setShowCreateForm] = useState(false)
  const [newName, setNewName] = useState('')
  const [newScope, setNewScope] = useState<TokenScope>('read_only')
  const [newExpiresInDays, setNewExpiresInDays] = useState<number | null>(90)
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState('')
  const [revealedToken, setRevealedToken] = useState<NewTokenResponse | null>(null)
  const [revokingId, setRevokingId] = useState<number | null>(null)

  const load = useCallback(async () => {
    setLoadError('')
    try {
      setTokens(await tokensApi.list())
    } catch (err) {
      setLoadError(`Your personal access tokens could not be loaded. ${messageOf(err)}`)
    }
  }, [])

  useEffect(() => { void load() }, [load])

  async function handleCreate(e: React.FormEvent) {
    e.preventDefault()
    if (!newName.trim()) return
    setCreating(true)
    setCreateError('')
    try {
      const created = await tokensApi.create(newName.trim(), newScope, newExpiresInDays)
      setRevealedToken(created)
      setNewName('')
      setShowCreateForm(false)
      await load()
    } catch (err) {
      setCreateError(`The token was not created. ${messageOf(err)}`)
    } finally {
      setCreating(false)
    }
  }

  function closeCreate() {
    setShowCreateForm(false)
    setNewName('')
    setCreateError('')
  }

  async function handleRevoke(t: TokenInfo) {
    const ok = await confirm({
      title: `Revoke token "${t.name}"?`,
      message: 'Anything using it stops working immediately. This cannot be undone.',
      confirmLabel: 'Revoke token',
      tone: 'danger',
    })
    if (!ok) return
    setRevokingId(t.id)
    try {
      await tokensApi.revoke(t.id)
      toast.success(`Token "${t.name}" revoked.`)
      await load()
    } catch (err) {
      toast.error(`The token was not revoked. ${messageOf(err)}`)
    } finally {
      setRevokingId(null)
    }
  }

  return (
    <SectionCard
      id={id}
      icon={KeyRound}
      title="Personal access tokens"
      description="Tokens for scripts and tools you run yourself. A token acts as you, with at most your own access, and can be revoked at any time."
      bodyClassName=""
      actions={
        <Button variant="primary" size="sm" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setShowCreateForm(true)}>
          New token
        </Button>
      }
    >
      <div className="space-y-4 p-5">
        <CredentialKinds highlight="pat" />
        {revealedToken && (
          <SecretReveal
            hashedOnServer
            title={`Token "${revealedToken.name}" created`}
            value={revealedToken.token}
            kind="token"
            onDismiss={() => setRevealedToken(null)}
          />
        )}
      </div>

      <Dialog
        open={showCreateForm}
        onClose={closeCreate}
        dismissible={!creating}
        title="New personal access token"
        description="The token acts as you, with at most your own access. It is shown once."
        footer={
          <>
            <Button onClick={closeCreate} disabled={creating}>Cancel</Button>
            <Button type="submit" form="new-token-form" variant="primary" loading={creating} disabled={!newName.trim()}>Create token</Button>
          </>
        }
      >
        <form id="new-token-form" onSubmit={e => void handleCreate(e)} className="space-y-4">
          {createError && <ErrorBanner message={createError} />}
          <Field label="Token name" hint="For example: Terraform on my laptop">
            {props => (
              <input
                {...props}
                data-autofocus
                type="text"
                value={newName}
                onChange={e => setNewName(e.target.value)}
                className={inputClass}
              />
            )}
          </Field>
          <div className="grid gap-4 sm:grid-cols-2">
            <Field
              label="Access"
              hint={
                newScope === 'propose'
                  ? 'For AI agents: can read, and propose flag changes that someone else must approve. It can never apply, approve or reject them.'
                  : undefined
              }
            >
              {props => (
                <select {...props} value={newScope} onChange={e => setNewScope(e.target.value as TokenScope)} className={selectClass}>
                  {TOKEN_SCOPES.map(o => <option key={o.value} value={o.value}>{o.label}</option>)}
                </select>
              )}
            </Field>
            <Field label="Expires">
              {props => (
                <select
                  {...props}
                  value={newExpiresInDays ?? ''}
                  onChange={e => setNewExpiresInDays(e.target.value === '' ? null : Number(e.target.value))}
                  className={selectClass}
                >
                  <option value="30">In 30 days</option>
                  <option value="90">In 90 days</option>
                  <option value="365">In 1 year</option>
                  <option value="">Never</option>
                </select>
              )}
            </Field>
          </div>
        </form>
      </Dialog>

      {loadError ? (
        <ErrorBanner className="m-5" message={loadError} onRetry={() => void load()} />
      ) : tokens === null ? (
        <Loading label="Loading tokens…" />
      ) : tokens.length === 0 ? (
        <EmptyState
          icon={KeyRound}
          title="No personal access tokens yet"
          description="Create one for the Checkgate CLI, the MCP server or Terraform when you run them yourself. For CI and other automation, use a service account instead."
        />
      ) : (
        <Table
          caption="Your personal access tokens"
          head={
            <>
              <Th>Name</Th>
              <Th>Starts with</Th>
              <Th>Access</Th>
              <Th>Expires</Th>
              <Th>Last used</Th>
              <Th srOnly>Actions</Th>
            </>
          }
        >
          {tokens.map(t => (
            <tr key={t.id}>
              <Td className="font-medium text-gray-900">{t.name}</Td>
              <Td><code className={codeClass}>{t.prefix}</code></Td>
              <Td>{scopeLabel(t.scope)}</Td>
              <Td className="whitespace-nowrap"><Timestamp value={t.expires_at} format="date" fallback="Never" /></Td>
              <Td className="whitespace-nowrap text-gray-600"><Timestamp value={t.last_used_at} format="relative" fallback="Never used" /></Td>
              <Td className="text-right">
                <IconButton
                  label={`Revoke token ${t.name}`}
                  icon={<Trash2 />}
                  tone="danger"
                  onClick={() => void handleRevoke(t)}
                  disabled={revokingId === t.id}
                />
              </Td>
            </tr>
          ))}
        </Table>
      )}
    </SectionCard>
  )
}
