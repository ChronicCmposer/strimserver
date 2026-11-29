import streamDeck, {
   action,
   SingletonAction,
   type KeyDownEvent,
   type WillAppearEvent,
   type WillDisappearEvent,
} from "@elgato/streamdeck";

import { statusStream } from "../client/status-stream";
import { sendControl } from "../client/control";
import { Endpoints } from "../client/config";
import { Stages, stageUIState, type ControllerStatus, type StageUIState } from "../client/types";
import { computeRemaining, evaluateWarning, type TimerLike } from "../client/timer";

// The egress button represents *either* egress implementation. Both stages are
// always present in /status (the inactive one sits at off/off), so merge their UI
// states and surface the most "active" one — in particular "on" if either stage is
// running, which is this button's contract.
const EGRESS_STAGES = [Stages.ScaleAndEgress, Stages.SingleStageEgress] as const;

// Highest-priority state wins. Since only one egress stage is active in a given
// pipeline mode, this mostly just surfaces that stage; the ordering only matters
// during transitions.
const UI_PRIORITY: StageUIState[] = ["on", "starting", "stopping", "off", "unknown"];

const COUNTDOWN_INTERVAL_MS = 1_000;
const STATUS_POLL_INTERVAL_MS = 60_000;

function mergeEgressState(s: ControllerStatus): StageUIState {
   const states = EGRESS_STAGES.map((name) => stageUIState(s.stages[name]));
   for (const candidate of UI_PRIORITY) {
      if (states.includes(candidate)) return candidate;
   }
   return "unknown";
}

/**
 * One clock for every timer calculation. `performance.now()` is monotonic and
 * preferred; `Date.now()` is the only fallback. The stamp and the tick must use
 * the same source, so this is the single entry point.
 */
function nowMono(): number {
   if (typeof performance !== "undefined" && typeof performance.now === "function") {
      return performance.now();
   }
   return Date.now();
}

@action({ UUID: "com.chroniccmposer.strimserver.egress" })
export class EgressToggle extends SingletonAction {
   #visible = 0;
   #unsubStatus?: () => void;
   #unsubConn?: () => void;
   #uiState: StageUIState = "unknown";
   #connected = false;

   // Countdown state: immutable base + the monotonic time it was received.
   #timer: TimerLike | undefined;
   #timerBaseRemainingSec = 0;
   #timerReceivedAtMonoMs = 0;
   #timerHasBase = false;
   #countdown?: ReturnType<typeof setInterval>;
   #lastStatusPollMonoMs = 0;

   // Per visible instance: the alert window key it was last alerted for. Cleared
   // whenever the window closes, so a re-entry alerts again.
   #alertedByAction = new Map<unknown, string>();

