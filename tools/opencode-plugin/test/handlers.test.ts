import { test } from "node:test"
import assert from "node:assert/strict"

import { runArm, runClear, runEgressStart, runStatus } from "../src/handlers.ts"
import type { Config } from "../src/config.ts"

type FetchCall = { input: string; init: RequestInit; method: string; body: unknown }

interface FakeFetch {
  impl: typeof fetch
  calls: FetchCall[]
}

type FetchHandler = (
  call: FetchCall,
  index: number,
) => Response | Promise<Response>

function fakeFetch(handler: FetchHandler): FakeFetch {
  const calls: FetchCall[] = []
  const impl = (async (input: string | URL | Request, init?: RequestInit) => {
    const url =
      typeof input === "string"
        ? input
        : input instanceof URL
          ? input.href
          : input.url
    const resolvedInit = init ?? {}
    const rawBody = resolvedInit.body
    const body = typeof rawBody === "string" ? JSON.parse(rawBody) : undefined
    const call: FetchCall = {
      input: url,
      init: resolvedInit,
      method: String(resolvedInit.method ?? "GET"),
      body,
    }
    calls.push(call)
    return handler(call, calls.length)
  }) as unknown as typeof fetch
  return { impl, calls }
}

function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  })
}

function textResponse(value: string, status = 200): Response {
  return new Response(value, { status })
}

function namedError(name: string, message: string, code?: string): Error {
  const err = new Error(message)
  err.name = name
  if (code !== undefined) {
    ;(err as Error & { code?: string }).code = code
  }
  return err
}

const TLS = {
  cert: "-----BEGIN CERTIFICATE-----\ncert\n-----END CERTIFICATE-----\n",
  key: "-----BEGIN EC PRIVATE KEY-----\nkey\n-----END EC PRIVATE KEY-----\n",
  ca: "-----BEGIN CERTIFICATE-----\nca\n-----END CERTIFICATE-----\n",
  rejectUnauthorized: true as const,
}

const CFG: Config = {
  controllerUrl: "https://strim.example:4000",
  token: undefined,
  requestTimeoutMs: 5000,
  tls: TLS,
}

function statusBody(timer?: unknown): Record<string, unknown> {
  const body: Record<string, unknown> = { paths: {}, stages: {} }
  if (timer !== undefined) body.timer = timer
  return body
}

function posts(calls: FetchCall[]): FetchCall[] {
  return calls.filter((call) => call.method === "POST")
}

function gets(calls: FetchCall[]): FetchCall[] {
  return calls.filter((call) => call.method === "GET")
}

async function expectReject(
  run: () => Promise<unknown>,
  check: (message: string) => void,
): Promise<void> {
  await assert.rejects(run, (err: unknown) => {
    assert.ok(err instanceof Error, `expected Error, got ${String(err)}`)
    check((err as Error).message)
    return true
  })
}

// ---------------------------------------------------------------------------
// Exact request bodies per tool
// ---------------------------------------------------------------------------

test("runArm POSTs the exact timer-arm body", async () => {
  const fake = fakeFetch(() => textResponse("ok"))
  const result = await runArm(CFG, 3600, { fetchImpl: fake.impl })

  assert.equal(fake.calls.length, 1)
  assert.equal(fake.calls[0].method, "POST")
  assert.equal(fake.calls[0].input, "https://strim.example:4000/control")
  assert.deepEqual(fake.calls[0].body, {
    component: "timer",
    action: "arm",
    durationSec: 3600,
  })
  assert.equal(result.title, "strimserver_timer_arm")
  assert.equal(
    result.output,
    "Timer armed for 1h 00m (3600s). It will count down only once egress is running; it does not start egress.",
  )
})

test("runClear POSTs the exact timer-clear body", async () => {
  const fake = fakeFetch(() => textResponse("ok"))
  const result = await runClear(CFG, { fetchImpl: fake.impl })

  assert.equal(fake.calls.length, 1)
  assert.equal(fake.calls[0].method, "POST")
  assert.deepEqual(fake.calls[0].body, { component: "timer", action: "clear" })
  assert.equal(result.title, "strimserver_timer_clear")
  assert.equal(result.output, "Timer cleared. Egress was not changed.")
})

