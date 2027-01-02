# strimserver repository architecture concept map

```text
 STRIMSERVER — REPOSITORY ARCHITECTURE CONCEPT MAP (Rust v2)
 Plane order: BUILD, SOURCE, PACKAGE, DELIVERY, RUNTIME.

 PLANE 1: BUILD, DEPENDENCIES AND RELEASE ─────────────────────────────────────────────────────────────
┌─────────────────────────────────────┐  ┌─────────────────────────────────────┐  ┌───────────────────────────────┐
│ BUILD INPUTS + PINS                 │  │ PINNED DEPENDENCY SOURCES           │  │ VENDORED + GOVERNED           │
│ BUILD.bazel, MODULE.bazel, .bazelrc │  │ MODULE.bazel http_archive + S3 fetch│  │ third_party/: libav, libsrt   │
│ Bazel 9.4.0; rules/ build_info.bzl  │  │ @offline_segment_dist, oracle:      │  │ libfdk_aac, cuda, curl,       │
│ tools/bazel/* transitions           │  │ libav, libsrt, libfdk_aac, curl     │  │ openssl, mbedtls, crates      │
│ rules_oci, rules_pkg, rules_go, rs  │  │ S3 env: STRIMSERVER_S3_BUCKET/REGION│  │ yyjson, check-deps, deps-pins │
└─────────────────────────────────────┘  └─────────────────────────────────────┘  └───────────────────────────────┘
                    │                                       │                                       │
                    └───────────────────────────────────────┼───────────────────────────────────────┘
                                                            ▼
                                      ┌──────────────────────────────────────────┐
                                      │ BAZEL GRAPH                              │
                                      │ analysis + actions; host-native default  │
                                      │ transitions amd64/arm64; builds tests,   │
                                      │ images, tars, bundles, generated files   │
                                      └──────────────────────────────────────────┘
                                                            │
 PLANE 2: SOURCE ────────────────────────────────────────────┼──────────────────────────────────────────
                    ┌───────────────────────────────────────┴───────────────────────────────────────┐
                    ▼                                       ▼                                       ▼
┌─────────────────────────────────────┐  ┌─────────────────────────────────────┐  ┌───────────────────────────────┐
│ SHARED TYPES + OPERATOR CLI         │  │ STRIMSERVER V2                      │  │ BUILD-TIME GENERATORS         │
│ core/types/control                  │  │ core/v2:strimserver (Rust, PID 1)   │  │ core/v2/tools/config_gen.rs   │
│ core/types/status                   │  │ single process: media + control     │  │ depends on server wire types  │
│ core/types/path; strimserver-deploy │  │ src/: config, control, health,      │  │ emits env example + Stream    │
│ core/cli: HTTP, config, stats, tools│  │ media, preflight, secret, telemetry │  │ Deck types; stale-check tests │
│ musl-static strimserver-cli         │  │ ffi/: av, srt, epoll, net shims     │  │                               │
└─────────────────────────────────────┘  └─────────────────────────────────────┘  └───────────────────────────────┘
                    │                                       │
                    └───────────────────┬───────────────────┘
                                        ▼
┌─────────────────────────────────────┐  ┌─────────────────────────────────────┐  ┌───────────────────────────────┐
│ CONTROL PLANE                       │  │ MEDIA DATA PLANE                    │  │ SUPERVISION + SUPPORT         │
│ HTTPS + WSS (mTLS) on :4000         │  │ SRT ingest UDP :9000                │  │ supervisor, backoff, drain    │
│ client cert (CA-verified) required  │  │ MPEG-TS demux (libavformat)         │  │ health gates: gpu/srt/control │
│ /healthz /status /metrics /telemetry│  │ HEVC decode (hevc_cuvid/CUDA)       │  │ preflight IMDSv2 + DryRun     │
│ /ingest/credentials; /subscribe WSS │  │ scale_cuda + fps=60 + setpts        │  │ self-termination worker       │
│ /control; /event compat; UDP 9001   │  │ h264_nvenc; AAC libfdk_aac          │  │ telemetry NDJSON/SSE, logs    │
│ epoll thread; timer; idle FSM       │  │ FLV/RTMP to Twitch; offline fallback│  │ config/env; --check-env       │
└─────────────────────────────────────┘  └─────────────────────────────────────┘  └───────────────────────────────┘
                                        │
 PLANE 3: PACKAGE AND ARTIFACTS ────────┼─────────────────────────────────────────────────────────────
                                        ▼
                          ┌──────────────────────────────────────────┐
                          │ PACKAGE COMPOSER (Bazel targets)         │
                          │ //core/v2:image = strimserver:latest     │
                          │ //core/v2:strimserver_image_tar_file     │
                          │ //:package* //:release //:publish_*      │
                          │ pkg_tar, OCI image, unit expansion       │
                          └──────────────────────────────────────────┘
                                        │
            ┌───────────────────────────┼───────────────────────────┐
            ▼                           ▼                           ▼
┌─────────────────────────────┐ ┌─────────────────────────────┐ ┌─────────────────────────────┐
│ STRIMSERVER IMAGE           │ │ STRIMSERVER BUNDLES         │ │ CLI + PLUGIN DISTRIBUTABLES │
│ /usr/local/bin/strimserver  │ │ //:package* ; macos tar.gz  │ │ //:package_cli(_arm64)      │
│ glibc, libstdc++/libgcc     │ │ strimserver-deployment-     │ │ Stream Deck plugin zip/tgz  │
│ offline mp4, CA certs       │ │ rust-{amd64,arm64}.tar      │ │ //tools/ddns image + units  │
│ CDI injects NVIDIA libs     │ │ + sha256; DDNS image/units  │ │ iperf3 bandwidth-test tar   │
└─────────────────────────────┘ └─────────────────────────────┘ └─────────────────────────────┘
                                        │
 PLANE 4: DELIVERY, DEPLOY AND RUNTIME ─┼─────────────────────────────────────────────────────────────
                                        ▼
                          ┌──────────────────────────────────────────┐
                          │ RELEASE + DEPLOY ENTRYPOINTS             │
                          │ //:release = scripts/release.sh (GitHub) │
                          │ //:publish_all / :publish_strimserver    │
                          │ //deploy/aws:stackctl (Go wrapper)       │
                          │ mutating stackctl verbs need release cfg │
                          └──────────────────────────────────────────┘
                                        │ stackctl deploy / launch
                                        ▼
                          ┌──────────────────────────────────────────┐
                          │ AWS CONTROL PLANE + BOOTSTRAP            │
                          │ stackctl infra/operator YAML             │
                          │ CloudFormation VPC/SG/IAM/Image Builder  │
                          │ deploy.sh imports tar, installs unit     │
                          │ lib/nvidia.sh / setup-gpu.sh floor       │
                          │ DDNS unit; secrets 0600; instance tags   │
                          └──────────────────────────────────────────┘
                                        │ boots unit on EC2
                                        ▼
                          ┌──────────────────────────────────────────┐
                          │ EC2 GPU HOST RUNTIME                     │
                          │ AL2023 DLAMI; /mnt/nvme containerd       │
                          │ systemd unit; CDI GPU device             │
                          │ ctr imports strimserver-container.tar    │
                          │ runs strimserver:latest (Rust v2)        │
                          │ env/passphrase/tls mounts                │
                          │ driver floor 620.70.06; GPU acceptance   │
                          └──────────────────────────────────────────┘
                                        │
            ┌───────────────────────────┼───────────────────────────┐
            ▼                           ▼                           ▼
┌─────────────────────────────┐ ┌─────────────────────────────┐ ┌─────────────────────────────┐
│ OBS PLUGIN + DEPLOY TOOL    │ │ CONTROL + TELEMETRY CLIENTS │ │ EGRESS + CLOUD SINK         │
│ tools/obs-plugin (arm64)    │ │ tools/streamdeck-plugin     │ │ RTMP to Twitch ingest       │
│ tools/strimserver-deploy    │ │ core/cli HTTPS/mTLS tools   │ │ logs redact secrets         │
│ HEVC/AAC -> TS + SEI        │ │ OpenCode timer tools; mTLS  │ │ telemetry NDJSON + summary  │
│ UDP probe 9001; mTLS creds  │ │ wss subscribe; /control     │ │ idle = TerminateInstances   │
│ SRT :9000 publish:ingress0  │ │ /healthz /status /metrics   │ │ DDNS via stackctl/strim-ddns│
└─────────────────────────────┘ └─────────────────────────────┘ └─────────────────────────────┘

LEGEND
  Solid boxes/edges = component and payload/artifact flow; ▼ = primary direction.
  [V2] = the single shipped Rust runtime; no legacy controller/ffmpeg/mediamtx stages.

ASSUMPTIONS / SIMPLIFICATIONS
  - Boxes are repo components, Bazel packages, artifacts, or runtime processes.
  - Ports: SRT UDP 9000, control HTTPS/WSS TCP 4000 (mTLS), UDP probe 9001; RTMP egress is outbound.
  - Media details collapse demux/decode/filter/encode/mux onto box lines.
  - Images ship without a bundled NVIDIA driver; CDI injects host driver libraries.
