import type {
  AuditEntry,
  ConnectedClient,
  EnvironmentHealth,
  EventKeyInfo,
  Experiment,
  ExperimentResults,
  ExperimentStatus,
  ExposureResponse,
  Flag,
  FlagPatch,
  ImpressionListResponse,
  ImpressionStats,
  Integration,
  IntegrationDelivery,
  IntegrationKind,
  IntegrationTestResult,
  PlaygroundEvaluation,
  ScheduledChange,
  Segment,
  SegmentPatch,
  Webhook,
  WebhookDelivery,
  WebhookPatch,
} from './types'

export interface ApiUser {
  id: number
  email: string
  name: string
  role: string
  created_at: string
  /** When the account was disabled; null while it is active. */
  disabled_at?: string | null
  /** Live dashboard sessions. */
  active_sessions?: number
  /** May sign in with a password while single sign-on is required. */
  emergency_access?: boolean
  /** Identities linked at enabled providers. */
  sso_identities?: number
}

/** A live dashboard session. Never carries the secret in the cookie. */
export interface SessionInfo {
  id: number
  auth_method: 'password' | 'setup' | 'legacy' | 'oidc' | 'break_glass'
  created_at: string
  last_seen_at: string
  expires_at: string
  idle_expires_at: string | null
  client_ip: string | null
  user_agent: string | null
  /** The session of the browser making the request. */
  current: boolean
}

/** An error the server explained: its message, and a stable code when it sent one. */
export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly code?: string,
    readonly blockers?: string[],
  ) {
    super(message)
    this.name = 'ApiError'
  }
}

/** The stable code of an error from the server, if any. */
export function errorCode(err: unknown): string | undefined {
  return err instanceof ApiError ? err.code : undefined
}

function baseUrl(): string {
  return import.meta.env.VITE_API_URL ?? ''
}

async function requestRaw<T>(path: string, init?: RequestInit): Promise<{ status: number; body: T }> {
  const res = await fetch(`${baseUrl()}${path}`, {
    ...init,
    // `same-origin` ensures the HttpOnly session cookie is sent automatically.
    // Never `include` (would send cookies cross-origin) or `omit` (would break auth).
    credentials: 'same-origin',
    headers: {
      'Content-Type': 'application/json',
      // CSRF defence-in-depth header. Cross-origin requests cannot include this
      // header because CORS only allows Authorization and Content-Type — so the
      // server's CSRF middleware effectively blocks cross-origin mutations.
      'X-Checkgate-Request': 'true',
      ...init?.headers,
    },
  })
  if (!res.ok) {
    const text = await res.text().catch(() => '')
    try {
      const json = JSON.parse(text) as { error?: string; code?: string; blockers?: string[] }
      if (json.error) throw new ApiError(json.error, res.status, json.code, json.blockers)
    } catch (e) {
      if (e instanceof SyntaxError === false) throw e
    }
    throw new Error(text || res.statusText || `Error ${res.status}`)
  }
  if (res.status === 204) return { status: res.status, body: undefined as T }
  return { status: res.status, body: await res.json() as T }
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  return (await requestRaw<T>(path, init)).body
}

/** One page of a listing (v0.3.0 M7). `total` is null when the server did not report it. */
export interface Paged<T> {
  items: T[]
  total: number | null
  /** The server stopped at its cap (`X-Checkgate-Truncated`). */
  truncated: boolean
}

/** Paging parameters for administration listings. */
export interface PageQuery {
  q?: string
  limit: number
  offset: number
}

/** GET returning an array plus the paging headers. */
async function requestPage<T>(path: string): Promise<Paged<T>> {
  const res = await fetch(`${baseUrl()}${path}`, {
    credentials: 'same-origin',
    headers: { 'X-Checkgate-Request': 'true' },
  })
  if (!res.ok) {
    const text = await res.text().catch(() => '')
    let json: { error?: string; code?: string } | null = null
    try {
      json = JSON.parse(text) as { error?: string; code?: string }
    } catch {
      json = null
    }
    if (json?.error) throw new ApiError(json.error, res.status, json.code)
    throw new ApiError(text || res.statusText || `Error ${res.status}`, res.status)
  }
  const total = res.headers.get('x-total-count')
  const parsed = total == null ? NaN : Number(total)
  return {
    items: (await res.json()) as T[],
    total: Number.isFinite(parsed) ? parsed : null,
    truncated: res.headers.get('x-checkgate-truncated') === 'true',
  }
}

function pageParams(p: PageQuery, prefix = ''): string {
  const qs = new URLSearchParams()
  if (p.q?.trim()) qs.set(`${prefix}q`, p.q.trim())
  qs.set(`${prefix}limit`, String(p.limit))
  qs.set(`${prefix}offset`, String(p.offset))
  return qs.toString()
}

/** Flags per list request — the server's maximum page size. */
const FLAG_PAGE_SIZE = 500
/** The server clamps deeper offsets, so paging past this would repeat a page. */
const MAX_FLAG_OFFSET = 1_000_000

