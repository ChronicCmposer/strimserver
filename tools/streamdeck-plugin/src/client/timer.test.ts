import assert from "node:assert/strict";
import { test } from "node:test";

import { computeRemaining, evaluateWarning, formatRemaining, timerWarning } from "./timer.ts";

test("formatRemaining renders m:ss", () => {
   assert.equal(formatRemaining(1200), "20:00");
   assert.equal(formatRemaining(1198), "19:58");
   assert.equal(formatRemaining(59), "0:59");
   assert.equal(formatRemaining(0), "0:00");
   assert.equal(formatRemaining(-5), "0:00");
});

test("timerWarning is true at or below 20 minutes", () => {
   assert.equal(timerWarning(1200), true);
   assert.equal(timerWarning(1201), false);
   assert.equal(timerWarning(0), true);
});

test("computeRemaining follows a monotonic jump", () => {
   // Base 1200s received at t=1000ms; after a 60s jump 1140s remain.
   assert.equal(computeRemaining(1200, 1_000, 61_000), 1140);
});

test("computeRemaining clamps at zero after passing the deadline", () => {
   assert.equal(computeRemaining(10, 0, 60_000), 0);
});

test("computeRemaining returns zero after a disconnect resets the base", () => {
   // Disconnect clears the base and stops the interval; a stale tick must not
   // resurrect time from a previous window.
   assert.equal(computeRemaining(0, 5_000, 9_000), 0);
});

test("computeRemaining resyncs from each fresh status push", () => {
   assert.equal(computeRemaining(600, 10_000, 13_000), 597);
   assert.equal(computeRemaining(540, 20_000, 23_000), 537);
});

test("running timer at zero still warns and formats 0:00", () => {
   const ev = evaluateWarning({ state: "running", targetSec: 7200, remainingSec: 0 }, 0);
   assert.equal(ev.warn, true);
   assert.equal(ev.title, "0:00");
   assert.equal(ev.alertKey, "running:7200");
});

test("expired timer keeps a warn 0:00 without a new alert", () => {
   const ev = evaluateWarning({ state: "expired", targetSec: 7200, remainingSec: 0 }, 0);
   assert.equal(ev.warn, true);
   assert.equal(ev.title, "0:00");
   assert.equal(ev.alertKey, null);
});

test("remaining above 1200 resets the alert window", () => {
   const timer = { state: "running" as const, targetSec: 7200, remainingSec: 1201 };

   const above = evaluateWarning(timer, 1201);
   assert.equal(above.warn, false);
   assert.equal(above.title, "");
   assert.equal(above.alertKey, null);

   const back = evaluateWarning(timer, 900);
   assert.equal(back.warn, true);
   assert.equal(back.alertKey, "running:7200");
});

test("targetSec change opens a fresh warning window", () => {
   const first = evaluateWarning({ state: "running", targetSec: 7200, remainingSec: 900 }, 900);
   const second = evaluateWarning({ state: "running", targetSec: 3600, remainingSec: 900 }, 900);
   assert.notEqual(first.alertKey, second.alertKey);
});

test("timer leaving running clears the warning window", () => {
   const armed = evaluateWarning({ state: "armed", targetSec: 7200, remainingSec: 1200 }, 1200);
   assert.equal(armed.warn, false);
   assert.equal(armed.alertKey, null);
});

test("missing timer (older controller) is treated as idle", () => {
   const ev = evaluateWarning(undefined, 0);
   assert.equal(ev.warn, false);
   assert.equal(ev.title, "");
   assert.equal(ev.alertKey, null);
});
