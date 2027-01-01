import { readFileSync } from "node:fs";
import { join } from "node:path";

export const DEFAULT_SERVER_HOST = "strim.cmposer.cc";
export const DEFAULT_CONTROLLER_PORT = 4000;
export const DEFAULT_REQUEST_TIMEOUT_MS = 5_000;
export const CONFIG_SCHEMA_VERSION = 1;
export const PKI_DIR_ENV = "STRIMSERVER_PKI_DIR";
export const CLIENT_CERT_FILE = "client.crt";
export const CLIENT_KEY_FILE = "client.key";
export const CA_CERT_FILE = "ca.crt";

const HOST_PATTERN =
   /^[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:\.[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)*$/;
const MAX_REQUEST_TIMEOUT_MS = 600_000;
const PEM_BLOCK = /-----BEGIN [A-Z0-9 ]+-----[\s\S]*?-----END [A-Z0-9 ]+-----\r?\n?/g;
const BEARER_TOKEN = /\bBearer\s+[A-Za-z0-9._~+/=-]+/gi;
const NAMED_SECRET = /\b(passphrase|password|token|secret)\b\s*[:=]\s*("[^"]*"|'[^']*'|[^\s,;}]+)/gi;

export class ConfigError extends Error {
   constructor(message: string) {
      super(message);
      this.name = "ConfigError";
   }
}

export interface StreamerEnv {
   XDG_CONFIG_HOME?: string;
   HOME?: string;
   STRIMSERVER_PKI_DIR?: string;
}

export interface ServerSettings {
   host: string;
   controllerPort: number;
   requestTimeoutMs: number;
}

export interface PkiPaths {
   cert: string;
   key: string;
   ca: string;
}

export interface PkiMaterial {
   cert: string;
   key: string;
   ca: string;
}

export interface TlsOptions {
   cert: string;
   key: string;
   ca: string;
   rejectUnauthorized: true;
}

export interface Endpoints {
   healthz: string;
   control: string;
   status: string;
   subscribe: string;
}

export interface ClientContext {
   settings: ServerSettings;
   endpoints: Endpoints;
   pki: PkiPaths;
   tls: TlsOptions;
}

function validateHost(value: unknown): string {
   if (typeof value !== "string") throw new ConfigError("server.host must be a string");
   const host = value.trim();
   if (host === "") throw new ConfigError("server.host must not be empty");
   if (!HOST_PATTERN.test(host)) {
      throw new ConfigError(`server.host must be a bare hostname without scheme, port, or path: ${host}`);
   }
   return host;
}

function validatePort(value: unknown): number {
   if (typeof value !== "number" || !Number.isInteger(value) || value < 1 || value > 65535) {
      throw new ConfigError("server.controller_port must be an integer in 1..=65535");
   }
   return value;
}

function validateRequestTimeout(value: unknown): number {
   if (
      typeof value !== "number" ||
      !Number.isInteger(value) ||
      value < 1 ||
      value > MAX_REQUEST_TIMEOUT_MS
   ) {
      throw new ConfigError(
         `server.request_timeout_ms must be an integer in 1..=${MAX_REQUEST_TIMEOUT_MS}`,
      );
   }
   return value;
}

export function parseStreamerConfig(text: string): ServerSettings {
   let parsed: unknown;
   try {
      parsed = JSON.parse(text);
   } catch (e) {
      throw new ConfigError(`invalid streamer.json: ${(e as Error).message}`);
   }
   if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      throw new ConfigError("invalid streamer.json: expected a JSON object");
   }
   const root = parsed as { schema_version?: unknown; server?: unknown };
   if (root.schema_version !== undefined && root.schema_version !== CONFIG_SCHEMA_VERSION) {
      throw new ConfigError(
         `unsupported schema_version ${String(root.schema_version)} (expected ${CONFIG_SCHEMA_VERSION})`,
      );
   }
   if (
      root.server !== undefined &&
      (typeof root.server !== "object" || root.server === null || Array.isArray(root.server))
   ) {
      throw new ConfigError("invalid streamer.json: server must be an object");
   }
   const server = (root.server ?? {}) as {
      host?: unknown;
      controller_port?: unknown;
      request_timeout_ms?: unknown;
   };
   return {
      host: server.host === undefined ? DEFAULT_SERVER_HOST : validateHost(server.host),
      controllerPort:
         server.controller_port === undefined
            ? DEFAULT_CONTROLLER_PORT
            : validatePort(server.controller_port),
      requestTimeoutMs:
         server.request_timeout_ms === undefined
            ? DEFAULT_REQUEST_TIMEOUT_MS
            : validateRequestTimeout(server.request_timeout_ms),
   };
}