export const api = {
  /**
   * Every flag in the environment. The server pages this list (200 flags per
   * page by default), so fetch until a short page — one request would silently
   * drop the rest from search, comparison, and dependency pickers.
   */
  async listFlags(
    envId: string,
    opts: { includeArchived?: boolean; tag?: string } = {},
  ): Promise<Flag[]> {
    const flags: Flag[] = []
    for (let offset = 0; offset <= MAX_FLAG_OFFSET; offset += FLAG_PAGE_SIZE) {
      const params = new URLSearchParams({ limit: String(FLAG_PAGE_SIZE), offset: String(offset) })
      if (opts.includeArchived) params.set('include_archived', 'true')
      if (opts.tag) params.set('tag', opts.tag)
      const page = await request<Flag[]>(`/api/environments/${envId}/flags?${params}`)
      flags.push(...page)
      if (page.length < FLAG_PAGE_SIZE) break
    }
    return flags
  },

  getFlag(envId: string, key: string): Promise<Flag> {
    return request(`/api/environments/${envId}/flags/${encodeURIComponent(key)}`)
  },

  /**
   * Evaluates a flag for a hypothetical user on the server, with the SDK
   * engine and the configuration revision SDKs are served. Changes nothing
   * and stores nothing.
   */
  evaluateFlag(
    envId: string,
    key: string,
    targetingKey: string,
    attributes: Record<string, string | number | boolean>,
  ): Promise<PlaygroundEvaluation> {
    return request(`/api/environments/${envId}/flags/${encodeURIComponent(key)}/evaluate`, {
      method: 'POST',
      body: JSON.stringify({ targeting_key: targetingKey, attributes }),
    })
  },

  // Returns { applied: true, flag } when the flag was created, or
  // { applied: false, changeRequest } when the environment requires approval
  // and the creation was queued instead (202 Accepted) — anything but a
  // disabled flag serving the built-in `false` is, there.
  async createFlag(
    envId: string,
    flag: Flag,
  ): Promise<{ applied: true; flag: Flag } | { applied: false; changeRequest: ChangeRequest }> {
    const { status, body } = await requestRaw<Flag | ChangeRequest>(
      `/api/environments/${envId}/flags`,
      { method: 'POST', body: JSON.stringify(flag) },
    )
    return status === 202
      ? { applied: false, changeRequest: body as ChangeRequest }
      : { applied: true, flag: body as Flag }
  },

  // Returns { applied: true, flag } when the patch took effect immediately,
  // or { applied: false, changeRequest } when the environment requires
  // approval and the patch was queued instead (202 Accepted).
  async patchFlag(
    envId: string,
    key: string,
    patch: FlagPatch,
  ): Promise<{ applied: true; flag: Flag } | { applied: false; changeRequest: ChangeRequest }> {
    const { status, body } = await requestRaw<Flag | ChangeRequest>(
      `/api/environments/${envId}/flags/${encodeURIComponent(key)}`,
      { method: 'PATCH', body: JSON.stringify(patch) },
    )
    return status === 202
      ? { applied: false, changeRequest: body as ChangeRequest }
      : { applied: true, flag: body as Flag }
  },

  deleteFlag(envId: string, key: string): Promise<void> {
    return request(`/api/environments/${envId}/flags/${encodeURIComponent(key)}`, {
      method: 'DELETE',
    })
  },

  promoteFlag(envId: string, key: string, targetEnvId: string): Promise<Flag> {
    return request(`/api/environments/${envId}/flags/${encodeURIComponent(key)}/promote`, {
      method: 'POST',
      body: JSON.stringify({ target_env_id: targetEnvId }),
    })
  },

  archiveFlag(envId: string, key: string): Promise<Flag> {
    return request(`/api/environments/${envId}/flags/${encodeURIComponent(key)}/archive`, {
      method: 'POST',
    })
  },

  unarchiveFlag(envId: string, key: string): Promise<Flag> {
    return request(`/api/environments/${envId}/flags/${encodeURIComponent(key)}/unarchive`, {
      method: 'POST',
    })
  },

  listImpressions(
    envId: string,
    opts: {
      flagKey?: string
      userId?: string
      value?: string
      sinceId?: number
      limit?: number
      offset?: number
    } = {},
  ): Promise<ImpressionListResponse> {
    const params = new URLSearchParams()
    if (opts.flagKey) params.set('flag_key', opts.flagKey)
    if (opts.userId) params.set('user_id', opts.userId)
    if (opts.value) params.set('value', opts.value)
    if (opts.sinceId != null) params.set('since_id', String(opts.sinceId))
    if (opts.limit != null) params.set('limit', String(opts.limit))
    if (opts.offset != null) params.set('offset', String(opts.offset))
    const qs = params.toString()
    return request(`/api/environments/${envId}/impressions${qs ? `?${qs}` : ''}`)
  },

  impressionStats(envId: string): Promise<ImpressionStats[]> {
    return request(`/api/environments/${envId}/impressions/stats`)
  },

  exposure(envId: string, flagKey: string, days?: number): Promise<ExposureResponse> {
    const params = new URLSearchParams({ flag_key: flagKey })
    if (days != null) params.set('days', String(days))
    return request(`/api/environments/${envId}/impressions/exposure?${params.toString()}`)
  },
}

export const eventsApi = {
  keys(envId: string): Promise<EventKeyInfo[]> {
    return request(`/api/environments/${envId}/events/keys`)
  },
}

export const experimentsApi = {
  list(envId: string): Promise<Experiment[]> {
    return request(`/api/environments/${envId}/experiments`)
  },

  get(envId: string, key: string): Promise<Experiment> {
    return request(`/api/environments/${envId}/experiments/${encodeURIComponent(key)}`)
  },

  create(
    envId: string,
    data: {
      key: string
      name: string
      description?: string
      flag_key: string
      goal_event_key: string
      control_variant?: string | null
    },
  ): Promise<Experiment> {
    return request(`/api/environments/${envId}/experiments`, {
      method: 'POST',
      body: JSON.stringify(data),
    })
  },

  patch(
    envId: string,
    key: string,
    patch: {
      name?: string
      description?: string
      goal_event_key?: string
      control_variant?: string | null
      status?: ExperimentStatus
    },
  ): Promise<Experiment> {
    return request(`/api/environments/${envId}/experiments/${encodeURIComponent(key)}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    })
  },

  delete(envId: string, key: string): Promise<void> {
    return request(`/api/environments/${envId}/experiments/${encodeURIComponent(key)}`, {
      method: 'DELETE',
    })
  },

  results(envId: string, key: string): Promise<ExperimentResults> {
    return request(`/api/environments/${envId}/experiments/${encodeURIComponent(key)}/results`)
  },
}

export const auditApi = {
  list(
    envId: string,
    opts: { flagKey?: string; limit?: number; offset?: number } = {},
  ): Promise<AuditEntry[]> {
    const params = new URLSearchParams()
    if (opts.flagKey) params.set('flag_key', opts.flagKey)
    if (opts.limit != null) params.set('limit', String(opts.limit))
    if (opts.offset != null) params.set('offset', String(opts.offset))
    const qs = params.toString()
    return request(`/api/environments/${envId}/audit${qs ? `?${qs}` : ''}`)
  },
}

export const segmentsApi = {
  list(envId: string): Promise<Segment[]> {
    return request(`/api/environments/${envId}/segments`)
  },

  get(envId: string, key: string): Promise<Segment> {
    return request(`/api/environments/${envId}/segments/${encodeURIComponent(key)}`)
  },

  create(
    envId: string,
    data: { name: string; key: string; description?: string; rules?: Segment['rules'] },
  ): Promise<Segment> {
    return request(`/api/environments/${envId}/segments`, {
      method: 'POST',
      body: JSON.stringify(data),
    })
  },

  patch(envId: string, key: string, patch: SegmentPatch): Promise<Segment> {
    return request(`/api/environments/${envId}/segments/${encodeURIComponent(key)}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    })
  },

  delete(envId: string, key: string): Promise<void> {
    return request(`/api/environments/${envId}/segments/${encodeURIComponent(key)}`, {
      method: 'DELETE',
    })
  },
}

