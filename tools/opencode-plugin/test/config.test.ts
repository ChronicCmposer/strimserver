import test, { after } from "node:test"
import assert from "node:assert/strict"
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

import {
  CA_CERT_FILE,
  CLIENT_CERT_FILE,
  CLIENT_KEY_FILE,
  ConfigError,
  PKI_DIR_ENV,
  loadPkiMaterial,
  normalizeConfig,
  pkiPaths,
  resolveConfigDir,
  resolvePkiDir,
  tlsOptions,
  type Config,
  type PkiPaths,
} from "../src/config.ts"

const CERT_PEM = "-----BEGIN CERTIFICATE-----\nZmFrZS1jZXJ0\n-----END CERTIFICATE-----\n"
const KEY_PEM = "-----BEGIN EC PRIVATE KEY-----\nZmFrZS1rZXk=\n-----END EC PRIVATE KEY-----\n"
const CA_PEM = "-----BEGIN CERTIFICATE-----\nZmFrZS1jYQ==\n-----END CERTIFICATE-----\n"

const TEST_URL = "https://controller.example.test:4000"
const DEFAULT_TIMEOUT = 10000
const INVALID_URL_MESSAGE =
  "invalid controllerUrl: must be an absolute https: URL"
const REQUIRED_URL_MESSAGE =
  "controllerUrl is required: set the controllerUrl option or STRIMSERVER_CONTROLLER_URL"
const USERINFO_MESSAGE = "controllerUrl must not contain userinfo (username/password)"

const PKI_ROOT = mkdtempSync(join(tmpdir(), "strimserver-opencode-plugin-config-"))
const PKI_DIR = join(PKI_ROOT, "pki")
mkdirSync(PKI_DIR, { recursive: true })
writeFileSync(join(PKI_DIR, CLIENT_CERT_FILE), CERT_PEM)
writeFileSync(join(PKI_DIR, CLIENT_KEY_FILE), KEY_PEM)
writeFileSync(join(PKI_DIR, CA_CERT_FILE), CA_PEM)

after(() => rmSync(PKI_ROOT, { recursive: true, force: true }))

const DEFAULT_TLS = {
  cert: CERT_PEM,
  key: KEY_PEM,
  ca: CA_PEM,
  rejectUnauthorized: true,
}

function normalize(
  options: Record<string, unknown> | undefined,
  env: Record<string, string | undefined> = {},
): Config {
  return normalizeConfig(options, { [PKI_DIR_ENV]: PKI_DIR, ...env })
}

function assertConfigError(run: () => unknown, expectedMessage: string): void {
  assert.throws(run, (error: unknown) => {
    assert.ok(
      error instanceof ConfigError,
      `expected a ConfigError, got ${String(error)}`,
    )
    assert.equal((error as ConfigError).message, expectedMessage)
    return true
  })
}

function withTempDir(fn: (root: string) => void): void {
  const root = mkdtempSync(join(PKI_ROOT, "case-"))
  try {
    fn(root)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
}

function writePki(dir: string): PkiPaths {
  mkdirSync(dir, { recursive: true })
  const paths = pkiPaths(dir)
  writeFileSync(paths.cert, CERT_PEM)
  writeFileSync(paths.key, KEY_PEM)
  writeFileSync(paths.ca, CA_PEM)
  return paths
}

test("uses the configured https controller URL and applies timeout/PKI defaults", () => {
  assert.deepEqual(normalize({ controllerUrl: TEST_URL }), {
    controllerUrl: TEST_URL,
    token: undefined,
    requestTimeoutMs: DEFAULT_TIMEOUT,
    tls: DEFAULT_TLS,
  })
})

test("requires controllerUrl when options and env are absent", () => {
  assertConfigError(() => normalize(undefined), REQUIRED_URL_MESSAGE)
  assertConfigError(() => normalize({}, {}), REQUIRED_URL_MESSAGE)
})

test("requires controllerUrl when options and env controller URLs are empty", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "" }, { STRIMSERVER_CONTROLLER_URL: "" }),
    REQUIRED_URL_MESSAGE,
  )
})