export function loadStreamerSettings(path: string): ServerSettings {
   let text: string;
   try {
      text = readFileSync(path, "utf8");
   } catch (e) {
      if ((e as NodeJS.ErrnoException).code === "ENOENT") {
         return {
            host: DEFAULT_SERVER_HOST,
            controllerPort: DEFAULT_CONTROLLER_PORT,
            requestTimeoutMs: DEFAULT_REQUEST_TIMEOUT_MS,
         };
      }
      throw new ConfigError(`cannot read streamer.json: ${path} (${(e as NodeJS.ErrnoException).code ?? "error"})`);
   }
   return parseStreamerConfig(text);
}

export function resolveConfigDir(env: StreamerEnv): string {
   const xdg = env.XDG_CONFIG_HOME?.trim();
   if (xdg) return join(xdg, "strimserver");
   const home = env.HOME?.trim();
   if (home) return join(home, ".config", "strimserver");
   throw new ConfigError("cannot resolve config directory: set XDG_CONFIG_HOME or HOME");
}

export function streamerConfigPath(env: StreamerEnv): string {
   return join(resolveConfigDir(env), "streamer.json");
}

export function resolvePkiDir(env: StreamerEnv): string {
   const override = env.STRIMSERVER_PKI_DIR;
   if (override !== undefined) {
      const trimmed = override.trim();
      if (trimmed === "") throw new ConfigError(`${PKI_DIR_ENV} is empty`);
      return trimmed;
   }
   return join(resolveConfigDir(env), "pki");
}

export function pkiPaths(pkiDir: string): PkiPaths {
   return {
      cert: join(pkiDir, CLIENT_CERT_FILE),
      key: join(pkiDir, CLIENT_KEY_FILE),
      ca: join(pkiDir, CA_CERT_FILE),
   };
}

function readPemFile(label: string, path: string): string {
   let text: string;
   try {
      text = readFileSync(path, "utf8");
   } catch (e) {
      throw new ConfigError(
         `client ${label} file is missing or unreadable: ${path} (${(e as NodeJS.ErrnoException).code ?? "error"})`,
      );
   }
   if (!text.includes("-----BEGIN ")) {
      throw new ConfigError(`client ${label} file is not PEM data: ${path}`);
   }
   return text;
}

export function loadPkiMaterial(paths: PkiPaths): PkiMaterial {
   return {
      cert: readPemFile("certificate", paths.cert),
      key: readPemFile("key", paths.key),
      ca: readPemFile("CA", paths.ca),
   };
}

export function tlsOptions(material: PkiMaterial): TlsOptions {
   return {
      cert: material.cert,
      key: material.key,
      ca: material.ca,
      rejectUnauthorized: true,
   };
}

export function deriveBaseUrl(settings: ServerSettings): string {
   const host = validateHost(settings.host);
   const port = validatePort(settings.controllerPort);
   return `https://${host}:${port}`;
}

export function endpointsFor(settings: ServerSettings): Endpoints {
   const base = deriveBaseUrl(settings);
   return {
      healthz: `${base}/healthz`,
      control: `${base}/control`,
      status: `${base}/status`,
      subscribe: `${base.replace(/^https:/, "wss:")}/subscribe`,
   };
}

export function loadClientContext(env: StreamerEnv = process.env): ClientContext {
   const settings = loadStreamerSettings(streamerConfigPath(env));
   const pki = pkiPaths(resolvePkiDir(env));
   return {
      settings,
      endpoints: endpointsFor(settings),
      pki,
      tls: tlsOptions(loadPkiMaterial(pki)),
   };
}

export function redactSecrets(text: string): string {
   return text
      .replace(PEM_BLOCK, "[redacted]")
      .replace(BEARER_TOKEN, "Bearer [redacted]")
      .replace(NAMED_SECRET, "$1=[redacted]");
}

export function formatError(error: unknown): string {
   if (error instanceof Error) {
      return `${error.name}: ${redactSecrets(error.message)}`;
   }
   return redactSecrets(String(error));
}