export const webhooksApi = {
  list(envId: string): Promise<Webhook[]> {
    return request(`/api/environments/${envId}/webhooks`)
  },

  create(
    envId: string,
    data: { name: string; url: string; secret?: string; enabled?: boolean },
  ): Promise<Webhook> {
    return request(`/api/environments/${envId}/webhooks`, {
      method: 'POST',
      body: JSON.stringify(data),
    })
  },

  patch(envId: string, id: string, patch: WebhookPatch): Promise<Webhook> {
    return request(`/api/environments/${envId}/webhooks/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    })
  },

  delete(envId: string, id: string): Promise<void> {
    return request(`/api/environments/${envId}/webhooks/${id}`, { method: 'DELETE' })
  },

  listDeliveries(envId: string, webhookId: string): Promise<WebhookDelivery[]> {
    return request(`/api/environments/${envId}/webhooks/${webhookId}/deliveries`)
  },
}

export const scheduledApi = {
  list(envId: string): Promise<ScheduledChange[]> {
    return request(`/api/environments/${envId}/scheduled-changes`)
  },

  listForFlag(envId: string, flagKey: string): Promise<ScheduledChange[]> {
    return request(
      `/api/environments/${envId}/flags/${encodeURIComponent(flagKey)}/scheduled-changes`,
    )
  },

  create(
    envId: string,
    flagKey: string,
    data: { scheduled_at: string; patch: Record<string, unknown> },
  ): Promise<ScheduledChange> {
    return request(
      `/api/environments/${envId}/flags/${encodeURIComponent(flagKey)}/scheduled-changes`,
      {
        method: 'POST',
        body: JSON.stringify(data),
      },
    )
  },

  delete(envId: string, id: string): Promise<void> {
    return request(`/api/environments/${envId}/scheduled-changes/${id}`, { method: 'DELETE' })
  },
}

export const healthApi = {
  connections(): Promise<ConnectedClient[]> {
    return request('/api/health/connections')
  },
  environments(): Promise<EnvironmentHealth[]> {
    return request('/api/health/environments')
  },
}

export const userApi = {
  /** Every account (unpaged; prefer {@link userApi.page} for display). */
  list(): Promise<ApiUser[]> {
    return request('/api/users')
  },
  /**
   * One page of accounts, filtered by name or email (v0.3.0 M7). An older
   * server ignores the parameters and returns everyone: the page is then cut
   * here and the total is the full count.
   */
  async page(p: PageQuery): Promise<Paged<ApiUser>> {
    const page = await requestPage<ApiUser>(`/api/users?${pageParams(p)}`)
    if (page.total != null) return page
    const needle = p.q?.trim().toLowerCase() ?? ''
    const all = needle
      ? page.items.filter(u => u.name.toLowerCase().includes(needle) || u.email.toLowerCase().includes(needle))
      : page.items
    return { items: all.slice(p.offset, p.offset + p.limit), total: all.length, truncated: false }
  },

  /**
   * Workspace role: admin, or editor / viewer (member). Needs a recent
   * sign-in. Making someone an administrator is a request another
   * administrator approves (`admin_grant_request` set; the role is unchanged).
   */
  setRole(id: number, role: string): Promise<{ id: number; role: string; admin_grant_request?: AdminGrantPending }> {
    return request(`/api/users/${id}`, { method: 'PATCH', body: JSON.stringify({ role }) })
  },

  /** An administrator is created as a member with a pending request (`admin_grant_request`). */
  create(data: { name: string; email: string; role: string; password: string }): Promise<ApiUser & { admin_grant_request?: AdminGrantPending }> {
    return request('/api/users', {
      method: 'POST',
      body: JSON.stringify(data),
    })
  },

  remove(id: number): Promise<void> {
    return request(`/api/users/${id}`, { method: 'DELETE' })
  },

  disable(id: number): Promise<{ disabled: boolean; sessions_ended: number }> {
    return request(`/api/users/${id}/disable`, { method: 'POST' })
  },

  /** Reactivating an administrator is a request another administrator approves. */
  enable(id: number): Promise<{ disabled: boolean; admin_grant_request?: AdminGrantPending }> {
    return request(`/api/users/${id}/enable`, { method: 'POST' })
  },

  /** A person's personal access tokens (never their values). Workspace administrators. */
  tokens(id: number): Promise<PersonalToken[]> {
    return request(`/api/users/${id}/tokens`)
  },

  /** Revokes one of a person's tokens for good, with every token it created. */
  revokeToken(id: number, tokenId: number): Promise<void> {
    return request(`/api/users/${id}/tokens/${tokenId}`, { method: 'DELETE' })
  },

  /** Revokes all of a person's tokens for good. */
  revokeTokens(id: number): Promise<void> {
    return request(`/api/users/${id}/tokens`, { method: 'DELETE' })
  },

  sessions(id: number): Promise<SessionInfo[]> {
    return request(`/api/users/${id}/sessions`)
  },

  revokeSessions(id: number): Promise<{ sessions_ended: number }> {
    return request(`/api/users/${id}/sessions`, { method: 'DELETE' })
  },

  revokeSession(id: number, sessionId: number): Promise<void> {
    return request(`/api/users/${id}/sessions/${sessionId}`, { method: 'DELETE' })
  },
}

/** The signed-in person's own sessions and password (My account). */
export const accountApi = {
  sessions(): Promise<SessionInfo[]> {
    return request('/api/account/sessions')
  },

  revokeSession(id: number): Promise<void> {
    return request(`/api/account/sessions/${id}`, { method: 'DELETE' })
  },

  /** Signs out every session, this browser included. */
  revokeAll(): Promise<{ sessions_ended: number }> {
    return request('/api/account/sessions/revoke-all', { method: 'POST' })
  },

  /** Ends every other session; this browser receives a new session id. */
  changePassword(currentPassword: string, newPassword: string): Promise<{ other_sessions_ended: number }> {
    return request('/api/account/password', {
      method: 'POST',
      body: JSON.stringify({ current_password: currentPassword, new_password: newPassword }),
    })
  },
}

// ---------------------------------------------------------------------------
// Single sign-on (OpenID Connect)
// ---------------------------------------------------------------------------

/** A sign-in button: an enabled provider. Public. */
export interface SsoButton {
  slug: string
  name: string
}

export type PresetName = 'kanidm' | 'keycloak' | 'entra' | 'okta' | 'google' | 'generic'
/** `verified`: tested in CI against the real provider; `unverified`: simulated only; `standard`: generic. */
export type Compatibility = 'verified' | 'unverified' | 'standard'

/** A provider preset, as the server describes it. */
export interface ProviderPreset {
  preset: PresetName
  label: string
  compatibility: Compatibility
  scopes: string[]
  signing_algs: string[]
  allowed_algs: string[]
  token_auth_method: 'client_secret_basic' | 'client_secret_post'
  subject_strategy: 'sub' | 'tid_oid'
  userinfo: boolean
  groups_claim: string | null
  roles_claim: string | null
  tenant_label: string | null
  public_only: boolean
}

/** A provider as administrators see it. The client secret is never returned. */
export interface IdentityProvider {
  id: number
  slug: string
  display_name: string
  preset: PresetName
  preset_label: string
  compatibility: Compatibility
  subject_strategy: 'sub' | 'tid_oid'
  tenant_id: string | null
  allowed_domains: string[]
  groups_claim: string | null
  roles_claim: string | null
  /** A test sign-in succeeded since the last change. */
  verified: boolean
  verified_at: string | null
  issuer: string
  client_id: string
  secret_source: 'db' | 'env'
  has_client_secret: boolean
  /** For `secret_source = env`: the variable to set on every server. */
  secret_env_var: string | null
  /** For `secret_source = env`: the variable pinning the issuer the secret may be sent to. */
  secret_env_issuer_var: string | null
  token_auth_method: 'client_secret_basic' | 'client_secret_post'
  scopes: string[]
  signing_algs: string[]
  userinfo: boolean
  enabled: boolean
  /** The callback URL to register at the provider; null without CHECKGATE_PUBLIC_URL. */
  redirect_uri: string | null
  linked_identities: number
  updated_at: string
}

/** Fields an administrator may send. `client_secret` is write-only: omit to keep, "" to remove. */
export interface IdentityProviderInput {
  slug?: string
  display_name?: string
  preset?: PresetName
  allowed_domains?: string[]
  groups_claim?: string
  roles_claim?: string
  issuer?: string
  client_id?: string
  client_secret?: string
  secret_source?: 'db' | 'env'
  token_auth_method?: 'client_secret_basic' | 'client_secret_post'
  scopes?: string[]
  signing_algs?: string[]
  userinfo?: boolean
  enabled?: boolean
}

export interface ProviderCheck {
  name: string
  ok: boolean
  detail: string
}

/** One list claim in a test sign-in preview. */
export interface ClaimListPreview {
  state: 'not_configured' | 'absent' | 'present' | 'incomplete' | 'invalid'
  count: number
  sample: string[]
}

/** What a test sign-in found (mapped fields only, never the token). */
export interface SignInPreview {
  provider: string
  preset: PresetName
  issuer: string
  identity_key: string
  tenant: string | null
  hosted_domain: string | null
  email: string | null
  name: string | null
  groups: ClaimListPreview
  roles: ClaimListPreview
  linked: 'yours' | 'another_account' | 'none'
  verified: boolean
}

export interface SsoPolicy {
  mode: 'optional' | 'required'
  enforced_since: string | null
  pat_max_days: number
  pat_idle_days: number
  /** Tokens stop working once their owner has not signed in through single sign-on for this many days. */
  sso_fresh_days: number
  recovery_override_active: boolean
  verified_providers: { id: number; slug: string; display_name: string }[]
  emergency_admins: { id: number; email: string; name: string; usable: boolean }[]
  accounts_without_sso: number
  blockers: string[]
}

export interface LinkedIdentity {
  id: number
  provider: string
  provider_name: string
  provider_enabled: boolean
  email_at_link: string | null
  linked_at: string
  last_login_at: string | null
}

export const ssoApi = {
  /** Enabled providers for the sign-in page (no session needed). */
  async buttons(): Promise<SsoButton[]> {
    const res = await fetch(`${baseUrl()}/api/auth/providers`, { credentials: 'same-origin' })
    return res.ok ? ((await res.json()) as SsoButton[]) : []
  },

  /** Where the browser goes to sign in with `slug`. */
  startUrl(slug: string, returnTo = '/'): string {
    return `${baseUrl()}/api/auth/oidc/${encodeURIComponent(slug)}/start?return_to=${encodeURIComponent(returnTo)}`
  },

  providers(): Promise<IdentityProvider[]> {
    return request('/api/identity-providers')
  },

  create(input: IdentityProviderInput): Promise<IdentityProvider> {
    return request('/api/identity-providers', { method: 'POST', body: JSON.stringify(input) })
  },

  update(id: number, input: IdentityProviderInput): Promise<IdentityProvider> {
    return request(`/api/identity-providers/${id}`, { method: 'PATCH', body: JSON.stringify(input) })
  },

  remove(id: number): Promise<void> {
    return request(`/api/identity-providers/${id}`, { method: 'DELETE' })
  },

  test(id: number): Promise<{ ok: boolean; checks: ProviderCheck[] }> {
    return request(`/api/identity-providers/${id}/test`, { method: 'POST' })
  },

  identities(): Promise<LinkedIdentity[]> {
    return request('/api/account/identities')
  },

  /** Starts linking; the browser then goes to `authorize_url`. */
  link(provider: string, password?: string): Promise<{ authorize_url: string }> {
    return request('/api/account/identities/link', {
      method: 'POST',
      body: JSON.stringify(password ? { provider, password } : { provider }),
    })
  },

  unlink(id: number): Promise<void> {
    return request(`/api/account/identities/${id}`, { method: 'DELETE' })
  },

  presets(): Promise<ProviderPreset[]> {
    return request('/api/identity-providers/presets')
  },

  /** Starts an administrator's test sign-in; the browser then goes to `authorize_url`. */
  testSignIn(id: number): Promise<{ authorize_url: string }> {
    return request(`/api/identity-providers/${id}/test-sign-in`, { method: 'POST' })
  },

  /** The preview of the last test sign-in in this browser (once). */
  testResult(): Promise<SignInPreview> {
    return request('/api/identity-providers/test-result')
  },

  policy(): Promise<SsoPolicy> {
    return request('/api/sso/policy')
  },

  setPolicy(input: Partial<Pick<SsoPolicy, 'mode' | 'pat_max_days' | 'pat_idle_days' | 'sso_fresh_days'>>): Promise<{
    mode: string
    accounts_signed_out: number
    you_were_signed_out: boolean
  }> {
    return request('/api/sso/policy', { method: 'PUT', body: JSON.stringify(input) })
  },

  /** Granting is a request another administrator approves (`admin_grant_request`). */
  setEmergencyAccess(userId: number, enabled: boolean): Promise<{ emergency_access: boolean; admin_grant_request?: AdminGrantPending }> {
    return request(`/api/users/${userId}/emergency-access`, { method: 'PUT', body: JSON.stringify({ enabled }) })
  },

  /**
   * A single-use sign-in invite (shown once). For an administrator it is a
   * recovery request instead, which another administrator approves.
   */
  createInvite(userId: number): Promise<InviteResult> {
    return request(`/api/users/${userId}/sso-invites`, { method: 'POST' })
  },

  recoveryRequests(): Promise<RecoveryRequest[]> {
    return request('/api/sso-recovery-requests')
  },

  /** Approves another administrator's recovery request: the requester's link starts to work. */
  approveRecovery(id: number): Promise<void> {
    return request(`/api/sso-recovery-requests/${id}/approve`, { method: 'POST' })
  },

  rejectRecovery(id: number): Promise<void> {
    return request(`/api/sso-recovery-requests/${id}/reject`, { method: 'POST' })
  },

  provisioning(providerId: number): Promise<Provisioning> {
    return request(`/api/identity-providers/${providerId}/provisioning`)
  },

  setProvisioning(
    providerId: number,
    input: { jit_mode: JitMode; jit_values: string[]; group_grant_hours: number },
  ): Promise<unknown> {
    return request(`/api/identity-providers/${providerId}/provisioning`, {
      method: 'PUT',
      body: JSON.stringify(input),
    })
  },

  addMapping(providerId: number, input: { claim: 'groups' | 'roles'; value: string; group_id: number }): Promise<unknown> {
    return request(`/api/identity-providers/${providerId}/group-mappings`, {
      method: 'POST',
      body: JSON.stringify(input),
    })
  },

  removeMapping(providerId: number, mappingId: number): Promise<void> {
    return request(`/api/identity-providers/${providerId}/group-mappings/${mappingId}`, { method: 'DELETE' })
  },

  /** Redeems an invite: links the identity at `provider`, then signs in. */
  startInvite(code: string, provider: string): Promise<{ authorize_url: string }> {
    return request('/api/auth/sso-invite/start', { method: 'POST', body: JSON.stringify({ code, provider }) })
  },

  /** Confirms it is you with your password (sensitive settings). */
  reauthenticate(password: string): Promise<void> {
    return request('/api/account/reauthenticate', { method: 'POST', body: JSON.stringify({ password }) })
  },

  /** Confirms it is you at a linked provider; the browser then goes to `authorize_url`. */
  reauthenticateSso(provider: string, returnTo: string): Promise<{ authorize_url: string }> {
    return request('/api/account/reauthenticate/sso', {
      method: 'POST',
      body: JSON.stringify({ provider, return_to: returnTo }),
    })
  },
}

export interface SdkKeyInfo {
  id: number
  name: string
  prefix: string
  environment_id: string
  environment_name: string
  created_at: string
}

export interface NewKeyResponse {
  id: number
  name: string
  key: string
  prefix: string
  environment_id: string
  environment_name: string
  created_at: string
}

export const keysApi = {
  list(projectId: string): Promise<SdkKeyInfo[]> {
    return request(`/api/projects/${projectId}/keys`)
  },

  create(projectId: string, name: string, environmentId: string): Promise<NewKeyResponse> {
    return request(`/api/projects/${projectId}/keys`, {
      method: 'POST',
      body: JSON.stringify({ name, environment_id: environmentId }),
    })
  },

  revoke(projectId: string, id: number): Promise<void> {
    return request(`/api/projects/${projectId}/keys/${id}`, { method: 'DELETE' })
  },
}

/**
 * `propose` (for AI agents and other automation): reads, plus proposing flag
 * changes that someone else must approve — it can never apply, approve or
 * reject a change itself.
 */
export type TokenScope = 'read_only' | 'propose' | 'read_write'

export interface TokenInfo {
  id: number
  /** The token that created this one; revoking it revoked this one too. */
  parent_token_id?: number | null
  name: string
  prefix: string
  scope: TokenScope
  created_at: string
  last_used_at: string | null
  expires_at: string | null
}

export interface NewTokenResponse {
  id: number
  name: string
  token: string
  prefix: string
  scope: TokenScope
  created_at: string
  expires_at: string | null
}

export const tokensApi = {
  list(): Promise<TokenInfo[]> {
    return request('/api/tokens')
  },

  create(name: string, scope: TokenScope, expiresInDays: number | null): Promise<NewTokenResponse> {
    return request('/api/tokens', {
      method: 'POST',
      body: JSON.stringify({ name, scope, expires_in_days: expiresInDays }),
    })
  },

  revoke(id: number): Promise<void> {
    return request(`/api/tokens/${id}`, { method: 'DELETE' })
  },
}

export type ChangeRequestStatus = 'pending' | 'approved' | 'rejected' | 'cancelled'

export interface ChangeRequest {
  id: number
  environment_id: string
  flag_key: string
  /** `update`: `patch` is merged onto the flag. `create`: `patch` is the new flag. */
  action: 'update' | 'create'
  patch: Record<string, unknown>
  requested_by: string
  status: ChangeRequestStatus
  reviewed_by: string | null
  reason: string | null
  created_at: string
  reviewed_at: string | null
}

export const changeRequestsApi = {
  list(envId: string, status?: ChangeRequestStatus): Promise<ChangeRequest[]> {
    const qs = status ? `?status=${status}` : ''
    return request(`/api/environments/${envId}/change-requests${qs}`)
  },

  approve(envId: string, id: number): Promise<Flag> {
    return request(`/api/environments/${envId}/change-requests/${id}/approve`, { method: 'POST' })
  },

  reject(envId: string, id: number, reason?: string): Promise<void> {
    return request(`/api/environments/${envId}/change-requests/${id}/reject`, {
      method: 'POST',
      body: JSON.stringify({ reason: reason ?? null }),
    })
  },

  cancel(envId: string, id: number): Promise<void> {
    return request(`/api/environments/${envId}/change-requests/${id}`, { method: 'DELETE' })
  },
}

export interface ProjectSummary {
  id: string
  name: string
  slug: string
  environment_count: number
  member_count: number
  created_at: string
}

export interface ProjectMemberInfo {
  user_id: number
  name: string
  email: string
  /** Built-in key (viewer, editor, admin) or "custom". */
  role: string
  role_id: number
  role_name: string
}

export interface MemberCandidate {
  id: number
  name: string
  email: string
}

export interface PermissionInfo {
  id: string
  scope: 'workspace' | 'project'
  grantable: boolean
  description: string
}

export interface RoleInfo {
  id: number
  key: string | null
  builtin: boolean
  name: string
  description: string
  permissions: string[]
  /** Memberships using it (workspace administrators only). */
  assignments?: number
  updated_at: string
}

export interface RoleAssignment {
  project_id: string
  project_name: string
  /** A person's direct role (null for a group's). */
  user_id: number | null
  email: string | null
  name: string | null
  /** A group's role in the project. */
  group_id: number | null
  group_name: string | null
}

export const rolesApi = {
  permissions(): Promise<PermissionInfo[]> {
    return request('/api/permissions')
  },
  list(): Promise<RoleInfo[]> {
    return request('/api/roles')
  },
  assignments(id: number): Promise<RoleAssignment[]> {
    return request(`/api/roles/${id}/assignments`)
  },
  create(data: { name: string; description: string; permissions: string[] }): Promise<RoleInfo> {
    return request('/api/roles', { method: 'POST', body: JSON.stringify(data) })
  },
  update(id: number, data: { name?: string; description?: string; permissions?: string[] }): Promise<RoleInfo> {
    return request(`/api/roles/${id}`, { method: 'PATCH', body: JSON.stringify(data) })
  },
  duplicate(id: number, name?: string): Promise<RoleInfo> {
    return request(`/api/roles/${id}/duplicate`, { method: 'POST', body: JSON.stringify({ name: name ?? null }) })
  },
  delete(id: number): Promise<void> {
    return request(`/api/roles/${id}`, { method: 'DELETE' })
  },
}

/** A project's environments (any project the caller can read). */
export const environmentsApi = {
  list(projectId: string): Promise<{ id: string; name: string; slug: string; color: string; is_default: boolean; protected?: boolean; require_approval: boolean; created_at: string }[]> {
    return request(`/api/projects/${encodeURIComponent(projectId)}/environments`)
  },
}

export const projectsApi = {
  list(): Promise<ProjectSummary[]> {
    return request('/api/projects')
  },

  create(name: string): Promise<ProjectSummary> {
    return request('/api/projects', { method: 'POST', body: JSON.stringify({ name }) })
  },

  rename(projectId: string, name: string): Promise<ProjectSummary> {
    return request(`/api/projects/${projectId}`, {
      method: 'PATCH',
      body: JSON.stringify({ name }),
    })
  },

  delete(projectId: string): Promise<void> {
    return request(`/api/projects/${projectId}`, { method: 'DELETE' })
  },

  listMembers(projectId: string): Promise<ProjectMemberInfo[]> {
    return request(`/api/projects/${projectId}/members`)
  },

  memberCandidates(projectId: string): Promise<MemberCandidate[]> {
    return request(`/api/projects/${projectId}/member-candidates`)
  },

  addMember(projectId: string, userId: number, roleId: number): Promise<ProjectMemberInfo> {
    return request(`/api/projects/${projectId}/members`, {
      method: 'POST',
      body: JSON.stringify({ user_id: userId, role_id: roleId }),
    })
  },

  updateMemberRole(projectId: string, userId: number, roleId: number): Promise<void> {
    return request(`/api/projects/${projectId}/members/${userId}`, {
      method: 'PATCH',
      body: JSON.stringify({ role_id: roleId }),
    })
  },

  setProtected(projectId: string, envId: string, value: boolean): Promise<unknown> {
    return request(`/api/projects/${projectId}/environments/${envId}/protected`, {
      method: 'POST',
      body: JSON.stringify({ protected: value }),
    })
  },

  removeMember(projectId: string, userId: number): Promise<void> {
    return request(`/api/projects/${projectId}/members/${userId}`, { method: 'DELETE' })
  },
}

/** Longer than the server's 10 s delivery timeout, so its answer arrives first. */
export const INTEGRATION_TEST_TIMEOUT_MS = 20_000

export const integrationsApi = {
  list(envId: string): Promise<Integration[]> {
    return request(`/api/environments/${envId}/integrations`)
  },

  create(
    envId: string,
    data: {
      kind: IntegrationKind
      name: string
      webhook_url: string
      events?: string[]
      enabled?: boolean
    },
  ): Promise<Integration> {
    return request(`/api/environments/${envId}/integrations`, {
      method: 'POST',
      body: JSON.stringify(data),
    })
  },

  patch(
    envId: string,
    id: string,
    patch: { name?: string; webhook_url?: string; events?: string[]; enabled?: boolean },
  ): Promise<Integration> {
    return request(`/api/environments/${envId}/integrations/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    })
  },

  delete(envId: string, id: string): Promise<void> {
    return request(`/api/environments/${envId}/integrations/${id}`, { method: 'DELETE' })
  },

  /**
   * Sends a sample message to this integration alone and resolves with what
   * its receiver did. The server makes one attempt of at most 10 s; the
   * request gives up after {@link INTEGRATION_TEST_TIMEOUT_MS}.
   */
  test(envId: string, id: string): Promise<IntegrationTestResult> {
    return request(`/api/environments/${envId}/integrations/${id}/test`, {
      method: 'POST',
      signal: AbortSignal.timeout(INTEGRATION_TEST_TIMEOUT_MS),
    })
  },

  listDeliveries(envId: string, id: string): Promise<IntegrationDelivery[]> {
    return request(`/api/environments/${envId}/integrations/${id}/deliveries`)
  },
}

