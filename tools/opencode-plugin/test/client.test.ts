import { test } from "node:test"
import assert from "node:assert/strict"

import { EventEmitter } from "node:events"

import {
  ControllerError,
  EXCERPT_BYTES,
  READ_CAP_BYTES,
  createMtlsFetch,
  redactText,
  request,
  stripUserinfo,
  type RequestSpec,
} from "../src/client.ts"
import type { TlsOptions } from "../src/config.ts"

type FetchCall = { input: string; init: RequestInit }
type FetchHandler = (input: string, init: RequestInit, call: number) => Response | Promise<Response>

interface FakeFetch {
  impl: typeof fetch
  calls: FetchCall[]
}

function fakeFetch(handler: FetchHandler): FakeFetch {
  const calls: FetchCall[] = []
  const impl = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url
    const resolvedInit = init ?? {}
    calls.push({ input: url, init: resolvedInit })
    return handler(url, resolvedInit, calls.length)
  }) as unknown as typeof fetch
  return { impl, calls }
}

function jsonResponse(value: unknown, status = 200): Response {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  })
}

function namedError(name: string, message: string, code?: string): Error {
  const err = new Error(message)
  err.name = name
  if (code !== undefined) {
    ;(err as Error & { code?: string }).code = code
  }
  return err
}

const TLS: TlsOptions = {
  cert: "-----BEGIN CERTIFICATE-----\nZmFrZS1jZXJ0\n-----END CERTIFICATE-----\n",
  key: "-----BEGIN EC PRIVATE KEY-----\nZmFrZS1rZXk=\n-----END EC PRIVATE KEY-----\n",
  ca: "-----BEGIN CERTIFICATE-----\nZmFrZS1jYQ==\n-----END CERTIFICATE-----\n",
  rejectUnauthorized: true,
}

const BASE: RequestSpec = {
  controllerUrl: "https://strim.example:4000",
  tls: TLS,
  timeoutMs: 5000,
  method: "GET",
  path: "/status",
  wantJson: true,
}

async function expectControllerError(
  spec: RequestSpec,
  check: (err: ControllerError) => void,
): Promise<void> {
  await assert.rejects(
    () => request(spec),
    (err: unknown) => {
      assert.ok(err instanceof ControllerError, `expected ControllerError, got ${String(err)}`)
      check(err as ControllerError)
      return true
    },
  )
}

// ---------------------------------------------------------------------------
// Request construction
// ---------------------------------------------------------------------------

test("builds URL from controllerUrl + path and forwards method", async () => {
  const fake = fakeFetch(() => jsonResponse({ ok: true }))
  await request({ ...BASE, controllerUrl: "https://strim.example:4000", path: "/status", fetchImpl: fake.impl })

  assert.equal(fake.calls.length, 1)
  assert.equal(fake.calls[0].input, "https://strim.example:4000/status")
  assert.equal(fake.calls[0].init.method, "GET")
})

test("sets Content-Type only when a body is present", async () => {
  const withBody = fakeFetch(() => jsonResponse({ ok: true }))
  await request({
    ...BASE,
    method: "POST",
    path: "/control",
    body: { component: "timer", action: "clear" },
    wantJson: false,
    fetchImpl: withBody.impl,
  })
  const sentHeaders = withBody.calls[0].init.headers as Record<string, string>
  assert.equal(sentHeaders["Content-Type"], "application/json")

  const withoutBody = fakeFetch(() => jsonResponse({ ok: true }))
  await request({ ...BASE, method: "GET", path: "/status", wantJson: true, fetchImpl: withoutBody.impl })
  const plainHeaders = withoutBody.calls[0].init.headers as Record<string, string>
  assert.equal(Object.hasOwn(plainHeaders, "Content-Type"), false)
})

