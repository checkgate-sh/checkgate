import { useEffect, useState } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { FolderKanban, Plus, Settings2, Trash2 } from 'lucide-react'
import { projectsApi, type ProjectSummary } from '../api'
import type { Project } from '../types'
import { useProject } from '../context/ProjectContext'
import {
  Button,
  Card,
  Dialog,
  EmptyState,
  ErrorBanner,
  Field,
  IconButton,
  Loading,
  PageHeader,
  Pagination,
  Table,
  Td,
  Th,
  codeClass,
  inputClass,
  pageOf,
  useConfirm,
  useToast,
  Timestamp,
} from '../components/ui'

const PAGE_SIZE = 50

function slugify(name: string): string {
  return name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '')
}

function NewProjectDialog({ open, onClose, onCreated }: {
  open: boolean
  onClose: () => void
  onCreated: (p: ProjectSummary) => void
}) {
  const [name, setName] = useState('')
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState('')

  useEffect(() => {
    if (open) {
      setName('')
      setError('')
    }
  }, [open])

  async function handleCreate(e: React.FormEvent) {
    e.preventDefault()
    if (!name.trim()) return
    setLoading(true)
    setError('')
    try {
      onCreated(await projectsApi.create(name.trim()))
    } catch (err) {
      setError(err instanceof Error && err.message ? err.message : 'The project was not created.')
    } finally {
      setLoading(false)
    }
  }

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="New project"
      description="A project holds its own environments, flags, segments and SDK keys."
      footer={
        <>
          <Button onClick={onClose}>Cancel</Button>
          <Button type="submit" form="new-project-form" variant="primary" loading={loading} disabled={!name.trim()}>
            Create project
          </Button>
        </>
      }
    >
      <form id="new-project-form" onSubmit={e => void handleCreate(e)} className="space-y-3">
        {error && <ErrorBanner message={error} />}
        <Field
          label="Project name"
          hint={name.trim() ? <>Identifier: <code className={codeClass}>{slugify(name)}</code></> : 'For example: Web shop'}
        >
          {props => (
            <input {...props} data-autofocus type="text" value={name} onChange={e => setName(e.target.value)} className={inputClass} />
          )}
        </Field>
      </form>
    </Dialog>
  )
}

/** Workspace administrators: every project, create and delete. */
export default function Projects() {
  const navigate = useNavigate()
  const confirm = useConfirm()
  const toast = useToast()
  // The project list (with counts) is the one the context already reads:
  // refresh it on arrival so the counts are current, instead of a second copy.
  const { projects, loading, error, reload } = useProject()
  const [showDialog, setShowDialog] = useState(false)
  const [deleting, setDeleting] = useState<string | null>(null)
  const [offset, setOffset] = useState(0)

  useEffect(() => {
    void reload()
  }, [reload])

  async function handleDelete(p: Project) {
    if (projects.length <= 1) return
    const ok = await confirm({
      title: `Delete project "${p.name}"?`,
      message: 'This permanently removes its environments, flags, impressions and SDK keys. It cannot be undone.',
      confirmLabel: 'Delete project',
      tone: 'danger',
    })
    if (!ok) return
    setDeleting(p.id)
    try {
      await projectsApi.delete(p.id)
      toast.success(`Project "${p.name}" deleted.`)
      await reload()
    } catch (err) {
      toast.error(`The project was not deleted. ${err instanceof Error && err.message ? err.message : 'That did not work.'}`)
    } finally {
      setDeleting(null)
    }
  }

  async function handleCreated(p: ProjectSummary) {
    setShowDialog(false)
    toast.success(`Project "${p.name}" created.`)
    await reload()
    navigate(`/projects/${p.id}`)
  }

  const page = pageOf(projects, offset, PAGE_SIZE)
  const onlyOne = projects.length <= 1

  return (
    <div>
      <PageHeader
        title="Projects"
        description="Each project has its own environments, flags, segments and SDK keys."
        actions={
          <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setShowDialog(true)}>
            New project
          </Button>
        }
      />

      {error && <ErrorBanner className="mb-4" message={error} onRetry={() => void reload()} />}

      <Card>
        {loading && projects.length === 0 ? (
          <Loading label="Loading projects…" />
        ) : projects.length === 0 ? (
          <EmptyState
            icon={FolderKanban}
            title="Create your first project"
            description="A project usually matches one product or application. Create it, add environments (for example Development and Production), then create flags and an SDK key."
            action={
              <Button variant="primary" icon={<Plus className="h-4 w-4" aria-hidden="true" />} onClick={() => setShowDialog(true)}>
                New project
              </Button>
            }
          />
        ) : (
          <>
            <Table
              caption="Projects"
              head={
                <>
                  <Th>Project</Th>
                  <Th>Environments</Th>
                  <Th>Members</Th>
                  <Th>Created</Th>
                  <Th srOnly>Actions</Th>
                </>
              }
            >
              {page.map(p => (
                <tr key={p.id}>
                  <Td>
                    <Link to={`/projects/${p.id}`} className="font-medium text-brand-700 hover:underline">
                      {p.name}
                    </Link>
                    <p className="font-mono text-xs text-gray-600">{p.slug}</p>
                  </Td>
                  <Td>{p.environment_count ?? '—'}</Td>
                  <Td>{p.member_count ?? '—'}</Td>
                  <Td className="whitespace-nowrap text-gray-600"><Timestamp value={p.created_at} format="date" /></Td>
                  <Td>
                    <div className="flex items-center justify-end gap-1">
                      <Link
                        to={`/projects/${p.id}`}
                        aria-label={`Settings of project ${p.name}`}
                        title={`Settings of project ${p.name}`}
                        className="inline-flex h-8 w-8 items-center justify-center rounded-md text-gray-600 hover:bg-gray-100 hover:text-gray-900 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand-600"
                      >
                        <Settings2 className="h-4 w-4" aria-hidden="true" />
                      </Link>
                      <IconButton
                        label={`Delete project ${p.name}`}
                        icon={<Trash2 />}
                        tone="danger"
                        onClick={() => void handleDelete(p)}
                        disabled={onlyOne || deleting === p.id}
                        {...(onlyOne ? { title: 'The only project cannot be deleted.' } : {})}
                      />
                    </div>
                  </Td>
                </tr>
              ))}
            </Table>
            <Pagination offset={offset} pageSize={PAGE_SIZE} count={page.length} total={projects.length} onChange={setOffset} noun="projects" />
          </>
        )}
      </Card>

      <NewProjectDialog open={showDialog} onClose={() => setShowDialog(false)} onCreated={p => void handleCreated(p)} />
    </div>
  )
}