// ---------------------------------------------------------------------------
// Groups, provisioning, recovery (v0.3.0 M4)
// ---------------------------------------------------------------------------

export type InviteResult =
  | { url: string; expires_at: string; status?: undefined }
  /** An administrator: the link works only after another administrator approves. */
  | { status: 'approval_required'; request_id: number; url: string; expires_at: string }

export interface RecoveryRequest {
  id: number
  user_id: number
  user_email: string
  user_name: string
  requested_by: number | null
  requested_by_email: string | null
  created_at: string
  expires_at: string
  status: 'pending' | 'approved' | 'rejected' | 'cancelled' | 'expired'
  decided_by_email: string | null
  can_approve: boolean
}

export type JitMode = 'off' | 'claim' | 'tenant'

export interface GroupMappingView {
  id: number
  claim: 'groups' | 'roles'
  value: string
  group_id: number
  group_name: string
}

export interface Provisioning {
  provider_id: number
  slug: string
  preset: string
  jit_mode: JitMode
  jit_values: string[]
  group_grant_hours: number
  groups_claim: string | null
  roles_claim: string | null
  tenant_restricted: boolean
  mappings: GroupMappingView[]
  sync: { status: string; people: number }[]
  recent: {
    at: string
    action: string
    outcome: string
    user_id: string | null
    status: string | null
    reason: string | null
    added: number
    removed: number
  }[]
}

