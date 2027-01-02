import type { Config } from "./config.ts"
import { request, ControllerError } from "./client.ts"
import { formatTarget, renderStatus } from "./render.ts"

export interface ToolResult {
  title: string
  output: string
  metadata?: Record<string, unknown>
}

export interface HandlerDeps {
  fetchImpl?: typeof fetch
}

const STATUS_TOOL = "strimserver_status"
const ARM_TOOL = "strimserver_timer_arm"
const CLEAR_TOOL = "strimserver_timer_clear"
const EGRESS_START_TOOL = "strimserver_egress_start"

const INVALID_STATUS_PREFIX = "controller returned an invalid status response: "

function messageOf(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

function prefixed(tool: string, message: string): Error {
  return new Error(`${tool}: ${message}`)
}

export async function runStatus(cfg: Config, deps?: HandlerDeps): Promise<ToolResult> {
  try {
    let raw: Awaited<ReturnType<typeof request>>
    try {
      raw = await request({
        controllerUrl: cfg.controllerUrl,
        token: cfg.token,
        tls: cfg.tls,
        timeoutMs: cfg.requestTimeoutMs,
        method: "GET",
        path: "/status",
        wantJson: true,
        retryTransport: true,
        fetchImpl: deps?.fetchImpl,
      })
    } catch (err) {
      if (err instanceof ControllerError) return statusError(err)
      throw err
    }

    const summary = renderStatus(raw.json)
    if (!summary.ok) {
      const message = INVALID_STATUS_PREFIX + summary.detail
      return {
        title: STATUS_TOOL,
        output: `${STATUS_TOOL}: ${message}`,
        metadata: { reachable: true, ok: false, error: message },
      }
    }

    const serialized = JSON.stringify(raw.json)
    const statusTruncated = new TextEncoder().encode(serialized).length > 65536
    return {
      title: STATUS_TOOL,
      output: summary.text,
      metadata: {
        reachable: true,
        ok: true,
        timerPresent: summary.timer.present,
        status: statusTruncated ? null : (raw.json as Record<string, unknown>),
        statusTruncated,
      },
    }
  } catch (err) {
    const message = INVALID_STATUS_PREFIX + messageOf(err)
    return {
      title: STATUS_TOOL,
      output: `${STATUS_TOOL}: ${message}`,
      metadata: { reachable: true, ok: false, error: message },
    }
  }
}

function statusError(err: ControllerError): ToolResult {
  if (err.errorClass === "transport") {
    return {
      title: STATUS_TOOL,
      output: `${STATUS_TOOL}: ${err.message}. No timer data available.`,
      metadata: { reachable: false, ok: false, error: err.message },
    }
  }
  return {
    title: STATUS_TOOL,
    output: `${STATUS_TOOL}: ${err.message}`,
    metadata: { reachable: true, ok: false, error: err.message },
  }
}

async function control(cfg: Config, deps: HandlerDeps | undefined, body: unknown) {
  return request({
    controllerUrl: cfg.controllerUrl,
    token: cfg.token,
    tls: cfg.tls,
    timeoutMs: cfg.requestTimeoutMs,
    method: "POST",
    path: "/control",
    body,
    wantJson: false,
    fetchImpl: deps?.fetchImpl,
  })
}

export async function runArm(
  cfg: Config,
  durationSec: number,
  deps?: HandlerDeps,
): Promise<ToolResult> {
  try {
    await control(cfg, deps, { component: "timer", action: "arm", durationSec })
  } catch (err) {
    throw prefixed(ARM_TOOL, messageOf(err))
  }
  return {
    title: ARM_TOOL,
    output: `Timer armed for ${formatTarget(durationSec)} (${durationSec}s). It will count down only once egress is running; it does not start egress.`,
  }
}

export async function runClear(cfg: Config, deps?: HandlerDeps): Promise<ToolResult> {
  try {
    await control(cfg, deps, { component: "timer", action: "clear" })
  } catch (err) {
    throw prefixed(CLEAR_TOOL, messageOf(err))
  }
  return {
    title: CLEAR_TOOL,
    output: "Timer cleared. Egress was not changed.",
  }
}

export async function runEgressStart(
  cfg: Config,
  durationSec: number | undefined,
  deps?: HandlerDeps,
): Promise<ToolResult> {
  if (durationSec === undefined) {
    try {
      await control(cfg, deps, { component: "egress", action: "start" })
    } catch (err) {
      throw prefixed(EGRESS_START_TOOL, messageOf(err))
    }
    return { title: EGRESS_START_TOOL, output: "Egress start requested." }
  }

  let preflight: Awaited<ReturnType<typeof request>>
  try {
    preflight = await request({
      controllerUrl: cfg.controllerUrl,
      token: cfg.token,
      tls: cfg.tls,
      timeoutMs: cfg.requestTimeoutMs,
      method: "GET",
      path: "/status",
      wantJson: true,
      fetchImpl: deps?.fetchImpl,
    })
  } catch (err) {
    throw prefixed(EGRESS_START_TOOL, messageOf(err))
  }

  const summary = renderStatus(preflight.json)
  if (!summary.ok) {
    throw prefixed(EGRESS_START_TOOL, INVALID_STATUS_PREFIX + summary.detail)
  }

  const kind = summary.timer.rawState.kind
  if (kind === "absent") {
    throw prefixed(
      EGRESS_START_TOOL,
      "controller predates the timer wire (no timer in /status); the duration start was not sent. Use a plain egress start or upgrade the controller.",
    )
  }
  if (kind !== "string") {
    throw prefixed(
      EGRESS_START_TOOL,
      `controller timer is present but malformed (${kind}); the duration start was not sent.`,
    )
  }

  try {
    await control(cfg, deps, { component: "egress", action: "start", durationSec })
  } catch (err) {
    throw prefixed(EGRESS_START_TOOL, messageOf(err))
  }
  return {
    title: EGRESS_START_TOOL,
    output: `Egress start requested with a ${formatTarget(durationSec)} timer.`,
  }
}