test("missing controllerUrl fails before PKI loading", () => {
  assertConfigError(
    () =>
      normalizeConfig(
        undefined,
        { [PKI_DIR_ENV]: join(PKI_ROOT, "missing") },
      ),
    REQUIRED_URL_MESSAGE,
  )
})

test("options.controllerUrl wins over env.STRIMSERVER_CONTROLLER_URL", () => {
  const cfg = normalize(
    { controllerUrl: "https://options.example:4444" },
    { STRIMSERVER_CONTROLLER_URL: "https://env.example:5555" },
  )
  assert.equal(cfg.controllerUrl, "https://options.example:4444")
})

test("env.STRIMSERVER_CONTROLLER_URL is used when options do not set it", () => {
  const cfg = normalize({}, { STRIMSERVER_CONTROLLER_URL: "https://env.example:5555" })
  assert.equal(cfg.controllerUrl, "https://env.example:5555")
})

test("empty options.controllerUrl is treated as absent and falls through to env", () => {
  const cfg = normalize(
    { controllerUrl: "" },
    { STRIMSERVER_CONTROLLER_URL: "https://env.example" },
  )
  assert.equal(cfg.controllerUrl, "https://env.example")
})

test("options.token wins over env.STRIMSERVER_CONTROLLER_TOKEN", () => {
  const cfg = normalize(
    { controllerUrl: "https://ctrl.example", token: "options-token" },
    { STRIMSERVER_CONTROLLER_TOKEN: "env-token" },
  )
  assert.equal(cfg.token, "options-token")
})

test("env.STRIMSERVER_CONTROLLER_TOKEN is used when options do not set a token", () => {
  const cfg = normalize(
    { controllerUrl: "https://ctrl.example" },
    { STRIMSERVER_CONTROLLER_TOKEN: "env-token" },
  )
  assert.equal(cfg.token, "env-token")
})

test("empty options.token is treated as absent and falls through to env", () => {
  const cfg = normalize(
    { controllerUrl: "https://ctrl.example", token: "" },
    { STRIMSERVER_CONTROLLER_TOKEN: "env-token" },
  )
  assert.equal(cfg.token, "env-token")
})

test("empty token in both options and env resolves to undefined", () => {
  const cfg = normalize(
    { controllerUrl: "https://ctrl.example", token: "" },
    { STRIMSERVER_CONTROLLER_TOKEN: "" },
  )
  assert.equal(cfg.token, undefined)
})

test("absent token resolves to undefined", () => {
  const cfg = normalize({ controllerUrl: "https://ctrl.example" })
  assert.equal(cfg.token, undefined)
})

test("token is preserved alongside mTLS when the controller is https", () => {
  const cfg = normalize({ controllerUrl: "https://ctrl.example", token: "secret" })
  assert.deepEqual(cfg, {
    controllerUrl: "https://ctrl.example",
    token: "secret",
    requestTimeoutMs: DEFAULT_TIMEOUT,
    tls: DEFAULT_TLS,
  })
})

test("strips a single trailing slash from the resolved URL", () => {
  assert.equal(
    normalize({ controllerUrl: "https://ctrl.example/" }).controllerUrl,
    "https://ctrl.example",
  )
})

test("strips multiple trailing slashes from the resolved URL", () => {
  assert.equal(
    normalize({ controllerUrl: "https://ctrl.example///" }).controllerUrl,
    "https://ctrl.example",
  )
})

test("strips trailing slash after a path segment", () => {
  assert.equal(
    normalize({ controllerUrl: "https://ctrl.example/api/" }).controllerUrl,
    "https://ctrl.example/api",
  )
})

test("strips trailing slash from the configured URL", () => {
  assert.equal(
    normalize({ controllerUrl: `${TEST_URL}/` }).controllerUrl,
    TEST_URL,
  )
})

test("rejects a URL carrying a username and password", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "https://user:pass@ctrl.example" }),
    USERINFO_MESSAGE,
  )
})

test("rejects a URL carrying only a username", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "https://user@ctrl.example" }),
    USERINFO_MESSAGE,
  )
})