export interface GroupSummary {
  id: number
  name: string
  description: string
  manual_members: number
  external_members: number
  projects: number
  mappings: number
  updated_at: string
}

export interface GroupMember {
  user_id: number
  name: string
  email: string
  disabled: boolean
  source: 'manual' | 'provider'
  provider_id: number | null
  provider: string | null
  expires_at: string | null
  expired: boolean
  added_at: string
}

export interface GroupGrant {
  group_id: number
  group_name: string
  project_id: string
  project_name: string
  role: string
  role_id: number
  role_name: string
}

export interface GroupDetail extends GroupSummary {
  members: GroupMember[]
  /** Members matching the member filter (v0.3.0 M7); absent from older servers. */
  member_count?: number
  grants: GroupGrant[]
  mapping_rules: { id: number; provider_id: number; provider: string; provider_name: string; claim: string; value: string }[]
}

export interface AccessRole { role_id: number; role_name: string }
export interface AccessGroup extends AccessRole { group_id: number; group_name: string }

export interface ProjectAccessRow {
  /** A person's id, or a service account's when `service` is set. */
  user_id: number
  /** A service account (v0.3.0 M5): its permissions are capped. */
  service?: boolean
  name: string
  email: string
  disabled: boolean
  direct: AccessRole | null
  groups: AccessGroup[]
  permissions: string[]
}