test("sets Authorization only for a non-empty token", async () => {
  const withToken = fakeFetch(() => jsonResponse({ ok: true }))
  await request({ ...BASE, token: "sekret", fetchImpl: withToken.impl })
  assert.equal((withToken.calls[0].init.headers as Record<string, string>)["Authorization"], "Bearer sekret")

  const emptyToken = fakeFetch(() => jsonResponse({ ok: true }))
  await request({ ...BASE, token: "", fetchImpl: emptyToken.impl })
  assert.equal(Object.hasOwn(emptyToken.calls[0].init.headers as Record<string, string>, "Authorization"), false)

  const noToken = fakeFetch(() => jsonResponse({ ok: true }))
  await request({ ...BASE, fetchImpl: noToken.impl })
  assert.equal(Object.hasOwn(noToken.calls[0].init.headers as Record<string, string>, "Authorization"), false)
})

test("serializes the JSON body exactly and uses redirect: manual", async () => {
  const fake = fakeFetch(() => new Response(null, { status: 200 }))
  await request({
    ...BASE,
    method: "POST",
    path: "/control",
    body: { component: "timer", action: "arm", durationSec: 60 },
    wantJson: false,
    fetchImpl: fake.impl,
  })

  assert.equal(fake.calls[0].init.body, '{"component":"timer","action":"arm","durationSec":60}')
  assert.equal(fake.calls[0].init.redirect, "manual")
})

test("omits body for a body-less request", async () => {
  const fake = fakeFetch(() => jsonResponse({ ok: true }))
  await request({ ...BASE, fetchImpl: fake.impl })
  assert.equal(fake.calls[0].init.body, undefined)
})

// ---------------------------------------------------------------------------
// Status mapping
// ---------------------------------------------------------------------------

test("302 maps to redirect refusal and is reachable", async () => {
  const fake = fakeFetch(() => new Response(null, { status: 302, headers: { location: "/elsewhere" } }))
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller redirected request (HTTP 302) — refusing to follow")
    assert.equal(err.errorClass, "redirect")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 302)
  })
})

test("400 maps to rejected request with excerpt", async () => {
  const fake = fakeFetch(() => new Response("bad payload", { status: 400 }))
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller rejected request (HTTP 400): bad payload")
    assert.equal(err.errorClass, "http-400")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 400)
  })
})

test("404 maps to does-not-expose with the request path", async () => {
  const fake = fakeFetch(() => new Response("nope", { status: 404 }))
  await expectControllerError({ ...BASE, path: "/control", fetchImpl: fake.impl }, (err) => {
    assert.equal(
      err.message,
      "controller does not expose /control (HTTP 404) — is this a strimserver controller?",
    )
    assert.equal(err.errorClass, "http-404")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 404)
  })
})

test("405 shares the does-not-expose mapping and error class", async () => {
  const fake = fakeFetch(() => new Response("no", { status: 405 }))
  await expectControllerError({ ...BASE, path: "/status", fetchImpl: fake.impl }, (err) => {
    assert.equal(
      err.message,
      "controller does not expose /status (HTTP 405) — is this a strimserver controller?",
    )
    assert.equal(err.errorClass, "http-404")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 405)
  })
})

test("other 4xx maps to refused request", async () => {
  const fake = fakeFetch(() => new Response("slow down", { status: 429 }))
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller refused request (HTTP 429): slow down")
    assert.equal(err.errorClass, "http-4xx")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 429)
  })
})

test("5xx maps to controller error", async () => {
  const fake = fakeFetch(() => new Response("boom", { status: 503 }))
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller error (HTTP 503): boom")
    assert.equal(err.errorClass, "http-5xx")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 503)
  })
})

// ---------------------------------------------------------------------------
// Transport failures
// ---------------------------------------------------------------------------

test("TimeoutError is a timeout transport failure", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "the operation timed out")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller unreachable at https://strim.example:4000/status: the operation timed out")
    assert.equal(err.errorClass, "transport")
    assert.equal(err.reachable, false)
    assert.equal(err.transportKind, "timeout")
  })
})

test("AbortError is a timeout transport failure", async () => {
  const fake = fakeFetch(() => {
    throw namedError("AbortError", "aborted")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.transportKind, "timeout")
    assert.equal(err.reachable, false)
  })
})

