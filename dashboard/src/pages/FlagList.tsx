import { useEffect, useState, useCallback, useMemo, useRef } from 'react'
import { useSearchParams } from 'react-router-dom'
import { Archive, ArchiveRestore, ArrowRightLeft, Copy, Eye, Flag as FlagIcon, Pencil, Plus, Search, Trash2 } from 'lucide-react'
import { api } from '../api'
import type { Flag, FlagType } from '../types'
import { useEnvironment } from '../context/EnvironmentContext'
import { P, useCan } from '../permissions'
import Drawer from '../components/Drawer'
import FlagForm from '../components/FlagForm'
import {
  Badge,
  Button,
  Card,
  Dialog,
  EmptyState,
  ErrorBanner,
  IconButton,
  Loading,
  Notice,
  PageHeader,
  Pagination,
  Table,
  Td,
  Th,
  Toggle,
  inputClass,
  labelClass,
  pageOf,
  selectClass,
  useConfirm,
  focusPageHeading,
  useToast,
} from '../components/ui'

const PAGE_SIZE = 50

const TYPE_LABEL: Partial<Record<FlagType, string>> = {
  string: 'Text',
  integer: 'Number',
  json: 'JSON',
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : 'That did not work.'
}

// ---------------------------------------------------------------------------
// Copy to another environment
// ---------------------------------------------------------------------------

