import { request as httpsRequest } from "node:https"

import type { TlsOptions } from "./config.ts"

export type TransportKind = "timeout" | "reset" | "tls" | "other"

export type ErrorClass =
  | "transport"
  | "redirect"
  | "http-400"
  | "http-404"
  | "http-4xx"
  | "http-5xx"
  | "invalid-status"

export class ControllerError extends Error {
  readonly reachable: boolean
  readonly ok: false = false
  readonly errorClass: ErrorClass
  readonly httpStatus?: number
  readonly transportKind?: TransportKind

  constructor(
    reachable: boolean,
    errorClass: ErrorClass,
    message: string,
    details: { httpStatus?: number; transportKind?: TransportKind } = {},
  ) {
    super(message)
    this.name = "ControllerError"
    this.reachable = reachable
    this.errorClass = errorClass
    this.httpStatus = details.httpStatus
    this.transportKind = details.transportKind
  }
}

export interface RequestSpec {
  controllerUrl: string
  token?: string
  tls: TlsOptions
  timeoutMs: number
  method: "GET" | "POST"
  path: string
  body?: unknown
  wantJson: boolean
  retryTransport?: boolean
  fetchImpl?: typeof fetch
}

export interface RawResponse {
  status: number
  text: string
  json: unknown
  truncated: boolean
}

export const READ_CAP_BYTES = 1_048_576
export const EXCERPT_BYTES = 4_096

const USERINFO_PATTERN = /([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)[^/\s@]+@/g
const PEM_PATTERN = /-----BEGIN [A-Z0-9 ]+-----[\s\S]*?-----END [A-Z0-9 ]+-----/g
const TLS_ERROR_CODES = new Set([
  "CERT_HAS_EXPIRED",
  "CERT_NOT_YET_VALID",
  "CERT_REJECTED",
  "CERT_UNTRUSTED",
  "DEPTH_ZERO_SELF_SIGNED_CERT",
  "EPROTO",
  "ERR_TLS_CERT_ALTNAME_INVALID",
  "ERR_TLS_HANDSHAKE_TIMEOUT",
  "SELF_SIGNED_CERT_IN_CHAIN",
  "UNABLE_TO_GET_ISSUER_CERT",
  "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
  "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
])

export function redactText(text: string, token: string | undefined): string {
  let redacted = text.replace(PEM_PATTERN, "***")
  if (typeof token === "string" && token.length > 0) {
    redacted = redacted.split(token).join("***")
  }
  return redacted
}

export function stripUserinfo(text: string): string {
  return text.replace(USERINFO_PATTERN, "$1")
}

function classifyTransport(err: unknown): TransportKind {
  const name = String((err as { name?: unknown })?.name ?? "")
  if (name === "TimeoutError" || name === "AbortError") {
    return "timeout"
  }
  const code = String((err as { code?: unknown })?.code ?? "")
  if (code === "ECONNRESET" || code === "EPIPE") {
    return "reset"
  }
  const message = String((err as { message?: unknown })?.message ?? "")
  if (/reset|socket hang up/i.test(message)) {
    return "reset"
  }
  if (
    TLS_ERROR_CODES.has(code) ||
    code.startsWith("ERR_TLS_") ||
    code.startsWith("ERR_SSL_") ||
    /tls|ssl|certificate|self[- ]signed|handshake|altname|unable to verify|wrong version number/i.test(message)
  ) {
    return "tls"
  }
  return "other"
}

async function readCappedBody(
  response: Response,
  cap: number,
): Promise<{ text: string; oversized: boolean }> {
  let oversized = false

  const contentLengthHeader = response.headers.get("content-length")
  if (contentLengthHeader !== null) {
    const declared = Number(contentLengthHeader)
    if (Number.isFinite(declared) && declared > cap) {
      oversized = true
    }
  }

  if (response.body === null) {
    return { text: "", oversized }
  }

  const reader = response.body.getReader()
  const chunks: Uint8Array[] = []
  let total = 0

  while (true) {
    const { done, value } = await reader.read()
    if (done) {
      break
    }
    if (value === undefined) {
      continue
    }
    if (total + value.byteLength > cap) {
      oversized = true
      const remaining = cap - total
      if (remaining > 0) {
        chunks.push(value.subarray(0, remaining))
      }
      await reader.cancel()
      break
    }
    chunks.push(value)
    total += value.byteLength
  }

  const merged = new Uint8Array(chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0))
  let offset = 0
  for (const chunk of chunks) {
    merged.set(chunk, offset)
    offset += chunk.byteLength
  }

  return { text: new TextDecoder().decode(merged), oversized }
}

