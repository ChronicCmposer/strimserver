# strimserver repository architecture concept map

```text
 STRIMSERVER - REPOSITORY ARCHITECTURE CONCEPT MAP (2026-12-20)
 Plane order top to bottom: BUILD, SOURCE, PACKAGE, DELIVERY, RUNTIME. Solid edges = payload/artifact; dashed = control/signal.
 [shipped] = current Rust v2 single-binary path; [legacy/alt] = retained rollback or alternate implementation (not on shipped v2 path)

 ─ PLANE 1: BUILD, DEPENDENCIES AND RELEASE ─────────────────────────────────────────────────────────────────────────────────────────────
 ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐
 │ BUILD INPUTS + PINS                      │  │ PINNED DEPENDENCY SOURCES                │  │ VENDORED + GOVERNED                      │
 │ BUILD.bazel, MODULE.bazel, .bazelrc      │  │ MODULE.bazel http_archive + s3 fetch     │  │ third_party/: libav libsrt libfdk_aac    │
 │ Bazel 9.3.3; rules/ build_info.bzl       │  │ @ffmpeg_dist, @offline_segment_dist      │  │ cuda curl mbedtls crates protobuf-c      │
 │ tools/bazel/* transitions + qemu         │  │ tools/ffmpeg-dist, brb-screen, openssh   │  │ containerd-api ca-certificates yyjson    │
 │ rules_oci, rules_pkg, rules_go, rules_rs │  │ publish pinned tarballs to S3/release    │  │ tools/check-deps, deps-pins, lint;       │
 │ S3 fetch and mirror fallback in MODULE   │  │ S3 env: STRIMSERVER_S3_BUCKET/REGION     │  │ Makefile, README, plans/, docs/defects/  │
 └──────────────────────────────────────────┘  └──────────────────────────────────────────┘  └──────────────────────────────────────────┘
                       │                                             │                                             │
                       ┴─────────────────────────────────────────────┼─────────────────────────────────────────────┴
                                                                     │ locks, parses, configures
                                                                     ▼
                                               ┌──────────────────────────────────────────┐
                                               │ BAZEL GRAPH                              │
                                               │ analysis + actions; host-native default  │
                                               │ arch transitions amd64/arm64, musl/glibc │
                                               │ builds binaries, libs, tests, OCI images │
                                               │ packages tars, bundles, plugins, release │
                                               └──────────────────────────────────────────┘
                                                                     │
 ─ PLANE 2: SOURCE - SHARED TYPES, SHIPPED V2, LEGACY/ALT ───────────┼───────────────────────────────────────────────────────────────────
                       ┬─────────────────────────────────────────────┼─────────────────────────────────────────────┬
                       │                                             │ builds, links, tests                        │
                       ▼                                             ▼                                             ▼
 ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐
 │ SHARED TYPES + OPERATOR CLI              │  │ STRIMSERVER V2 [shipped]                 │  │ LEGACY / ALT + RUNTIME GLUE              │
 │ core/types/control: ControlRequest,      │  │ core/v2:strimserver (Rust, PID 1)        │  │ core/controller Go: containerd stage mgr │
 │ timer bounds, command errors             │  │ single process: media + control          │  │ HTTP/WS /status /control /event          │
 │ core/types/status: StatusSnapshot,       │  │ src/: config, control, health,           │  │ core/controller/c: C port of main.go     │
 │ health, timer, instance-idle types       │  │ logging, media, preflight, secret,       │  │ alternate/c: ARM64 C libs for asm port   │
 │ core/types/path: ingress0/normalized     │  │ supervisor, telemetry, termination,      │  │ alternate/asm: AArch64 asm controller    │
 │ core/cli: config, curl, llm/, session,   │  │ runtime; main.rs entrypoint              │  │ core/entrypoint.c + notify*.c: legacy    │
 │ render, signal, stats, tools; musl bin   │  │ ffi/: av, srt, epoll, net shims          │  │ mediamtx init + path events              │
 │                                          │  │                                          │  │ core/transcode.sh = legacy ffmpeg stage  │
 │                                          │  │                                          │  │ mediamtx.yaml.template + env files       │
 └──────────────────────────────────────────┘  └──────────────────────────────────────────┘  └──────────────────────────────────────────┘
                                                                     │ v2 modules
                       ┬─────────────────────────────────────────────┼─────────────────────────────────────────────┬
                       │                                             │                                             │
                       ▼                                             ▼                                             ▼
 ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐
 │ CONTROL PLANE [shipped]                  │  │ MEDIA DATA PLANE [shipped]               │  │ SUPERVISION + SUPPORT [shipped]          │
 │ HTTP + WebSocket on :4000                │  │ SRT ingest UDP :9000 (publish:ingress0)  │  │ supervisor: desired/actual, backoff,     │
 │ optional Bearer auth:                    │  │ MPEG-TS demux (libavformat)              │  │ bounded drain/join, restart classes      │
 │ CONTROLLER_AUTH_TOKEN                    │  │ HEVC decode hevc_cuvid / CUDA            │  │ health gates: gpu, srt, control, sup     │
 │ /healthz,/telemetry unauthenticated      │  │ scale_cuda + fps=60 + setpts             │  │ preflight: IMDSv2 + EC2 DryRun           │
 │ GET /status /healthz /metrics            │  │ h264_nvenc encode; AAC libfdk_aac        │  │ termination_worker: EC2 self-terminate   │
 │ GET /telemetry SSE; GET /subscribe WS    │  │ silence when audio absent; pacing/rebase │  │ telemetry: per-frame NDJSON + SSE        │
 │ POST /control (egress,timer,instance)    │  │ FLV over RTMP to Twitch                  │  │ logging; secret redaction; signals       │
 │ POST /event legacy path events           │  │ offline clip fallback when no publisher  │  │ config/envfile + --check-env flag        │
 │ epoll thread: 64 conns; status bus       │  │                                          │  │                                          │
 │ timer media-time; idle state machine     │  │                                          │  │                                          │
 └──────────────────────────────────────────┘  └──────────────────────────────────────────┘  └──────────────────────────────────────────┘
                       │                                             │                                             │
                       ┴─────────────────────────────────────────────┼─────────────────────────────────────────────┴
 ─ PLANE 3: PACKAGE AND ARTIFACTS ───────────────────────────────────┼───────────────────────────────────────────────────────────────────
                                                                     │ images, tars, units
                                                                     ▼
                                               ┌──────────────────────────────────────────┐
                                               │ PACKAGE COMPOSER (Bazel targets)         │
                                               │ oci_image / oci_load: scratch or base    │
                                               │ pkg_tar + expand_template unit rules     │
                                               │ //:package*, //:release, //:publish_*    │
                                               │ Makefile facade; scripts/*.sh            │
                                               └──────────────────────────────────────────┘
                                                                     │
                       ┬─────────────────────────────────────────────┼─────────────────────────────────────────────┬
                       │                                             │ bundle matrix + tools                       │
                       ▼                                             ▼                                             ▼
 ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐
 │ SHIPPED IMAGE + RUST BUNDLES             │  │ LEGACY BUNDLES + SATELLITES              │  │ CLI + TOOL DISTRIBUTABLES                │
 │ //core/v2:image = strimserver:latest     │  │ //core:ffmpeg_image, mediamtx_image      │  │ //core/cli:strimserver_cli_amd64/arm64   │
 │ /usr/local/bin/strimserver + glibc       │  │ //core/controller:controller_image(_c)   │  │ musl-static strimserver-cli binary       │
 │ ca certs, nsswitch, offline mp4          │  │ //:strimserver_deployment_tar_go_*       │  │ //:package_cli / //:package_cli_arm64    │
 │ CDI injects NVIDIA driver libs           │  │ //:strimserver_deployment_tar_c_*        │  │ //tools/streamdeck-plugin:               │
 │ //:strimserver_deployment_tar_rust_*     │  │ legacy tars: controller/ffmpeg/mediamtx  │  │ streamdeck_plugin_bundle (.zip)          │
 │ amd64/arm64 tar + sha256                 │  │ + offline mp4, openssh rpm, scripts      │  │ + streamdeck_plugin_tar_gz (.tar.gz)     │
 │ strimserver-container.tar + v2 unit      │  │ //tools/ddns:strim_ddns_image            │  │ //:package_all = eight deployment tars   │
 │ scripts, ddns, nvidia/deploy libs        │  │ //tools/bandwidth-test iperf3 tar        │  │ //:release adds plugin zip + tar.gz      │
 └──────────────────────────────────────────┘  └──────────────────────────────────────────┘  └──────────────────────────────────────────┘
                       │                                             │                                             │
                       ┴─────────────────────────────────────────────┼─────────────────────────────────────────────┴
 ─ PLANE 4: DELIVERY, DEPLOY AND RUNTIME ────────────────────────────┼───────────────────────────────────────────────────────────────────
                                                                     │ release assets; S3 uploads
                                                                     ▼
                                               ┌──────────────────────────────────────────┐
                                               │ RELEASE + DEPLOY ENTRYPOINTS             │
                                               │ //:release = scripts/release.sh (GitHub) │
                                               │ //:publish_all = S3 (publish_*.sh)       │
                                               │ //deploy/aws:stackctl: Go wrapper for    │
                                               │ pinned stackctl; --project deploy/aws;   │
                                               │ mutating verbs need --config=release     │
                                               └──────────────────────────────────────────┘
                                                                     │ stackctl deploy / launch
                                                                     ▼
                                               ┌──────────────────────────────────────────┐
                                               │ AWS CONTROL PLANE + BOOTSTRAP            │
                                               │ deploy/stackctl-{infra,operator}.yaml    │
                                               │ CloudFormation VPC/SG/IAM/Image Builder  │
                                               │ stackctl-setup.sh mounts nvme, SSM key   │
                                               │ deploy.sh imports tars, installs unit    │
                                               │ lib/nvidia.sh / setup-gpu.sh floor       │
                                               │ DDNS unit; secrets 0600; instance tags   │
                                               │ docs: deploy/aws/README.md migration     │
                                               └──────────────────────────────────────────┘
                                                                     │ boots unit on EC2
                                                                     ▼
                                               ┌──────────────────────────────────────────┐
                                               │ EC2 GPU HOST RUNTIME                     │
                                               │ AL2023 DLAMI; /mnt/nvme containerd       │
                                               │ systemd unit; CDI GPU device             │
                                               │ ctr imports strimserver-container.tar    │
                                               │ or legacy controller/ffmpeg/mediamtx     │
                                               │ runs strimserver:latest (Rust v2)        │
                                               │ mounts env + passphrase (ro) + logs      │
                                               │ driver floor 620.70.06; gpu acceptance   │
                                               └──────────────────────────────────────────┘
                                                                     │
                       ┌─────────────────────────────────────────────┴─────────────────────────────────────────────┐
                       ▲                                             ┆                                             │
                       │                                             ▼                                             ▼
 ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐  ┌──────────────────────────────────────────┐
 │ OPERATOR ENCODER (SRT INPUT)             │  │ CONTROL + TELEMETRY CLIENTS              │  │ EGRESS + CLOUD SINK                      │
 │ tools/local-encoder (OBS/FFmpeg)         │  │ tools/streamdeck-plugin on :4000         │  │ RTMP to Twitch ingest (outbound)         │
 │ SRT encrypted UDP :9000                  │  │ GET /subscribe + POST /control           │  │ logs redact Twitch key and secrets       │
 │ streamid publish:ingress0                │  │ core/cli: strimserver-cli HTTP + LLM     │  │ TELEMETRY_DIR NDJSON + summary files     │
 │ passphrase via read-only mount           │  │ tools/opencode-plugin: timer tools       │  │ instance idle = EC2 TerminateInstances   │
 │ tools/stream-mode: macOS diagnostics     │  │ GET /status + POST /control              │  │ preflight DryRun before side effects     │
 │ local-encoder scripts + env example      │  │ optional Bearer token; local/remote      │  │ DDNS update: stackctl or strim-ddns unit │
 └──────────────────────────────────────────┘  └──────────────────────────────────────────┘  └──────────────────────────────────────────┘

 LEGEND
   ─ │  box outline, plane banner rule, and solid payload/artifact edge (corners ┌ ┐ └ ┘)
   ▼ ▲  arrowheads on their own row (vertical directed edge)
   ┆    dashed vertical edge = control/signal/telemetry interaction
   ┬ ┴ ┼  split (one to many) / collect (many to one) / crossing junction
   [shipped] = current Rust v2 path; [legacy/alt] = retained rollback or alternate implementation

 ASSUMPTIONS / SIMPLIFICATIONS
   - Box = repo component, Bazel package, deploy artifact, or runtime process; rows share a 3-column grid
     (lefts 1/47/93, width 44, right edge 136); edges are primary producer to consumer/dependency flows.
   - Solid edges = payload/artifact/data flow; vertical stem + arrowhead = direction. Dashed = control/signal.
     Arrow labels name the handoff; arrows are simplified, not every internal call or test link is drawn.
     Dashed control edges abbreviate interactions (commands up / status down), not direction-exhaustive.
   - Ports: SRT UDP 9000, control HTTP/WS TCP 4000 (defaults in config/env example); RTMP egress is outbound.
   - Shipped path is Rust v2 + single scratch OCI image + Rust bundles; Go/C bundles retain legacy
     images/units, and alternate/{c,asm} are not wired into the shipped v2 bundle.
   - [simplified]: media pipeline collapses demux/decode/filter/encode/mux onto box lines; error, restart,
     timer, idle, telemetry, auth, and test details are summarized rather than enumerated.
   - Quantities: 64 conns = control epoll connection cap; 8 deployment tars = go/c/rust/cli x amd64/arm64.
     one process = v2 single PID 1 binary with no sibling stage containers.
```
