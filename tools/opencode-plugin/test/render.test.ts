import test from "node:test"
import assert from "node:assert/strict"

import {
  aggregateEgress,
  formatCountdown,
  formatTarget,
  isPlainObject,
  normalizeTimer,
  renderStatus,
  sanitizeState,
} from "../src/render.ts"

const egressRunning = { desired: "running", actual: "running" }

function validStatus(extra: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    paths: {},
    stages: {
      scale_and_egress: { ...egressRunning },
      single_stage_egress: { ...egressRunning },
    },
    ...extra,
  }
}

test("formatTarget matches the contract examples", () => {
  assert.equal(formatTarget(7200), "2h 00m")
  assert.equal(formatTarget(2700), "45m")
  assert.equal(formatTarget(3599), "59m 59s")
  assert.equal(formatTarget(7201), "2h 00m 01s")
  assert.equal(formatTarget(0), "0m")
})

test("formatTarget preserves seconds and guards non-positive input", () => {
  assert.equal(formatTarget(1), "1s")
  assert.equal(formatTarget(60), "1m")
  assert.equal(formatTarget(61), "1m 01s")
  assert.equal(formatTarget(3661), "1h 01m 01s")
  assert.equal(formatTarget(-5), "0m")
  assert.equal(formatTarget(NaN), "0m")
  assert.equal(formatTarget(Infinity), "0m")
})

test("formatCountdown renders m:ss below an hour", () => {
  assert.equal(formatCountdown(0), "0:00")
  assert.equal(formatCountdown(59), "0:59")
  assert.equal(formatCountdown(60), "1:00")
  assert.equal(formatCountdown(2700), "45:00")
  assert.equal(formatCountdown(3599), "59:59")
})

test("formatCountdown renders h:mm:ss at or above an hour", () => {
  assert.equal(formatCountdown(3600), "1:00:00")
  assert.equal(formatCountdown(3661), "1:01:01")
  assert.equal(formatCountdown(7200), "2:00:00")
  assert.equal(formatCountdown(86399), "23:59:59")
})

test("formatCountdown clamps negatives and floors floats/non-finite input", () => {
  assert.equal(formatCountdown(-5), "0:00")
  assert.equal(formatCountdown(59.9), "0:59")
  assert.equal(formatCountdown(3600.9), "1:00:00")
  assert.equal(formatCountdown(NaN), "0:00")
  assert.equal(formatCountdown(Infinity), "0:00")
})

test("sanitizeState escapes newline, tab, and other C0 control codes", () => {
  assert.equal(sanitizeState("line\nbreak"), "line\\nbreak")
  assert.equal(sanitizeState("tab\there"), "tab\\there")
  assert.equal(sanitizeState("\x00"), "\\x00")
  assert.equal(sanitizeState("\x01"), "\\x01")
  assert.equal(sanitizeState("\x1f"), "\\x1F")
  assert.equal(sanitizeState("idle"), "idle")
  assert.equal(sanitizeState("héllo"), "héllo")
})

test("sanitizeState truncates escaped output past 64 characters", () => {
  assert.equal(sanitizeState("a".repeat(64)), "a".repeat(64))
  assert.equal(sanitizeState("a".repeat(65)), "a".repeat(64) + "…")
  assert.equal(sanitizeState("\n".repeat(32)), "\\n".repeat(32))
  assert.equal(sanitizeState("\n".repeat(33)), "\\n".repeat(32) + "…")
})

test("isPlainObject accepts plain and null-prototype objects", () => {
  assert.equal(isPlainObject({}), true)
  assert.equal(isPlainObject({ a: 1 }), true)
  assert.equal(isPlainObject(Object.create(null)), true)
})

test("isPlainObject rejects arrays, null, scalars, class instances, and dates", () => {
  class Widget {}
  assert.equal(isPlainObject([]), false)
  assert.equal(isPlainObject(null), false)
  assert.equal(isPlainObject("x"), false)
  assert.equal(isPlainObject(42), false)
  assert.equal(isPlainObject(true), false)
  assert.equal(isPlainObject(new Widget()), false)
  assert.equal(isPlainObject(new Date()), false)
})

test("normalizeTimer reports an absent timer when status is not a plain object or has no timer", () => {
  const expected = {
    state: "idle",
    targetSec: 0,
    remainingSec: 0,
    present: false,
    rawState: { kind: "absent" },
  }
  assert.deepEqual(normalizeTimer({}), expected)
  assert.deepEqual(normalizeTimer(null), expected)
  assert.deepEqual(normalizeTimer([]), expected)
  assert.deepEqual(normalizeTimer("x"), expected)
})

test("normalizeTimer treats a plain object without state as missing", () => {
  const timer = normalizeTimer({ timer: {} })
  assert.equal(timer.present, true)
  assert.equal(timer.state, "unknown")
  assert.deepEqual(timer.rawState, { kind: "missing" })
})

test("normalizeTimer treats a non-object timer value as invalid and present", () => {
  for (const timer of [[], null, "x"]) {
    const result = normalizeTimer({ timer })
    assert.equal(result.present, true)
    assert.equal(result.state, "unknown")
    assert.equal(result.targetSec, 0)
    assert.equal(result.remainingSec, 0)
    assert.deepEqual(result.rawState, { kind: "invalid" })
  }
})

