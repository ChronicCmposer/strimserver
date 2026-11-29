// Pure countdown/warning helpers for the egress button. Deliberately free of
// any @elgato/streamdeck import so the module is unit-testable with `node --test`.
// The controller owns enforcement; the plugin only renders the timer it reports.

export type TimerState = "idle" | "armed" | "running" | "expired";

/** The subset of the wire `TimerStatus` the plugin consumes. */
export interface TimerLike {
   state: TimerState;
   targetSec: number;
   remainingSec: number;
}

/** Warning window: the button turns amber for the final 20 minutes. */
const WARN_THRESHOLD_SEC = 1200;

/** Render whole seconds as `m:ss`, clamped at zero (e.g. `20:00`, `0:00`). */
export function formatRemaining(sec: number): string {
   const total = Math.max(0, Math.floor(sec));
   const minutes = Math.floor(total / 60);
   const seconds = total % 60;
   return `${minutes}:${seconds.toString().padStart(2, "0")}`;
}

/** True while a running timer is at or inside the warning window (0 included). */
export function timerWarning(remainingSec: number): boolean {
   return remainingSec <= WARN_THRESHOLD_SEC;
}

/**
 * Seconds left at `nowMonoMs`, recomputed from an immutable base + receive time.
 * Both timestamps must come from the same monotonic clock. Never negative.
 */
export function computeRemaining(
   baseSec: number,
   receivedAtMonoMs: number,
   nowMonoMs: number,
): number {
   const elapsedMs = Math.max(0, nowMonoMs - receivedAtMonoMs);
   return Math.max(0, baseSec - elapsedMs / 1000);
}

export interface WarningEvaluation {
   /** Show the amber warn state. */
   warn: boolean;
   /** Key title (`m:ss`), or `""` for the clean on look. */
   title: string;
   /**
    * Stable identity of the current alert window; `null` means no alert may
    * fire. A change of key begins a new window (alert again), and `null` resets
    * the per-instance flags — including when the timer leaves `running` or the
    * remaining time climbs back above the threshold.
    */
   alertKey: string | null;
}

/**
 * Pure rendering decision for a timer reported by the controller. Expiry is
 * shown as a persistent warn `0:00`; `idle`/`armed` (or a missing timer on an
 * older controller) leaves normal rendering untouched.
 */
export function evaluateWarning(
   timer: TimerLike | undefined,
   remainingSec: number,
): WarningEvaluation {
   if (timer === undefined) return { warn: false, title: "", alertKey: null };

   if (timer.state === "expired") {
      return { warn: true, title: formatRemaining(0), alertKey: null };
   }
   if (timer.state !== "running") return { warn: false, title: "", alertKey: null };
   if (!timerWarning(remainingSec)) return { warn: false, title: "", alertKey: null };

   return {
      warn: true,
      title: formatRemaining(remainingSec),
      alertKey: `running:${timer.targetSec}`,
   };
}