test("rejects a URL carrying only a password", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "https://:pass@ctrl.example" }),
    USERINFO_MESSAGE,
  )
})

test("rejects a plaintext http controller URL", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "http://ctrl.example" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects a plaintext http controller URL carrying a token", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "http://ctrl.example", token: "secret" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects an env plaintext controller URL", () => {
  assertConfigError(
    () => normalize(undefined, { STRIMSERVER_CONTROLLER_URL: "http://ctrl.example" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects a non-absolute URL with the exact message", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "ctrl.example:4000" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects a clearly malformed URL with the exact message", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "not a url" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects a non-http(s) protocol with the exact message", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "ftp://ctrl.example" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects a file: URL with the exact message", () => {
  assertConfigError(
    () => normalize({ controllerUrl: "file:///tmp/socket" }),
    INVALID_URL_MESSAGE,
  )
})

test("rejects an invalid env URL with the exact message", () => {
  assertConfigError(
    () => normalize(undefined, { STRIMSERVER_CONTROLLER_URL: "ftp://ctrl.example" }),
    INVALID_URL_MESSAGE,
  )
})

test("URL validation precedes PKI loading", () => {
  assertConfigError(
    () => normalizeConfig(
      { controllerUrl: "http://ctrl.example" },
      { [PKI_DIR_ENV]: join(PKI_ROOT, "missing") },
    ),
    INVALID_URL_MESSAGE,
  )
})

test("keeps an in-range integer timeout unchanged", () => {
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 5000 }).requestTimeoutMs, 5000)
})

test("uses the inclusive lower bound of 1000", () => {
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 1000 }).requestTimeoutMs, 1000)
})

test("uses the inclusive upper bound of 60000", () => {
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 60000 }).requestTimeoutMs, 60000)
})

test("truncates fractional timeouts toward zero", () => {
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 5000.7 }).requestTimeoutMs, 5000)
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 1000.9 }).requestTimeoutMs, 1000)
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 60000.9 }).requestTimeoutMs, 60000)
})

test("clamps timeouts below the minimum up to 1000", () => {
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 999 }).requestTimeoutMs, 1000)
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 999.9 }).requestTimeoutMs, 1000)
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 0 }).requestTimeoutMs, 1000)
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: -100 }).requestTimeoutMs, 1000)
})

test("clamps timeouts above the maximum down to 60000", () => {
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 60001 }).requestTimeoutMs, 60000)
  assert.equal(normalize({ controllerUrl: TEST_URL, requestTimeoutMs: 123456 }).requestTimeoutMs, 60000)
})

test("falls back to 10000 for non-number and non-finite timeout values", () => {
  const fallbacks: unknown[] = [
    "5000",
    "abc",
    Number.NaN,
    Number.POSITIVE_INFINITY,
    Number.NEGATIVE_INFINITY,
    null,
    true,
    {},
    [],
  ]
  for (const value of fallbacks) {
    assert.equal(
      normalize({ controllerUrl: TEST_URL, requestTimeoutMs: value }).requestTimeoutMs,
      DEFAULT_TIMEOUT,
      `expected fallback for ${String(value)}`,
    )
  }
})

test("ignores an env timeout key because only options.requestTimeoutMs is read", () => {
  const cfg = normalize(
    { controllerUrl: TEST_URL },
    { STRIMSERVER_REQUEST_TIMEOUT_MS: "5000" } as Record<string, string | undefined>,
  )
  assert.equal(cfg.requestTimeoutMs, DEFAULT_TIMEOUT)
})

test("ignores unknown option keys and returns a plain four-key Config", () => {
  const cfg = normalize({
    controllerUrl: "https://ctrl.example",
    token: "secret",
    requestTimeoutMs: 5000,
    unknownKey: "ignored",
    anotherUnknown: 42,
  })
  assert.deepEqual(cfg, {
    controllerUrl: "https://ctrl.example",
    token: "secret",
    requestTimeoutMs: 5000,
    tls: DEFAULT_TLS,
  })
  assert.deepEqual(Object.keys(cfg).sort(), [
    "controllerUrl",
    "requestTimeoutMs",
    "tls",
    "token",
  ])
})

