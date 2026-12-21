import { useEffect, useState } from "react"

export interface Tokens {
  input_tokens: number
  output_tokens: number
  total_tokens: number
}

export interface IssueSummary {
  issue_id: string
  issue_identifier: string
  issue_title?: string
  issue_url?: string | null
  repository?: string | null
}

export interface RunningIssue extends IssueSummary {
  state: string
  session_id?: string | null
  output_id?: string
  model?: string | null
  stopping?: boolean
  turn_count: number
  last_event?: string | null
  last_message?: string | null
  started_at: string
  last_event_at?: string | null
  tokens: Tokens
}

export interface CompletedSession extends IssueSummary {
  session_id: string
  output_id?: string
  model?: string | null
  ended_at: string
  seconds_running: number
  outcome: string
  tokens: Tokens
}

export interface SessionFailureSummary {
  id: string
  output_id?: string
  issue_identifier: string
  session_id?: string | null
  attempt: number
  started_at: string
  ended_at: string
  stage: string
  reason: string
}

export interface SessionFailure extends SessionFailureSummary {
  entries: { at: string; message: string }[]
}

export interface OutputEntry {
  sequence: number
  at: string
  kind: "message" | "command" | "change" | "tool"
  label: string | null
  text: string
  exit_code: number | null
  complete: boolean
  truncated: boolean
}

export interface SessionTranscript {
  entries: OutputEntry[]
  revision: number
  truncated: boolean
}

export interface UsageHistory {
  started_at: string
  bucket_seconds: number
  points: { start: number; tokens: Tokens }[]
}

export interface RetryingIssue extends IssueSummary {
  attempt: number
  due_at: string
  error?: string | null
  expedited?: boolean
  delivery?: boolean
  held?: boolean
}

export type WorkspaceCleanup =
  | { status: "running" | "failed" }
  | { status: "done"; report: { cleaned: number; skipped: number; failed: number } }

export interface ActivityEvent {
  at: string
  event: string
  message?: string | null
  issue_identifier?: string | null
}

export interface DispatchQueueSnapshot {
  captured_at: string
  stale: boolean
  count: number
  urgent_count?: number
  repository_blocked?: number
  issues: (IssueSummary & { state: string; priority?: number | null })[]
}

export interface RunFlow {
  started: number
  ended: number
  window_seconds: number
}

export interface RepositorySettings {
  version: string
  source: "dashboard" | "workflow" | "default"
  awaiting_routes: boolean
  required_labels: string[]
}

export interface RepositoryConfiguration {
  generated_at: string
  repository_routes: Record<string, string>
  repository_settings: RepositorySettings
}

export interface RunSettingsValues {
  max_tokens_per_run: number | null
  max_daily_tokens: number | null
  max_total_tokens: number | null
  max_concurrent_agents: number
  max_concurrent_agents_by_state: Record<string, number>
  max_turns: number
  max_runs_per_issue: number
  max_retry_backoff_ms: number
  poll_interval_ms: number
  hook_timeout_ms: number
  read_timeout_ms: number
  turn_timeout_ms: number
  stall_timeout_ms: number
  codex_model: string | null
}

export interface RunSettings {
  generated_at: string
  version: string
  values: RunSettingsValues
  active_states: string[]
  overridden: (keyof RunSettingsValues)[]
}

export interface Snapshot {
  generated_at: string
  counts: { running: number; retrying: number }
  dispatch_paused?: boolean
  dispatch_queue?: DispatchQueueSnapshot | null
  run_flow?: RunFlow
  running: RunningIssue[]
  retrying: RetryingIssue[]
  codex_totals: Tokens & { seconds_running: number }
  completed_sessions?: CompletedSession[]
  failed_sessions?: SessionFailureSummary[]
  output_ids?: string[]
  failure_log_storage_error?: string | null
  usage_history?: UsageHistory
  rate_limits?: unknown
  auth_required?: boolean
  chat_available?: boolean
  health?: {
    status: "starting" | "healthy" | "degraded"
    last_poll_at?: string | null
    last_error?: string | null
    tracker: string
    tracker_scope?: "project" | "workspace"
    poll_interval_ms: number
  }
  limits?: {
    max_concurrent_agents: number
    max_total_tokens?: number | null
    max_daily_tokens?: number | null
    max_tokens_per_run?: number | null
    daily_tokens?: number
    budget_day?: string
  }
  recent_events?: ActivityEvent[]
  repository_routes?: Record<string, string>
  repository_settings?: RepositorySettings
  run_settings?: RunSettings
  workspace_cleanup?: WorkspaceCleanup | null
}

