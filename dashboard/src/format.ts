const integer = new Intl.NumberFormat()
const compact = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 })
const clock = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", second: "2-digit" })
const eventNames = Object.fromEntries([
  ["session_started", "Session started"],
  ["startup_failed", "Startup failed"],
  ["turn_started", "Turn started"],
  ["turn_completed", "Turn completed"],
  ["turn_failed", "Turn failed"],
  ["turn_cancelled", "Turn cancelled"],
  ["turn_ended_with_error", "Turn ended with error"],
  ["turn_input_required", "Input required"],
  ["approval_auto_approved", "Approval granted"],
  ["unsupported_tool_call", "Unsupported tool call"],
  ["notification", "Agent notification"],
  ["other_message", "Agent message"],
  ["malformed", "Malformed message"],
  ["retry_scheduled", "Retry scheduled"],
  ["dispatch", "Issue dispatched"],
  ["worker_exit", "Worker exited"],
])

export function number(value?: number | null, shorten = false) {
  if (value == null || !Number.isFinite(value)) return "—"
  return (shorten && value >= 10_000 ? compact : integer).format(value)
}

export function duration(value?: number | null) {
  if (value == null || !Number.isFinite(value)) return "—"
  const seconds = Math.max(0, Math.floor(value))
  const days = Math.floor(seconds / 86_400)
  const hours = Math.floor(seconds / 3600) % 24
  const minutes = Math.floor(seconds / 60) % 60
  if (days) return `${days}d ${hours}h`
  if (hours) return `${hours}h ${minutes}m`
  if (minutes) return `${minutes}m ${seconds % 60}s`
  return `${seconds}s`
}

export function time(value?: string | null) {
  if (!value || !Number.isFinite(Date.parse(value))) return "—"
  return clock.format(new Date(value))
}

export function age(value: string | null | undefined, now: number) {
  return value ? duration((now - Date.parse(value)) / 1000) : "—"
}

export function retryDelay(value: string, now: number) {
  const seconds = (Date.parse(value) - now) / 1000
  return seconds <= 0 ? "Due now" : `In ${duration(Math.ceil(seconds))}`
}

export function eventLabel(event?: string | null) {
  if (!event) return "Waiting for agent"
  if (Object.hasOwn(eventNames, event)) return eventNames[event]
  return event.replace(/[_/]/g, " ").replace(/^./, (letter) => letter.toUpperCase())
}
