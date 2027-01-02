export type TimerStateName = "idle" | "armed" | "running" | "expired"
export type TimerState = TimerStateName | "unknown"
export type RawTimerKind = "absent" | "invalid" | "missing" | "non-string" | "string"
export interface RawTimerState { kind: RawTimerKind; value?: string }
export interface NormalizedTimer {
  state: TimerState
  targetSec: number
  remainingSec: number
  present: boolean
  rawState: RawTimerState
}
export type EgressState = "running" | "starting" | "stopping" | "stopped" | "unknown"
export type StatusSummary =
  | { ok: true; text: string; timer: NormalizedTimer }
  | { ok: false; detail: string }

const TIMER_STATE_NAMES: ReadonlySet<string> = new Set<TimerStateName>(["idle", "armed", "running", "expired"])
const EGRESS_STAGE_NAMES = ["scale_and_egress", "single_stage_egress"] as const
const EGRESS_PRIORITY: Record<EgressState, number> = {
  running: 0,
  starting: 1,
  stopping: 2,
  stopped: 3,
  unknown: 4,
}

const hasOwn = (obj: object, key: PropertyKey): boolean =>
  Object.prototype.hasOwnProperty.call(obj, key)

export function isPlainObject(v: unknown): v is Record<string, unknown> {
  if (v === null || typeof v !== "object" || Array.isArray(v)) return false
  const proto = Object.getPrototypeOf(v)
  return proto === Object.prototype || proto === null
}

function toSec(v: unknown): number {
  return typeof v === "number" && Number.isFinite(v) && v >= 0 ? Math.trunc(v) : 0
}

function isTimerStateName(value: string): value is TimerStateName {
  return TIMER_STATE_NAMES.has(value)
}

export function normalizeTimer(status: unknown): NormalizedTimer {
  if (!isPlainObject(status) || !hasOwn(status, "timer")) {
    return {
      state: "idle",
      targetSec: 0,
      remainingSec: 0,
      present: false,
      rawState: { kind: "absent" },
    }
  }

  const raw = status.timer
  if (!isPlainObject(raw)) {
    return {
      state: "unknown",
      targetSec: 0,
      remainingSec: 0,
      present: true,
      rawState: { kind: "invalid" },
    }
  }

  const { rawState, state } = readRawTimerState(raw)
  const targetSec = toSec(raw.targetSec)
  const remainingSec = clampRemaining(state, toSec(raw.remainingSec), targetSec)

  return { state, targetSec, remainingSec, present: true, rawState }
}

function readRawTimerState(raw: Record<string, unknown>): { rawState: RawTimerState; state: TimerState } {
  if (!hasOwn(raw, "state")) return { rawState: { kind: "missing" }, state: "unknown" }
  if (typeof raw.state !== "string") return { rawState: { kind: "non-string" }, state: "unknown" }
  return {
    rawState: { kind: "string", value: raw.state },
    state: isTimerStateName(raw.state) ? raw.state : "unknown",
  }
}

function clampRemaining(state: TimerState, remaining: number, target: number): number {
  switch (state) {
    case "running":
    case "armed":
      return Math.min(Math.max(remaining, 0), target)
    case "idle":
    case "expired":
      return 0
    default:
      return Math.min(Math.max(remaining, 0), Math.max(target, 0))
  }
}

export function formatTarget(sec: number): string {
  if (!Number.isFinite(sec) || sec <= 0) return "0m"
  const total = Math.floor(sec)
  const hours = Math.floor(total / 3600)
  const minutes = Math.floor((total % 3600) / 60)
  const seconds = total % 60
  const parts: string[] = []
  if (hours > 0) {
    parts.push(`${hours}h`)
    parts.push(`${pad2(minutes)}m`)
  } else if (minutes > 0) {
    parts.push(`${minutes}m`)
  }
  if (seconds > 0) {
    parts.push(hours > 0 || minutes > 0 ? `${pad2(seconds)}s` : `${seconds}s`)
  }
  return parts.join(" ")
}

function pad2(n: number): string {
  return String(n).padStart(2, "0")
}

