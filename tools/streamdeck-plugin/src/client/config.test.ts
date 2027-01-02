import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import {
   ConfigError,
   DEFAULT_CONTROLLER_PORT,
   DEFAULT_REQUEST_TIMEOUT_MS,
   deriveBaseUrl,
   endpointsFor,
   formatError,
   loadClientContext,
   loadPkiMaterial,
   loadStreamerSettings,
   parseStreamerConfig,
   pkiPaths,
   redactSecrets,
   resolveConfigDir,
   resolvePkiDir,
   streamerConfigPath,
   tlsOptions,
   type PkiPaths,
} from "./config.ts";

const CERT_PEM = "-----BEGIN CERTIFICATE-----\nZmFrZS1jZXJ0\n-----END CERTIFICATE-----\n";
const KEY_PEM = "-----BEGIN EC PRIVATE KEY-----\nZmFrZS1rZXk=\n-----END EC PRIVATE KEY-----\n";
const CA_PEM = "-----BEGIN CERTIFICATE-----\nZmFrZS1jYQ==\n-----END CERTIFICATE-----\n";

function withTempDir(fn: (root: string) => void): void {
   const root = mkdtempSync(join(tmpdir(), "strimserver-streamdeck-"));
   try {
      fn(root);
   } finally {
      rmSync(root, { recursive: true, force: true });
   }
}

function writePki(pkiDir: string): PkiPaths {
   mkdirSync(pkiDir, { recursive: true });
   const paths = pkiPaths(pkiDir);
   writeFileSync(paths.cert, CERT_PEM);
   writeFileSync(paths.key, KEY_PEM);
   writeFileSync(paths.ca, CA_PEM);
   return paths;
}

test("parseStreamerConfig requires server.host", () => {
   assert.throws(() => parseStreamerConfig("{}"), /server\.host is required/);
   assert.throws(
      () => parseStreamerConfig(JSON.stringify({ server: {} })),
      /server\.host is required/,
   );
});

test("parseStreamerConfig rejects empty server.host", () => {
   assert.throws(
      () => parseStreamerConfig(JSON.stringify({ server: { host: "" } })),
      /server\.host must not be empty/,
   );
   assert.throws(
      () => parseStreamerConfig(JSON.stringify({ server: { host: "   " } })),
      /server\.host must not be empty/,
   );
});

test("parseStreamerConfig reads server settings and ignores unrelated keys", () => {
   const settings = parseStreamerConfig(
      JSON.stringify({
         schema_version: 1,
         server: { host: "controller.example.test", controller_port: 4443, request_timeout_ms: 1500 },
         video: { width: 1920 },
      }),
   );
   assert.deepEqual(settings, {
      host: "controller.example.test",
      controllerPort: 4443,
      requestTimeoutMs: 1500,
   });
});

test("parseStreamerConfig fills missing server keys with defaults", () => {
   const settings = parseStreamerConfig(JSON.stringify({ server: { host: "controller.example.test" } }));
   assert.equal(settings.host, "controller.example.test");
   assert.equal(settings.controllerPort, DEFAULT_CONTROLLER_PORT);
   assert.equal(settings.requestTimeoutMs, DEFAULT_REQUEST_TIMEOUT_MS);
});

test("parseStreamerConfig rejects malformed JSON and non-object roots", () => {
   assert.throws(() => parseStreamerConfig("{"), ConfigError);
   assert.throws(() => parseStreamerConfig("[]"), /expected a JSON object/);
   assert.throws(() => parseStreamerConfig("null"), /expected a JSON object/);
});

test("parseStreamerConfig rejects unsupported schema versions", () => {
   assert.throws(() => parseStreamerConfig(JSON.stringify({ schema_version: 2 })), /unsupported schema_version 2/);
   assert.throws(() => parseStreamerConfig(JSON.stringify({ schema_version: "1" })), /unsupported schema_version/);
});

test("parseStreamerConfig rejects plaintext or malformed hosts", () => {
   for (const host of [
      "",
      "  ",
      "http://localhost",
      "https://controller.example.test",
      "controller.example.test:4000",
      "controller.example.test/path",
      "bad host",
      42,
   ]) {
      assert.throws(
         () => parseStreamerConfig(JSON.stringify({ server: { host } })),
         ConfigError,
         `host ${JSON.stringify(host)} must be rejected`,
      );
   }
});