export interface UserAccess {
  user_id: number
  workspace_role: 'admin' | 'member'
  projects: { project_id: string; project_name: string; direct: AccessRole | null; groups: AccessGroup[]; permissions: string[] }[]
  groups: { group_id: number; group_name: string; source: 'manual' | 'provider'; provider_id: number | null; provider: string | null; expires_at: string | null; expired: boolean }[]
  truncated: boolean
}

export const groupsApi = {
  list(): Promise<GroupSummary[]> {
    return request('/api/groups')
  },
  /** The group; with `members`, one page of its members (v0.3.0 M7). */
  get(id: number, members?: PageQuery): Promise<GroupDetail> {
    return request(`/api/groups/${id}${members ? `?${pageParams(members, 'member_')}` : ''}`)
  },
  create(input: { name: string; description: string }): Promise<GroupSummary> {
    return request('/api/groups', { method: 'POST', body: JSON.stringify(input) })
  },
  update(id: number, input: { name?: string; description?: string }): Promise<void> {
    return request(`/api/groups/${id}`, { method: 'PATCH', body: JSON.stringify(input) })
  },
  remove(id: number): Promise<void> {
    return request(`/api/groups/${id}`, { method: 'DELETE' })
  },
  addMember(id: number, userId: number): Promise<void> {
    return request(`/api/groups/${id}/members`, { method: 'POST', body: JSON.stringify({ user_id: userId }) })
  },
  /** The manual membership, or (with `providerId`) the one from that provider until the next sign-in. */
  removeMember(id: number, userId: number, providerId?: number | null): Promise<void> {
    const q = providerId ? `?provider=${providerId}` : ''
    return request(`/api/groups/${id}/members/${userId}${q}`, { method: 'DELETE' })
  },
  projectGroups(projectId: string): Promise<GroupGrant[]> {
    return request(`/api/projects/${projectId}/groups`)
  },
  candidates(projectId: string): Promise<{ id: number; name: string }[]> {
    return request(`/api/projects/${projectId}/group-candidates`)
  },
  setGrant(projectId: string, groupId: number, roleId: number): Promise<void> {
    return request(`/api/projects/${projectId}/groups/${groupId}`, {
      method: 'PUT',
      body: JSON.stringify({ role_id: roleId }),
    })
  },
  removeGrant(projectId: string, groupId: number): Promise<void> {
    return request(`/api/projects/${projectId}/groups/${groupId}`, { method: 'DELETE' })
  },
  projectAccess(projectId: string): Promise<ProjectAccessRow[]> {
    return request(`/api/projects/${projectId}/access`)
  },
  /** Effective access with the server's truncation marker (v0.3.0 M7). */
  projectAccessPage(projectId: string): Promise<Paged<ProjectAccessRow>> {
    return requestPage(`/api/projects/${projectId}/access`)
  },
  userAccess(userId: number): Promise<UserAccess> {
    return request(`/api/users/${userId}/access`)
  },
  clearExternal(userId: number): Promise<{ memberships_removed: number }> {
    return request(`/api/users/${userId}/external-groups`, { method: 'DELETE' })
  },
}