function CopyToEnvironmentDialog({ flag, onClose }: { flag: Flag | null; onClose: () => void }) {
  const { environments, activeEnv } = useEnvironment()
  const can = useCan()
  const toast = useToast()
  const [targetId, setTargetId] = useState('')
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // Reset when a different flag is chosen.
  useEffect(() => {
    setTargetId('')
    setError(null)
  }, [flag])

  const canWriteProtected = can(P.flagWriteProtected)
  const targets = environments.filter(e => e.id !== activeEnv?.id)
  const target = targets.find(e => e.id === targetId)

  async function handleCopy() {
    if (!activeEnv || !flag || !target) return
    setLoading(true)
    setError(null)
    try {
      await api.promoteFlag(activeEnv.id, flag.key, target.id)
      toast.success(`Copied ${flag.key} to ${target.name}.`)
      onClose()
    } catch (e) {
      setError(errorText(e))
    } finally {
      setLoading(false)
    }
  }

  return (
    <Dialog
      open={flag !== null}
      onClose={onClose}
      size="sm"
      dismissible={!loading}
      title={flag ? `Copy ${flag.key} to another environment` : ''}
      description="Copies this flag's settings (on/off, rollout, rules and values). If the flag already exists there, its settings are replaced."
      footer={
        <>
          <Button variant="secondary" onClick={onClose} disabled={loading}>Cancel</Button>
          <Button variant="primary" onClick={() => void handleCopy()} disabled={!target} loading={loading}>
            {target ? `Copy to ${target.name}` : 'Copy'}
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <ErrorBanner message={error} />
        <div>
          <label htmlFor="copy-target-env" className={labelClass}>Environment</label>
          <select
            id="copy-target-env"
            value={targetId}
            onChange={e => setTargetId(e.target.value)}
            className={`${selectClass} mt-1.5`}
          >
            <option value="">Choose an environment…</option>
            {targets.map(e => {
              const blocked = Boolean(e.protected) && !canWriteProtected
              return (
                <option key={e.id} value={e.id} disabled={blocked}>
                  {e.name}
                  {e.protected ? ' (protected)' : ''}
                  {blocked ? ': you cannot change flags here' : ''}
                </option>
              )
            })}
          </select>
        </div>
      </div>
    </Dialog>
  )
}

// ---------------------------------------------------------------------------
// Main page
// ---------------------------------------------------------------------------

type StatusFilter = 'all' | 'enabled' | 'disabled'

export default function FlagList() {
  const { activeEnv, environments } = useEnvironment()
  const can = useCan()
  const confirm = useConfirm()
  const toast = useToast()
  const canWrite = can(P.flagWrite) && (!activeEnv?.protected || can(P.flagWriteProtected))
  const [searchParams, setSearchParams] = useSearchParams()
  const [flags, setFlags] = useState<Flag[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [query, setQuery] = useState('')
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all')
  const [showArchived, setShowArchived] = useState(false)
  const [offset, setOffset] = useState(0)
  const [copyingFlag, setCopyingFlag] = useState<Flag | null>(null)
  const [busyKey, setBusyKey] = useState<string | null>(null)
  const searchRef = useRef<HTMLInputElement>(null)

  const envId = activeEnv?.id
  const load = useCallback(async () => {
    if (!envId) return
    setLoading(true)
    setError(null)
    try {
      setFlags(await api.listFlags(envId, { includeArchived: showArchived }))
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The flags could not be loaded.')
    } finally {
      setLoading(false)
    }
  }, [envId, showArchived])

  useEffect(() => {
    void load()
  }, [load])

  // '/' or Ctrl+K focuses the search box.
  useEffect(() => {
    function handler(e: KeyboardEvent) {
      const target = e.target as HTMLElement
      const tag = target.tagName
      if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable) return
      // Never reach behind an open dialog or drawer (WCAG 2.4.3).
      if (document.querySelector('[aria-modal="true"]')) return
      if (e.key === '/' || (e.key === 'k' && (e.metaKey || e.ctrlKey))) {
        e.preventDefault()
        searchRef.current?.focus()
      }
    }
    document.addEventListener('keydown', handler)
    return () => document.removeEventListener('keydown', handler)
  }, [])

  // A new search or filter starts at the first page.
  useEffect(() => setOffset(0), [query, statusFilter, showArchived])

  async function toggleEnabled(flag: Flag) {
    if (!activeEnv) return
    // A protected environment (usually production): one stray click must not
    // switch a feature for everyone.
    if (activeEnv.protected) {
      const ok = await confirm({
        title: `Turn ${flag.key} ${flag.is_enabled ? 'off' : 'on'} in ${activeEnv.name}?`,
        message: `${activeEnv.name} is a protected environment. The change applies to everyone using it.`,
        confirmLabel: flag.is_enabled ? 'Turn off' : 'Turn on',
        tone: flag.is_enabled ? 'danger' : 'default',
      })
      if (!ok) return
    }
    setBusyKey(flag.key)
    try {
      const result = await api.patchFlag(activeEnv.id, flag.key, { is_enabled: !flag.is_enabled })
      if (result.applied) {
        setFlags(prev => prev.map(f => (f.key === flag.key ? result.flag : f)))
      } else {
        toast.info(`${activeEnv.name} needs approval for changes. Turning ${flag.is_enabled ? 'off' : 'on'} ${flag.key} is waiting in Change requests.`)
      }
    } catch (e) {
      toast.error(errorText(e))
    } finally {
      setBusyKey(null)
    }
  }

  async function handleDelete(key: string) {
    if (!activeEnv) return
    const ok = await confirm({
      title: `Delete flag ${key}?`,
      message: `It is removed from ${activeEnv.name} and apps stop receiving it. This cannot be undone.`,
      confirmLabel: 'Delete flag',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await api.deleteFlag(activeEnv.id, key)
      setFlags(prev => prev.filter(f => f.key !== key))
      // The row (and the button that had focus) is gone.
      window.setTimeout(focusPageHeading, 0)
      toast.success(`Flag ${key} deleted.`)
    } catch (e) {
      toast.error(errorText(e))
    }
  }

  async function toggleArchived(flag: Flag) {
    if (!activeEnv) return
    setBusyKey(flag.key)
    try {
      const updated = flag.archived_at
        ? await api.unarchiveFlag(activeEnv.id, flag.key)
        : await api.archiveFlag(activeEnv.id, flag.key)
      // Archiving hides the flag from the default (non-archived) view.
      setFlags(prev =>
        !showArchived && !flag.archived_at
          ? prev.filter(f => f.key !== flag.key)
          : prev.map(f => (f.key === flag.key ? updated : f)),
      )
      if (!showArchived && !flag.archived_at) window.setTimeout(focusPageHeading, 0)
      toast.success(flag.archived_at ? `Flag ${flag.key} restored.` : `Flag ${flag.key} archived. It keeps working; turn on "Show archived" to see it.`)
    } catch (e) {
      toast.error(errorText(e))
    } finally {
      setBusyKey(null)
    }
  }

  function copyKey(key: string) {
    const write = navigator.clipboard?.writeText(key)
    if (!write) {
      toast.error('Copying is not available here: select the key and copy it.')
      return
    }
    write.then(
      () => toast.success(`Copied ${key}.`),
      () => toast.error('Copying failed: select the key and copy it.'),
    )
  }

  // The panel's open/target state lives in the URL, so it survives a refresh,
  // is linkable, and closes on browser Back.
  const editingKey = searchParams.get('edit')
  const creating = searchParams.get('new') === '1' && canWrite
  const panelOpen = creating || editingKey !== null

  const openNew = useCallback(() => setSearchParams({ new: '1' }), [setSearchParams])
  const openEdit = useCallback(
    (flagKey: string) => setSearchParams({ edit: flagKey }),
    [setSearchParams],
  )
  const closePanel = useCallback(() => setSearchParams({}), [setSearchParams])

  /** Merge a created/updated flag into the list without a full refetch. */
  const upsertFlag = useCallback((saved: Flag) => {
    setFlags(prev =>
      prev.some(f => f.key === saved.key)
        ? prev.map(f => (f.key === saved.key ? saved : f))
        : [...prev, saved],
    )
  }, [])

  const handleSaved = useCallback((saved: Flag, mode: 'created' | 'updated') => {
    upsertFlag(saved)
    closePanel()
    toast.success(mode === 'created' ? `Flag ${saved.key} created.` : `Flag ${saved.key} saved.`)
  }, [upsertFlag, closePanel, toast])

  const handleFlagChanged = useCallback((changed: Flag) => {
    // Archiving from inside the panel removes the row from the default view,
    // matching what the list-row archive button does.
    setFlags(prev =>
      !showArchived && changed.archived_at
        ? prev.filter(f => f.key !== changed.key)
        : prev.map(f => (f.key === changed.key ? changed : f)),
    )
  }, [showArchived])

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase()
    return flags.filter(f => {
      if (statusFilter === 'enabled' && !f.is_enabled) return false
      if (statusFilter === 'disabled' && f.is_enabled) return false
      if (!q) return true
      return f.key.toLowerCase().includes(q) || (f.description?.toLowerCase().includes(q) ?? false)
    })
  }, [flags, query, statusFilter])
  const page = pageOf(filtered, offset, PAGE_SIZE)
  const filtering = query.trim() !== '' || statusFilter !== 'all'
  const canCopyElsewhere = canWrite && environments.length > 1

  const newButton = canWrite ? (
    <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={openNew}>
      New flag
    </Button>
  ) : undefined

  return (
    <div className="space-y-4">
      <PageHeader
        title="Flags"
        description="Turn features on and off, roll them out gradually and target users, without deploying."
        icon={FlagIcon}
        meta={activeEnv ? <span>Environment: {activeEnv.name}{activeEnv.protected ? ' (protected)' : ''}</span> : undefined}
        actions={newButton}
      />

      {!canWrite && (
        <Notice tone="info">
          You can view flags here. Creating, changing and deleting them
          {activeEnv?.protected ? ' in this protected environment' : ''} needs more permissions; ask a project
          administrator if you need them.
        </Notice>
      )}

      <CopyToEnvironmentDialog flag={copyingFlag} onClose={() => setCopyingFlag(null)} />

      <Drawer
        open={panelOpen}
        onClose={closePanel}
        title={creating ? 'New flag' : canWrite ? 'Edit flag' : 'Flag details'}
        subtitle={
          creating ? (
            activeEnv ? `Creating in ${activeEnv.name}` : undefined
          ) : (
            <span className="font-mono text-brand-700">{editingKey}</span>
          )
        }
      >
        {/* Keyed so switching between flags (or create ↔ edit) remounts the
            form rather than reusing another flag's field state. */}
        <FlagForm
          key={creating ? '__new__' : editingKey}
          flagKey={creating ? undefined : (editingKey ?? undefined)}
          flags={loading || error ? undefined : flags}
          onSaved={handleSaved}
          onFlagChanged={handleFlagChanged}
          onCancel={closePanel}
        />
      </Drawer>

      {/* Filters */}
      <div className="flex flex-col gap-3 sm:flex-row sm:flex-wrap sm:items-end">
        <div className="w-full sm:max-w-sm sm:flex-1">
          <label htmlFor="flag-search" className={labelClass}>Search</label>
          <div className="relative mt-1.5">
            <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-gray-500" aria-hidden="true" />
            <input
              id="flag-search"
              ref={searchRef}
              type="search"
              placeholder="Key or description (press /)"
              value={query}
              onChange={e => setQuery(e.target.value)}
              className={`${inputClass} pl-9`}
            />
          </div>
        </div>

        <div>
          <label htmlFor="flag-status" className={labelClass}>Show</label>
          <select
            id="flag-status"
            value={statusFilter}
            onChange={e => setStatusFilter(e.target.value as StatusFilter)}
            className={`${selectClass} mt-1.5 w-auto`}
          >
            <option value="all">All flags</option>
            <option value="enabled">Only flags that are on</option>
            <option value="disabled">Only flags that are off</option>
          </select>
        </div>

        <div className="pb-2">
          <Toggle label="Show archived" showLabel checked={showArchived} onChange={setShowArchived} size="sm" />
        </div>
      </div>

      <Card>
        {loading ? (
          <Loading label="Loading flags…" />
        ) : error ? (
          <div className="p-4">
            <ErrorBanner message={error} onRetry={() => void load()} />
          </div>
        ) : filtered.length === 0 ? (
          filtering ? (
            <EmptyState
              icon={Search}
              title="No flags match"
              description={query.trim() ? `Nothing matches "${query.trim()}" with this filter.` : 'No flags match this filter.'}
              action={
                <Button onClick={() => { setQuery(''); setStatusFilter('all') }}>Clear search and filter</Button>
              }
            />
          ) : (
            <EmptyState
              icon={FlagIcon}
              title={`No flags in ${activeEnv?.name ?? 'this environment'} yet`}
              description={
                canWrite
                  ? 'A flag lets you turn a feature on or off without deploying. Create one, then read it from your app with an SDK key.'
                  : 'Flags created in this environment will appear here.'
              }
              action={newButton && (
                <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={openNew}>
                  Create your first flag
                </Button>
              )}
            />
          )
        ) : (
          <>
            <Table
              caption={`Flags in ${activeEnv?.name ?? 'this environment'}`}
              head={
                <>
                  <Th>Key</Th>
                  <Th className="hidden md:table-cell">Description</Th>
                  <Th className="hidden md:table-cell">Rollout</Th>
                  <Th className="hidden lg:table-cell">Rules</Th>
                  <Th>Status</Th>
                  <Th className="text-right">Actions</Th>
                </>
              }
            >
              {page.map(flag => {
                const typeLabel = flag.flag_type ? TYPE_LABEL[flag.flag_type] : undefined
                const busy = busyKey === flag.key
                return (
                  <tr key={flag.key} className={flag.archived_at ? 'bg-gray-50' : 'hover:bg-gray-50'}>
                    <Td>
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="font-mono text-sm font-semibold text-brand-700">{flag.key}</span>
                        {typeLabel && <Badge tone="info" title="Value type">{typeLabel}</Badge>}
                        {flag.archived_at && (
                          <Badge icon={<Archive />}>Archived</Badge>
                        )}
                      </div>
                      {flag.tags && flag.tags.length > 0 && (
                        <ul className="mt-1 flex flex-wrap gap-1" aria-label={`Tags on ${flag.key}`}>
                          {flag.tags.map(t => (
                            <li key={t}><Badge>{t}</Badge></li>
                          ))}
                        </ul>
                      )}
                      {flag.description && <p className="mt-1 max-w-[14rem] truncate text-xs text-gray-600 md:hidden">{flag.description}</p>}
                    </Td>
                    <Td className="hidden md:table-cell">
                      <span className="block max-w-xs truncate text-gray-700" title={flag.description ?? undefined}>
                        {flag.description ?? <span className="text-gray-600">No description</span>}
                      </span>
                    </Td>
                    <Td className="hidden whitespace-nowrap tabular-nums md:table-cell">
                      {flag.rollout_percentage != null ? `${flag.rollout_percentage}%` : 'Everyone'}
                    </Td>
                    <Td className="hidden whitespace-nowrap lg:table-cell">
                      {flag.rules.length > 0 ? (
                        <Badge tone="warning">{flag.rules.length} rule{flag.rules.length !== 1 ? 's' : ''}</Badge>
                      ) : (
                        <span className="text-gray-600">None</span>
                      )}
                    </Td>
                    <Td className="whitespace-nowrap">
                      {canWrite ? (
                        <div className="flex items-center gap-2">
                          <Toggle
                            label={`Flag ${flag.key}`}
                            checked={flag.is_enabled}
                            disabled={busy}
                            size="sm"
                            onChange={() => void toggleEnabled(flag)}
                          />
                          <span className="text-sm text-gray-700" aria-hidden="true">{flag.is_enabled ? 'On' : 'Off'}</span>
                        </div>
                      ) : (
                        <Badge tone={flag.is_enabled ? 'success' : 'neutral'}>{flag.is_enabled ? 'On' : 'Off'}</Badge>
                      )}
                    </Td>
                    <Td>
                      <div className="flex items-center justify-end gap-0.5">
                        <IconButton label={`Copy key ${flag.key}`} icon={<Copy />} size="sm" className="hidden sm:inline-flex" onClick={() => copyKey(flag.key)} />
                        {canCopyElsewhere && (
                          <IconButton
                            label={`Copy ${flag.key} to another environment`}
                            icon={<ArrowRightLeft />}
                            size="sm"
                            className="hidden sm:inline-flex"
                            onClick={() => setCopyingFlag(flag)}
                          />
                        )}
                        <IconButton
                          label={canWrite ? `Edit flag ${flag.key}` : `View flag ${flag.key}`}
                          icon={canWrite ? <Pencil /> : <Eye />}
                          size="sm"
                          onClick={() => openEdit(flag.key)}
                        />
                        {canWrite && (
                          <>
                            <IconButton
                              label={flag.archived_at ? `Restore flag ${flag.key}` : `Archive flag ${flag.key}`}
                              icon={flag.archived_at ? <ArchiveRestore /> : <Archive />}
                              size="sm"
                              className="hidden sm:inline-flex"
                              disabled={busy}
                              onClick={() => void toggleArchived(flag)}
                            />
                            <IconButton
                              label={`Delete flag ${flag.key}`}
                              icon={<Trash2 />}
                              tone="danger"
                              size="sm"
                              onClick={() => void handleDelete(flag.key)}
                            />
                          </>
                        )}
                      </div>
                    </Td>
                  </tr>
                )
              })}
            </Table>
            <Pagination
              offset={offset}
              pageSize={PAGE_SIZE}
              count={page.length}
              total={filtered.length}
              onChange={setOffset}
              noun={filtering ? 'matching flags' : 'flags'}
            />
          </>
        )}
      </Card>
    </div>
  )
}
