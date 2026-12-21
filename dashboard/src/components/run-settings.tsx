import { AlertCircle, ArrowUpRight, Plus, Trash2 } from "lucide-react"
import { useRef, useState, type FormEvent, type ReactNode } from "react"

import { ApiError, request, type RunSettings, type RunSettingsValues } from "@/api"
import { Alert, AlertDescription } from "./ui/alert"
import { Button } from "./ui/button"
import { Field, FieldDescription, FieldLabel } from "./ui/field"
import { Input } from "./ui/input"
import { Skeleton } from "./ui/skeleton"

type NumericKey = Exclude<keyof RunSettingsValues, "codex_model" | "max_concurrent_agents_by_state">
type BudgetKey = "max_tokens_per_run" | "max_daily_tokens" | "max_total_tokens"
type InputKey = NumericKey | "codex_model"

type NumericField = {
  label: string
  min?: number
  max?: number
  description?: string
} & (
  | { key: BudgetKey; optional: true }
  | { key: Exclude<NumericKey, BudgetKey>; optional?: false }
)

const budgets: NumericField[] = [
  { key: "max_tokens_per_run", label: "Per-run token cap", optional: true },
  { key: "max_daily_tokens", label: "Daily token cap (UTC)", optional: true },
  { key: "max_total_tokens", label: "Service-wide token cap", optional: true },
]

const dispatch: NumericField[] = [
  { key: "max_concurrent_agents", label: "Maximum concurrent runs", min: 0, description: "Set to 0 to pause new starts." },
  { key: "max_turns", label: "Maximum turns per run", min: 0, max: 4_294_967_295, description: "Set to 0 for unlimited turns. Token caps still apply." },
  { key: "max_runs_per_issue", label: "Maximum runs per issue", max: 4_294_967_295, description: "Includes retries and continuations. The issue goes on hold at this limit." },
  { key: "poll_interval_ms", label: "Tracker poll interval (ms)" },
  { key: "max_retry_backoff_ms", label: "Maximum retry delay (ms)" },
]

const timeouts: NumericField[] = [
  { key: "read_timeout_ms", label: "Codex response timeout (ms)" },
  { key: "turn_timeout_ms", label: "Codex turn timeout (ms)" },
  { key: "stall_timeout_ms", label: "Inactivity timeout (ms)", min: Number.MIN_SAFE_INTEGER, description: "Set to 0 to disable." },
  { key: "hook_timeout_ms", label: "Workspace hook timeout (ms)" },
]

interface StateLimit {
  id: string
  name: string
  value: string
}

interface Draft {
  version: string
  fields: Partial<Record<InputKey, string>>
  stateLimits?: StateLimit[]
}

function Card({ title, id, children, description }: {
  title: string
  id: string
  children: ReactNode
  description?: string
}) {
  return <section className="panel settings-card" aria-labelledby={id}>
    <header className="panel-heading">
      <div>
        <h2 id={id}>{title}</h2>
        {description && <p>{description}</p>}
      </div>
    </header>
    <div className="settings-fields">{children}</div>
  </section>
}

