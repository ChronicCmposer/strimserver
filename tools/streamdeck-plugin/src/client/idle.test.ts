import assert from "node:assert/strict";
import { test } from "node:test";

import {
   computeIdleRemaining,
   egressKeyPressAction,
   evaluateIdle,
   formatIdleRemaining,
   idleRed,
   renderTarget,
   shouldAlert,
   type InstanceIdleStatus,
} from "./idle.ts";

function idle(overrides: Partial<InstanceIdleStatus> = {}): InstanceIdleStatus {
   return {
      state: "idle_warning",
      remainingSec: 900,
      idleSec: 300,
      graceRemainingSec: 0,
      warnAfterSec: 1200,
      terminateAfterSec: 1800,
      ...overrides,
   };
}

test("formatIdleRemaining renders m:ss and clamps at 0:00", () => {
   assert.equal(formatIdleRemaining(1200), "20:00");
   assert.equal(formatIdleRemaining(1198), "19:58");
   assert.equal(formatIdleRemaining(59), "0:59");
   assert.equal(formatIdleRemaining(0), "0:00");
   assert.equal(formatIdleRemaining(-5), "0:00");
});

test("computeIdleRemaining follows a monotonic jump and clamps at zero", () => {
   assert.equal(computeIdleRemaining(1200, 1_000, 61_000), 1140);
   assert.equal(computeIdleRemaining(10, 0, 60_000), 0);
   assert.equal(computeIdleRemaining(0, 5_000, 9_000), 0);
});

test("red states are exactly idle_warning and termination_pending", () => {
   assert.equal(idleRed("idle_warning"), true);
   assert.equal(idleRed("termination_pending"), true);
   for (const state of [
      "auto_terminate_disabled",
      "egress_running",
      "boot_grace",
      "idle_below_warning",
   ] as const) {
      assert.equal(idleRed(state), false, state);
   }
});

test("evaluateIdle renders red countdown for warning and pending", () => {
   const warning = evaluateIdle(idle({ state: "idle_warning" }), 900);
   assert.equal(warning.red, true);
   assert.equal(warning.title, "15:00");
   assert.equal(warning.alertKey, "idle:idle_warning");

   const pending = evaluateIdle(idle({ state: "termination_pending", remainingSec: 0 }), -1);
   assert.equal(pending.red, true);
   assert.equal(pending.title, "0:00");
   assert.equal(pending.alertKey, "idle:termination_pending");
});

test("evaluateIdle is inert when not red or when field is missing (old controller)", () => {
   for (const state of [
      "auto_terminate_disabled",
      "egress_running",
      "boot_grace",
      "idle_below_warning",
   ] as const) {
      const ev = evaluateIdle(idle({ state }), 500);
      assert.deepEqual(ev, { red: false, title: "", alertKey: null }, state);
   }
   assert.deepEqual(evaluateIdle(undefined, 500), { red: false, title: "", alertKey: null });
});

test("alert dedup fires once entering warning and again entering pending", () => {
   const warning = evaluateIdle(idle({ state: "idle_warning" }), 900).alertKey;
   const warningAgain = evaluateIdle(idle({ state: "idle_warning" }), 899).alertKey;
   const pending = evaluateIdle(idle({ state: "termination_pending", remainingSec: 0 }), 0).alertKey;
   const left = evaluateIdle(idle({ state: "egress_running" }), 0).alertKey;

   assert.equal(shouldAlert(null, warning), true);
   assert.equal(shouldAlert(warning, warningAgain), false);
   assert.equal(shouldAlert(warningAgain, pending), true);
   assert.equal(shouldAlert(pending, pending), false);
   assert.equal(shouldAlert(pending, left), false);
   assert.equal(shouldAlert(null, left), false);
});

test("idle warning window re-opens after leaving", () => {
   assert.equal(shouldAlert(null, "idle:idle_warning"), true);
   assert.equal(shouldAlert(null, "idle:idle_warning"), true);
});

test("key press decision is unchanged and starts while red/off", () => {
   assert.equal(egressKeyPressAction("off"), "start");
   assert.equal(egressKeyPressAction("unknown"), "start");
   assert.equal(egressKeyPressAction("stopping"), "start");
   assert.equal(egressKeyPressAction("on"), "stop");
   assert.equal(egressKeyPressAction("starting"), "stop");
});

test("render priority is disconnected > idle red > normal", () => {
   const warning = idle({ state: "idle_warning" });
   assert.equal(renderTarget(false, warning), "disconnected");
   assert.equal(renderTarget(false, undefined), "disconnected");
   assert.equal(renderTarget(true, warning), "idle_red");
   assert.equal(renderTarget(true, idle({ state: "termination_pending" })), "idle_red");
   assert.equal(renderTarget(true, idle({ state: "egress_running" })), "normal");
   assert.equal(renderTarget(true, undefined), "normal");
});