test("ECONNRESET and EPIPE are reset transport failures", async () => {
  const reset = fakeFetch(() => {
    throw namedError("Error", "connection lost", "ECONNRESET")
  })
  await expectControllerError({ ...BASE, fetchImpl: reset.impl }, (err) => {
    assert.equal(err.errorClass, "transport")
    assert.equal(err.transportKind, "reset")
    assert.equal(err.reachable, false)
  })

  const pipe = fakeFetch(() => {
    throw namedError("Error", "broken pipe", "EPIPE")
  })
  await expectControllerError({ ...BASE, fetchImpl: pipe.impl }, (err) => {
    assert.equal(err.transportKind, "reset")
  })
})

test("socket hang up message is classified as reset", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "socket hang up")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.transportKind, "reset")
  })
})

test("other thrown errors are other transport failures", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "getaddrinfo ENOTFOUND")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller unreachable at https://strim.example:4000/status: getaddrinfo ENOTFOUND")
    assert.equal(err.errorClass, "transport")
    assert.equal(err.transportKind, "other")
    assert.equal(err.reachable, false)
  })
})

// ---------------------------------------------------------------------------
// Retry semantics
// ---------------------------------------------------------------------------

test("retries exactly once on timeout and succeeds on the second attempt", async () => {
  const fake = fakeFetch((_, __, call) => {
    if (call === 1) {
      throw namedError("TimeoutError", "timed out")
    }
    return jsonResponse({ ok: true })
  })
  const raw = await request({ ...BASE, retryTransport: true, fetchImpl: fake.impl })
  assert.equal(fake.calls.length, 2)
  assert.deepEqual(raw.json, { ok: true })
})

test("retries exactly once on reset", async () => {
  const fake = fakeFetch((_, __, call) => {
    if (call === 1) {
      throw namedError("Error", "reset", "ECONNRESET")
    }
    return jsonResponse({ ok: true })
  })
  await request({ ...BASE, retryTransport: true, fetchImpl: fake.impl })
  assert.equal(fake.calls.length, 2)
})

test("retries at most once and then surfaces the transport error", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  await expectControllerError({ ...BASE, retryTransport: true, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.errorClass, "transport")
    assert.equal(err.transportKind, "timeout")
  })
  assert.equal(fake.calls.length, 2)
})

test("never retries a 4xx response", async () => {
  const fake = fakeFetch(() => new Response("nope", { status: 400 }))
  await expectControllerError({ ...BASE, retryTransport: true, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.errorClass, "http-400")
  })
  assert.equal(fake.calls.length, 1)
})

test("does not retry a mutation even when it could be retryable", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  await expectControllerError(
    { ...BASE, method: "POST", path: "/control", body: { component: "timer", action: "clear" }, wantJson: false, retryTransport: true, fetchImpl: fake.impl },
    (err) => {
      assert.equal(err.errorClass, "transport")
      assert.equal(err.transportKind, "timeout")
    },
  )
  assert.equal(fake.calls.length, 1)
})

test("does not retry when retryTransport is unset", async () => {
  const fake = fakeFetch(() => {
    throw namedError("TimeoutError", "timed out")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.transportKind, "timeout")
  })
  assert.equal(fake.calls.length, 1)
})

// ---------------------------------------------------------------------------
// Body cap (1 MiB)
// ---------------------------------------------------------------------------

function oversizedText(): string {
  return "a".repeat(READ_CAP_BYTES + 1)
}

test("2xx status body over the 1 MiB cap with wantJson is invalid-status", async () => {
  const fake = fakeFetch(() => new Response(oversizedText(), { status: 200 }))
  await expectControllerError({ ...BASE, wantJson: true, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller returned an invalid status response: response body exceeded 1 MiB cap")
    assert.equal(err.errorClass, "invalid-status")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 200)
  })
})

test("over-cap 5xx keeps the HTTP mapping", async () => {
  const fake = fakeFetch(() => new Response(oversizedText(), { status: 500 }))
  await expectControllerError({ ...BASE, wantJson: false, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.errorClass, "http-5xx")
    assert.equal(err.reachable, true)
    assert.equal(err.httpStatus, 500)
    assert.ok(err.message.startsWith("controller error (HTTP 500): "))
  })
})

