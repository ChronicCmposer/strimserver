import { tool, type Plugin } from "@opencode-ai/plugin"

import { normalizeConfig } from "./config.ts"
import { runArm, runClear, runEgressStart, runStatus } from "./handlers.ts"

const DURATION_SCHEMA = tool.schema.number().int().min(1).max(604800)

const STATUS_DESCRIPTION = [
  "Read the strimserver controller's egress and timer state.",
  "Reports the two egress stages (scale_and_egress and single_stage_egress) and the timer",
  "(idle, armed, running, or expired) with its target and remaining time.",
  "The controller is authoritative: never estimate or guess the countdown from wall-clock time;",
  "always call this tool for the current value.",
  "A controller that reports no timer is treated as idle.",
  "A transport failure means the controller is unreachable; an HTTP, decode, or response-shape",
  "failure is a controller error, not an unreachable host.",
  "This tool never throws.",
].join(" ")

const ARM_DESCRIPTION = [
  "Set the timer target to durationSec seconds (1..604800).",
  "Arming does NOT start a stopped stream — it only sets the target; the timer counts down",
  "only once egress is running.",
  "Arming while a timer is running restarts the countdown from the new target.",
  "If the timer is expired but egress is still running, arming cancels the committed stop and",
  "counts down from now.",
  "If egress is stopped, arming just sets the target and waits.",
  "To stream for N seconds starting from a stopped stream, use strimserver_egress_start with",
  "durationSec instead.",
  "The controller enforces the deadline.",
].join(" ")

const CLEAR_DESCRIPTION = [
  "Clear the timer target.",
  "Idempotent: clearing when no timer is set is a no-op success.",
  "Clearing does not resume egress and does not cancel an already-committed stop.",
  "Because this is an explicit clear, it suppresses the environment-default auto-arm until an",
  "explicit arm, an explicit egress start, or an egress stop from another client.",
].join(" ")

const EGRESS_START_DESCRIPTION = [
  "Start egress.",
  "With durationSec, first GET /status as a preflight, and only when the timer carries a string",
  "state send a single atomic POST /control that arms and starts egress — do not also call",
  "strimserver_timer_arm.",
  "An absent timer means the controller predates the timer wire (version mismatch): use a plain",
  "start or upgrade the controller.",
  "A present-but-malformed timer is reported as a malformed-timer error.",
  "Without durationSec it is a plain start with no preflight.",
  "Starting egress is consequential because there is no stop tool.",
].join(" ")

export const StrimserverTimerPlugin: Plugin = async (_input, options) => {
  const cfg = normalizeConfig(options as Record<string, unknown> | undefined, process.env)

  return {
    tool: {
      strimserver_status: tool({
        description: STATUS_DESCRIPTION,
        args: {},
        execute: () => runStatus(cfg),
      }),
      strimserver_timer_arm: tool({
        description: ARM_DESCRIPTION,
        args: { durationSec: DURATION_SCHEMA },
        execute: ({ durationSec }) => runArm(cfg, durationSec),
      }),
      strimserver_timer_clear: tool({
        description: CLEAR_DESCRIPTION,
        args: {},
        execute: () => runClear(cfg),
      }),
      strimserver_egress_start: tool({
        description: EGRESS_START_DESCRIPTION,
        args: { durationSec: DURATION_SCHEMA.optional() },
        execute: ({ durationSec }) => runEgressStart(cfg, durationSec),
      }),
    },
  }
}

export default StrimserverTimerPlugin