test("runEgressStart plain start POSTs an egress-start body with no durationSec", async () => {
  const fake = fakeFetch(() => textResponse("ok"))
  const result = await runEgressStart(CFG, undefined, { fetchImpl: fake.impl })

  assert.equal(fake.calls.length, 1)
  assert.equal(fake.calls[0].method, "POST")
  assert.equal(fake.calls[0].input, "https://strim.example:4000/control")
  assert.deepEqual(fake.calls[0].body, { component: "egress", action: "start" })
  assert.equal(Object.hasOwn(fake.calls[0].body as object, "durationSec"), false)
  assert.equal(result.title, "strimserver_egress_start")
  assert.equal(result.output, "Egress start requested.")
})

test("runEgressStart plain start issues no preflight GET", async () => {
  const fake = fakeFetch(() => textResponse("ok"))
  await runEgressStart(CFG, undefined, { fetchImpl: fake.impl })

  assert.equal(gets(fake.calls).length, 0)
})

// ---------------------------------------------------------------------------
// Duration start preflight
// ---------------------------------------------------------------------------

test("duration start with a string timer state sends exactly one preflight GET then one POST", async () => {
  const fake = fakeFetch((call) => {
    if (call.method === "GET") return jsonResponse(statusBody({ state: "running" }))
    return textResponse("ok")
  })
  const result = await runEgressStart(CFG, 7200, { fetchImpl: fake.impl })

  assert.equal(fake.calls.length, 2)
  assert.equal(fake.calls[0].method, "GET")
  assert.equal(fake.calls[0].input, "https://strim.example:4000/status")
  assert.equal(fake.calls[1].method, "POST")
  assert.equal(fake.calls[1].input, "https://strim.example:4000/control")
  assert.deepEqual(fake.calls[1].body, {
    component: "egress",
    action: "start",
    durationSec: 7200,
  })
  assert.equal(result.title, "strimserver_egress_start")
  assert.equal(result.output, "Egress start requested with a 2h 00m timer.")
})

test("duration start sends exactly one non-mutating preflight before the mutating POST", async () => {
  const fake = fakeFetch((call) => {
    if (call.method === "GET") return jsonResponse(statusBody({ state: "idle" }))
    return textResponse("ok")
  })
  await runEgressStart(CFG, 60, { fetchImpl: fake.impl })

  assert.equal(gets(fake.calls).length, 1)
  assert.equal(posts(fake.calls).length, 1)
  assert.equal(fake.calls[0].method, "GET")
  assert.equal(fake.calls[1].method, "POST")
})

test("duration start does not perform a separate timer arm", async () => {
  const fake = fakeFetch((call) => {
    if (call.method === "GET") return jsonResponse(statusBody({ state: "armed", targetSec: 60 }))
    return textResponse("ok")
  })
  await runEgressStart(CFG, 60, { fetchImpl: fake.impl })

  const arms = posts(fake.calls).filter((call) => {
    const body = call.body as Record<string, unknown>
    return body.component === "timer" && body.action === "arm"
  })
  assert.equal(arms.length, 0)
})

// ---------------------------------------------------------------------------
// Absent / malformed timer errors (no POST)
// ---------------------------------------------------------------------------

test("absent timer reports version mismatch and never POSTs", async () => {
  const fake = fakeFetch(() => jsonResponse(statusBody()))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller predates the timer wire (no timer in /status); the duration start was not sent. Use a plain egress start or upgrade the controller.",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
  assert.equal(fake.calls.length, 1)
})

test("malformed timer (missing state) reports malformed-timer and never POSTs", async () => {
  const fake = fakeFetch(() => jsonResponse(statusBody({ targetSec: 60 })))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller timer is present but malformed (missing); the duration start was not sent.",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
})