test("mutating 2xx over the cap succeeds and reports truncated", async () => {
  const fake = fakeFetch(() => new Response(oversizedText(), { status: 200 }))
  const raw = await request({
    ...BASE,
    method: "POST",
    path: "/control",
    body: { component: "timer", action: "clear" },
    wantJson: false,
    fetchImpl: fake.impl,
  })
  assert.equal(raw.status, 200)
  assert.equal(raw.truncated, true)
  assert.equal(raw.json, undefined)
})

test("streamed body over the cap is detected without Content-Length", async () => {
  const chunk = new Uint8Array(64 * 1024).fill(0x62)
  let sent = 0
  const stream = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (sent >= READ_CAP_BYTES + 64 * 1024) {
        controller.close()
        return
      }
      sent += chunk.byteLength
      controller.enqueue(chunk)
    },
  })
  const fake = fakeFetch(() => new Response(stream, { status: 200 }))
  await expectControllerError({ ...BASE, wantJson: true, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.errorClass, "invalid-status")
    assert.equal(err.message, "controller returned an invalid status response: response body exceeded 1 MiB cap")
  })
})

// ---------------------------------------------------------------------------
// 2xx JSON validity
// ---------------------------------------------------------------------------

test("2xx wantJson non-JSON body is invalid-status not JSON", async () => {
  const fake = fakeFetch(() => new Response("definitely not json", { status: 200 }))
  await expectControllerError({ ...BASE, wantJson: true, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller returned an invalid status response: not JSON")
    assert.equal(err.errorClass, "invalid-status")
    assert.equal(err.reachable, true)
  })
})

test("2xx wantJson empty body is invalid-status not JSON", async () => {
  const fake = fakeFetch(() => new Response("", { status: 200 }))
  await expectControllerError({ ...BASE, wantJson: true, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message, "controller returned an invalid status response: not JSON")
    assert.equal(err.errorClass, "invalid-status")
  })
})

test("2xx wantJson valid body returns parsed json and untruncated", async () => {
  const fake = fakeFetch(() => jsonResponse({ timer: { state: "idle" } }))
  const raw = await request({ ...BASE, fetchImpl: fake.impl })
  assert.deepEqual(raw.json, { timer: { state: "idle" } })
  assert.equal(raw.truncated, false)
  assert.equal(raw.status, 200)
})

test("2xx non-wantJson valid body returns undefined json", async () => {
  const fake = fakeFetch(() => new Response("ok", { status: 200 }))
  const raw = await request({ ...BASE, wantJson: false, fetchImpl: fake.impl })
  assert.equal(raw.text, "ok")
  assert.equal(raw.json, undefined)
  assert.equal(raw.truncated, false)
})

// ---------------------------------------------------------------------------
// Excerpt capping
// ---------------------------------------------------------------------------

test("4xx excerpt is capped at 4096 characters", async () => {
  const body = "x".repeat(8192)
  const fake = fakeFetch(() => new Response(body, { status: 400 }))
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    const prefix = "controller rejected request (HTTP 400): "
    assert.ok(err.message.startsWith(prefix))
    assert.equal(err.message.length, prefix.length + EXCERPT_BYTES)
    assert.equal(err.message.slice(prefix.length), "x".repeat(EXCERPT_BYTES))
  })
})

test("oversized declared body adds the truncation marker inside the excerpt", async () => {
  const fake = fakeFetch(
    () =>
      new Response("short detail", {
        status: 400,
        headers: { "content-length": String(READ_CAP_BYTES * 2) },
      }),
  )
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(
      err.message,
      "controller rejected request (HTTP 400): short detail…<truncated>",
    )
  })
})

// ---------------------------------------------------------------------------
// Redaction
// ---------------------------------------------------------------------------

test("redactText replaces every token occurrence and leaves text without a token", () => {
  assert.equal(redactText("a TOK b TOK", "TOK"), "a *** b ***")
  assert.equal(redactText("unchanged", undefined), "unchanged")
  assert.equal(redactText("unchanged", ""), "unchanged")
})

test("stripUserinfo removes userinfo from URLs", () => {
  assert.equal(stripUserinfo("http://user:pass@host.example/x"), "http://host.example/x")
  assert.equal(
    stripUserinfo("see http://u:p@a.example/x and https://v@b.example/y"),
    "see http://a.example/x and https://b.example/y",
  )
  assert.equal(stripUserinfo("nothing to strip"), "nothing to strip")
})