test("normalizeTimer treats a non-string state as non-string", () => {
  const timer = normalizeTimer({ timer: { state: null } })
  assert.equal(timer.present, true)
  assert.equal(timer.state, "unknown")
  assert.deepEqual(timer.rawState, { kind: "non-string" })
})

test("normalizeTimer preserves an unknown string state as a raw string", () => {
  const timer = normalizeTimer({ timer: { state: "bogus", targetSec: 120 } })
  assert.equal(timer.present, true)
  assert.equal(timer.state, "unknown")
  assert.deepEqual(timer.rawState, { kind: "string", value: "bogus" })
  assert.equal(timer.targetSec, 120)
})

test("normalizeTimer recognizes the four timer state names", () => {
  for (const name of ["idle", "armed", "running", "expired"] as const) {
    const timer = normalizeTimer({ timer: { state: name, targetSec: 100, remainingSec: 40 } })
    assert.equal(timer.state, name)
    assert.deepEqual(timer.rawState, { kind: "string", value: name })
  }
})

test("normalizeTimer converts non-finite and negative numerics to 0", () => {
  const timer = normalizeTimer({
    timer: { state: "unknown", targetSec: NaN, remainingSec: Infinity },
  })
  assert.equal(timer.targetSec, 0)
  assert.equal(timer.remainingSec, 0)

  const negative = normalizeTimer({
    timer: { state: "running", targetSec: -10, remainingSec: -5 },
  })
  assert.equal(negative.targetSec, 0)
  assert.equal(negative.remainingSec, 0)
})

test("normalizeTimer truncates float seconds toward zero", () => {
  const timer = normalizeTimer({
    timer: { state: "running", targetSec: 100.9, remainingSec: 50.9 },
  })
  assert.equal(timer.targetSec, 100)
  assert.equal(timer.remainingSec, 50)
})

test("normalizeTimer clamps remaining per state", () => {
  const running = normalizeTimer({
    timer: { state: "running", targetSec: 100, remainingSec: 500 },
  })
  assert.equal(running.remainingSec, 100)

  const armed = normalizeTimer({
    timer: { state: "armed", targetSec: 100, remainingSec: 500 },
  })
  assert.equal(armed.remainingSec, 100)

  for (const state of ["idle", "expired"] as const) {
    const timer = normalizeTimer({ timer: { state, targetSec: 100, remainingSec: 50 } })
    assert.equal(timer.remainingSec, 0)
  }

  const unknownClampHigh = normalizeTimer({
    timer: { state: "unknown", targetSec: 100, remainingSec: 500 },
  })
  assert.equal(unknownClampHigh.remainingSec, 100)

  const unknownZeroTarget = normalizeTimer({
    timer: { state: "unknown", targetSec: 0, remainingSec: 50 },
  })
  assert.equal(unknownZeroTarget.remainingSec, 0)

  const unknownWithin = normalizeTimer({
    timer: { state: "unknown", targetSec: 100, remainingSec: 50 },
  })
  assert.equal(unknownWithin.remainingSec, 50)
})

test("aggregateEgress maps all four desired/actual pairs in both stages", () => {
  const pairs: Array<[string, string, string]> = [
    ["running", "running", "running"],
    ["running", "stopped", "starting"],
    ["stopped", "running", "stopping"],
    ["stopped", "stopped", "stopped"],
  ]
  for (const [desired, actual, expected] of pairs) {
    for (const name of ["scale_and_egress", "single_stage_egress"]) {
      const result = aggregateEgress({ stages: { [name]: { desired, actual } } })
      assert.equal(result, expected, `${name} ${desired}/${actual}`)
    }
  }
})

test("aggregateEgress returns stopped only when both egress stages are stopped", () => {
  assert.equal(
    aggregateEgress({
      stages: {
        scale_and_egress: { desired: "stopped", actual: "stopped" },
        single_stage_egress: { desired: "stopped", actual: "stopped" },
      },
    }),
    "stopped",
  )
  assert.equal(
    aggregateEgress({
      stages: {
        scale_and_egress: { desired: "stopped", actual: "stopped" },
        single_stage_egress: { desired: "running", actual: "running" },
      },
    }),
    "running",
  )
  assert.equal(
    aggregateEgress({
      stages: {
        scale_and_egress: { desired: "running", actual: "stopped" },
        single_stage_egress: { desired: "stopped", actual: "running" },
      },
    }),
    "starting",
  )
})

test("aggregateEgress treats a missing stage as unknown and keeps the lower priority", () => {
  assert.equal(aggregateEgress({ stages: {} }), "unknown")
  assert.equal(aggregateEgress({ stages: { scale_and_egress: { ...egressRunning } } }), "running")
  assert.equal(
    aggregateEgress({
      stages: { scale_and_egress: { desired: "stopped", actual: "stopped" } },
    }),
    "stopped",
  )
})

