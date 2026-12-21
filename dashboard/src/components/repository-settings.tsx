import { AlertCircle, ArrowRight, BrushCleaning, GitBranch, Pencil, Plus, Tag, Trash2 } from "lucide-react"
import { useRef, useState } from "react"
import type { FormEvent, ReactNode } from "react"

import { ApiError, request } from "@/api"
import type { RepositoryConfiguration, Snapshot } from "@/api"
import { number } from "@/format"
import { Alert, AlertDescription } from "./ui/alert"
import { Badge } from "./ui/badge"
import { Button } from "./ui/button"
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "./ui/empty"
import { Field, FieldLabel } from "./ui/field"
import { Input } from "./ui/input"
import { Skeleton } from "./ui/skeleton"
import { Spinner } from "./ui/spinner"

interface Route {
  id: string
  label: string
  repository: string
}

interface Draft {
  version: string
  routes: Route[]
}

function repositoryName(value: string) {
  const input = value.trim()
  return /^https:\/\/github\.com\//i.test(input)
    ? input.replace(/^https:\/\/github\.com\//i, "").replace(/\/$/, "").replace(/\.git$/i, "")
    : input
}

export function RepositorySettingsPanel({ snapshot, connected, onReload, onUnauthorized, heading }: {
  snapshot: Snapshot | null
  connected: boolean
  onReload: () => void
  onUnauthorized: () => void
  heading: (action: ReactNode) => ReactNode
}) {
  const [draft, setDraft] = useState<Draft | null>(null)
  const [lastSave, setLastSave] = useState<RepositoryConfiguration | null>(null)
  const [pending, setPending] = useState(false)
  const [message, setMessage] = useState("")
  const [error, setError] = useState("")
  const [cleanupPending, setCleanupPending] = useState(false)
  const [cleanupError, setCleanupError] = useState("")
  const rowId = useRef(0)
  const [focusRoute, setFocusRoute] = useState<string | null>(null)
  const configuration = lastSave && (!snapshot || Date.parse(lastSave.generated_at) > Date.parse(snapshot.generated_at))
    ? lastSave
    : snapshot
  const settings = configuration?.repository_settings
  const savedRoutes = configuration?.repository_routes
  const routes = draft?.routes ?? Object.entries(savedRoutes ?? {})
    .map(([label, repository]) => ({ id: `saved-${label}`, label, repository }))
  const stale = Boolean(draft && draft.version !== settings?.version)
  const canSave = Boolean(settings && (draft || settings.source === "workflow") && !stale && connected)
  const cleanup = snapshot?.workspace_cleanup
  const cleaning = cleanupPending || cleanup?.status === "running"

  async function cleanWorktrees() {
    if (!connected || cleaning) return
    setCleanupPending(true)
    setCleanupError("")
    try {
      await request("workspaces/cleanup", { method: "POST" })
      onReload()
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) onUnauthorized()
      else setCleanupError(cause instanceof ApiError ? cause.message : "Could not confirm workspace cleanup.")
    } finally {
      setCleanupPending(false)
    }
  }

  function updateRoutes(next: Route[]) {
    if (!settings) return
    setDraft({ version: draft?.version ?? settings.version, routes: next })
    setError("")
    setMessage("")
  }

  function addRoute() {
    const id = `new-${rowId.current++}`
    setFocusRoute(id)
    updateRoutes([...routes, { id, label: "", repository: "" }])
  }

  function editRoute(id: string, field: "label" | "repository", value: string) {
    updateRoutes(routes.map((route) => route.id === id ? { ...route, [field]: value } : route))
  }

  function discardDraft() {
    setDraft(null)
    setError("")
    setMessage("")
    onReload()
  }

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!settings || !canSave || pending) return
    setPending(true)
    setError("")
    setMessage("")
    try {
      const saved = await request<RepositoryConfiguration>("settings/repositories", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          version: draft?.version ?? settings.version,
          routes: routes.map(({ label, repository }) => ({ label, repository: repositoryName(repository) })),
        }),
      })
      setLastSave(saved)
      setDraft(null)
      setMessage(saved.repository_settings.awaiting_routes
        ? "Routes saved. Dispatch is paused until a route is added."
        : "Repository routes saved.")
      onReload()
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 401) {
        onUnauthorized()
      } else {
        setError(cause instanceof ApiError ? cause.message : "Couldn’t confirm the save. Check the current settings before retrying.")
        if (!(cause instanceof ApiError) || cause.status === 409 || cause.status >= 500) onReload()
      }
    } finally {
      setPending(false)
    }
  }

  const activeRuns = new Map<string, number>()
  for (const issue of snapshot?.running ?? []) {
    if (issue.repository) {
      const name = issue.repository.toLowerCase()
      activeRuns.set(name, (activeRuns.get(name) ?? 0) + 1)
    }
  }

  return (
    <>
      {heading(settings && <div className="flex flex-wrap gap-2">
        <Button type="button" variant="secondary" onClick={() => void cleanWorktrees()} disabled={!connected || cleaning}>
          {cleaning ? <Spinner aria-hidden="true" /> : <BrushCleaning aria-hidden="true" />}
          {cleaning ? "Cleaning worktrees…" : "Clean finished worktrees"}
        </Button>
        <Button type="button" className="surface-action" onClick={addRoute} disabled={pending || stale}>
          <Plus aria-hidden="true" /> Add route
        </Button>
      </div>)}
      {(cleanupError || cleanup?.status === "failed") && <Alert variant="destructive" className="mb-4">
        <AlertCircle aria-hidden="true" />
        <AlertDescription>{cleanupError || "Could not complete workspace cleanup. Check the worker and Linear connection."}</AlertDescription>
      </Alert>}
      <p role="status" className={cleaning || cleanup?.status === "done" ? "mb-4 text-sm text-muted-foreground" : "sr-only"}>
        {cleaning ? "Checking workspaces against their current Linear states…" :
          cleanup?.status === "done" ? `Cleaned ${number(cleanup.report.cleaned)} issue workspaces · ${number(cleanup.report.skipped)} skipped · ${number(cleanup.report.failed)} failed` : ""}
      </p>
      {!settings ? (
        <div className="panel p-6">
          {snapshot
            ? <p className="text-sm text-muted-foreground">Repository settings are unavailable on this service.</p>
            : <Skeleton className="h-12 w-full" role="status" aria-label="Loading repository settings" />}
        </div>
      ) : (
        <form className="repository-form" onSubmit={save}>
          {settings.required_labels.length > 0 && (
            <div className="panel required-labels">
              <div>
                <h2>{settings.required_labels.length === 1 ? "Required Linear label" : "Required Linear labels"}</h2>
                <p>Issues must include {settings.required_labels.length === 1 ? "this label" : "these labels"} before matching a repository route.</p>
              </div>
              <div className="label-list">
                {settings.required_labels.map((label, index) => <Badge key={`${label}-${index}`} variant="secondary" className="mono">{label}</Badge>)}
              </div>
            </div>
          )}
          {stale ? <Alert>
            <AlertCircle aria-hidden="true" />
            <AlertDescription>Repository settings changed while you were editing. Load the latest routes to continue.</AlertDescription>
          </Alert> : error && <Alert variant="destructive">
            <AlertCircle aria-hidden="true" />
            <AlertDescription>{error}</AlertDescription>
          </Alert>}
          {routes.length === 0 ? (
            <Empty className="panel min-h-52">
              <EmptyHeader>
                <EmptyMedia variant="icon"><GitBranch aria-hidden="true" /></EmptyMedia>
                <EmptyTitle>No repository routes</EmptyTitle>
                <EmptyDescription>{settings.awaiting_routes ? "Add a route to enable dispatch." : "Add a route to direct issues by label."}</EmptyDescription>
              </EmptyHeader>
            </Empty>
          ) : (
            <div className="route-grid">
              {routes.map((route, index) => {
                const count = activeRuns.get(repositoryName(route.repository).toLowerCase()) ?? 0
                const remove = () => updateRoutes(routes.filter(({ id }) => id !== route.id))
                return <section className="panel route-card" key={route.id} aria-label={`Repository route ${route.label || index + 1}`}>
                  {draft ? <fieldset disabled={pending || stale} className="route-fields">
                    <Field className="min-w-0 gap-1.5">
                      <FieldLabel htmlFor={`route-label-${index}`}>Linear label</FieldLabel>
                      <Input id={`route-label-${index}`} value={route.label} onChange={(event) => editRoute(route.id, "label", event.target.value)}
                        autoFocus={focusRoute === route.id} placeholder="repo:api" autoComplete="off" maxLength={200} required />
                    </Field>
                    <Field className="min-w-0 gap-1.5">
                      <FieldLabel htmlFor={`route-repository-${index}`}>GitHub repository</FieldLabel>
                      <Input id={`route-repository-${index}`} value={route.repository} onChange={(event) => editRoute(route.id, "repository", event.target.value)}
                        placeholder="owner/repo" autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={170} required />
                    </Field>
                    <Button type="button" variant="ghost" size="icon" aria-label={`Remove route ${route.label || index + 1}`} onClick={remove}>
                      <Trash2 aria-hidden="true" />
                    </Button>
                  </fieldset> : <div className="route-summary">
                    <Badge variant="secondary" className="mono"><Tag aria-hidden="true" />{route.label}</Badge>
                    <ArrowRight size={14} aria-hidden="true" className="shrink-0 text-muted-foreground" />
                    <h2>{route.repository}</h2>
                    <div className="route-actions">
                      <Button type="button" variant="ghost" size="icon" aria-label={`Edit route ${route.label}`} disabled={pending} onClick={() => {
                        setFocusRoute(route.id)
                        updateRoutes(routes)
                      }}><Pencil aria-hidden="true" /></Button>
                      <Button type="button" variant="ghost" size="icon" aria-label={`Remove route ${route.label}`} disabled={pending} onClick={remove}>
                        <Trash2 aria-hidden="true" />
                      </Button>
                    </div>
                  </div>}
                  <p className={`route-caption mono ${count > 0 ? "tone-mint" : "text-muted-foreground"}`}>
                    {snapshot ? `${number(count)} active ${count === 1 ? "run" : "runs"}` : "Active runs unavailable"}
                  </p>
                </section>
              })}
            </div>
          )}
          <footer className="repository-footer">
            <p className="text-sm text-muted-foreground" role="status">
              {message || (draft ? routes.length === 0 ? "Saving an empty list pauses dispatch." : "Unsaved changes" : settings.source === "workflow" ? "Loaded from workflow configuration." : "")}
            </p>
            {(draft || settings.source === "workflow") && <div className="ml-auto flex flex-wrap gap-2">
              {draft && <Button type="button" variant="ghost" onClick={discardDraft} disabled={pending}>
                {stale ? "Load latest routes" : "Discard changes"}
              </Button>}
              <Button type="submit" className="surface-action" disabled={!canSave || pending}>
                {pending && <Spinner aria-hidden="true" />}
                {pending ? "Saving…" : "Save routes"}
              </Button>
            </div>}
          </footer>
        </form>
      )}
    </>
  )
}