test("ignores an env record with unrelated keys", () => {
  const cfg = normalize({ controllerUrl: TEST_URL }, {
    PATH: "/usr/bin",
    HOME: "/home/user",
    SOMETHING_ELSE: "value",
  })
  assert.deepEqual(cfg, {
    controllerUrl: TEST_URL,
    token: undefined,
    requestTimeoutMs: DEFAULT_TIMEOUT,
    tls: DEFAULT_TLS,
  })
})

test("resolveConfigDir prefers XDG_CONFIG_HOME then HOME", () => {
  assert.equal(resolveConfigDir({ XDG_CONFIG_HOME: "/xdg", HOME: "/home/u" }), join("/xdg", "strimserver"))
  assert.equal(resolveConfigDir({ XDG_CONFIG_HOME: "  ", HOME: "/home/u" }), join("/home/u", ".config", "strimserver"))
  assert.equal(resolveConfigDir({ HOME: "/home/u" }), join("/home/u", ".config", "strimserver"))
  assertConfigError(
    () => resolveConfigDir({}),
    "cannot resolve config directory: set XDG_CONFIG_HOME or HOME",
  )
})

test("resolvePkiDir defaults to the sibling pki directory and honours the override", () => {
  assert.equal(resolvePkiDir({ HOME: "/home/u" }), join("/home/u", ".config", "strimserver", "pki"))
  assert.equal(
    resolvePkiDir({ HOME: "/home/u", STRIMSERVER_PKI_DIR: "/custom/pki" }),
    "/custom/pki",
  )
  assert.equal(
    resolvePkiDir({ HOME: "/home/u", STRIMSERVER_PKI_DIR: " /trimmed/pki " }),
    "/trimmed/pki",
  )
  assertConfigError(
    () => resolvePkiDir({ HOME: "/home/u", STRIMSERVER_PKI_DIR: "   " }),
    "STRIMSERVER_PKI_DIR is empty",
  )
})

test("pkiPaths uses the fixed client certificate filenames", () => {
  assert.deepEqual(pkiPaths("/pki"), {
    cert: join("/pki", "client.crt"),
    key: join("/pki", "client.key"),
    ca: join("/pki", "ca.crt"),
  })
  assert.equal(CLIENT_CERT_FILE, "client.crt")
  assert.equal(CLIENT_KEY_FILE, "client.key")
  assert.equal(CA_CERT_FILE, "ca.crt")
})

test("loadPkiMaterial reads cert, key, and CA", () => {
  withTempDir((root) => {
    const paths = writePki(join(root, "pki"))
    assert.deepEqual(loadPkiMaterial(paths), {
      cert: CERT_PEM,
      key: KEY_PEM,
      ca: CA_PEM,
    })
  })
})

test("loadPkiMaterial reports missing files per label and path", () => {
  withTempDir((root) => {
    const paths = pkiPaths(join(root, "pki"))
    assert.throws(
      () => loadPkiMaterial(paths),
      (error: unknown) => {
        assert.ok(error instanceof ConfigError)
        assert.match(
          (error as Error).message,
          /^client certificate file is missing or unreadable: .*client\.crt \(ENOENT\)$/,
        )
        return true
      },
    )
  })
})

test("loadPkiMaterial rejects non-PEM certificate, key, and CA files", () => {
  withTempDir((root) => {
    const paths = pkiPaths(join(root, "pki"))
    mkdirSync(join(root, "pki"), { recursive: true })
    writeFileSync(paths.cert, "")
    assertConfigError(
      () => loadPkiMaterial(paths),
      `client certificate file is not PEM data: ${paths.cert}`,
    )

    writeFileSync(paths.cert, CERT_PEM)
    writeFileSync(paths.key, "not a key")
    assertConfigError(
      () => loadPkiMaterial(paths),
      `client key file is not PEM data: ${paths.key}`,
    )

    writeFileSync(paths.key, KEY_PEM)
    writeFileSync(paths.ca, "not a ca")
    assertConfigError(
      () => loadPkiMaterial(paths),
      `client CA file is not PEM data: ${paths.ca}`,
    )
  })
})