test("parseStreamerConfig rejects out-of-range controller ports", () => {
   for (const port of [0, 65536, -1, 4000.5, "4000"]) {
      assert.throws(
         () => parseStreamerConfig(
            JSON.stringify({ server: { host: "controller.example.test", controller_port: port } }),
         ),
         /server.controller_port/,
      );
   }
});

test("parseStreamerConfig rejects out-of-range request timeouts", () => {
   for (const timeout of [0, 600_001, 1.5, "5000"]) {
      assert.throws(
         () => parseStreamerConfig(
            JSON.stringify({ server: { host: "controller.example.test", request_timeout_ms: timeout } }),
         ),
         /server.request_timeout_ms/,
      );
   }
});

test("loadStreamerSettings fails when streamer.json is absent", () => {
   withTempDir((root) => {
      assert.throws(
         () => loadStreamerSettings(join(root, "missing", "streamer.json")),
         /streamer\.json is missing/,
      );
   });
});

test("loadStreamerSettings fails when streamer.json is unreadable", () => {
   withTempDir((root) => {
      const path = join(root, "streamer.json");
      mkdirSync(path);
      assert.throws(() => loadStreamerSettings(path), /cannot read streamer\.json/);
   });
});

test("loadStreamerSettings reads streamer.json and rejects invalid content", () => {
   withTempDir((root) => {
      const path = join(root, "streamer.json");
      writeFileSync(path, JSON.stringify({ server: { host: "controller.example.test", controller_port: 4001 } }));
      assert.equal(loadStreamerSettings(path).host, "controller.example.test");
      assert.equal(loadStreamerSettings(path).controllerPort, 4001);
      writeFileSync(path, "{ not json");
      assert.throws(() => loadStreamerSettings(path), /invalid streamer.json/);
   });
});

test("resolveConfigDir prefers XDG_CONFIG_HOME then HOME", () => {
   assert.equal(resolveConfigDir({ XDG_CONFIG_HOME: "/xdg", HOME: "/home/u" }), join("/xdg", "strimserver"));
   assert.equal(resolveConfigDir({ XDG_CONFIG_HOME: "  ", HOME: "/home/u" }), join("/home/u", ".config", "strimserver"));
   assert.equal(resolveConfigDir({ HOME: "/home/u" }), join("/home/u", ".config", "strimserver"));
   assert.throws(() => resolveConfigDir({}), /set XDG_CONFIG_HOME or HOME/);
   assert.equal(streamerConfigPath({ HOME: "/home/u" }), join("/home/u", ".config", "strimserver", "streamer.json"));
});

test("resolvePkiDir defaults to the sibling pki directory and honours the override", () => {
   assert.equal(resolvePkiDir({ HOME: "/home/u" }), join("/home/u", ".config", "strimserver", "pki"));
   assert.equal(
      resolvePkiDir({ HOME: "/home/u", STRIMSERVER_PKI_DIR: "/custom/pki" }),
      "/custom/pki",
   );
   assert.throws(
      () => resolvePkiDir({ HOME: "/home/u", STRIMSERVER_PKI_DIR: "   " }),
      /STRIMSERVER_PKI_DIR is empty/,
   );
});

test("pkiPaths uses the fixed client certificate filenames", () => {
   assert.deepEqual(pkiPaths("/pki"), {
      cert: join("/pki", "client.crt"),
      key: join("/pki", "client.key"),
      ca: join("/pki", "ca.crt"),
   });
});

test("loadPkiMaterial reads cert, key, and CA", () => {
   withTempDir((root) => {
      const paths = writePki(join(root, "pki"));
      assert.deepEqual(loadPkiMaterial(paths), { cert: CERT_PEM, key: KEY_PEM, ca: CA_PEM });
   });
});