test("malformed timer (non-string state) reports malformed-timer and never POSTs", async () => {
  const fake = fakeFetch(() => jsonResponse(statusBody({ state: 5 })))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller timer is present but malformed (non-string); the duration start was not sent.",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
})

test("malformed timer (invalid timer object) reports malformed-timer and never POSTs", async () => {
  const fake = fakeFetch(() => jsonResponse(statusBody([])))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller timer is present but malformed (invalid); the duration start was not sent.",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
})

// ---------------------------------------------------------------------------
// Preflight failures abort without POST
// ---------------------------------------------------------------------------

test("preflight transport failure aborts with no POST and no transport retry", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.ok(message.startsWith("strimserver_egress_start: controller unreachable at "))
      assert.ok(message.includes("timed out"))
    },
  )
  assert.equal(fake.calls.length, 1)
  assert.equal(posts(fake.calls).length, 0)
})

test("preflight HTTP failure aborts with no POST", async () => {
  const fake = fakeFetch(() => textResponse("boom", 500))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller error (HTTP 500): boom",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
})

test("preflight decode failure aborts with no POST", async () => {
  const fake = fakeFetch(() => textResponse("definitely not json"))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller returned an invalid status response: not JSON",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
})

test("preflight shape failure aborts with no POST", async () => {
  const fake = fakeFetch(() => jsonResponse({ timer: { state: "idle" } }))
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.equal(
        message,
        "strimserver_egress_start: controller returned an invalid status response: paths is not an object",
      )
    },
  )
  assert.equal(posts(fake.calls).length, 0)
})

// ---------------------------------------------------------------------------
// Mutation error prefix + no retry
// ---------------------------------------------------------------------------

test("mutation transport error is prefixed and POST is attempted exactly once", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  await expectReject(
    () => runArm(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.ok(message.startsWith("strimserver_timer_arm: controller unreachable at "))
    },
  )
  assert.equal(fake.calls.length, 1)
  assert.equal(posts(fake.calls).length, 1)
})

test("clear transport error is prefixed and never retried", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "socket hang up")
  })
  await expectReject(
    () => runClear(CFG, { fetchImpl: fake.impl }),
    (message) => {
      assert.ok(message.startsWith("strimserver_timer_clear: controller unreachable at "))
    },
  )
  assert.equal(fake.calls.length, 1)
})

test("duration start POST transport error is prefixed and never retried", async () => {
  const fake = fakeFetch((call) => {
    if (call.method === "GET") return jsonResponse(statusBody({ state: "idle" }))
    throw namedError("TimeoutError", "timed out")
  })
  await expectReject(
    () => runEgressStart(CFG, 60, { fetchImpl: fake.impl }),
    (message) => {
      assert.ok(message.startsWith("strimserver_egress_start: controller unreachable at "))
    },
  )
  assert.equal(posts(fake.calls).length, 1)
  assert.equal(fake.calls.length, 2)
})

// ---------------------------------------------------------------------------
// runStatus success + metadata union
// ---------------------------------------------------------------------------

test("runStatus success returns rendered text and the metadata union", async () => {
  const body = {
    paths: { input: "/live" },
    stages: {
      scale_and_egress: { desired: "running", actual: "running" },
      single_stage_egress: { desired: "running", actual: "running" },
    },
    timer: { state: "armed", targetSec: 2700, remainingSec: 2700 },
  }
  const fake = fakeFetch(() => jsonResponse(body))
  const result = await runStatus(CFG, { fetchImpl: fake.impl })

  assert.equal(fake.calls.length, 1)
  assert.equal(fake.calls[0].method, "GET")
  assert.equal(fake.calls[0].input, "https://strim.example:4000/status")
  assert.equal(result.title, "strimserver_status")
  assert.equal(
    result.output,
    "egress: running\ntimer: armed, target 45m (not counting until egress runs)",
  )
  assert.deepEqual(result.metadata, {
    reachable: true,
    ok: true,
    timerPresent: true,
    status: body,
    statusTruncated: false,
  })
})