function buildExcerpt(text: string, oversized: boolean, token: string | undefined): string {
  const head = new TextEncoder().encode(text).subarray(0, EXCERPT_BYTES)
  let excerpt = new TextDecoder().decode(head)
  if (oversized) {
    excerpt += "…<truncated>"
  }
  excerpt = stripUserinfo(redactText(excerpt, token))
  return excerpt.slice(0, EXCERPT_BYTES)
}

function redactedUrl(url: URL): string {
  const clone = new URL(url.href)
  clone.username = ""
  clone.password = ""
  return stripUserinfo(clone.href)
}

export function createMtlsFetch(
  tls: TlsOptions,
  requestImpl: typeof httpsRequest = httpsRequest,
): typeof fetch {
  return (async (
    input: string | URL | Request,
    init?: RequestInit,
  ): Promise<Response> => {
    const rawUrl =
      typeof input === "string"
        ? input
        : input instanceof URL
          ? input.href
          : input.url
    let url: URL
    try {
      url = new URL(rawUrl)
    } catch {
      throw new Error("invalid controller URL")
    }
    if (url.protocol !== "https:") {
      throw new Error(`insecure controller URL rejected (https required): ${rawUrl}`)
    }
    const requestInit = init ?? {}
    const headers: Record<string, string> = {}
    new Headers(requestInit.headers).forEach((value, key) => {
      headers[key] = value
    })
    const method = requestInit.method ?? "GET"
    const body = requestInit.body
    return await new Promise<Response>((resolve, reject) => {
      const req = requestImpl(
        url,
        {
          method,
          headers,
          agent: false,
          cert: tls.cert,
          key: tls.key,
          ca: tls.ca,
          rejectUnauthorized: tls.rejectUnauthorized,
          signal: requestInit.signal ?? undefined,
        },
        (res) => {
          const chunks: Buffer[] = []
          res.on("data", (chunk: Buffer | string) => {
            chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk)
          })
          res.on("error", (error: Error) => reject(error))
          res.on("end", () => {
            const responseHeaders = new Headers()
            for (const [key, value] of Object.entries(res.headers)) {
              if (Array.isArray(value)) {
                for (const item of value) responseHeaders.append(key, item)
              } else if (value !== undefined) {
                responseHeaders.set(key, value)
              }
            }
            const status = res.statusCode ?? 0
            if (status < 200) {
              reject(new Error(`controller returned an unexpected HTTP ${status}`))
              return
            }
            const merged = Buffer.concat(chunks)
            const nullBody = status === 204 || status === 205 || status === 304
            resolve(
              new Response(nullBody ? null : merged, {
                status,
                headers: responseHeaders,
              }),
            )
          })
        },
      )
      req.on("error", (error: Error) => reject(error))
      if (typeof body === "string") {
        req.write(body)
      } else if (body instanceof Uint8Array) {
        req.write(Buffer.from(body))
      } else if (body !== undefined && body !== null) {
        req.destroy()
        reject(new Error("unsupported request body type"))
        return
      }
      req.end()
    })
  }) as typeof fetch
}