test("tlsOptions verifies the server and carries client credentials", () => {
  const options = tlsOptions({ cert: CERT_PEM, key: KEY_PEM, ca: CA_PEM })
  assert.deepEqual(options, {
    cert: CERT_PEM,
    key: KEY_PEM,
    ca: CA_PEM,
    rejectUnauthorized: true,
  })
})

test("normalizeConfig resolves the default pki directory from XDG_CONFIG_HOME", () => {
  withTempDir((root) => {
    writePki(join(root, "strimserver", "pki"))
    const cfg = normalizeConfig({ controllerUrl: TEST_URL }, { XDG_CONFIG_HOME: root, HOME: "/ignored" })
    assert.deepEqual(cfg.tls, DEFAULT_TLS)
  })
})

test("normalizeConfig resolves the default pki directory from HOME", () => {
  withTempDir((root) => {
    writePki(join(root, ".config", "strimserver", "pki"))
    const cfg = normalizeConfig({ controllerUrl: TEST_URL }, { HOME: root })
    assert.deepEqual(cfg.tls, DEFAULT_TLS)
  })
})

test("normalizeConfig prefers STRIMSERVER_PKI_DIR over XDG paths", () => {
  withTempDir((root) => {
    const overrideDir = join(root, "override")
    writePki(overrideDir)
    const cfg = normalizeConfig({ controllerUrl: TEST_URL }, {
      XDG_CONFIG_HOME: join(root, "xdg-empty"),
      HOME: join(root, "home-empty"),
      STRIMSERVER_PKI_DIR: overrideDir,
    })
    assert.deepEqual(cfg.tls, DEFAULT_TLS)
  })
})

test("normalizeConfig fails clearly when default PKI files are missing", () => {
  withTempDir((root) => {
    assert.throws(
      () => normalizeConfig({ controllerUrl: TEST_URL }, { XDG_CONFIG_HOME: root }),
      (error: unknown) => {
        assert.ok(error instanceof ConfigError)
        assert.match(
          (error as Error).message,
          /^client certificate file is missing or unreadable: .*strimserver\/pki\/client\.crt \(ENOENT\)$/,
        )
        return true
      },
    )
  })
})

test("normalizeConfig fails clearly when no config directory can be resolved", () => {
  assertConfigError(
    () => normalizeConfig({ controllerUrl: TEST_URL }, {}),
    "cannot resolve config directory: set XDG_CONFIG_HOME or HOME",
  )
})

test("normalizeConfig does not include certificate contents in load errors", () => {
  withTempDir((root) => {
    const dir = join(root, "pki")
    mkdirSync(dir, { recursive: true })
    const paths = pkiPaths(dir)
    writeFileSync(paths.cert, CERT_PEM)
    writeFileSync(paths.key, KEY_PEM)
    writeFileSync(paths.ca, "invalid ca material")
    assert.throws(
      () => normalizeConfig({ controllerUrl: TEST_URL }, { STRIMSERVER_PKI_DIR: dir }),
      (error: unknown) => {
        assert.ok(error instanceof ConfigError)
        assert.equal((error as Error).message.includes("ZmFrZS1jZXJ0"), false)
        assert.equal((error as Error).message.includes("ZmFrZS1rZXk"), false)
        return true
      },
    )
  })
})

test("normalizeConfig reads the certificate bytes unchanged from the pki files", () => {
  withTempDir((root) => {
    const dir = join(root, "pki")
    writePki(dir)
    const cfg = normalizeConfig({ controllerUrl: TEST_URL }, { STRIMSERVER_PKI_DIR: dir })
    assert.equal(cfg.tls.cert, readFileSync(join(dir, "client.crt"), "utf8"))
    assert.equal(cfg.tls.key, readFileSync(join(dir, "client.key"), "utf8"))
    assert.equal(cfg.tls.ca, readFileSync(join(dir, "ca.crt"), "utf8"))
  })
})