// ---------------------------------------------------------------------------
// runStatus transport / invalid-status (never throws)
// ---------------------------------------------------------------------------

test("runStatus transport failure never throws and appends the no-timer suffix", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  const result = await runStatus(CFG, { fetchImpl: fake.impl })

  assert.equal(result.title, "strimserver_status")
  assert.equal(
    result.output,
    "strimserver_status: controller unreachable at https://strim.example:4000/status: timed out. No timer data available.",
  )
  assert.deepEqual(result.metadata, {
    reachable: false,
    ok: false,
    error: "controller unreachable at https://strim.example:4000/status: timed out",
  })
})

test("runStatus retries a timeout transport failure exactly once", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  await runStatus(CFG, { fetchImpl: fake.impl })
  assert.equal(fake.calls.length, 2)
})

test("runStatus HTTP failure is reachable and carries no no-timer suffix", async () => {
  const fake = fakeFetch(() => textResponse("boom", 503))
  const result = await runStatus(CFG, { fetchImpl: fake.impl })

  assert.equal(result.output, "strimserver_status: controller error (HTTP 503): boom")
  assert.deepEqual(result.metadata, {
    reachable: true,
    ok: false,
    error: "controller error (HTTP 503): boom",
  })
})

test("runStatus decode failure reports an invalid status response", async () => {
  const fake = fakeFetch(() => textResponse("not json"))
  const result = await runStatus(CFG, { fetchImpl: fake.impl })

  assert.equal(
    result.output,
    "strimserver_status: controller returned an invalid status response: not JSON",
  )
  assert.equal((result.metadata as Record<string, unknown>).reachable, true)
  assert.equal((result.metadata as Record<string, unknown>).ok, false)
})

test("runStatus shape failure reports the render detail", async () => {
  const fake = fakeFetch(() => jsonResponse({ paths: {}, stages: {} }))
  // absent timer is valid; force a failure with a non-object stage entry
  const bad = fakeFetch(() =>
    jsonResponse({ paths: {}, stages: { mediamtx: null } }),
  )
  const result = await runStatus(CFG, { fetchImpl: bad.impl })

  assert.equal(
    result.output,
    "strimserver_status: controller returned an invalid status response: stages.mediamtx is not an object",
  )
  assert.equal((result.metadata as Record<string, unknown>).ok, false)
  assert.equal(fake.calls.length, 0)
})

// ---------------------------------------------------------------------------
// runStatus 64 KiB boundary
// ---------------------------------------------------------------------------

test("runStatus marks statusTruncated false at exactly 65536 bytes", async () => {
  const base = statusBody({ state: "idle" })
  base.paths = { pad: "" }
  const baseLength = new TextEncoder().encode(JSON.stringify(base)).length
  const pad = "x".repeat(65536 - baseLength)
  base.paths = { pad }
  const serialized = JSON.stringify(base)
  assert.equal(new TextEncoder().encode(serialized).length, 65536)

  const fake = fakeFetch(() => jsonResponse(base))
  const result = await runStatus(CFG, { fetchImpl: fake.impl })
  const metadata = result.metadata as Record<string, unknown>

  assert.equal(metadata.statusTruncated, false)
  assert.deepEqual(metadata.status, base)
  assert.equal(metadata.timerPresent, true)
})

test("runStatus marks statusTruncated true and nulls status above 65536 bytes", async () => {
  const base = statusBody({ state: "idle" })
  base.paths = { pad: "" }
  const baseLength = new TextEncoder().encode(JSON.stringify(base)).length
  base.paths = { pad: "x".repeat(65537 - baseLength) }
  const serialized = JSON.stringify(base)
  assert.equal(new TextEncoder().encode(serialized).length, 65537)

  const fake = fakeFetch(() => jsonResponse(base))
  const result = await runStatus(CFG, { fetchImpl: fake.impl })
  const metadata = result.metadata as Record<string, unknown>

  assert.equal(metadata.statusTruncated, true)
  assert.equal(metadata.status, null)
})