export async function request(spec: RequestSpec): Promise<RawResponse> {
  const token = spec.token
  const url = new URL(spec.controllerUrl + spec.path)
  const safe = (text: string): string => stripUserinfo(redactText(text, token))
  if (url.protocol !== "https:") {
    throw new ControllerError(
      false,
      "transport",
      safe(`insecure controller URL rejected (https required): ${redactedUrl(url)}`),
      { transportKind: "tls" },
    )
  }

  const headers: Record<string, string> = {}
  if (spec.body !== undefined) {
    headers["Content-Type"] = "application/json"
  }
  if (typeof token === "string" && token.length > 0) {
    headers["Authorization"] = `Bearer ${token}`
  }

  const fetchImpl = spec.fetchImpl ?? createMtlsFetch(spec.tls)

  const attempt = async (): Promise<Response> => {
    try {
      return await fetchImpl(url.href, {
        method: spec.method,
        headers,
        redirect: "manual",
        body: spec.body === undefined ? undefined : JSON.stringify(spec.body),
        signal: AbortSignal.timeout(spec.timeoutMs),
      })
    } catch (err) {
      if (err instanceof ControllerError) {
        throw err
      }
      const transportKind = classifyTransport(err)
      const reason = safe(String((err as { message?: unknown })?.message ?? err))
      const prefix =
        transportKind === "tls"
          ? `controller TLS handshake failed at ${redactedUrl(url)}`
          : `controller unreachable at ${redactedUrl(url)}`
      throw new ControllerError(
        false,
        "transport",
        safe(`${prefix}: ${reason}`),
        { transportKind },
      )
    }
  }

  let response: Response
  try {
    response = await attempt()
  } catch (err) {
    const retryable =
      spec.method === "GET" &&
      spec.retryTransport === true &&
      err instanceof ControllerError &&
      err.errorClass === "transport" &&
      (err.transportKind === "timeout" || err.transportKind === "reset")
    if (!retryable) {
      throw err
    }
    response = await attempt()
  }

  const status = response.status
  const { text, oversized } = await readCappedBody(response, READ_CAP_BYTES)

  if (status >= 300 && status <= 399) {
    throw new ControllerError(
      true,
      "redirect",
      safe(`controller redirected request (HTTP ${status}) — refusing to follow`),
      { httpStatus: status },
    )
  }

  if (status === 400) {
    const excerpt = buildExcerpt(text, oversized, token)
    throw new ControllerError(
      true,
      "http-400",
      safe(`controller rejected request (HTTP 400): ${excerpt}`),
      { httpStatus: status },
    )
  }

  if (status === 404 || status === 405) {
    throw new ControllerError(
      true,
      "http-404",
      safe(
        `controller does not expose ${spec.path} (HTTP ${status}) — is this a strimserver controller?`,
      ),
      { httpStatus: status },
    )
  }

  if (status >= 400 && status <= 499) {
    const excerpt = buildExcerpt(text, oversized, token)
    throw new ControllerError(
      true,
      "http-4xx",
      safe(`controller refused request (HTTP ${status}): ${excerpt}`),
      { httpStatus: status },
    )
  }

  if (status >= 500 && status <= 599) {
    const excerpt = buildExcerpt(text, oversized, token)
    throw new ControllerError(
      true,
      "http-5xx",
      safe(`controller error (HTTP ${status}): ${excerpt}`),
      { httpStatus: status },
    )
  }

  if (status >= 200 && status <= 299) {
    if (oversized && spec.wantJson) {
      throw new ControllerError(
        true,
        "invalid-status",
        safe("controller returned an invalid status response: response body exceeded 1 MiB cap"),
        { httpStatus: status },
      )
    }
    if (!spec.wantJson) {
      return { status, text, json: undefined, truncated: oversized }
    }
    let json: unknown
    try {
      json = JSON.parse(text)
    } catch {
      throw new ControllerError(
        true,
        "invalid-status",
        safe("controller returned an invalid status response: not JSON"),
        { httpStatus: status },
      )
    }
    return { status, text, json, truncated: false }
  }

  throw new ControllerError(
    true,
    "invalid-status",
    safe(`controller returned an invalid status response: unexpected HTTP ${status}`),
    { httpStatus: status },
  )
}