   override onWillAppear(_ev: WillAppearEvent): void {
      if (++this.#visible === 1) {
         this.#unsubStatus = statusStream.onStatus((s) => this.#applyStatus(s));
         this.#unsubConn   = statusStream.onConnectionState((c) => {
            this.#connected = c;
            if (!c) this.#handleDisconnect();
            void this.#render();
         });
      }
      void this.#render();
   }

   override onWillDisappear(_ev: WillDisappearEvent): void {
      if (--this.#visible === 0) {
         this.#stopCountdown();
         this.#unsubStatus?.(); this.#unsubStatus = undefined;
         this.#unsubConn?.();   this.#unsubConn   = undefined;
         statusStream.releaseIfIdle();
      }
   }

   override async onKeyDown(ev: KeyDownEvent): Promise<void> {
      // Decide from last-known actual state; never pre-flip the button.
      const goingTo = this.#uiState === "on" || this.#uiState === "starting" ? "stop" : "start";
      const result = await sendControl("egress", goingTo);

      switch (result.kind) {
         case "ok":
            // Do nothing: the controller will push the new status over the WS.
            break;
         case "rejected":
            streamDeck.logger.warn(`control ${goingTo} rejected: ${result.message}`);
            await ev.action.showAlert();          // e.g. "normalized path is not ready"
            break;
         case "unreachable":
            streamDeck.logger.error(`control ${goingTo} unreachable: ${result.cause.message}`);
            await ev.action.showAlert();
            break;
      }
   }

   #applyStatus(s: ControllerStatus): void {
      this.#uiState = mergeEgressState(s);
      // Version skew: an older controller has no `timer`; treat it as idle.
      this.#timer = (s as unknown as { timer?: TimerLike }).timer;

      const running = this.#uiState === "on" && this.#timer?.state === "running";
      if (running) {
         this.#timerBaseRemainingSec = this.#timer!.remainingSec;
         this.#timerReceivedAtMonoMs = nowMono();
         this.#timerHasBase = true;
         this.#startCountdown();
         this.#syncAlertWindow(this.#timer!.remainingSec);
      } else {
         this.#timerHasBase = false;
         this.#timerBaseRemainingSec = 0;
         this.#stopCountdown();
         this.#alertedByAction.clear();
      }

      void this.#render();
   }

   #handleDisconnect(): void {
      // The socket is gone: stop the interval, drop the base, and let #render
      // show its disconnected state. A tick already in flight no-ops below.
      this.#stopCountdown();
      this.#timer = undefined;
      this.#timerHasBase = false;
      this.#timerBaseRemainingSec = 0;
      this.#alertedByAction.clear();
   }

   #startCountdown(): void {
      if (this.#countdown !== undefined) return;
      this.#lastStatusPollMonoMs = nowMono();
      this.#countdown = setInterval(() => this.#tick(), COUNTDOWN_INTERVAL_MS);
   }

   #stopCountdown(): void {
      if (this.#countdown === undefined) return;
      clearInterval(this.#countdown);
      this.#countdown = undefined;
   }

   #tick(): void {
      // Disconnect precedence: never overwrite the disconnected rendering.
      if (!this.#connected) return;
      if (this.#uiState !== "on" || this.#timer?.state !== "running") {
         this.#stopCountdown();
         return;
      }

      const remaining = this.#currentRemaining();
      this.#syncAlertWindow(remaining);
      void this.#render();
      this.#maybePollStatus();
   }

   #currentRemaining(): number {
      if (!this.#timerHasBase) return 0;
      return computeRemaining(this.#timerBaseRemainingSec, this.#timerReceivedAtMonoMs, nowMono());
   }

   #syncAlertWindow(remainingSec: number): void {
      const evaluation = evaluateWarning(this.#timer, remainingSec);
      if (evaluation.alertKey === null) {
         this.#alertedByAction.clear();
         return;
      }
      this.#alertVisible(evaluation.alertKey);
   }

   #alertVisible(alertKey: string): void {
      for (const act of this.actions) {
         if (!act.isKey()) continue;
         if (this.#alertedByAction.get(act) === alertKey) continue;
         this.#alertedByAction.set(act, alertKey);
         void act.showAlert();
      }
   }

   #maybePollStatus(): void {
      const now = nowMono();
      if (now - this.#lastStatusPollMonoMs < STATUS_POLL_INTERVAL_MS) return;
      this.#lastStatusPollMonoMs = now;
      void this.#pollStatus();
   }

   async #pollStatus(): Promise<void> {
      // Safety net for monotonic clocks that pause across suspend. Best-effort:
      // failures are ignored; the disconnect path owns real unreachability.
      try {
         const res = await fetch(Endpoints.status());
         if (!res.ok) return;
         const status = (await res.json()) as ControllerStatus;
         if (this.#connected) this.#applyStatus(status);
      } catch {
         // ignored on purpose
      }
   }

   async #render(): Promise<void> {
      // Update every visible instance of this action.
      for (const act of this.actions) {
         if (!act.isKey()) continue;
         if (!this.#connected) {
            await act.setState(0);
            await act.setTitle("⚠");
            continue;
         }
         if (this.#uiState !== "on") {
            switch (this.#uiState) {
               case "off":      await act.setState(0); await act.setTitle("");      break;
               case "starting": await act.setState(1); await act.setTitle("…");     break;
               case "stopping": await act.setState(0); await act.setTitle("…");     break;
               case "unknown":  await act.setState(0); await act.setTitle("?");     break;
            }
            continue;
         }
         // Egress is on: idle/armed render normally, running/expired may warn.
         if (this.#timer?.state === "running" || this.#timer?.state === "expired") {
            const evaluation = evaluateWarning(this.#timer, this.#currentRemaining());
            await act.setState(evaluation.warn ? 2 : 1);
            await act.setTitle(evaluation.title);
            continue;
         }
         await act.setState(1);
         await act.setTitle("");
      }
   }
}