export interface IssueDetails extends Partial<IssueSummary> {
  issue_identifier: string
  status: string
  tracked?: { state?: string }
  workspace?: { path?: string | null } | null
  attempts?: { restart_count?: number | null; current_retry_attempt?: number | null }
  running?: RunningIssue | null
  retry?: RetryingIssue | null
  recent_events?: ActivityEvent[]
  last_error?: string | null
  latest_failure_id?: string | null
}

export class ApiError extends Error {
  constructor(readonly status: number, message: string) {
    super(message)
  }
}

export async function request<T>(path: string, init: RequestInit = {}, timeoutMs = 10_000): Promise<T> {
  const timeout = AbortSignal.timeout(timeoutMs)
  const response = await fetch(`/api/v1/${path}`, {
    ...init,
    credentials: "same-origin",
    cache: "no-store",
    headers: { Accept: "application/json", ...init.headers },
    signal: init.signal ? AbortSignal.any([init.signal, timeout]) : timeout,
  })
  if (!response.ok) {
    const error = await response.json().catch(() => null)
    const message = error?.error?.message
    const fallback = response.status >= 500
      ? `The dashboard API is unavailable (HTTP ${response.status}).`
      : `Request failed (HTTP ${response.status}).`
    throw new ApiError(response.status, typeof message === "string" ? message : fallback)
  }
  if (response.status === 204) return undefined as T
  return await response.json() as T
}

export interface Resource<T> {
  path: string | null
  data: T | null
  error: Error | null
  status: "loading" | "ready" | "error" | "unauthorized"
}

export function useResource<T>(path: string | null, revision = 0, pollMs: number | null = 4_000): Resource<T> {
  const [resource, setResource] = useState<Resource<T>>({ path, data: null, error: null, status: "loading" })
  useEffect(() => {
    if (!path) {
      setResource({ path, data: null, error: null, status: "loading" })
      return
    }
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    let pending = false
    let unauthorized = false
    let delay = pollMs ?? 4_000

    async function load() {
      if (!path || pending || unauthorized || document.hidden || controller.signal.aborted) return
      clearTimeout(timer)
      pending = true
      try {
        const data = await request<T>(path, { signal: controller.signal })
        if (controller.signal.aborted) return
        delay = pollMs ?? 4_000
        setResource({ path, data, error: null, status: "ready" })
      } catch (cause) {
        if (controller.signal.aborted) return
        unauthorized = cause instanceof ApiError && cause.status === 401
        const error = cause instanceof ApiError ? cause : new Error("Couldn’t reach Symphony. Check the connection and try again.")
        delay = Math.min(delay * 2, 30_000)
        setResource((previous) => ({
          path,
          data: !unauthorized && previous.path === path ? previous.data : null,
          error,
          status: unauthorized ? "unauthorized" : "error",
        }))
      } finally {
        pending = false
        if (pollMs !== null && !unauthorized && !document.hidden && !controller.signal.aborted) {
          timer = setTimeout(load, delay)
        }
      }
    }

    void load()
    document.addEventListener("visibilitychange", load)
    window.addEventListener("online", load)
    return () => {
      controller.abort()
      clearTimeout(timer)
      document.removeEventListener("visibilitychange", load)
      window.removeEventListener("online", load)
    }
  }, [path, revision, pollMs])

  return path === resource.path ? resource : { path, data: null, error: null, status: "loading" }
}

export function safeLink(value?: string | null): string | undefined {
  if (!value) return
  try {
    const url = new URL(value)
    if ((url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password) {
      return url.href
    }
  } catch {
    return
  }
}
