// Pure idle self-termination helpers for the egress button. Deliberately free
// of any @elgato/streamdeck import so the module is unit-testable with
// `node --test`. The controller owns enforcement; the plugin only renders the
// `instanceIdle` snapshot it reports.

import type { InstanceIdleState, InstanceIdleStatus } from "./types.generated";

export type { InstanceIdleState, InstanceIdleStatus };

/** Render whole seconds as `m:ss`, clamped at zero (e.g. `20:00`, `0:00`). */
export function formatIdleRemaining(sec: number): string {
   const total = Math.max(0, Math.floor(sec));
   const minutes = Math.floor(total / 60);
   const seconds = total % 60;
   return `${minutes}:${seconds.toString().padStart(2, "0")}`;
}

/** Seconds left at `nowMonoMs`, from an immutable base + receive time. */
export function computeIdleRemaining(
   baseSec: number,
   receivedAtMonoMs: number,
   nowMonoMs: number,
): number {
   const elapsedMs = Math.max(0, nowMonoMs - receivedAtMonoMs);
   return Math.max(0, baseSec - elapsedMs / 1000);
}

/** Red states: warning window and the terminal pending state. */
export function idleRed(state: InstanceIdleState | undefined): boolean {
   return state === "idle_warning" || state === "termination_pending";
}

/** Explicit rendering precedence: disconnected > idle red > normal egress. */
export type RenderTarget = "disconnected" | "idle_red" | "normal";

export function renderTarget(
   connected: boolean,
   idle: InstanceIdleStatus | undefined,
): RenderTarget {
   if (!connected) return "disconnected";
   if (idleRed(idle?.state)) return "idle_red";
   return "normal";
}

export interface IdleEvaluation {
   /** Show the red state and countdown title. */
   red: boolean;
   /** Key title (`m:ss`), or `""` when not red. */
   title: string;
   /**
    * Alert window identity: `idle_warning` and `termination_pending` are
    * distinct windows, so entering each fires one alert; repeated ticks in the
    * same state reuse the key and do not re-alert; leaving both yields null.
    */
   alertKey: string | null;
}

export function evaluateIdle(
   idle: InstanceIdleStatus | undefined,
   remainingSec: number,
): IdleEvaluation {
   if (idle === undefined) return { red: false, title: "", alertKey: null };
   if (!idleRed(idle.state)) return { red: false, title: "", alertKey: null };
   return {
      red: true,
      title: formatIdleRemaining(remainingSec),
      alertKey: `idle:${idle.state}`,
   };
}

/** True when a visible action should fire showAlert for the new window key. */
export function shouldAlert(previousKey: string | null, alertKey: string | null): boolean {
   return alertKey !== null && previousKey !== alertKey;
}

/**
 * Pure key-press decision, unchanged from the pre-Phase-5 behavior: press
 * starts egress unless the last-known egress state is on/starting, in which
 * case it stops. Pressing while red still starts egress (the controller cancels
 * the pending termination); there is no separate control action.
 */
export function egressKeyPressAction(uiState: "off" | "on" | "starting" | "stopping" | "unknown"): "start" | "stop" {
   return uiState === "on" || uiState === "starting" ? "stop" : "start";
}