test("loadPkiMaterial rejects missing, non-regular, and non-PEM files", () => {
   withTempDir((root) => {
      const paths = pkiPaths(join(root, "pki"));
      assert.throws(() => loadPkiMaterial(paths), /client certificate file is missing or unreadable/);

      mkdirSync(paths.cert, { recursive: true });
      assert.throws(() => loadPkiMaterial(paths), /client certificate file is missing or unreadable/);

      rmSync(paths.cert, { recursive: true, force: true });
      mkdirSync(join(root, "pki"), { recursive: true });
      writeFileSync(paths.cert, "");
      assert.throws(() => loadPkiMaterial(paths), /client certificate file is not PEM data/);

      writeFileSync(paths.cert, CERT_PEM);
      writeFileSync(paths.key, "not a key");
      assert.throws(() => loadPkiMaterial(paths), /client key file is not PEM data/);

      writeFileSync(paths.key, KEY_PEM);
      writeFileSync(paths.ca, "");
      assert.throws(() => loadPkiMaterial(paths), /client CA file is not PEM data/);
   });
});

test("tlsOptions verifies the server and carries client credentials", () => {
   const options = tlsOptions({ cert: CERT_PEM, key: KEY_PEM, ca: CA_PEM });
   assert.deepEqual(options, {
      cert: CERT_PEM,
      key: KEY_PEM,
      ca: CA_PEM,
      rejectUnauthorized: true,
   });
});

test("deriveBaseUrl and endpointsFor always produce HTTPS and WSS URLs", () => {
   const settings = { host: "controller.example.test", controllerPort: 4000, requestTimeoutMs: 5000 };
   assert.equal(deriveBaseUrl(settings), "https://controller.example.test:4000");
   const endpoints = endpointsFor(settings);
   assert.equal(endpoints.healthz, "https://controller.example.test:4000/healthz");
   assert.equal(endpoints.control, "https://controller.example.test:4000/control");
   assert.equal(endpoints.status, "https://controller.example.test:4000/status");
   assert.equal(endpoints.subscribe, "wss://controller.example.test:4000/subscribe");
   for (const url of Object.values(endpoints)) {
      assert.equal(url.startsWith("http://"), false);
      assert.equal(url.startsWith("ws://"), false);
   }
   assert.throws(() => deriveBaseUrl({ ...settings, host: "http://localhost" }), ConfigError);
});

test("redactSecrets removes PEM blocks, bearer tokens, and named secrets", () => {
   const raw = `failed with ${KEY_PEM} and Authorization: Bearer abc.def-123 passphrase: "hunter2" token=xyz`;
   const redacted = redactSecrets(raw);
   assert.equal(redacted.includes("ZmFrZS1rZXk="), false);
   assert.equal(redacted.includes("abc.def-123"), false);
   assert.equal(redacted.includes("hunter2"), false);
   assert.equal(redacted.includes("xyz"), false);
   assert.equal(redacted.includes("-----BEGIN"), false);
   assert.equal(redactSecrets("connection refused"), "connection refused");
});

test("formatError redacts Error messages and non-Error values", () => {
   assert.equal(formatError(new Error(`bad key ${KEY_PEM}`)), "Error: bad key [redacted]");
   assert.equal(formatError("Bearer secret-token"), "Bearer [redacted]");
});

test("loadClientContext wires streamer.json, sibling pki, and TLS options", () => {
   withTempDir((root) => {
      const configDir = join(root, "strimserver");
      mkdirSync(configDir, { recursive: true });
      writeFileSync(
         join(configDir, "streamer.json"),
         JSON.stringify({ schema_version: 1, server: { host: "controller.example.test", controller_port: 4443 } }),
      );
      const paths = writePki(join(configDir, "pki"));
      const context = loadClientContext({ XDG_CONFIG_HOME: root });
      assert.equal(context.endpoints.control, "https://controller.example.test:4443/control");
      assert.equal(context.endpoints.subscribe, "wss://controller.example.test:4443/subscribe");
      assert.deepEqual(context.pki, paths);
      assert.equal(context.tls.rejectUnauthorized, true);
      assert.equal(context.tls.cert, CERT_PEM);
      assert.equal(context.tls.key, KEY_PEM);
      assert.equal(context.tls.ca, CA_PEM);
   });
});

test("loadClientContext fails when streamer.json is absent", () => {
   withTempDir((root) => {
      writePki(join(root, "strimserver", "pki"));
      assert.throws(
         () => loadClientContext({ XDG_CONFIG_HOME: root }),
         /streamer\.json is missing/,
      );
   });
});