// ---------------------------------------------------------------------------
// Service accounts, token administration, administrator grants (v0.3.0 M5)
// ---------------------------------------------------------------------------

/** A person's personal access token, as an administrator sees it (no value). */
export interface PersonalToken {
  id: number
  parent_token_id: number | null
  name: string
  prefix: string
  scope: string
  created_at: string
  last_used_at: string | null
  expires_at: string | null
}

export interface ServiceAccountSummary {
  id: number
  name: string
  description: string
  status: 'active' | 'disabled'
  disabled_at: string | null
  created_at: string
  created_by: string | null
  updated_at: string
  projects: number
  /** Live (unexpired) tokens. */
  tokens: number
  last_used_at: string | null
  next_expiry: string | null
}

export interface ServiceAccountGrant {
  project_id: string
  project_name: string
  role: string
  role_id: number
  role_name: string
  /** What the account may do in the project. */
  permissions: string[]
  /** What the role holds that a service account never gets. */
  withheld: string[]
}

export interface ServiceToken {
  id: number
  name: string
  prefix: string
  scope: 'read_only' | 'propose' | 'read_write'
  created_at: string
  created_by: string | null
  expires_at: string
  expired: boolean
  last_used_at: string | null
  rotated_from: number | null
  /** Set once rotated: it keeps working until `expires_at` (the grace period). */
  replaced_at: string | null
}

export interface ServiceAccountDetail extends ServiceAccountSummary {
  grants: ServiceAccountGrant[]
  token_list: ServiceToken[]
  /** The most any role can give a service account. */
  ceiling: string[]
}

/** Returned once, when a token is created or rotated. */
export interface NewServiceToken {
  id: number
  service_account_id: number
  name: string
  token: string
  prefix: string
  scope: string
  created_at: string
  expires_at: string
  rotated_from: number | null
}

export const serviceAccountsApi = {
  list(): Promise<ServiceAccountSummary[]> {
    return request('/api/service-accounts')
  },
  get(id: number): Promise<ServiceAccountDetail> {
    return request(`/api/service-accounts/${id}`)
  },
  create(input: { name: string; description: string }): Promise<ServiceAccountSummary> {
    return request('/api/service-accounts', { method: 'POST', body: JSON.stringify(input) })
  },
  update(id: number, input: { name?: string; description?: string }): Promise<ServiceAccountSummary> {
    return request(`/api/service-accounts/${id}`, { method: 'PATCH', body: JSON.stringify(input) })
  },
  /** Disables the account and revokes every token it has. */
  disable(id: number): Promise<{ status: 'disabled'; tokens_revoked: number }> {
    return request(`/api/service-accounts/${id}/disable`, { method: 'POST' })
  },
  /** Reactivates it (recent sign-in). No token comes back. */
  enable(id: number): Promise<{ status: 'active' }> {
    return request(`/api/service-accounts/${id}/enable`, { method: 'POST' })
  },
  remove(id: number): Promise<void> {
    return request(`/api/service-accounts/${id}`, { method: 'DELETE' })
  },
  /** Gives or changes its role in a project (recent sign-in). */
  setGrant(id: number, projectId: string, roleId: number): Promise<ServiceAccountGrant> {
    return request(`/api/service-accounts/${id}/projects/${projectId}`, {
      method: 'PUT',
      body: JSON.stringify({ role_id: roleId }),
    })
  },
  removeGrant(id: number, projectId: string): Promise<void> {
    return request(`/api/service-accounts/${id}/projects/${projectId}`, { method: 'DELETE' })
  },
  /** A new token, shown once (recent sign-in). */
  createToken(id: number, input: { name: string; scope: string; expires_in_days: number }): Promise<NewServiceToken> {
    return request(`/api/service-accounts/${id}/tokens`, { method: 'POST', body: JSON.stringify(input) })
  },
  /** Replaces a token, shown once; the old one ends now or after the grace period. */
  rotateToken(id: number, tokenId: number, graceMinutes: number): Promise<NewServiceToken> {
    return request(`/api/service-accounts/${id}/tokens/${tokenId}/rotate`, {
      method: 'POST',
      body: JSON.stringify({ grace_minutes: graceMinutes }),
    })
  },
  revokeToken(id: number, tokenId: number): Promise<void> {
    return request(`/api/service-accounts/${id}/tokens/${tokenId}`, { method: 'DELETE' })
  },
  revokeTokens(id: number): Promise<void> {
    return request(`/api/service-accounts/${id}/tokens`, { method: 'DELETE' })
  },
}

/** A request answered `202`: another administrator must approve it. */
export interface AdminGrantPending {
  id: number
  kind: 'promote' | 'emergency_access' | 'reactivate'
  status: 'pending'
  message: string
}

export interface AdminGrantRequest {
  id: number
  /** The account; null for a retention request. */
  user_id: number | null
  user_name: string | null
  user_email: string | null
  /** `audit_retention`: a shorter audit retention period (v0.3.0 M7). */
  kind: 'promote' | 'emergency_access' | 'reactivate' | 'audit_retention'
  /** The requested period, for `audit_retention`. */
  retention_days?: number | null
  requested_by: number | null
  requested_by_name: string | null
  created_at: string
  expires_at: string
  status: 'pending' | 'approved' | 'rejected' | 'cancelled' | 'expired'
  decided_by_name: string | null
  decided_at: string | null
}

export const adminGrantsApi = {
  list(): Promise<AdminGrantRequest[]> {
    return request('/api/admin-grant-requests')
  },
  /** Approves and applies it (another administrator, recent sign-in). */
  approve(id: number): Promise<void> {
    return request(`/api/admin-grant-requests/${id}/approve`, { method: 'POST' })
  },
  /** Rejects it, or withdraws your own. */
  reject(id: number): Promise<void> {
    return request(`/api/admin-grant-requests/${id}/reject`, { method: 'POST' })
  },
}

// ---------------------------------------------------------------------------
// Enterprise audit log (v0.3.0 M6)
// ---------------------------------------------------------------------------

export type AuditOutcome = 'success' | 'failure' | 'denied'
export type AuditActorType = 'user' | 'service' | 'sdk_key' | 'system' | 'anonymous'

