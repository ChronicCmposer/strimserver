# Phase 01 defect log — Strimserver CLI shared wire-type crates

Date: 2026-12-19
Scope: new `core/types/{path,control,status}` crates and `core/v2` dependency/re-export migration.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked wire field names, serde rename attributes and Serialize/Deserialize round-trips for path/control/status DTOs and health types, CommandError status/body mapping, timer bounds/error messages, v2 re-exports preserving existing paths, absence of duplicate wire-type definitions in v2, no comment tokens in new `.rs` files, and preserving the pre-existing `.gitignore` modification. |

## Phase 02 defect log — CLI skeleton, config, theme/renderer, build info, signals

Date: 2026-12-19
Scope: new `core/cli` crate/binary, config bootstrap, theme/renderer, build info, and signal handling.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked build-info wiring parity with `core/v2`, `--version`/`--help`/unknown-arg exit codes, strict config schema/defaults/URL/color/model validation, atomic 0600 write and no-reprompt behavior, xterm-256 quantization and off-tty ANSI suppression, renderer layout 1 transitions/flushing, signal flag transitions, no new crates or comment tokens, and preservation of the pre-existing `.gitignore` modification. |

## Phase 03 defect log — curl FFI transport and strimserver REST client

Date: 2026-12-19
Scope: new `core/cli/src/curl.rs`, `core/cli/src/strimserver.rs`, BUILD wiring for pinned curl/mbedTLS/c-ares, and loopback transport/client tests.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked option constants against `third_party/curl/include/curl/curl.h`, pinned static curl/mbedTLS/c-ares linkage with host CA defaults (no embedded bundle), easy-handle/slist cleanup on all paths, safe callback abort/shutdown observation, capped body and streaming write paths, loopback status/control/healthz decoding and classification, token/userinfo redaction, absence of comment tokens in new `.rs` files, clean `git diff --check`, and preservation of the pre-existing `.gitignore` modification. |

## Phase 04 defect log — tool registry and built-in tools

Date: 2026-12-19
Scope: `core/cli/src/tools/{mod,strimserver,current_time,build_info}.rs`, tool registry, and built-in tool tests.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| 04-01 | Minor | Wire serialization | fixed | phase-01 `core/types/control/src/lib.rs` `ControlRequest::duration_secs` lacked `skip_serializing_if`; plugin `handlers.test.ts` expects plain clear/egress-start bodies without `durationSec` | Serializing a `ControlRequest` with `duration_secs: None` emitted `"durationSec":null`, diverging from plugin request bodies for `strimserver_timer_clear` and plain `strimserver_egress_start`. | Added `skip_serializing_if = "Option::is_none"` to `ControlRequest::duration_secs`; exact raw-body assertions in `tools_strimserver_test` now verify clear and plain-start bodies omit `durationSec`. |
| — | — | — | — | — | No other defects found. | Checked all six tool registrations/schemas/verbatim descriptions, OpenAI definition shape, malformed/missing argument error paths, plugin-parity status rendering/validation/timer/stage edge cases, egress duration preflight refusal and no-post behavior, timer bounds, current_time fixed-TZ output fields/format, build_info constants, absence of comment tokens in new `.rs` files, and preservation of the pre-existing `.gitignore` modification. |

## Phase 05 defect log — inference API client, SSE streaming, preflight probes

Date: 2026-12-19
Scope: `core/cli/src/llm/{mod,request,sse,client,preflight}.rs`, chat request construction, SSE stream assembly/metadata, `/usage` and `/models` preflight probes, and loopback tests.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked pinned request URL/headers/body fields and forbidden-field absence, stable per-process `x-opencode-session` UUID, empty-system omission and history ordering/reasoning/tool-call replay, SSE chunk/UTF-8/CRLF/keepalive/malformed/EOF handling without `[DONE]`, fragmented/parallel tool-call assembly, usage/cache/reasoning/cost/opencode metadata and rate-limit/log-id/retry header capture, HTTP/transport/abort error classification with redaction, zero-token `/usage` and unauthenticated `/models` preflight parsing and distinct failures, absence of comment tokens in new `.rs` files, clean `git diff --check`, and preservation of the pre-existing `.gitignore` modification. |

## Phase 06 defect log — session loop, streaming transcript, stats, shutdown

Date: 2026-12-19
Scope: `core/cli/src/{session,stats}.rs`, `core/cli/src/tools/mod.rs` error-result marking, CLI startup wiring, option-B statistics and summary formatting, signal/EOF shutdown, and loopback integration tests.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked startup config load-or-bootstrap ordering and validation, help/version bypass, terminal color check only on tty, healthz then usage then models preflight ordering and distinct plain-stderr exit-1 failures, one-line prompt loop with whitespace re-prompt and EOF graceful path, streaming thinking/content/tool-call layout-1 rendering with off-tty ANSI suppression, sequential tool loop with reasoning/tool-call replay and protocol-valid history, hybrid failed-turn rollback both branches, shared monotonic step counter and option-B assistant/tool blocks plus summary/per-tool aggregates/exit usage poll fallback, SIGINT/SIGTERM abort and second-signal force behavior, absence of comment tokens in new `.rs` files, loopback-only tests with temp XDG config, clean `git diff --check`, and preservation of the pre-existing `.gitignore` modification. |

## Phase 07 defect log — static musl packaging, deployment tars, publish wiring

Date: 2026-12-19
Scope: `tools/bazel/rust_musl_transition.bzl`, `core/cli` musl arch targets and Go ELF linkage test, root CLI deployment tar/checksum/package/release/publish targets, and release/publish script argument handling.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| 07-01 | Info | Pre-existing test failure | deferred | `bazel test //tools/check-deps/...` → `//tools/check-deps:extractorimpl_test` fails `TestExtractVendoredPinsRealRepo`: `got 64 pins, want 67` (missing `ra_ap_rustc_lexer`, `unicode_properties`, `unicode_xid`). | Pre-existing vendored-pin extraction mismatch already recorded in `docs/defects/2026-12-17-phase7.md` (P7-D4); unrelated to Phase 07 changes and no Rust pins were edited. | Deferred to the vendored-pin/check-deps owner; not masked by editing the fixture. |
| — | — | — | — | No new defects found. | Checked amd64/arm64 transitioned CLI binaries are ELF64 x86-64/aarch64 with no `PT_INTERP`/`DT_NEEDED`; CLI tars contain exactly one root `strimserver-cli` member mode `0755`; sha256 files verify and name the published basenames; `package_all`/`package_cli`/`release`/`publish_strimserver`/`publish_all` and existing scripts match argument positions and S3 keys; no new crates/pins, no new Bash scripts, no comments added to new `.rs`/Go/Starlark sources, clean `git diff --check`, and pre-existing `.gitignore` untouched. |

## Phase 08 defect log — commit, version bump, stackctl deploy

Date: 2026-12-19
Scope: final commit/push to both remotes, patch version bump, and stackctl deploy.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked working-tree hygiene (only intended phase 01–07 artifacts plus `.gitignore`; ignored `.ralph/` excluded), `git diff --check`, secret scan of new files, `bazel test //core/types/... //core/v2:all //core/cli/...` (50/50 pass), clean tree and synced `origin/dev` before bump, annotated tag on HEAD on both remotes, and `BAZEL_RELEASE_CONFIG=release` in `deploy/aws/.env`. |
