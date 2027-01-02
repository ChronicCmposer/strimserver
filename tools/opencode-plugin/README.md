# strimserver egress stream timer — opencode plugin

An [opencode](https://opencode.ai) plugin that exposes the strimserver controller's
egress stream timer as four tools the model can call. It reads the live controller
state and drives the timer, so the assistant never has to guess a countdown.

The plugin talks to the controller's HTTPS mTLS API directly (`GET /status`,
`POST /control`). It uses Node's built-in `node:https` transport with the
client certificate, key, and CA from the installed PKI directory. Its only
import beyond the standard library is `@opencode-ai/plugin`, the host package
(targeting `1.19.5`). The build inlines that package into `dist/index.js`, so
the installed plugin needs no runtime module resolution and no `node_modules`
beside it.

## Install

The plugin ships as a self-contained ESM bundle. Build it once, then point
opencode at the package directory — the same layout dcp uses:

```sh
cd tools/opencode-plugin
bun run build        # writes dist/index.js with @opencode-ai/plugin bundled in
```

```jsonc
// ~/.config/opencode/opencode.json
{
  "plugin": ["file:///absolute/path/to/tools/opencode-plugin"]
}
```

opencode reads `package.json` (`exports["./server"]`, then `main`) and imports
`dist/index.js`. Because the bundle contains the host package, opencode's
embedded Bun runtime never has to resolve `@opencode-ai/plugin` from the plugin
directory. The build itself must be able to see the host package (the checkout's
local `node_modules`, or opencode's config `node_modules`).

### Alternate: copy the sources under a config directory

opencode installs `@opencode-ai/plugin` into each config directory, so sources
copied there resolve it by walking up to `~/.config/opencode/node_modules` and
need no build:

```sh
mkdir -p ~/.config/opencode/plugins/strimserver-timer
cp -R tools/opencode-plugin/src/. ~/.config/opencode/plugins/strimserver-timer/
```

Copy the contents of `src/` together, keeping the relative import specifiers
(`./config.ts`, `./client.ts`, …) intact — `plugin.ts` imports its siblings by
relative path, so the files must stay in the same directory.

## Configuration

Configuration is resolved once when the plugin loads. Options can be supplied in
the plugin's options object or through environment variables; for each key the
first non-empty value wins, and an empty string counts as absent.

| option | environment variable | default |
|---|---|---|
| `controllerUrl` | `STRIMSERVER_CONTROLLER_URL` | required (no default) |
| `token` | `STRIMSERVER_CONTROLLER_TOKEN` | unset |
| `requestTimeoutMs` | — (options only) | `10000` |
| — | `STRIMSERVER_PKI_DIR` | `$XDG_CONFIG_HOME/strimserver/pki`, fallback `~/.config/strimserver/pki` |

- **`controllerUrl`** is required and has no default; set the `controllerUrl`
  option or `STRIMSERVER_CONTROLLER_URL`. When neither is set, plugin load fails
  with `controllerUrl is required: set the controllerUrl option or
  STRIMSERVER_CONTROLLER_URL`. It must be an absolute `https:` URL. Plaintext
  `http:` URLs are rejected with a configuration error. Trailing slashes are
  stripped before use. A URL carrying a username or password is rejected — put
  credentials in the token or client certificate, never in the URL.
- **`token`** is optional and, when set, is sent as `Authorization: Bearer
  <token>`. An empty value means "no token". The plugin always authenticates
  with the client certificate; a token is only an additional header and is
  never a substitute for mTLS.
- **`requestTimeoutMs`** is an options-only key (no env var). A finite number is
  truncated and clamped to the inclusive range **1000–60000 ms**; any other
  value (including numeric strings, `NaN`, or `Infinity`) falls back to
  `10000`.
- **`STRIMSERVER_PKI_DIR`** overrides the client PKI directory. Otherwise the
  plugin uses `$XDG_CONFIG_HOME/strimserver/pki`, falling back to
  `~/.config/strimserver/pki`. The directory must contain the fixed filenames
  `client.crt`, `client.key`, and `ca.crt`.

All three PKI files are read and validated when the plugin loads. A missing,
unreadable, or non-PEM certificate, key, or CA file fails plugin load with a
clear `ConfigError` naming the file. Invalid configuration fails plugin load
with a clear `ConfigError`; the plugin is not started with a partial or unsafe
configuration.

## Tools

The plugin registers exactly four tools.

### `strimserver_status`

Reads the controller's `/status` and reports the egress stages
(`scale_and_egress` and `single_stage_egress`) plus the timer. The timer is one of
`idle`, `armed`, `running`, or `expired`, with its target and — while running —
the remaining time. This is the authoritative source for the countdown: never
estimate it. A controller that reports no timer is shown as `idle`. A transport
failure is reported as unreachable; an HTTP, decode, or shape failure is reported
as a controller error (the controller is reachable but unhealthy). This tool never
throws.

### `strimserver_timer_arm`

Sets the timer target to `durationSec` (1–604800 seconds).

Arming is **not** starting. It only sets a target:

- It does not start a stopped stream.
- The countdown begins only once egress is running.
- Arming while running restarts the countdown.
- Arming while `expired` and still running cancels the committed stop and
  counts from now.
- Arming while stopped just sets the target and waits.

To stream for N seconds from a stopped state, use `strimserver_egress_start` with
`durationSec` instead. The controller enforces the deadline.

### `strimserver_timer_clear`

Clears the timer target idempotently. It does not resume egress and does not
cancel an already-committed stop. Clearing also suppresses the environment
default auto-arm until an explicit arm, an explicit egress start, or an egress
stop from another client.

### `strimserver_egress_start`

Starts egress. This is **consequential** — there is no stop tool — so use it
deliberately.

- **Without `durationSec`:** a plain start. One `POST /control`; no preflight.
- **With `durationSec`:** first a `GET /status` preflight. Only when the timer
  carries a string `state` does the plugin send a single atomic `POST /control`
  that arms and starts together. Do not also call `strimserver_timer_arm` in that
  case. If the preflight shows an absent timer, the controller predates the timer
  wire: the request is refused as a version mismatch and nothing is sent (use a
  plain start or upgrade the controller). A present-but-malformed timer is
  refused with a malformed-timer error. The duration start checks the timer
  shape before mutating; exactly one non-mutating preflight precedes at most one
  mutating request.

### Arm vs. start at a glance

| goal | tool |
|---|---|
| read state and remaining time | `strimserver_status` |
| set a target without touching egress | `strimserver_timer_arm` |
| forget the target | `strimserver_timer_clear` |
| start egress that auto-stops after N seconds | `strimserver_egress_start` with `durationSec` |
| start egress and leave the timer alone | `strimserver_egress_start` without `durationSec` |

Arming never starts egress; starting with a duration arms and starts atomically
in one request.

## Security boundary

The plugin reaches the controller only over HTTPS with mutual TLS. Understand
the boundary before you deploy it.

- **No plaintext fallback.** `controllerUrl` must be configured explicitly with
  no default. A plaintext `http:` URL is rejected at configuration load and
  again by the request transport before any socket is opened.
- **Client certificates are required.** The plugin presents `client.crt` and
  `client.key`, verifies the controller against `ca.crt` with hostname
  verification enabled, and refuses to load when the PKI files are missing or
  invalid. The controller rejects connections without a trusted client
  certificate.
- **Handshake failures are distinct.** Certificate and TLS handshake errors are
  reported as `controller TLS handshake failed at <url>` and are never retried.
- **Certificates and tokens are never logged and are redacted in errors.**
  Request errors pass through PEM certificate, token, and URL userinfo redaction
  before they reach a tool result, so certificate contents, a token, or an
  embedded `user:pass@` never appear in output. PKI load errors include only the
  file path and error code, never the file contents.

## Compatibility with an older controller

A controller that predates the timer wire has no `timer` field in `/status`.
Against such a controller:

- `strimserver_status` still reports the egress stages and shows the timer as
  `idle (controller reports no timer)`.
- `strimserver_egress_start` **with** `durationSec` refuses: it reports that the
  controller predates the timer wire, does not send the duration start, and
  suggests a plain egress start or a controller upgrade.
- `strimserver_egress_start` **without** `durationSec`, and the other tools that
  only require `/control`, behave normally where the controller supports them.

## Testing

The test suites use `node:test` and inject a fake `fetch` or fake HTTPS
transport; they never contact a real controller and never import `src/plugin.ts`
(which imports the host package). They cover HTTPS-only enforcement, PKI path
and file loading, certificate option wiring, handshake error classification,
and certificate/token redaction.

- On a host **without Node TypeScript support** (for example Node 24), run the
  tests with Bun:

  ```sh
  bun test test/*.test.ts
  ```

- On **Node >= 26**, which strips TypeScript types natively, run:

  ```sh
  node --test test/*.test.ts
  ```

The tests do not need the build. `bun run build` produces only
`dist/index.js`, which is gitignored.
