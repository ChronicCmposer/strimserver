# Defect log - repository architecture concept map

Date: 2026-12-20
Scope: self-review of the new `docs/architecture-concept-map.md` (architecture concept map for the entire strimserver repository), covering mechanical diagram checks, factual verification against repository files and Bazel targets, and a 4-layer document review.

## Findings

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| 01 | Medium | accuracy/security-misstatement | fixed | `docs/architecture-concept-map.md:51-54` and `docs/architecture-concept-map.md:137`; repo evidence `core/v2/src/control/http.rs:326` (healthz and telemetry are allowed before bearer auth), `core/v2/src/control/auth.rs:79-92` (no token configured disables auth), `README.md:153-155` (`/telemetry` is unauthenticated on the control port). | The first draft stated `Bearer auth (CONTROLLER_AUTH_TOKEN)` and `Bearer token` as blanket facts in the control-plane and client boxes. That could mislead readers into believing the control surface always required bearer auth and that every endpoint was authenticated, omitting that the token is optional and that `/healthz` and `/telemetry` are unauthenticated. | Fixed the map: lines 52-54 now state `optional Bearer auth:`, `CONTROLLER_AUTH_TOKEN`, and `/healthz,/telemetry unauthenticated`; line 137 now states `optional Bearer token; local/remote`. Re-verified with `python3 /tmp/check_arch_map.py docs/architecture-concept-map.md` (exit 0, OK). |

## Review outcome

APPROVE after the fix. Four-layer review result:

1. Correctness/accuracy: one Medium defect found and fixed (ID 01). All asserted repository paths, Bazel labels, crate/binary names, services, ports, routes, and shipped-vs-legacy relationships were checked against the repo.
2. Omissions/misleading/security claims: the only security-relevant misstatement was the auth wording in ID 01; remaining abstractions are declared in the in-diagram ASSUMPTIONS panel (including dashed-edge semantics, simplified media stages, and quantity definitions).
3. Consistency with repo layout/naming and `ascii-concept-maps` rules: one fenced `text` block, fixed 3-column canvas (lefts 1/47/93, width 44, right edge 136), no tabs/wide glyphs, continuous borders, arrowheads on their own rows, filled horizontal connectors, complete legend, and in-block assumptions/quantity definitions.
4. Presentation/maintainability/readability: the map uses labelled plane handoffs and clearly separates shipped Rust v2 + Rust bundles from retained Go/C bundles and alternate C/asm implementations.

Positive observation: the map is more than a box list - it shows the build-to-package-to-deploy flow, splits the v2 control plane from the media data plane, labels the runtime network interfaces (:9000 SRT, :4000 HTTP/WS, outbound RTMP), and marks `[shipped]`, `[legacy/alt]`, and `[simplified]` consistently.

## Final verification evidence

- Mechanical checker (final state after the review fix):
  - Command: `python3 /tmp/check_arch_map.py docs/architecture-concept-map.md`
  - Exit code: `0`
  - Output: `OK: docs/architecture-concept-map.md: 156 lines, max 137 cols, 20 boxes, glyphs=─│┆┌┐└┘┬┴┼▲▼, 1 text fence, legend+assumptions complete`
- Factual verification:
  - Path/dir check for all repository paths and directories cited by the map printed no `MISSING` lines and ended with `path_checks=OK`.
  - Bazel label query of 31 asserted labels returned 31 labels with exit code `0`: `bazel query --noshow_progress 'set(//core/v2:strimserver //core/v2:image //core/v2:strimserver_image_tar_file //core/cli:strimserver-cli //core/cli:strimserver_cli_amd64 //core/cli:strimserver_cli_arm64 //core/types/control:strimserver_control_types //core/types/status:strimserver_status_types //core/types/path:strimserver_path_types //core:ffmpeg_image //core:mediamtx_image //core/controller:controller_image //core/controller:controller_image_c //core/controller/c:strimserver-controller //core/controller/alternate/asm:controller_asm //deploy/aws:stackctl //tools/ddns:strim_ddns_image //tools/bandwidth-test:iperf3_deployment_tar //tools/streamdeck-plugin:streamdeck_plugin_bundle //tools/streamdeck-plugin:streamdeck_plugin_tar_gz //:strimserver_deployment_tar_rust_amd64 //:strimserver_deployment_tar_rust_arm64 //:strimserver_deployment_tar_go_amd64 //:strimserver_deployment_tar_go_arm64 //:strimserver_deployment_tar_c_amd64 //:strimserver_deployment_tar_c_arm64 //:package_all //:package_cli //:package_cli_arm64 //:release //:publish_all)'`.
  - Key fact greps confirmed: SRT default `9000` (`core/v2/src/media/ingest_srt.rs:16`), stream id `publish:ingress0` (`core/v2/src/media/ingest_srt.rs:22`), control default `4000` (`core/v2/src/config/mod.rs:223`), `MAX_CONNECTIONS = 64` (`core/v2/src/control/server.rs:24`), healthz/telemetry auth bypass (`core/v2/src/control/http.rs:326`), optional token (`core/v2/src/control/auth.rs:82`), `libfdk_aac` (`core/v2/src/runtime.rs:546`), `h264_nvenc` (`core/v2/src/media/encode_video.rs:8`), `fps={VIDEO_FRAME_RATE},setpts` filter (`core/v2/src/media/filter.rs:62`), v2 bundle detection via `strimserver-container.tar` (`deploy/aws/deploy.sh:175`), and `strimserver:latest` repo tag (`core/v2/BUILD.bazel:753`).
- Repository hygiene: only `docs/architecture-concept-map.md` and `docs/defects/2026-12-20-repo-architecture-concept-map.md` were created; no other tracked repo files were modified, and scratch builder/checker scripts live under `/tmp`.