test("token never appears in a 4xx excerpt message", async () => {
  const token = "supersecrettoken"
  const fake = fakeFetch(() => new Response(`rejected for ${token}`, { status: 400 }))
  await expectControllerError({ ...BASE, token, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message.includes(token), false)
    assert.ok(err.message.includes("***"))
  })
})

test("token never appears in a transport message", async () => {
  const token = "supersecrettoken"
  const fake = fakeFetch(() => {
    throw namedError("Error", `handshake failed for ${token}`)
  })
  await expectControllerError({ ...BASE, token, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message.includes(token), false)
    assert.ok(err.message.includes("***"))
  })
})

test("URL userinfo is stripped from transport messages", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "boom")
  })
  await expectControllerError(
    { ...BASE, controllerUrl: "https://user:pass@strim.example:4000", fetchImpl: fake.impl },
    (err) => {
      assert.equal(err.message, "controller unreachable at https://strim.example:4000/status: boom")
      assert.equal(err.message.includes("user:pass"), false)
    },
  )
})

test("cap and excerpt constants match the contract", () => {
  assert.equal(READ_CAP_BYTES, 1_048_576)
  assert.equal(EXCERPT_BYTES, 4_096)
})

type FakeHttpsPlan = {
  status?: number
  headers?: Record<string, string | string[]>
  body?: string
  requestError?: boolean
  error?: Error
}

function fakeHttpsRequest(respond: (call: { url: URL; options: Record<string, unknown> }) => FakeHttpsPlan) {
  const calls: Array<{ url: URL; options: Record<string, unknown>; written: string[] }> = []
  const impl = ((url: URL, options: Record<string, unknown>, callback: (res: unknown) => void) => {
    const call = { url, options, written: [] as string[] }
    calls.push(call)
    const req = new EventEmitter() as EventEmitter & {
      write(chunk: unknown): void
      end(): void
      destroy(): void
    }
    req.write = (chunk: unknown) => {
      call.written.push(
        typeof chunk === "string" ? chunk : Buffer.from(chunk as Uint8Array).toString(),
      )
    }
    req.destroy = () => {}
    req.end = () => {
      const plan = respond(call)
      queueMicrotask(() => {
        if (plan.requestError) {
          req.emit("error", plan.error ?? new Error("request failed"))
          return
        }
        const res = new EventEmitter() as EventEmitter & {
          statusCode: number
          headers: Record<string, string | string[]>
        }
        res.statusCode = plan.status ?? 200
        res.headers = plan.headers ?? {}
        callback(res)
        queueMicrotask(() => {
          if (plan.body !== undefined && plan.body !== "") {
            res.emit("data", Buffer.from(plan.body))
          }
          res.emit("end")
        })
      })
    }
    return req
  }) as unknown as Parameters<typeof createMtlsFetch>[1]
  return { impl, calls }
}

test("createMtlsFetch passes client certificate options and forwards the request", async () => {
  const fake = fakeHttpsRequest(() => ({
    status: 200,
    headers: { "content-type": "application/json" },
    body: '{"ok":true}',
  }))
  const fetchImpl = createMtlsFetch(TLS, fake.impl)
  const response = await fetchImpl("https://strim.example:4000/control", {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: "Bearer t" },
    body: '{"a":1}',
  })

  assert.equal(response.status, 200)
  assert.deepEqual(await response.json(), { ok: true })
  assert.equal(fake.calls.length, 1)
  const call = fake.calls[0]
  assert.equal(call.url.protocol, "https:")
  assert.equal(call.options.method, "POST")
  assert.equal(call.options.agent, false)
  assert.equal(call.options.cert, TLS.cert)
  assert.equal(call.options.key, TLS.key)
  assert.equal(call.options.ca, TLS.ca)
  assert.equal(call.options.rejectUnauthorized, true)
  const sentHeaders = call.options.headers as Record<string, string>
  assert.equal(sentHeaders["authorization"], "Bearer t")
  assert.equal(sentHeaders["content-type"], "application/json")
  assert.deepEqual(call.written, ['{"a":1}'])
})