/** One audit event as the server shows it to the caller. */
export interface AuditEvent {
  id: number
  occurred_at: string
  category: string
  action: string
  outcome: AuditOutcome
  actor: {
    type: AuditActorType
    id: number | null
    /** The name or address recorded with the event. */
    display: string | null
    /** The account's name or address now (null when gone or the same kind of actor has none). */
    current: string | null
    deleted: boolean
    auth_method: string | null
    credential_id: number | null
  }
  /** Withheld (null) for other people's events in a project view. */
  client: { ip: string | null; user_agent: string | null } | null
  target: { type: string | null; id: string | null }
  project: { id: string; name: string | null } | null
  environment: { id: string; name: string | null } | null
  has_details: boolean
  /** Only on the single-event route. */
  details?: Record<string, unknown> | null
}

export interface AuditPage {
  events: AuditEvent[]
  next_cursor: string | null
  scope: 'workspace' | 'project'
}

export interface AuditCategory {
  id: string
  actions: string[]
}

export interface AuditSettings {
  /** Days events are kept; null = forever. */
  retention_days: number | null
  source: 'operator' | 'workspace' | 'default'
  editable: boolean
  min_days: number
  max_days: number
  last_purge_at: string | null
  /** Whether the caller may read workspace-wide events (administrators). */
  workspace_access: boolean
  page_limit: number
  export_max_days: number
  export_max_rows: number
  categories: AuditCategory[]
  /** A shorter period needs another administrator's approval (v0.3.0 M7). */
  reduction_needs_approval?: boolean
  /** The shorter period waiting for approval (administrators). */
  pending_reduction?: AuditRetentionRequest | null
  /** Set on the answer to a request for a shorter period (202). */
  retention_request?: { id: number; status: 'pending'; retention_days: number; message: string }
}

export interface AuditRetentionRequest {
  id: number
  retention_days: number
  requested_by: number | null
  requested_by_name: string | null
  created_at: string
  expires_at: string
}

export interface AuditFilters {
  /** Omitted: the whole workspace (administrators only). */
  projectId?: string
  environmentId?: string
  category?: string
  action?: string
  outcome?: string
  actorType?: string
  actorId?: number
  q?: string
  /** ISO 8601 date and time. */
  from?: string
  to?: string
}

/** The query string of `filters` (empty values left out). */
export function auditQuery(filters: AuditFilters, extra: Record<string, string> = {}): string {
  const params = new URLSearchParams()
  const set = (k: string, v: string | number | undefined) => {
    if (v !== undefined && v !== '') params.set(k, String(v))
  }
  set('project_id', filters.projectId)
  set('environment_id', filters.environmentId)
  set('category', filters.category)
  set('action', filters.action)
  set('outcome', filters.outcome)
  set('actor_type', filters.actorType)
  set('actor_id', filters.actorId)
  set('q', filters.q?.trim())
  set('from', filters.from)
  set('to', filters.to)
  for (const [k, v] of Object.entries(extra)) set(k, v)
  const s = params.toString()
  return s ? `?${s}` : ''
}

/** The parts of the File System Access API the export uses. */
type SaveFileHandle = { createWritable(): Promise<WritableStream<Uint8Array>> }
type ShowSaveFilePicker = (options: {
  suggestedName?: string
  types?: { description: string; accept: Record<string, string[]> }[]
}) => Promise<SaveFileHandle>

export const auditLogApi = {
  search(filters: AuditFilters, cursor?: string, limit = 50): Promise<AuditPage> {
    const extra: Record<string, string> = { limit: String(limit) }
    if (cursor) extra.cursor = cursor
    return request(`/api/audit/events${auditQuery(filters, extra)}`)
  },
  get(id: number, projectId?: string): Promise<AuditEvent> {
    return request(`/api/audit/events/${id}${auditQuery({ projectId })}`)
  },
  settings(): Promise<AuditSettings> {
    return request('/api/audit/settings')
  },
  /** Days, or null to keep events forever (recent sign-in). */
  setRetention(days: number | null): Promise<AuditSettings> {
    return request('/api/audit/settings', { method: 'PUT', body: JSON.stringify({ retention_days: days }) })
  },
  /** The export's address (same origin; the session cookie authenticates the GET). */
  exportUrl(filters: AuditFilters, format: 'csv' | 'ndjson'): string {
    return `${baseUrl()}/api/audit/export${auditQuery(filters, { format })}`
  },
  /**
   * Exports without holding the file in memory (v0.3.0 M7). Where the
   * browser can write files (File System Access API), the person picks the
   * file first and the response is streamed into it, with progress, errors
   * shown in the page and cancellation (the partial file is discarded).
   * Elsewhere the browser downloads the same address itself (`native`):
   * it streams to disk, and a refusal shows as a failed download.
   *
   * The request is the same GET either way: the session cookie
   * (`SameSite=Strict`) authenticates it, the server authorizes and audits
   * it, and no token or secret is put in the address.
   */
  async exportToFile(
    filters: AuditFilters,
    format: 'csv' | 'ndjson',
    opts: { signal?: AbortSignal; onProgress?: (bytes: number) => void; suggestedName?: string } = {},
  ): Promise<{ mode: 'stream' | 'native' | 'cancelled'; bytes: number }> {
    const url = this.exportUrl(filters, format)
    const picker = (window as unknown as { showSaveFilePicker?: ShowSaveFilePicker }).showSaveFilePicker
    if (typeof picker !== 'function') {
      const a = document.createElement('a')
      a.href = url
      a.download = ''
      a.rel = 'noopener'
      document.body.appendChild(a)
      a.click()
      a.remove()
      return { mode: 'native', bytes: 0 }
    }
    let handle: SaveFileHandle
    try {
      handle = await picker({
        suggestedName: opts.suggestedName ?? `checkgate-audit.${format}`,
        types: [
          format === 'csv'
            ? { description: 'CSV', accept: { 'text/csv': ['.csv'] } }
            : { description: 'JSON Lines', accept: { 'application/x-ndjson': ['.ndjson'] } },
        ],
      })
    } catch (e) {
      if (e instanceof DOMException && e.name === 'AbortError') return { mode: 'cancelled', bytes: 0 }
      throw e
    }
    const res = await fetch(url, { credentials: 'same-origin', signal: opts.signal })
    if (!res.ok || !res.body) {
      const text = await res.text().catch(() => '')
      let json: { error?: string; code?: string } | null = null
      try {
        json = JSON.parse(text) as { error?: string; code?: string }
      } catch {
        json = null
      }
      throw new ApiError(json?.error ?? (text || res.statusText || `Error ${res.status}`), res.status, json?.code)
    }
    const writable = await handle.createWritable()
    let bytes = 0
    const counter = new TransformStream<Uint8Array, Uint8Array>({
      transform(chunk, controller) {
        bytes += chunk.byteLength
        opts.onProgress?.(bytes)
        controller.enqueue(chunk)
      },
    })
    try {
      await res.body.pipeThrough(counter).pipeTo(writable, { signal: opts.signal })
    } catch (e) {
      // pipeTo aborts the writable on failure, which discards the partial file.
      if (e instanceof DOMException && e.name === 'AbortError') return { mode: 'cancelled', bytes }
      throw e
    }
    return { mode: 'stream', bytes }
  },
}
