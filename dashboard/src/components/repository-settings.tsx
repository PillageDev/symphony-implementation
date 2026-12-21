import { AlertCircle, GitBranch, Plus, Trash2 } from "lucide-react"
import { useRef, useState } from "react"
import type { FormEvent } from "react"

import { ApiError, request } from "@/api"
import type { RepositoryConfiguration, Snapshot } from "@/api"
import { Alert, AlertDescription } from "./ui/alert"
import { Badge } from "./ui/badge"
import { Button } from "./ui/button"
import { Card, CardContent, CardFooter, CardHeader } from "./ui/card"
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "./ui/empty"
import { Field, FieldLabel } from "./ui/field"
import { Input } from "./ui/input"
import { Separator } from "./ui/separator"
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

export function RepositorySettingsPanel({ snapshot, connected, onReload, onUnauthorized }: {
  snapshot: Snapshot | null
  connected: boolean
  onReload: () => void
  onUnauthorized: () => void
}) {
  const [draft, setDraft] = useState<Draft | null>(null)
  const [lastSave, setLastSave] = useState<RepositoryConfiguration | null>(null)
  const [pending, setPending] = useState(false)
  const [message, setMessage] = useState("")
  const [error, setError] = useState("")
  const rowId = useRef(0)
  const configuration = lastSave && (!snapshot || Date.parse(lastSave.generated_at) > Date.parse(snapshot.generated_at))
    ? lastSave
    : snapshot
  const settings = configuration?.repository_settings
  const savedRoutes = configuration?.repository_routes
  const routes = draft?.routes ?? Object.entries(savedRoutes ?? {})
    .map(([label, repository]) => ({ id: `saved-${label}`, label, repository }))
  const stale = Boolean(draft && draft.version !== settings?.version)
  const canSave = Boolean(settings && (draft || settings.source === "workflow") && !stale && connected)

  function updateRoutes(next: Route[]) {
    if (!settings) return
    setDraft({ version: draft?.version ?? settings.version, routes: next })
    setError("")
    setMessage("")
  }

  function addRoute() {
    updateRoutes([...routes, { id: `new-${rowId.current++}`, label: "", repository: "" }])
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

  return (
    <Card className="panel max-w-4xl" aria-labelledby="repository-routes-title">
      <CardHeader className="panel-heading flex-wrap justify-between border-b">
        <div className="min-w-0">
          <h2 id="repository-routes-title">Repository routes</h2>
          <p className="mt-1 text-sm text-muted-foreground">Match a Linear label to the GitHub repository an agent should check out.</p>
        </div>
        {settings && routes.length > 0 && (
          <Button type="button" variant="outline" size="sm" onClick={addRoute} disabled={pending || stale}>
            <Plus aria-hidden="true" /> Add route
          </Button>
        )}
      </CardHeader>
      {!settings ? (
        <CardContent className="px-5 py-6">
          {snapshot
            ? <p className="text-sm text-muted-foreground">Repository settings are unavailable on this service.</p>
            : <Skeleton className="h-16 w-full" role="status" aria-label="Loading repository settings" />}
        </CardContent>
      ) : (
        <form onSubmit={save}>
          <CardContent className="grid gap-4 px-5 py-4">
            {settings.required_labels.length > 0 && (
              <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                <span>Issues also require</span>
                {settings.required_labels.map((label, index) => <Badge key={`${label}-${index}`} variant="outline">{label}</Badge>)}
              </div>
            )}
            {stale ? (
              <Alert>
                <AlertCircle aria-hidden="true" />
                <AlertDescription>Repository settings changed while you were editing. Load the latest routes to continue.</AlertDescription>
              </Alert>
            ) : error && (
              <Alert variant="destructive">
                <AlertCircle aria-hidden="true" />
                <AlertDescription>{error}</AlertDescription>
              </Alert>
            )}
            {routes.length === 0 ? (
              <Empty className="min-h-52 border bg-muted/35">
                <EmptyHeader>
                  <EmptyMedia variant="icon"><GitBranch aria-hidden="true" /></EmptyMedia>
                  <EmptyTitle>No repository routes</EmptyTitle>
                  <EmptyDescription>{settings.awaiting_routes ? "Add a route to enable dispatch." : "Add a route to direct issues by label."}</EmptyDescription>
                </EmptyHeader>
                <Button type="button" variant="outline" onClick={addRoute} disabled={pending || stale}>
                  <Plus aria-hidden="true" /> Add route
                </Button>
              </Empty>
            ) : (
              <div className="grid divide-y rounded-lg border">
                {routes.map((route, index) => (
                  <fieldset key={route.id} aria-label={`Repository route ${index + 1}`} disabled={pending || stale}
                    className="grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-end gap-3 px-3 py-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)_auto]">
                    <Field className="col-span-full min-w-0 gap-1.5 sm:col-span-1">
                      <FieldLabel htmlFor={`route-label-${index}`}>Linear label</FieldLabel>
                      <Input id={`route-label-${index}`} value={route.label} onChange={(event) => editRoute(route.id, "label", event.target.value)}
                        autoFocus={route.id.startsWith("new-")}
                        placeholder="repo:api" autoComplete="off" maxLength={200} required />
                    </Field>
                    <Field className="min-w-0 gap-1.5">
                      <FieldLabel htmlFor={`route-repository-${index}`}>GitHub repository</FieldLabel>
                      <Input id={`route-repository-${index}`} value={route.repository} onChange={(event) => editRoute(route.id, "repository", event.target.value)}
                        placeholder="owner/repo" autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={170} required />
                    </Field>
                    <Button type="button" variant="ghost" size="icon" aria-label={`Remove route ${route.label || index + 1}`}
                      onClick={() => updateRoutes(routes.filter(({ id }) => id !== route.id))}>
                      <Trash2 aria-hidden="true" />
                    </Button>
                  </fieldset>
                ))}
              </div>
            )}
          </CardContent>
          <Separator />
          <CardFooter className="flex flex-wrap justify-between gap-3 px-5 py-3">
            <p className="text-sm text-muted-foreground" role="status">
              {message || (draft ? routes.length === 0 ? "Saving an empty list pauses dispatch." : "Unsaved changes" : settings.source === "workflow" ? "Loaded from workflow configuration." : "")}
            </p>
            <div className="ml-auto flex flex-wrap gap-2">
              {draft && <Button type="button" variant="ghost" onClick={discardDraft} disabled={pending}>
                {stale ? "Load latest routes" : "Discard changes"}
              </Button>}
              <Button type="submit" disabled={!canSave || pending}>
                {pending && <Spinner aria-hidden="true" />}
                {pending ? "Saving…" : "Save routes"}
              </Button>
            </div>
          </CardFooter>
        </form>
      )}
    </Card>
  )
}