export function RunSettingsPanel({ configuration, connected, onReload, onUnauthorized, heading }: {
  configuration: RunSettings | undefined
  connected: boolean
  onReload: () => void
  onUnauthorized: () => void
  heading: (action?: ReactNode) => ReactNode
}) {
  const [draft, setDraft] = useState<Draft | null>(null)
  const [lastSave, setLastSave] = useState<RunSettings | null>(null)
  const [pending, setPending] = useState(false)
  const [message, setMessage] = useState("")
  const [error, setError] = useState("")
  const rowId = useRef(0)
  const settings = lastSave && (!configuration || Date.parse(lastSave.generated_at) >= Date.parse(configuration.generated_at))
    ? lastSave
    : configuration
  const stale = Boolean(draft && draft.version !== settings?.version)

  if (!settings) return <>{heading()}<div className="panel p-6">
    {connected
      ? <p className="text-sm text-muted-foreground">Run settings are unavailable on this service.</p>
      : <Skeleton className="h-12 w-full" role="status" aria-label="Loading run settings" />}
  </div></>

  const defaults = settings.values
  const version = draft?.version ?? settings.version
  const stateLimits = draft?.stateLimits ?? Object.entries(defaults.max_concurrent_agents_by_state)
    .map(([name, value]) => ({
      id: `saved-${name}`,
      name: settings.active_states.find((state) => state.trim().toLowerCase() === name) ?? name,
      value: String(value),
    }))

  function edit(key: InputKey, value: string) {
    setDraft({ ...draft, version, fields: { ...draft?.fields, [key]: value } })
    setError("")
    setMessage("")
  }

  function editLimits(next: StateLimit[]) {
    setDraft({ version, fields: draft?.fields ?? {}, stateLimits: next })
    setError("")
    setMessage("")
  }

  function discard() {
    setDraft(null)
    setError("")
    setMessage("")
    onReload()
  }

  async function save(changes: Partial<RunSettingsValues> | null) {
    if (pending || stale || !connected) return
    setPending(true)
    setError("")
    setMessage("")
    try {
      const saved = await request<RunSettings>("settings/run", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ version, changes }),
      })
      setLastSave(saved)
      setDraft(null)
      setMessage(changes === null ? "Workflow defaults restored." : "Settings saved.")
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

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (!draft) return
    const changes: Partial<RunSettingsValues> = {}
    for (const field of [...budgets, ...dispatch, ...timeouts]) {
      const raw = draft.fields[field.key]
      if (raw === undefined) continue
      if (field.optional && !raw.trim()) {
        changes[field.key] = null
        continue
      }
      const value = Number(raw)
      if (!raw.trim() || !Number.isSafeInteger(value) || value < (field.min ?? (field.optional ? 0 : 1)) || value > (field.max ?? Number.MAX_SAFE_INTEGER)) {
        setError(`Enter a valid whole number for ${field.label.toLowerCase()}.`)
        return
      }
      changes[field.key] = value
    }
    if (draft.fields.codex_model !== undefined) {
      changes.codex_model = draft.fields.codex_model.trim() || null
    }
    if (draft.stateLimits) {
      const entries = new Map<string, number>()
      for (const row of draft.stateLimits) {
        const name = row.name.trim().toLowerCase()
        const value = Number(row.value)
        if (!name || entries.has(name) || !Number.isSafeInteger(value) || value < 1) {
          setError("Set one positive concurrency limit per state.")
          return
        }
        entries.set(name, value)
      }
      changes.max_concurrent_agents_by_state = Object.fromEntries(entries)
    }
    void save(changes)
  }

  function numericFields(fields: NumericField[]) {
    return fields.map(({ key, label, min, max, optional, description }) => (
      <Field key={key} className="gap-1.5">
        <FieldLabel htmlFor={`setting-${key}`}>{label}</FieldLabel>
        <Input id={`setting-${key}`} type="number" inputMode="numeric" step="1" min={min ?? (optional ? 0 : 1)}
          max={max} required={!optional}
          aria-describedby={description ? `description-${key}` : undefined}
          placeholder={optional ? "Unlimited" : undefined}
          value={draft?.fields[key] ?? defaults[key] ?? ""}
          onChange={(event) => edit(key, event.target.value)} />
        {description && <FieldDescription id={`description-${key}`}>{description}</FieldDescription>}
      </Field>
    ))
  }

  return <>
    {heading(<div className="flex flex-wrap items-center gap-2">
      {draft && <Button type="button" variant="ghost" disabled={pending} onClick={discard}>
        {stale ? "Load latest settings" : "Discard changes"}
      </Button>}
      <Button type="submit" form="run-settings" className="surface-action"
        disabled={!draft || pending || stale || !connected}>
        {pending ? "Saving…" : "Save changes"}
      </Button>
    </div>)}
    {stale || error ? <Alert variant={stale ? "default" : "destructive"} className="mb-4">
      <AlertCircle aria-hidden="true" />
      <AlertDescription>{stale ? "Settings changed while you were editing. Load the latest settings to continue." : error}</AlertDescription>
    </Alert> : null}
    <p role="status" className={message ? "mb-4 text-sm tone-mint" : "sr-only"}>{message}</p>
    <form id="run-settings" onSubmit={submit}>
      <fieldset className="settings-grid" disabled={pending || stale || !connected}>
        <Card title="Token budgets" id="settings-tokens"
          description="Leave a cap blank for unlimited usage. A new per-run cap applies when a run starts.">
          {numericFields(budgets)}
        </Card>
        <Card title="Dispatch and retries" id="settings-dispatch">
          {numericFields(dispatch)}
        </Card>
        <Card title="Codex and workspace" id="settings-codex">
          <Field className="gap-1.5">
            <FieldLabel htmlFor="setting-codex-model">Codex model</FieldLabel>
            <Input id="setting-codex-model" placeholder="Codex default" autoComplete="off" spellCheck={false}
              maxLength={200} aria-describedby="description-codex-model"
              value={draft?.fields.codex_model ?? defaults.codex_model ?? ""}
              onChange={(event) => edit("codex_model", event.target.value)} />
            <FieldDescription id="description-codex-model">Used for new Codex sessions.</FieldDescription>
          </Field>
          {numericFields(timeouts)}
        </Card>
        <Card title="Concurrency by state" id="settings-states"
          description="Limit how many runs can start in each Linear state.">
          <datalist id="settings-active-states">
            {settings.active_states.map((state) => <option key={state} value={state} />)}
          </datalist>
          {stateLimits.map((row, index) => <div className="settings-state-row" key={row.id}>
            <Field className="gap-1.5">
              <FieldLabel htmlFor={`limit-state-${row.id}`}>State</FieldLabel>
              <Input id={`limit-state-${row.id}`} value={row.name} list="settings-active-states" maxLength={200}
                required onChange={(event) => editLimits(stateLimits.map((item) => item.id === row.id ? { ...item, name: event.target.value } : item))} />
            </Field>
            <Field className="gap-1.5">
              <FieldLabel htmlFor={`limit-value-${row.id}`}>Runs</FieldLabel>
              <Input id={`limit-value-${row.id}`} value={row.value} type="number" min="1"
                step="1" required onChange={(event) => editLimits(stateLimits.map((item) => item.id === row.id ? { ...item, value: event.target.value } : item))} />
            </Field>
            <Button type="button" variant="ghost" size="icon" aria-label={`Remove limit for ${row.name || `state ${index + 1}`}`}
              onClick={() => editLimits(stateLimits.filter((item) => item.id !== row.id))}><Trash2 aria-hidden="true" /></Button>
          </div>)}
          <Button type="button" variant="secondary" size="sm" className="self-start"
            onClick={() => editLimits([...stateLimits, { id: `new-${rowId.current++}`, name: "", value: "" }])}>
            <Plus aria-hidden="true" /> Add state limit
          </Button>
        </Card>
      </fieldset>
    </form>
    <footer className="settings-footer">
      <a href="#repositories" className="inline-flex items-center gap-1.5 text-sm text-muted-foreground hover:text-foreground">
        Repository routes <ArrowUpRight size={14} aria-hidden="true" />
      </a>
      <Button type="button" variant="ghost" size="sm" disabled={pending || Boolean(draft) || !connected || !settings.overridden.length}
        onClick={() => void save(null)}>Restore workflow defaults</Button>
    </footer>
  </>
}