test("createMtlsFetch rejects plaintext and invalid controller URLs before opening a request", async () => {
  const fake = fakeHttpsRequest(() => ({}))
  const fetchImpl = createMtlsFetch(TLS, fake.impl)
  await assert.rejects(
    fetchImpl("http://strim.example:4000/status"),
    /https required/,
  )
  await assert.rejects(fetchImpl("not a url"), /invalid controller URL/)
  assert.equal(fake.calls.length, 0)
})

test("createMtlsFetch returns an empty body for 204 responses", async () => {
  const fake = fakeHttpsRequest(() => ({ status: 204 }))
  const fetchImpl = createMtlsFetch(TLS, fake.impl)
  const response = await fetchImpl("https://strim.example:4000/control", { method: "POST" })
  assert.equal(response.status, 204)
  assert.equal(await response.text(), "")
})

test("request rejects a plaintext controller URL before invoking fetch", async () => {
  const fake = fakeFetch(() => jsonResponse({ ok: true }))
  await expectControllerError(
    { ...BASE, controllerUrl: "http://strim.example:4000", fetchImpl: fake.impl },
    (err) => {
      assert.equal(err.errorClass, "transport")
      assert.equal(err.transportKind, "tls")
      assert.equal(err.reachable, false)
      assert.equal(
        err.message,
        "insecure controller URL rejected (https required): http://strim.example:4000/status",
      )
    },
  )
  assert.equal(fake.calls.length, 0)
})

test("TLS certificate errors map to a clear tls transport failure", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "self-signed certificate", "DEPTH_ZERO_SELF_SIGNED_CERT")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(
      err.message,
      "controller TLS handshake failed at https://strim.example:4000/status: self-signed certificate",
    )
    assert.equal(err.errorClass, "transport")
    assert.equal(err.transportKind, "tls")
    assert.equal(err.reachable, false)
  })
})

test("TLS protocol errors map to tls transport failures", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "wrong version number", "EPROTO")
  })
  await expectControllerError({ ...BASE, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.transportKind, "tls")
    assert.ok(err.message.startsWith("controller TLS handshake failed at "))
  })
})

test("TLS failures are never retried", async () => {
  const fake = fakeFetch(() => {
    throw namedError("Error", "hostname mismatch", "ERR_TLS_CERT_ALTNAME_INVALID")
  })
  await expectControllerError(
    { ...BASE, retryTransport: true, fetchImpl: fake.impl },
    (err) => {
      assert.equal(err.transportKind, "tls")
      assert.equal(err.reachable, false)
    },
  )
  assert.equal(fake.calls.length, 1)
})

test("certificate PEM blocks and tokens are redacted from transport messages", async () => {
  const token = "supersecrettoken"
  const fake = fakeFetch(() => {
    throw namedError("Error", `handshake failed for ${TLS.key} ${TLS.cert} token ${token}`)
  })
  await expectControllerError({ ...BASE, token, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message.includes("BEGIN EC PRIVATE KEY"), false)
    assert.equal(err.message.includes("ZmFrZS1rZXk"), false)
    assert.equal(err.message.includes("ZmFrZS1jZXJ0"), false)
    assert.equal(err.message.includes(token), false)
    assert.ok(err.message.includes("***"))
  })
})

test("certificate PEM blocks are redacted from 4xx excerpts", async () => {
  const token = "supersecrettoken"
  const fake = fakeFetch(() => new Response(`rejected ${TLS.cert} ${token}`, { status: 400 }))
  await expectControllerError({ ...BASE, token, fetchImpl: fake.impl }, (err) => {
    assert.equal(err.message.includes("ZmFrZS1jZXJ0"), false)
    assert.equal(err.message.includes(token), false)
    assert.ok(err.message.includes("***"))
  })
})

test("redactText redacts PEM blocks even without a token", () => {
  assert.equal(redactText(TLS.key.trim(), undefined), "***")
  assert.equal(redactText(`prefix ${TLS.cert.trim()} suffix`, undefined), "prefix *** suffix")
})