export function formatCountdown(sec: number): string {
  const total = Math.max(0, Math.floor(Number.isFinite(sec) ? sec : 0))
  if (total >= 3600) {
    return `${Math.floor(total / 3600)}:${pad2(Math.floor((total % 3600) / 60))}:${pad2(total % 60)}`
  }
  return `${Math.floor(total / 60)}:${pad2(total % 60)}`
}

export function sanitizeState(raw: string): string {
  let escaped = ""
  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i)
    if (code === 0x0a) {
      escaped += "\\n"
    } else if (code === 0x09) {
      escaped += "\\t"
    } else if (code < 0x20) {
      escaped += "\\x" + code.toString(16).toUpperCase().padStart(2, "0")
    } else {
      escaped += raw[i]
    }
  }
  return escaped.length > 64 ? escaped.slice(0, 64) + "…" : escaped
}

function stageEgressState(stage: unknown): EgressState {
  if (!isPlainObject(stage)) return "unknown"
  if (typeof stage.desired !== "string" || typeof stage.actual !== "string") return "unknown"
  const { desired, actual } = stage
  if (desired === "running" && actual === "running") return "running"
  if (desired === "running" && actual === "stopped") return "starting"
  if (desired === "stopped" && actual === "running") return "stopping"
  if (desired === "stopped" && actual === "stopped") return "stopped"
  return "unknown"
}

export function aggregateEgress(status: Record<string, unknown>): EgressState {
  const stages = isPlainObject(status.stages) ? status.stages : undefined
  let worst: EgressState = "unknown"
  for (const name of EGRESS_STAGE_NAMES) {
    const candidate = stageEgressState(stages ? stages[name] : undefined)
    if (EGRESS_PRIORITY[candidate] < EGRESS_PRIORITY[worst]) worst = candidate
  }
  return worst
}

export function renderTimerLine(timer: NormalizedTimer): string {
  if (timer.rawState.kind === "absent") return "timer: idle (controller reports no timer)"

  switch (timer.state) {
    case "idle":
      return "timer: idle"
    case "armed":
      return `timer: armed, target ${formatTarget(timer.targetSec)} (not counting until egress runs)`
    case "running":
      return `timer: running, ${formatCountdown(timer.remainingSec)} remaining of ${formatTarget(timer.targetSec)}`
    case "expired":
      return `timer: expired, stop committed (0:00 of ${formatTarget(timer.targetSec)}); start egress to resume`
    default:
      return renderUnknownTimerLine(timer)
  }
}

function renderUnknownTimerLine(timer: NormalizedTimer): string {
  const target = `target ${formatTarget(timer.targetSec)}`
  switch (timer.rawState.kind) {
    case "string":
      return `timer: unknown (state="${sanitizeState(timer.rawState.value ?? "")}"), ${target}`
    case "missing":
      return `timer: unknown (state=<missing>), ${target}`
    case "non-string":
      return `timer: unknown (state=<non-string>), ${target}`
    default:
      return "timer: unknown (state=<invalid>)"
  }
}

export function renderStatus(status: unknown): StatusSummary {
  if (!isPlainObject(status)) return { ok: false, detail: "status is not a JSON object" }
  if (!isPlainObject(status.paths)) return { ok: false, detail: "paths is not an object" }
  if (!isPlainObject(status.stages)) return { ok: false, detail: "stages is not an object" }

  for (const key of Object.keys(status.paths)) {
    if (typeof status.paths[key] !== "string") {
      return { ok: false, detail: `paths.${key} is not a string` }
    }
  }
  for (const key of Object.keys(status.stages)) {
    const stage = status.stages[key]
    if (!isPlainObject(stage)) return { ok: false, detail: `stages.${key} is not an object` }
    if (typeof stage.actual !== "string") {
      return { ok: false, detail: `stages.${key}.actual is not a string` }
    }
  }

  const timer = normalizeTimer(status)
  const text = "egress: " + aggregateEgress(status) + "\n" + renderTimerLine(timer)
  return { ok: true, text, timer }
}