test("aggregateEgress treats a non-string desired or actual as unknown", () => {
  assert.equal(
    aggregateEgress({
      stages: {
        scale_and_egress: { desired: 5, actual: "running" },
        single_stage_egress: { ...egressRunning },
      },
    }),
    "running",
  )
  assert.equal(
    aggregateEgress({
      stages: {
        scale_and_egress: { desired: "running", actual: 5 },
        single_stage_egress: { ...egressRunning },
      },
    }),
    "running",
  )
  assert.equal(
    aggregateEgress({
      stages: { scale_and_egress: { desired: "running", actual: 5 } },
    }),
    "unknown",
  )
})

test("aggregateEgress ignores mediamtx and normalize stages", () => {
  const status = {
    stages: {
      scale_and_egress: { ...egressRunning },
      single_stage_egress: { ...egressRunning },
      mediamtx: { desired: "stopped", actual: "stopped" },
      normalize: { desired: "running", actual: "stopped" },
    },
  }
  assert.equal(aggregateEgress(status), "running")
})

test("renderStatus rejects non-object status values", () => {
  for (const status of [null, [], "x", 42]) {
    assert.deepEqual(renderStatus(status), { ok: false, detail: "status is not a JSON object" })
  }
})

test("renderStatus rejects missing or wrong-type paths", () => {
  assert.deepEqual(renderStatus({ stages: {} }), { ok: false, detail: "paths is not an object" })
  assert.deepEqual(renderStatus({ paths: [], stages: {} }), {
    ok: false,
    detail: "paths is not an object",
  })
  assert.deepEqual(renderStatus({ paths: null, stages: {} }), {
    ok: false,
    detail: "paths is not an object",
  })
})

test("renderStatus rejects missing or wrong-type stages", () => {
  assert.deepEqual(renderStatus({ paths: {} }), { ok: false, detail: "stages is not an object" })
  assert.deepEqual(renderStatus({ paths: {}, stages: [] }), {
    ok: false,
    detail: "stages is not an object",
  })
})

test("renderStatus rejects non-string path values", () => {
  assert.deepEqual(renderStatus({ paths: { out: 5 }, stages: {} }), {
    ok: false,
    detail: "paths.out is not a string",
  })
})

test("renderStatus rejects nested-null or non-object stage entries", () => {
  assert.deepEqual(renderStatus({ paths: {}, stages: { scale_and_egress: null } }), {
    ok: false,
    detail: "stages.scale_and_egress is not an object",
  })
  assert.deepEqual(renderStatus({ paths: {}, stages: { scale_and_egress: [] } }), {
    ok: false,
    detail: "stages.scale_and_egress is not an object",
  })
})

test("renderStatus rejects a stage without a string actual", () => {
  assert.deepEqual(
    renderStatus({ paths: {}, stages: { scale_and_egress: { desired: "running", actual: 5 } } }),
    { ok: false, detail: "stages.scale_and_egress.actual is not a string" },
  )
  assert.deepEqual(
    renderStatus({ paths: {}, stages: { single_stage_egress: { desired: "running" } } }),
    { ok: false, detail: "stages.single_stage_egress.actual is not a string" },
  )
})

test("renderStatus renders a two-line summary for every timer state and unknown variant", () => {
  const cases: Array<[Record<string, unknown>, string]> = [
    [{}, "timer: idle (controller reports no timer)"],
    [{ timer: { state: "idle", targetSec: 7200 } }, "timer: idle"],
    [
      { timer: { state: "armed", targetSec: 7200, remainingSec: 100 } },
      "timer: armed, target 2h 00m (not counting until egress runs)",
    ],
    [
      { timer: { state: "running", targetSec: 7200, remainingSec: 2700 } },
      "timer: running, 45:00 remaining of 2h 00m",
    ],
    [
      { timer: { state: "expired", targetSec: 7200, remainingSec: 0 } },
      "timer: expired, stop committed (0:00 of 2h 00m); start egress to resume",
    ],
    [
      { timer: { state: "weird", targetSec: 7200 } },
      'timer: unknown (state="weird"), target 2h 00m',
    ],
    [{ timer: {} }, "timer: unknown (state=<missing>), target 0m"],
    [{ timer: { state: null, targetSec: 0 } }, "timer: unknown (state=<non-string>), target 0m"],
    [{ timer: null }, "timer: unknown (state=<invalid>)"],
  ]

  for (const [extra, timerLine] of cases) {
    const summary = renderStatus(validStatus(extra))
    assert.equal(summary.ok, true)
    if (!summary.ok) return
    assert.equal(summary.text, "egress: running\n" + timerLine)
    assert.deepEqual(summary.timer, normalizeTimer(validStatus(extra)))
  }
})

test("renderStatus egress line reflects aggregateEgress across mixed stages", () => {
  const summary = renderStatus({
    paths: {},
    stages: {
      scale_and_egress: { desired: "running", actual: "stopped" },
      single_stage_egress: { desired: "stopped", actual: "stopped" },
    },
    timer: { state: "idle" },
  })
  assert.equal(summary.ok, true)
  if (!summary.ok) return
  assert.equal(summary.text, "egress: starting\ntimer: idle")
})
