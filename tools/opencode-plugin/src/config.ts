import { readFileSync } from "node:fs"
import { join } from "node:path"

export class ConfigError extends Error {
  constructor(message: string) {
    super(message)
    this.name = "ConfigError"
  }
}

export interface Config {
  controllerUrl: string
  token: string | undefined
  requestTimeoutMs: number
  tls: TlsOptions
}

export interface PkiPaths {
  cert: string
  key: string
  ca: string
}

export interface PkiMaterial {
  cert: string
  key: string
  ca: string
}

export interface TlsOptions {
  cert: string
  key: string
  ca: string
  rejectUnauthorized: true
}

export const PKI_DIR_ENV = "STRIMSERVER_PKI_DIR"
export const CLIENT_CERT_FILE = "client.crt"
export const CLIENT_KEY_FILE = "client.key"
export const CA_CERT_FILE = "ca.crt"

const DEFAULT_REQUEST_TIMEOUT_MS = 10000
const MIN_REQUEST_TIMEOUT_MS = 1000
const MAX_REQUEST_TIMEOUT_MS = 60000

function firstNonEmptyString(
  ...candidates: unknown[]
): string | undefined {
  for (const candidate of candidates) {
    if (typeof candidate === "string" && candidate !== "") return candidate
  }
  return undefined
}

function resolveTimeoutMs(value: unknown): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return DEFAULT_REQUEST_TIMEOUT_MS
  }
  const truncated = Math.trunc(value)
  if (truncated < MIN_REQUEST_TIMEOUT_MS) return MIN_REQUEST_TIMEOUT_MS
  if (truncated > MAX_REQUEST_TIMEOUT_MS) return MAX_REQUEST_TIMEOUT_MS
  return truncated
}

function parseControllerUrl(raw: string): URL {
  let url: URL
  try {
    url = new URL(raw)
  } catch {
    throw new ConfigError(
      "invalid controllerUrl: must be an absolute https: URL",
    )
  }
  if (url.protocol !== "https:") {
    throw new ConfigError(
      "invalid controllerUrl: must be an absolute https: URL",
    )
  }
  return url
}

export function resolveConfigDir(
  env: Record<string, string | undefined>,
): string {
  const xdg = env.XDG_CONFIG_HOME?.trim()
  if (xdg) return join(xdg, "strimserver")
  const home = env.HOME?.trim()
  if (home) return join(home, ".config", "strimserver")
  throw new ConfigError(
    "cannot resolve config directory: set XDG_CONFIG_HOME or HOME",
  )
}

export function resolvePkiDir(
  env: Record<string, string | undefined>,
): string {
  const override = env[PKI_DIR_ENV]
  if (override !== undefined) {
    const trimmed = override.trim()
    if (trimmed === "") throw new ConfigError(`${PKI_DIR_ENV} is empty`)
    return trimmed
  }
  return join(resolveConfigDir(env), "pki")
}

export function pkiPaths(pkiDir: string): PkiPaths {
  return {
    cert: join(pkiDir, CLIENT_CERT_FILE),
    key: join(pkiDir, CLIENT_KEY_FILE),
    ca: join(pkiDir, CA_CERT_FILE),
  }
}

function readPemFile(label: string, path: string): string {
  let text: string
  try {
    text = readFileSync(path, "utf8")
  } catch (error) {
    throw new ConfigError(
      `client ${label} file is missing or unreadable: ${path} (${(error as NodeJS.ErrnoException).code ?? "error"})`,
    )
  }
  if (!text.includes("-----BEGIN ")) {
    throw new ConfigError(`client ${label} file is not PEM data: ${path}`)
  }
  return text
}

export function loadPkiMaterial(paths: PkiPaths): PkiMaterial {
  return {
    cert: readPemFile("certificate", paths.cert),
    key: readPemFile("key", paths.key),
    ca: readPemFile("CA", paths.ca),
  }
}

export function tlsOptions(material: PkiMaterial): TlsOptions {
  return {
    cert: material.cert,
    key: material.key,
    ca: material.ca,
    rejectUnauthorized: true,
  }
}

export function normalizeConfig(
  options: Record<string, unknown> | undefined,
  env: Record<string, string | undefined>,
): Config {
  const resolvedOptions = options ?? {}

  const resolvedUrl = firstNonEmptyString(
    resolvedOptions.controllerUrl,
    env.STRIMSERVER_CONTROLLER_URL,
  )
  if (resolvedUrl === undefined) {
    throw new ConfigError(
      "controllerUrl is required: set the controllerUrl option or STRIMSERVER_CONTROLLER_URL",
    )
  }

  const token = firstNonEmptyString(
    resolvedOptions.token,
    env.STRIMSERVER_CONTROLLER_TOKEN,
  )

  const requestTimeoutMs = resolveTimeoutMs(resolvedOptions.requestTimeoutMs)

  const url = parseControllerUrl(resolvedUrl)

  if (url.username !== "" || url.password !== "") {
    throw new ConfigError(
      "controllerUrl must not contain userinfo (username/password)",
    )
  }

  const tls = tlsOptions(loadPkiMaterial(pkiPaths(resolvePkiDir(env))))

  return {
    controllerUrl: url.href.replace(/\/+$/, ""),
    token,
    requestTimeoutMs,
    tls,
  }
}
