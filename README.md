# strimserver

`strimserver` is a GPU-accelerated live-stream relay and
transcoding appliance for running a cloud-side streaming
endpoint. It accepts an encrypted SRT contribution feed,
demuxes the MPEG-TS input, decodes HEVC on the GPU, scales and
re-times the video, encodes H.264/AAC, and publishes a
Twitch-compatible RTMP egress stream.

The whole pipeline runs in a single Rust binary,
`strimserver` (`core/v2`). It listens for the SRT
contribution feed, demuxes the MPEG-TS input, decodes HEVC
on CUDA, scales and re-times to 60 fps, encodes H.264/AAC,
and muxes FLV over RTMP to Twitch — all in-process, with no
MediaMTX, no RTSP loopback, no shell transcode stage, and no
separate controller process. The binary exposes the same
HTTP/WebSocket control surface the Stream Deck plugin
already uses, plus a Prometheus `/metrics` endpoint and a
structured `health` object.

The project is designed around a local encoder plus an AWS
GPU instance. A local OBS/FFmpeg workflow sends MPEG-TS over
SRT to the EC2 host; the host uses NVIDIA
CUDA/NVENC/NVDEC to decode, scale, and re-encode the input
into H.264/AAC and forwards the result to Twitch. Deployment
scripts package one OCI image, the configuration, the
systemd unit, and a baked-in offline fallback clip into a
deployment bundle that can be attached to a GitHub release,
uploaded to S3, or used directly as a local file.

## Architecture

> **strimserver depends on [containerd](https://github.com/containerd/containerd)
> only to run its single OCI image.** There is no Docker,
> Kubernetes, or higher-level orchestrator in the loop, and
> there are no per-stage containers to reconcile. The pinned
> `debian:trixie-slim`-based `strimserver:latest` image is
> assembled by Bazel (`rules_oci`) from pinned inputs and
> imported with `ctr`.

v2 runs the entire pipeline in one process, `strimserver`:

```
SRT publish (streamid publish:ingress0)
  → MPEG-TS demux (libavformat)
  → HEVC decode (hevc_cuvid / CUDA)
  → scale_cuda + fps=60 + setpts
  → H.264 NVENC (h264_nvenc)
  → AAC (libfdk_aac; silence when the source has no audio)
  → FLV over RTMP to Twitch
```

A live publisher outranks the baked offline clip. With no
publisher, egress start still succeeds and streams the offline
"be right back" clip; a publisher taking over preempts it, and
publisher loss restores it without stopping egress.

The single image contains only `/usr/local/bin/strimserver`
(statically linked libav/libsrt, dynamic glibc) and the baked
`/video-files/strimserver-offline-2160p60.mp4`. It has no
shell, no `ffmpeg` binary, no MediaMTX, and no controller.
NVIDIA driver libraries and the GPU are injected at runtime via
CDI (`nvidia.com/gpu`); they are not baked into the image.

The six controller deployment bundle names (`strimserver-deployment-{go,c,rust}-{amd64,arm64}.tar`)
are retained during the migration so the on-box `deploy.sh` is shared, but
every v2 bundle carries the same `strimserver-container.tar` image regardless
of its `CONTROLLER_VARIANT` label. The standalone CLI is shipped separately as
`strimserver-deployment-cli-{amd64,arm64}.tar`, each containing the single bare
musl-static `strimserver-cli` executable.

### NVIDIA GPU access via CDI

The `strimserver` image deliberately ships **without** any NVIDIA
driver libraries. Instead, the GPU is attached at
container-creation time using the **Container Device
Interface (CDI)** — a runtime-agnostic specification
(originally modeled on CNI) that lets a device vendor
describe, in a JSON/YAML spec under `/etc/cdi` or
`/var/run/cdi`, exactly which device nodes, host driver
libraries/sonames, and environment edits a container needs
in order to use a device. The NVIDIA container toolkit
generates that spec from the host's installed driver, and
containerd applies it when the systemd unit passes
`--device nvidia.com/gpu=0`. This keeps the image
driver-version-agnostic, smaller, and decoupled from
whatever driver the DLAMI happens to ship. For more on CDI,
see the specification at
<https://github.com/cncf-tags/container-device-interface>.

The image stays driver-version-agnostic, but the **host** driver is a pinned
contract: CUDA 13.5 requires `nvidia-open 620.70.06` (T4/T4G `sm_75`, GSP
firmware required). The AMI pin selects a deterministic DLAMI image; it does
**not** pin the installed driver, which `deploy/aws/setup-gpu.sh` enforces and
fails closed on (see `deploy/aws/README.md` §1.1). The staged-version validator
covers `nvidia-*`, `libnvidia-*`, and `kmod-nvidia-open*`, requiring
`%{VERSION}` `620.70.06` for every driver payload; release and epoch are not
asserted. `nvidia-driver-selinux` is the only exact-name exemption — it must be
`noarch` and policy-only, with no `.ko` or `libnvidia*.so`; near-miss names are
still asserted. A stage with no asserted driver RPM, an unreadable/non-regular
path, or a nonzero `rpm` exit fails closed, and a validator failure restores the
original versionlock with no `.nvidia-upgrade.*` backup left behind. Optional
fabricmanager/persistenced packages are availability-gated and may be omitted
with a warning; a staged prebuilt kmod must carry `nvidia.ko` while a staged
`kmod-nvidia-open-dkms` must carry a factory `dkms.conf` — under either the
`nvidia-<floor>` or the legacy `nvidia-open-<floor>` source layout — with `dkms`
and the running kernel's build tree present. The DKMS identity
(`nvidia/620.70.06` or legacy `nvidia-open/620.70.06`) is derived from that
factory `dkms.conf`, and variant detection, `dkms status`, and post-install
verification accept both. That prerequisite is the tree, not a package name:
AL2023 6.12 hosts satisfy it with `kernel6.12-devel`/`kernel6.12-headers`, and
`lib/nvidia.sh` checks `/usr/src/kernels/$(uname -r)/Makefile` and
`/lib/modules/$(uname -r)/build`, failing closed before any driver
uninstall/install if the tree is missing. See `deploy/aws/README.md` §1.1
(*DKMS source layout and identity* and *Kernel build prerequisites*). The upgrade
restores only units that were active before the drain (fabricmanager start
failure is non-fatal; persistenced failure
is fatal), and an in-place rollback requires a pre-upgrade 595 artifact
preserved off-host. Staging itself is a permissions-sensitive step: the root-owned
`mktemp` stage and every parent component must be readable and traversable by the
deploying user, and DNF exiting `0` does not by itself prove staging succeeded —
an unreadable, empty, or non-traversable stage fails closed with `[closure]`
diagnostics. Run the read-only stage-only mode (`NVIDIA_STAGE_ONLY=1` /
`setup-gpu.sh --stage-only`) **on the host** from an extracted candidate bundle
to verify the stage before any drain or install; exporting it locally before
`setup_strimserver` is not forwarded. See `deploy/aws/README.md` §1.1
(*Staged-version validation* and *Staging directory access*) and §6 (*Rollback*).

### Control API and behavior

The binary listens on `CONTROLLER_HTTP_PORT` (default `4000`,
bound to `CONTROLLER_BIND_ADDR`, default `0.0.0.0`) and exposes
the plugin-compatible wire contract:

- `POST /event` — legacy path-readiness events
  (`ingress0`/`normalized` becoming `ready`/`not-ready`). v2
  logs them and returns `200 {"accepted":true}`, but they are
  non-authoritative: the SRT listener owns `ingress0`
  readiness.
- `POST /control` — `egress` `start`/`stop` and `timer`
  `arm`/`clear`, with an optional `durationSec` on egress
  `start` (see *Egress stream timer* below). Success is `204`
  with an empty body.
- `GET /status` — the frozen legacy `paths`/`stages`/`timer`
  shape plus additive fields (see below).
- `GET /subscribe` — WebSocket stream of the same status,
  consumed by the Stream Deck plugin.
- `GET /healthz` — readiness probe: `200 ok\n` only once the
  GPU, NVENC/CUVID, SRT bind, control listener, and supervisor
  gates pass; otherwise `503` with a JSON
  `{"status","reason","detail"}` body.
- `GET /metrics` — Prometheus text metrics.
- `GET /telemetry` — always-on Server-Sent Events stream of per-frame
  traces (`event: trace`) and 5 s summaries (`event: summary`). It is
  unauthenticated on the same control port and is close-delimited (no
  `Content-Length`). Every trace is also appended losslessly to
  `TELEMETRY_DIR/telemetry.ndjson`; rotated files use literal UTC ISO-8601
  start stamps (e.g. `telemetry-2026-12-11T18:00:00Z.ndjson.gz`) and are
  gzipped in-process. Each 5 s summary is appended to
  `TELEMETRY_DIR/telemetry-summary.log` (rotated at 64 MiB to
  `telemetry-summary-<UTC>.log`). `/status` is unchanged.

Every response carries `X-Strimserver-Version` and
`X-Strimserver-Commit`.

`/status` keeps the legacy three top-level keys and their value
domains, so an unmodified Stream Deck plugin keeps working. In
v2 the legacy `mediamtx`, `normalize`, and `scale_and_egress`
stages are always `stopped` (those processes no longer exist),
and the live stage is `single_stage_egress`. Additive fields on
`single_stage_egress` are `restartCount`, `lastError`,
`lastExit`, `droppedFrames`, and `reconnectCount`; a top-level
`health` object carries `{status, supervisor, gpu, srt,
control, reason}`. Readers ignore unknown keys, so the additions
are backward compatible.

Internally, the SRT listener and the single-stage libav
demux/decode/filter/encode/mux pipeline run on their own blocking
threads. One dedicated epoll thread owns the control listener,
every HTTP/WebSocket connection, status fan-out, and connection
deadlines (64 connections max). A bounded command channel
serializes control changes; a periodic reconcile tick
(`CONTROLLER_RECONCILE_INTERVAL`, validated 50 ms–60 s, 5 s by
default) refreshes health/metrics and converges desired/actual
state; timer expiry is no longer tick-driven. Shutdown drains
the pipeline in order, bounded by a derived deadline: the
current GOP duration at 60 fps, plus a 64-packet (~1 s) encoder
tail allowance, plus the SRT receive timeout. v2 no longer reads
`STAGE_STOP_TIMEOUT`; the shared Go/C controller environment
still requires the variable for compatibility, so the deployment
templates keep it.

#### Egress stream timer

The controller can bound an egress run with a timer whose
deadline it enforces itself. Three `/control` commands drive
it:

```bash
# Arm a 2-hour target (durationSec is 1..604800 seconds).
curl -sS -X POST http://strim.example.com:4000/control \
  -d '{"component":"timer","action":"arm","durationSec":7200}'

# Clear the timer (idempotent; durationSec is ignored).
curl -sS -X POST http://strim.example.com:4000/control \
  -d '{"component":"timer","action":"clear"}'

# Arm and start egress in one request.
curl -sS -X POST http://strim.example.com:4000/control \
  -d '{"component":"egress","action":"start","durationSec":7200}'
```

`durationSec` is ignored on `stop` and `clear`. An invalid
duration — an `arm` outside `1..604800`, or a present negative
value on egress `start` — returns HTTP `400`; an unknown
component or action keeps the existing HTTP `500`. When the
arm step of an `egress` `start` is rejected, the start is not
applied.

`/status` (and every `/subscribe` push) carries a top-level
`timer` object after `stages`:

```json
"timer": { "state": "running", "targetSec": 7200, "remainingSec": 1187 }
```

`state` is `idle` (no target), `armed` (target set, waiting
for egress to actually run, not counting), or `running`
(counting down). Expiry is a transient internal transition: the
media thread reports the terminal `TimerExpired` cause and the
control thread applies the expiry and the stopped actual state
in one atomic publish, so `/status` settles directly from
`running` to `idle` (with `remainingSec` `0` and the target
cleared) and never observes an `expired` state on the wire.
`remainingSec` counts **output media
time**, not wall time: the media thread publishes the latest
output video PTS and the anchor/deadline it latched, so the
countdown freezes when media is not flowing (for example while
a publisher is reconnecting). A timer that has not latched its
anchor yet shows the full target. Arming while egress is
already running restarts the countdown from the next encoded
keyframe (not from the arm request itself).

`STREAM_TARGET_DURATION` sets an optional default target. It
is a Go duration, rounded **up** to whole seconds and limited
to `1..604800s`; `0s` (or leaving it unset) disables the
default, while a negative value or one over 7 days is a
startup error. With a positive value the controller starts
`armed`, and after a manual stop or expiry the next egress
start re-arms the default. `timer.clear` suppresses that
re-arm for the current run until an explicit `arm`, an
explicit egress `start`, or a manual egress stop. The value is
read at process startup only, so editing `strimserver.env`
mid-stream has no effect — use the API.

The media thread is the single expiry authority. When the
anchor plus target is reached, a target aligned to the GOP
stops exactly before the deadline frame; a non-aligned target
completes the current output GOP. In both cases the next GOP's
first keyframe is dropped and never written, audio is cut at
the same boundary, the FLV/RTMP trailer is written, and the
terminal cause is reported as `TimerExpired`. A stop command or
SIGINT uses the same graceful GOP completion; only the derived
shutdown bound escalates to a hard cancel. Twitch may take
additional time to show the channel offline.

The timer deadline is enforced by the process itself. There is
no `/tmp/strimserver-egress-timeout` file and no ffmpeg `-t`
backstop: v2 has no separate ffmpeg stage and no shared `/tmp`
dependency. The timer commits the stop and the supervisor
drains the in-process pipeline.

Compatibility is additive: an older client ignores the extra
`timer` field, and the current plugin treats a missing `timer`
as `idle`.

### Instance idle / self-termination

The v2 controller can terminate its own EC2 instance after it has been idle.
Four environment variables control it (Go-duration syntax; values must be whole
seconds and <= 168h; sub-second values such as `500ms` are rejected):

- `INSTANCE_IDLE_GRACE_DURATION` — boot grace before idle accrual starts
  (default `10m`; accrual paused during grace)
- `INSTANCE_IDLE_WARN_DURATION` — threshold entering `idle_warning`
  (default `20m`; must be positive and <= terminate when enabled)
- `INSTANCE_IDLE_TERMINATE_DURATION` — threshold entering
  `termination_pending` (default `30m`; `0s` disables auto-termination)
- `INSTANCE_IDLE_TERMINATION_GRACE_DURATION` — final grace before the
  termination attempt (default `60s`; `0s` means immediate)

When auto-termination is enabled (`INSTANCE_IDLE_TERMINATE_DURATION` non-zero),
startup runs a fail-closed preflight before any media/control side effect:
IMDSv2 instance-id/region lookup plus a `TerminateInstances` `DryRun=true` for
only the own instance. Auth/EACCES failures and permanent 4xx AWS errors (except
408/429) fail fast; transient failures retry up to 5 attempts over ~60s. Logs
use target `preflight`; exhausted preflight exits non-zero. `0s` skips preflight
and logs that it is disabled.

`/status` and `/subscribe` carry `instanceIdle` with `state`, `remainingSec`,
`idleSec`, `graceRemainingSec`, `warnAfterSec`, and `terminateAfterSec`. The six
states are `auto_terminate_disabled`, `egress_running`, `boot_grace`,
`idle_below_warning`, `idle_warning`, and `termination_pending`. Starting egress
(or desired running) during a pending termination cancels it and returns to
`egress_running` with idle accumulation reset. Transitions log under target
`instance_idle`; metrics are
`strimserver_instance_idle_remaining_seconds` and
`strimserver_instance_idle_state{state="..."}`.

A manual termination uses the same worker and retry path without waiting for
the idle thresholds, and is not cancelled by egress:

```bash
curl -sS -X POST http://strim.example.com:4000/control \
  -d '{"component":"instance","action":"terminate"}'
```

It returns HTTP `204` once the worker accepts the request, or HTTP `503` when
self-termination is unavailable because auto-termination is disabled.

The Stream Deck action shows a red state with an `m:ss` countdown and one
deduplicated alert when entering `idle_warning` and `termination_pending`; it
never stops egress or terminates the instance itself. An older controller
without `instanceIdle` keeps rendering the normal egress state.

The instance role may call `ec2:TerminateInstances` only for instances tagged
`Project=<project>` **and** `SelfTerminate=true`; `stackctl launch` adds
`SelfTerminate=true` immediately after `RunInstances`, and the operator policy
has a `CreateTagsSelfTerminate` exception for that tag (see
`deploy/aws/README.md`).

Known limitations: DDNS is not updated on self-termination, so the A record
stays stale until `stackctl reset-ddns` (default parks at `0.0.0.0`) or the next
launch updates it. There is no systemd watchdog and no `Restart=` on the v2
unit, so a crash or hang prevents self-termination and requires operator action
(`stackctl terminate`/`launch`). Preflight retries transient errors only; a
permanent error exits at startup rather than waiting out the ~60s budget.
A process restart starts a fresh idle lifecycle (boot grace restarts).

## Features and capabilities

- Encrypted SRT ingest on a configurable port, defaulting to
  `9000`, requiring stream ID `publish:ingress0` and the
  negotiated passphrase.
- In-process single-stage pipeline: MPEG-TS demux, HEVC decode
  on CUDA (`hevc_cuvid`), `scale_cuda` + `fps=60` + `setpts`,
  H.264 encode (`h264_nvenc`), AAC encode (`libfdk_aac`), and
  FLV over RTMP to Twitch.
- Always-available fallback playback from the baked
  `strimserver-offline-2160p60.mp4` while no live publisher is
  present. A live publisher preempts it; publisher loss
  restores it without stopping egress.
- HTTP/WebSocket control surface for live status, manual egress
  start/stop, `/healthz` readiness, `/metrics`, and legacy
  path-readiness eventing.
- Stream Deck plugin providing a "Toggle Egress" button
  backed by the status stream.
- Optional bounded egress: an in-process timer stops egress at
  a target duration set through `/control` or
  `STREAM_TARGET_DURATION`, with a Stream Deck countdown
  warning. The deadline is enforced in-process; there is no
  `/tmp` backstop file.
- Low-latency encode profile: constant bitrate (`cbr`), high
  profile, NVENC `p7`/`hq`/`qres`, 120-frame GOP, up to 4
  B-frames, and configurable spatial/temporal AQ.
- Configurable egress video bitrate, maxrate, minrate, buffer
  size, audio bitrate, output height, and NVENC overrides via
  `EGRESS_NVENC_*`.
- Optional Twitch bandwidth-test mode via the
  `BANDWIDTH_TEST` environment variable.
- No recording, no RTSP server, and no `normalized` tap; v2
  streams the single egress path only.
- containerd runtime: one `strimserver:latest` container with
  host networking, `CAP_SYS_NICE`, GPU access via CDI, and
  bind-mounted config and SRT passphrase. No `CAP_SYS_ADMIN`,
  no containerd socket, and no host `/tmp` mount.
- Deployment packaging through `make package` (build a
  redistributable bundle plus SHA-256 checksum locally),
  `make release` (attach the bundle and checksum to a GitHub
  release via the GitHub CLI), and `make publish-strimserver`
  (build and upload a single-tenant bundle to S3). The Stream
  Deck plugin is published alongside the deployment tar as its
  own distributable: `make release` uploads
  `com.chroniccmposer.strimserver.sdPlugin.zip` and its
  `com.chroniccmposer.strimserver.sdPlugin.tar.gz` variant
  (+ checksums) to the GitHub release, and `make publish-strimserver` /
  `make publish-streamdeck` upload them to
  `strimserver-streamdeck-plugin.zip` and
  `strimserver-streamdeck-plugin.tar.gz` on S3. It is a separate
  artifact — `make package` never includes it inside
  `strimserver-deployment-go-amd64.tar`.
- EC2 setup automation that selects the NVMe ephemeral device by
  model (`Amazon EC2 NVMe Instance Storage`; numeric first match
  when several exist), refuses root/mounted/partitioned/swap
  targets before any mount or `mkfs`, and mounts it
  non-destructively at `/mnt/nvme` (see `deploy/aws/README.md`
  §4.4). `/dev/nvme1n1` is not a default; `NVME_DEVICE` is an
  optional, safety-checked override. It enforces/upgrades the host
  GPU driver to the pinned `620.70.06` floor (fail-closed, no
  reboot; see `deploy/aws/lib/nvidia.sh`), installing the systemd
  unit, generating the CDI device spec, importing the
  `strimserver` OCI image into containerd, generating the
  SRT passphrase (`0600`; printed only in the final encoder command),
  and preparing
  config/log/video directories (logs `0755`/`0640` root:root). The
  on-box `deploy.sh` sources pure helpers from `lib/deploy.sh` for
  the passphrase, containerd root/state, and log-directory work.
- Local encoder helper scripts for pointing the encoder at
  the `strim.example.com` Dynamic DNS hostname (no `/etc/hosts`
  edits), writing the SRT passphrase into a local env file,
  and streaming an OBS-provided Unix socket to the EC2 ingest
  endpoint.
- Offline "be right back" screen generation helpers for
  1080p60, 1440p60, and 2160p60 HEVC files.
- Optional `iperf3` bandwidth-test container and deployment
  scripts.
- Experimental OpenSSH RPM, bundled in the six controller
  `{go,c,rust}-{amd64,arm64}` release tars: built out-of-band by
  `tools/openssh/publish.sh` and fetched from the pinned
  `@openssh_dist` / `@openssh_dist_arm64` artifacts.

## Build dependencies and versions

### Pinned or declared repository dependencies

| Component | Version / source | Where used |
| --- | --- | --- |
| NVIDIA CUDA redistributables | `13.5.0` (`cuda_nvcc`, `cuda_cudart`, `cuda_crt`, `libnvvm`; per-component sha256 pinned via the `redistrib_13.5.0.json` manifest) | Compile the FFmpeg artifact in `tools/ffmpeg-dist` (producer-only; not needed for a normal package build) |
| Prebuilt FFmpeg artifact | `ffmpeg-8.1-deb20261104-cuda13.5.0-sm75-1a748fe.tar.gz` (sha256 pinned in `MODULE.bazel` via `s3_http_archive(name = "ffmpeg_dist", ...)`) | Legacy v1 ffmpeg image binary; v2 links the `@libav` libraries directly and ships no `ffmpeg` binary |
| [FFmpeg](https://github.com/FFmpeg/FFmpeg) | `8.1` at commit `1a748fe` (tip of `release/8.1`, 2026-08-28; pinned and baked into the prebuilt artifact) | Custom FFmpeg build with NVENC/NVDEC, CUDA filters, RTSP/SRT/RTMP-related muxing, and `libfdk_aac` |
| [nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers) | `n13.1.15.0` at commit `0a6fba9` (pinned in the artifact build) | NVIDIA codec integration for FFmpeg |
| FFmpeg CUDA `-gencode` | `arch=compute_75,code=sm_75` (Turing / T4 class) | Baked into the prebuilt artifact; see the EC2 note below |
| Runtime Debian snapshot | `20261104T000000Z` | The single Debian snapshot for the prebuilt FFmpeg artifact (`DEBIAN_SNAPSHOT` in `tools/ffmpeg-dist/{build,publish}.sh`) and the `strimserver:latest` runtime image (`third_party/debian/pin.json` direct donor packages via `@debian_donors`); see FFmpeg reproducibility below |
| [QEMU](https://www.qemu.org) | `11.0.4` source archive (sha256 pinned in `third_party/qemu/pin.json`, fetched as `@qemu`) | Static aarch64 `x86_64-linux-user` emulator `//third_party/qemu:qemu-x86-64` for in-tree non-x86_64 exec tooling (`//core/controller/c:codegen`); the mediamtx strip path uses `@llvm` `llvm-strip` and no QEMU |
| GLib static closure | Debian trixie `20261104T000000Z`: `libgio-2.0-dev` `2.84.4-3~deb13u5`, `libpcre2-dev` `10.46-1~deb13u2`, `libsysprof-capture-4-dev` `48.0-2` (arm64, pinned in `third_party/glib/pin.json`, fetched as `@glib_arm64`) | Static `libglib-2.0.a`/`libpcre2-8.a`/`libsysprof-capture-4.a` closure linked by `//third_party/qemu:qemu-x86-64` |
| Hermetic aarch64 sysroot | Debian trixie `libc6-dev-arm64-cross` `2.41-11cross1`, `libgcc-14-dev-arm64-cross` `14.2.0-19cross1`, `linux-libc-dev-arm64-cross` `6.12.38-1cross1` (pinned in `tools/bazel/arm64_sysroot.bzl`, fetched as `@arm64_sysroot`) | Static glibc 2.41 headers, CRT objects, and archives for `--config=hermetic_llvm` (GLib/QEMU/probe) |
| Rust toolchain | GNU targets `x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu` (registered in `MODULE.bazel`) | Builds `//core/v2:strimserver` and its tests |
| Go toolchain | `go 1.27.4` (rules_go `go_sdk` from `core/controller/go.mod`) | Legacy v1 controller build/test targets (retained for rollback) |
| [Bazel](https://bazel.build) | `9.3.3` (pinned in `.bazelversion`; launched via Bazelisk) | Build system for every target; downloads the pinned Rust, Go, Node.js, and other toolchains |
| [MediaMTX](https://github.com/bluenviron/mediamtx) | `v1.21.4`, Linux amd64 release tarball (`@mediamtx_dist` http_archive) | Legacy v1 image only (retained for rollback); v2 has no MediaMTX process |
| Vendored SRT | `1.5.7` (`@libsrt` `http_archive`, sha256 `017cd1e4…`) | Linked by `//core/v2:strimserver` for the in-process SRT listener |
| Vendored FDK AAC | `3.0.0` (`@libfdk_aac` `http_archive`, sha256 `8538ea8f…`) | Linked by `//core/v2:strimserver` for AAC encoding |
| Vendored nv-codec-headers | `n13.1.15.0` (`@nv_codec_headers` `http_archive`, sha256 `2255bc74…`) | FFmpeg NVENC/NVDEC/ffnvcodec headers for the out-of-band FFmpeg build |
| Vendored libav | `1a748fe` (`@libav` commit archive, sha256 `519e42c1…`) | FFmpeg `libav*` family (avutil/avcodec/avformat/avfilter/swresample/swscale) linked directly by `//core/v2:strimserver` |
| Vendored serde | `1.0.229` (plus serde_json `1.0.154` closure; each crate is its own crates.io archive pinned in the single central `third_party/rust/pins.json` and fetched by `third_party/rust/rust_crate.bzl`, exposed through the split packages `third_party/serde`, `third_party/serde_core`, `third_party/serde_derive`, and `third_party/serde_json`) | Rust JSON/serialization rlibs for `//core/v2` |
| `libfdk-aac` | `libfdk-aac2t64` (Debian trixie package from `@debian_donors`) | Legacy v1 ffmpeg image; v2 links the vendored `@libfdk_aac` build above |
| busybox | `busybox-static` (Debian trixie package from `@debian_donors`) | Legacy v1 scratch ffmpeg image only (`gettext-base`/`ca-certificates` Debian packages were dropped because no image consumes them: envsubst is replaced in C and the CA bundle comes from `third_party/ca-certificates`) |
| iperf3 | `3.19.1-r1` `.apk` (`@iperf3_apk` http_file) on alpine `3.23.3` (digest-pinned `@alpine_linux_amd64` oci.pull) | Optional bandwidth-test image |
| Node.js | `26.13.1` (from `tools/streamdeck-plugin/.nvmrc` via rules_nodejs `node_version_from_nvmrc`) | Stream Deck plugin build, run through the local hermetic launcher/runtime in `//tools/streamdeck-node` with `//toolchains:streamdeck_node_toolchain` |
| [pnpm](https://pnpm.io) | `12.23.0` (from `tools/streamdeck-plugin/package.json` `packageManager`) | Stream Deck plugin dependency install and build |
| [esbuild](https://esbuild.github.io) | `0.28.2` (npm package + `@esbuild/linux-arm64` / `@esbuild/linux-x64` binaries, pinned in `third_party/esbuild/pin.json` via the `esbuild` module extension) | Build-time bundler for the opencode plugin tooling; not linked into shipped images |
| [@opencode/plugin](https://www.npmjs.com/package/@opencode/plugin) | `2.6.7` (npm package pinned in `third_party/opencode-plugin-sdk/pin.json`, fetched as `@opencode_plugin_sdk`) | OpenCode v2.6.7 host plugin SDK (Promise/Effect APIs); not linked into shipped images |

> Note: the FFmpeg build currently compiles for `sm_75`
> (Turing, e.g. the T4 in `g4dn` instances). To run the
> ffmpeg stages on a different GPU family — for example the
> L4 (`sm_89`) in `g6` instances — adjust the `-gencode`
> target (`GENCODE`) in `tools/ffmpeg-dist` when rebuilding
> the artifact, or run on a matching instance type.

> **Architecture: host-native by default, per-arch release
> bundles.** The `strimserver` targets build for the
> architecture of whatever host runs Bazel — amd64 on an x86_64
> host, arm64 on an aarch64 host. The deployment bundle C/C++ targets
> use the registered hermetic zig toolchains: the Go bundles force their
> target arch with `arch_transition` (`//tools/bazel:linux_amd64`
> / `//tools/bazel:linux_arm64`), the C bundles use the hermetic
> zig-musl `c_controller_transition` (both arches), and the Rust v2
> bundles use the zig-glibc `glibc_arch_transition`. On an aarch64
> host, `bazel build //:package_all` builds all eight deployment
> tars in one invocation. *Running* cross-arch test binaries additionally
> requires `qemu-user` binfmt registered on the host (an OS-level
> setup, not a Bazel one).
>
> `//:package` is the amd64 primary bundle, `//:package_arm64`
> is the arm64 bundle, `//:package_cli` / `//:package_cli_arm64`
> are the standalone CLI tars, and `//:package_all` builds all
> eight deployment tars (the `{go,c,rust}-{amd64,arm64}` controller
> names plus `cli-{amd64,arm64}`). Every v2 controller bundle
> carries the same `strimserver-container.tar` image
> regardless of its `CONTROLLER_VARIANT` label. With no config,
> tests run natively on the host, and the Stream Deck plugin
> builds and tests natively (it is architecture-independent
> JavaScript). The default amd64 deployment target is the
> **AMD EPYC 7R13** processor used in current-generation AWS GPU
> instances.

### Hermetic build baseline

Build actions do not require a host C/C++ compiler, archive tool, or GNU build
utility. C/C++ targets use the registered hermetic zig toolchains; `rules_cc`
host autoconfiguration is disabled by the committed patch
`tools/bazel/patches/rules_cc_disable_host_autoconfig.patch`; Go targets build
with CGO disabled (`common --@rules_go//go/config:pure`); and file assembly
uses Bazel-native rules plus the repo-owned Go helper `//tools/build_tool`
(`tools/bazel/hermetic_actions.bzl`) instead of host `cp`, `chmod`,
`sha256sum`, `cut`, or `tar`. `//tools/hermetic-baseline:hermetic_baseline_test`
guards these repository settings. The manual `//core/controller/c:codegen` rule
uses the same repo-owned `build_tool` helper rather than a host shell; it is not
part of the default verification or package graph, and on non-x86_64 exec hosts
its QEMU branch invokes the in-repo hermetic `//third_party/qemu:qemu-x86-64`
target instead of a fetch-time QEMU build.

A hermetic aarch64 LLVM C/C++ toolchain is additionally available under
`--config=hermetic_llvm`: the platform `//tools/bazel:linux_arm64_hermetic_llvm`
carries `@llvm//constraints/libc:gnu.2.41`, `@llvm//constraints/cxxstdlib:libcxx`,
and `//tools/bazel:hermetic_llvm_target` (a distinct value in the
`@zig_sdk//libc:variant` setting), so it selects the registered
`@llvm//toolchain:linux_aarch64_to_linux_aarch64` toolchain while the existing
zig glibc/musl platforms keep selecting zig (registration order is unchanged,
and no zig toolchain targets the new constraint value). The static glibc
headers, CRT objects, and archives come from `@arm64_sysroot`, assembled from
the Debian trixie snapshot `20261104T000000Z` packages
`libc6-dev-arm64-cross_2.41-11cross1_all.deb` (sha256 `61e0b87d…`),
`libgcc-14-dev-arm64-cross_14.2.0-19cross1_all.deb` (sha256 `44d31567…`),
and `linux-libc-dev-arm64-cross_6.12.38-1cross1_all.deb` (sha256 `fd77c13f…`),
and exposed through `//tools/bazel:arm64_sysroot`. The toolchain is sandbox-clean:
`bazel aquery --config=hermetic_llvm` on `//tools/bazel/hermetic_probe:probe`
shows only `@llvm` prebuilt tools and repository headers/libraries, never host
`/usr/bin` or `/usr/include` paths. `//tools/bazel/hermetic_probe:probe_test`
links a static aarch64 probe against the sysroot and runs it.

The minimal static GLib closure for QEMU's `x86_64-linux-user --static` build
is pinned under `//third_party/glib` from the same Debian trixie snapshot
`20261104T000000Z` (arm64 `libgio-2.0-dev` 2.84.4-3~deb13u5, `libpcre2-dev`
10.46-1~deb13u2, and `libsysprof-capture-4-dev` 48.0-2; exact URLs and SHA-256s
in `third_party/glib/pin.json`). The `@glib_arm64` repository rule extracts the
headers, `glibconfig.h`, and static `libglib-2.0.a`/`libpcre2-8.a`/
`libsysprof-capture-4.a` with Bazel's native extractor and exposes them through
`//third_party/glib:glib` with the `GLIB_STATIC_COMPILATION` definition,
header include roots, and `-latomic -lm -pthread` link flags — no host
`pkg-config`, `gcc`, `g++`, or `clang`. `//third_party/glib:glib_smoke_test`
builds a static aarch64 binary with `--config=hermetic_llvm` against the
phase-02 sysroot, exercises GLib hash/string/regex/thread APIs (pulling PCRE2
and sysprof), and runs it. See `third_party/glib/README.md` for the closure
and labels.

The pinned QEMU 11.0.4 source and generated overlay live under
`//third_party/qemu`. The `@qemu` repository rule downloads the SHA-256-pinned
tarball, applies the committed `buildkit-direct-execve` patches with Bazel
`ctx.patch`, and overlays the committed `third_party/qemu/gen/`, `overlays.bzl`,
and `sources.bzl` (no fetch-time compilation and no host tools).
`//third_party/qemu:qemu-x86-64` is the static aarch64 emulator built from the
explicit source list with `--config=hermetic_llvm`, the phase-02 LLVM
toolchain/sysroot, and the phase-03 GLib closure; its smoke test
`//third_party/qemu:qemu_smoke_test` checks static ELF, the `safe_execve`
marker, version `11.0.4`, and execution of the committed x86_64 guest fixture.
The overlay is regenerated out of band by `//tools/qemu-overlay:qemu-overlay`;
see `third_party/qemu/README.md` for the procedure and labels.

`bazel aquery --config=hermetic_llvm` on the QEMU library and binary targets
shows only `@llvm` `clang`/`clang++`/`llvm-ar`/`llvm-strip` (including its link
wrapper) plus the pinned sysroot and GLib inputs; `//core:mediamtx_bin_stripped` is a `StripBinary`
action using `@llvm//tools:llvm-strip` (no QEMU action), and
`//third_party/qemu:qemu-x86-64` is consumed by the manual
`//core/controller/c:codegen` rule on non-x86_64 exec hosts.

Remaining host assumptions are outside that Bazel fetch/build path and are not
claimed as hermetic: the `--config=release` preflight invokes host `git`/SSH to
check the branch, annotated tag, configured remotes, and clean worktree; the
out-of-band `tools/ffmpeg-dist`, `tools/openssh`, `tools/brb-screen`, and
`tools/qemu/build-qemu.sh` (ffmpeg-dist/openssh only) scripts still require
host POSIX shell/unix utilities (and, on non-amd64 hosts, meson/ninja/python3/
pkg-config/gcc/g++/libglib2.0-dev for `build-qemu.sh`); and operator/AWS helper
scripts use host `jq`, Python 3, `tar`, `sudo`, OpenSSH, and standard shell
tooling.

### Host build and deployment tools

These tools are required by the repository but are not
pinned by the source tree:

- **Bazel** (via [Bazelisk](https://github.com/bazelbuild/bazelisk);
  see `.bazelversion`) — the build system. It downloads and
  pins the Go and Node.js toolchains itself (see
  `MODULE.bazel`); you don't need either installed separately
  just to build. `make` is kept as a thin facade over `bazel`
  for muscle memory — see `Makefile`.
- **containerd** — runs on the EC2 runtime host and runs the
  single `strimserver:latest` image. The image is assembled
  natively by Bazel (`rules_oci`) from pinned inputs.
- AWS CLI with credentials authorized to read and write the
  configured S3 bucket and launch/manage EC2 instances.
- `jq`, used by AWS helper scripts.
- Python 3, used by EC2 launch/setup helpers.
- `git`, `tar`, `sudo`, OpenSSH client, and standard POSIX shell
  tooling (`git`/SSH also back the release preflight).
- `qemu-user` and `qemu-user-binfmt` (Debian/Ubuntu) are
  needed only to *run* cross-arch test binaries — e.g.
  `--config=amd64` on an arm64 host. Install and register them
  at the OS level (not via Bazel); default (no config) tests
  run natively on the host and need no emulator.
- An NVIDIA-capable build environment (CUDA toolchain) is
  required only when **rebuilding** the GPU FFmpeg artifact
  via `tools/ffmpeg-dist`; a normal `make package` /
  `bazel build //:package` consumes the prebuilt artifact and
  needs no CUDA toolchain.

### Helper scripts (`scripts/`)

- `scripts/bucket-cidr-policy.sh` — scope HTTPS-only read
  access to the S3 bucket to an operator CIDR (the IP-scoped
  bucket policy that gates the published artifacts).
- `scripts/upload-artifact.sh` — upload a built FFmpeg
  artifact to S3 with no ACL modification (objects get the
  bucket's default private ACL; the policy above is the only
  access gate).

The old `check-env.sh` helper is gone. The v2 binary carries the
same self-check as a flag: build it with `bazel build
//core/v2:strimserver` and run `./strimserver --check-env` to
validate the required environment and exit. `--print-env-example`
emits the generated example file, and `--version` prints the
version and commit.

### Bazel S3 fetch rules (`STRIMSERVER_S3_BUCKET` / `STRIMSERVER_S3_REGION`)

`MODULE.bazel` fetches the two large artifacts through
`tools/bazel/s3_download.bzl`: the pinned FFmpeg tarball
(`@ffmpeg_dist`, via `s3_http_archive`) and the offline
fallback clip (`@offline_segment_dist`, via `s3_http_file`).
When **both** `STRIMSERVER_S3_BUCKET` and
`STRIMSERVER_S3_REGION` are set, the S3 URL is used as the
primary download source; when either is unset, the rules fall
back to `mirror_urls`. The offline-segment mirror is live, but
the FFmpeg artifact mirror is intentionally unpublished pending
the licensing review described under *FFmpeg reproducibility and
artifact pipeline*, so any build that fetches `@ffmpeg_dist`
needs both variables:

```bash
export STRIMSERVER_S3_BUCKET="your-bucket-name"   # no s3:// prefix
export STRIMSERVER_S3_REGION="<your-region>"
```

Setting exactly one of the two is an error (a half-configured
bucket must not silently resolve to the mirror). Caveat: Bazel
repo rules read these variables only when the Bazel server
starts. If you change them after a build, run `bazel shutdown`
and re-run, or pass them explicitly, e.g.
`bazel build //:package --repo_env=STRIMSERVER_S3_BUCKET=your-bucket-name --repo_env=STRIMSERVER_S3_REGION=<your-region>`.

`make package` and the `make publish-*` targets bridge the upload-side
variables onto the repo-rule variables automatically, passing them as
`--repo_env` flags:

- `S3_BUCKET_NAME` (bare bucket name, unlike `S3_BUCKET`) becomes
  `STRIMSERVER_S3_BUCKET`.
- `S3_BUCKET` becomes `STRIMSERVER_S3_BUCKET` with any `s3://` prefix stripped
  (only when the value actually starts with `s3://`).
- `AWS_REGION` (then `AWS_DEFAULT_REGION`, then the region configured for the
  `strimserver` AWS profile) becomes `STRIMSERVER_S3_REGION`.

Explicit `STRIMSERVER_S3_*` values still win, and empty/placeholder values are
omitted rather than passed as empty `--repo_env` flags. Flags are passed as a
pair: no S3 flags at all unless a bucket resolves, and a region only alongside
a bucket. This way a single set of exports configures both upload and fetch,
while an unconfigured machine keeps using the mirrors.

## Build instructions

Clone the repository:

```bash
git clone https://github.com/ChronicCmposer/strimserver.git
cd strimserver
```

Create the runtime configuration file and fill in the
bitrate and media settings:

```bash
make prepare          # bootstrap: cp core/strimserver.env.example core/strimserver.env
                      # (only when core/strimserver.env doesn't exist yet -- never overwrites)
$EDITOR core/strimserver.env
```

Bootstrap the pinned workspace status binary once after checkout (and after any
`third_party/workspace-tools` pin bump); `.bazelrc` points every Bazel build at
`./bazel-bin/third_party/workspace-tools/workspace_status`:

```bash
make bootstrap-workspace-status
# equivalent: bazel build --workspace_status_command=/bin/true //third_party/workspace-tools:workspace_status
```

Leave `TWITCH_STREAM_KEY` **empty** for any bundle you intend
to redistribute (via `make package` / `make release`): the
key is a secret injected at deploy time by
`setup_strimserver` / `deploy.sh`, not baked into the bundle,
and `make package` / `make release` refuse to build if it is
non-empty. A private, single-tenant S3 build (`make
publish-strimserver`) may bake your own key instead.

The redistributable bundle likewise ships DDNS disabled: leave
`ENABLE_DDNS="false"` and `DDNS_DOMAIN=""` in
`core/strimserver.env` (the same gate refuses to build with DDNS
enabled or a domain set). The operator sets `ENABLE_DDNS` /
`DDNS_HOST` / `DDNS_DOMAIN` in the root `.env`, and
`setup_strimserver` / `deploy.sh` propagate them to the box at
deploy time, exactly like the Twitch key.

`core/strimserver.env.example` is generated from the v2
`strimserver` configuration spec. If you change that spec,
regenerate the example (and the Stream Deck wire types)
with:

```bash
make generate          # rewrites the .env.example and types.generated.ts
make check-generated   # fails if those generated files are stale in git
```

The deployment bundle's offline fallback segment
(`strimserver-offline-2160p60.mp4`) is fetched by default: Bazel
pulls it through `MODULE.bazel`'s `s3_http_file(name =
"offline_segment_dist")` (S3, with a GitHub Release mirror) and
bundles the downloaded artifact into the deployment tar directly.
The clip is a 2160p60 HEVC/AAC encode produced out-of-band on
macOS — the `hevc_videotoolbox` + `aac_at` codecs are
VideoToolbox/AudioToolbox-only and cannot run inside the Bazel
graph. Publishing is a two-phase flow — generation needs macOS, upload
needs a Linux host with AWS credentials configured:

**Phase 1 — generate on macOS** (no AWS needed):

```bash
cd tools/brb-screen
./publish.sh generate
```

`publish.sh generate` sources `bslib.sh`'s `generate2160p` (the same
encode `bslib.sh` documents), writes
`~/Downloads/strimserver-offline-2160p60.mp4`, and prints its sha256.

**Phase 2 — upload from a Linux host with AWS credentials.** Copy the
clip to the host (e.g. `scp`), then:

```bash
cd tools/brb-screen
S3_BUCKET="s3://your-bucket-name" AWS_REGION="<your-region>" \
  ./publish.sh upload /path/to/strimserver-offline-2160p60.mp4
```

`AWS_REGION` is your bucket's own region — set it to your
value; there is no baked-in default. `publish.sh upload`
computes the sha256, uploads the mp4 to
`$S3_BUCKET/offline/`, and prints the `s3_http_file` stanza to paste
into `MODULE.bazel` — the sha256 there is the integrity pin. It also
prints the `gh release upload` command for the GitHub Release mirror
(tag `offline-segment`).

On a Mac that also has AWS credentials configured, running
`./publish.sh` with no subcommand generates and uploads in one flow.

The pinned clip is baked into the v2 image at
`/video-files/strimserver-offline-2160p60.mp4` (no local override flag); to ship
a new clip, regenerate and republish it via `tools/brb-screen/publish.sh`
and update the `s3_http_file` pin in `MODULE.bazel`.

No daemon or SSH tunnel is needed for any build: the
experimental OpenSSH RPM is a pinned, checksummed artifact
fetched through `@openssh_dist` (built out-of-band by
`tools/openssh/publish.sh`), and the `iperf3` bandwidth-test
image is assembled by rules_oci from the digest-pinned alpine
base plus the pinned `@iperf3_apk` layer. The main
`make package` / `bazel build //:package` path — including
the `strimserver` image, which is assembled by rules_oci from the
pinned binary and offline clip — needs no daemon and no
`sudo`.

## FFmpeg reproducibility and artifact pipeline

> v2 links the pinned libav sources (`@libav`) directly into
> `strimserver`, so the single v2 image does not contain an
> `ffmpeg` binary. The artifact pipeline below still builds and
> pins the prebuilt FFmpeg 8.1 artifact used by the legacy v1
> images retained for rollback.

The legacy `ffmpeg` image's binary is a pinned, checksummed prebuilt
artifact fetched by Bazel through `MODULE.bazel`'s
`s3_http_archive(name = "ffmpeg_dist", ...)`. The FFmpeg compile
does not run in the Bazel graph — it happens out-of-band, once
per version bump, in `tools/ffmpeg-dist/`, and **the sha256 in
`MODULE.bazel` is the integrity guarantee**.

To rebuild and publish a new artifact:

```bash
cd tools/ffmpeg-dist
S3_BUCKET="s3://your-bucket-name" AWS_REGION="<your-region>" ./publish.sh
```

`AWS_REGION` is your bucket's own region — set it to your
value; there is no baked-in default (`SKIP_UPLOAD=1` rebuilds
and checksums without either variable).

`publish.sh` needs no docker daemon. It pulls
the artifact pin's `debian:trixie-20261104-slim` base image via the
Docker Hub **registry API** (plain `curl` + `jq`), extracts it
into a rootfs, copies in the shared build script
`tools/ffmpeg-dist/build.sh`, and runs it inside a chroot. On
non-amd64 hosts the chroot invokes the tonistiigi
buildkit-direct-execve **patched qemu-x86_64** explicitly — upstream
qemu cannot intercept the guest's `execve` without binfmt_misc, and
the qemu bundled in the tonistiigi/binfmt images segfaults on
NVIDIA's `cicc`; amd64 hosts
run the guest natively with no qemu. All build steps (apt snapshot
pinning, CUDA redistributables, nv-codec-headers, FFmpeg) live in
the shared `tools/ffmpeg-dist/build.sh`, which is the single source
of truth (the sha256 in `MODULE.bazel` is the contract).

On non-amd64 hosts, `publish.sh` builds the patched qemu-x86_64
emulator from source when no valid one is available, via the shared
`tools/qemu/build-qemu.sh`. Qemu is pinned **per consumer**, with an
env-overridable default `QEMU_VERSION="${QEMU_VERSION:-8.2.2}"`; the
builder verifies the source tarball's sha256 for the pinned version
(8.2.2, 9.2.4, 11.0.2, and 11.0.4 are all mapped) and caches the built binary at a
version-stamped path,
`${XDG_CACHE_HOME:-$HOME/.cache}/qemu/qemu-x86_64-patched-${QEMU_VERSION}`,
so the two consumers never share a qemu binary:
`tools/ffmpeg-dist/publish.sh` pins **qemu 8.2.2** for byte-identical
reproducibility (qemu 8.1.5 exposes a different guest CPUID — leaf
0x07 EBX bit 29, AVX512_BF16 — which changes compiler/nvcc codegen
and so yields a different ffmpeg binary), and
`tools/openssh/publish.sh` pins **qemu 9.2.4** (the linux-user
`open_self_maps` MAPERR SIGSEGV fix, needed because amazonlinux's
glibc grep/awk/m4 crash under 8.2.2 when reading `/proc/self/maps`).
`tools/qemu/build-qemu.sh` also maps **qemu 11.0.4**, and remains the
out-of-band build script for these ffmpeg-dist/openssh pipelines only. The
in-tree controller C codegen path uses the hermetic
`//third_party/qemu:qemu-x86-64` target documented above (and the mediamtx
strip path uses `@llvm` `llvm-strip`); neither invokes the script. The `buildkit-direct-execve` patch series
is version-specific too:
qemu 8.2.2 uses the hand-ported v8.1 series committed at
`tools/qemu/qemu-patches-8.2.2/` (patches 0004 and 0005 were
hand-ported to 8.2.2's `ImageSource` API because no upstream v8.2
patch set exists — tonistiigi/binfmt jumps from v8.1 to v9.2), and
qemu 9.2.4 uses the v9.2 series at `tools/qemu/qemu-patches/`, and
qemu 11.0.2 and 11.0.4 use the upstream v11.0 series at
`tools/qemu/qemu-patches-11.0/`. Host build dependencies — meson,
ninja, python3, pkg-config, gcc, g++, and libglib2.0-dev — are
required only on non-amd64 hosts;
`tools/qemu/build-qemu.sh` fails loudly with the exact `apt-get
install` command if any are missing. To build the non-default pin,
run `QEMU_VERSION=9.2.4 tools/qemu/build-qemu.sh` (set `QEMU_VERSION`
whenever a consumer's pin differs from the 8.2.2 default). `QEMU_BIN`
may still be used to override with a pre-built patched qemu; it is
validated (must contain the buildkit-direct-execve marker
`safe_execve` and report the pinned version) and ignored with a
warning if it is not a patched emulator at that version.
The previous registry auto-fetch (`QEMU_IMAGE`, e.g.
`tonistiigi/binfmt:qemu-v8.1.5`) was removed because every registry tag
ships an **unpatched** emulator that cannot execute guest child
processes (ENOEXEC — the exact bug this replaces); amd64 hosts need no
qemu. An already-extracted rootfs can be reused by setting
`FFMPEG_DIST_ROOTFS`. `publish.sh` then extracts the stripped
`ffmpeg` binary plus its `BUILD-INFO.txt` provenance record, writes
`ffmpeg-<ffver>-deb<date>-cuda<ver>-sm<N>-<shortsha>.tar.gz`
(e.g. `ffmpeg-8.1-deb20261104-cuda13.5.0-sm75-1a748fe.tar.gz`),
uploads it to the `s3://<bucket>/ffmpeg/` prefix with no ACL
modification (objects get the bucket's default private ACL; the
IP-scoped HTTPS-only bucket policy from `scripts/bucket-cidr-policy.sh` is
the only access gate), and prints the `s3_http_archive` stanza to
paste into `MODULE.bazel`. `BUILD-INFO.txt` records the FFmpeg commit,
nv-codec-headers tag, Debian snapshot, CUDA component sha256s,
`-gencode` target, the full `configure` line, and `readelf -d`
output, so the blob always stays reproducible.

The date embedded in the artifact name is derived from
`DEBIAN_SNAPSHOT` (`20261104T000000Z`), so the name stays tied to the
published, reproducible `@ffmpeg_dist` tarball. One snapshot governs
both surfaces: the prebuilt artifact, through `DEBIAN_SNAPSHOT` in
`tools/ffmpeg-dist/build.sh` and `tools/ffmpeg-dist/publish.sh`, and
the runtime image debs, through the `@debian_donors` repo rule reading
`third_party/debian/pin.json`. There is no split pin to reconcile: a
snapshot bump moves the artifact name, both `DEBIAN_SNAPSHOT` defaults,
the donor pin URLs/hashes, and this README together.

The GitHub Release mirror assets for these artifacts are intentionally
unpublished pending a redistribution/licensing review. Builds therefore
fetch from the private, IP-scoped S3 bucket and require
`STRIMSERVER_S3_BUCKET` and `STRIMSERVER_S3_REGION`; setting only one of
the two is an error (see `tools/bazel/s3_download.bzl`). `mirror_urls`
still records the future release URLs so the gap stays explicit rather
than silent.

The `//tools/deps-pins` guard (`TestFFmpegDistCoherence`) enforces one
contract over five locations: the `ffmpeg_dist` artifact name in
`MODULE.bazel`, the `DEBIAN_SNAPSHOT` defaults in
`tools/ffmpeg-dist/build.sh` and `tools/ffmpeg-dist/publish.sh`, the
donor snapshot in `third_party/debian/pin.json`, and this README. A snapshot bump
therefore cannot land half-applied, and a divergence at any of the five
fails the test.

A weekly canary (`.github/workflows/ffmpeg-reproducibility.yml`)
rebuilds the artifact on an ordinary GitHub runner and compares
the rebuilt sha256 against the pin in `MODULE.bazel` — Tier 1,
bit-identical. A mismatch opens an issue rather than only going
red. The Tier 2 fallback compares a semantic fingerprint instead
(`ffmpeg -buildconf`, the `readelf -d` NEEDED set, and the
`-encoders` / `-filters` lists): weaker, but it still catches a
pin drift that silently drops `libfdk_aac`.

Build the deployment bundle. The build produces **eight** deployment tars:
the six controller bundles under the `{go,c,rust}-{amd64,arm64}` names plus the
two standalone CLI bundles `strimserver-deployment-cli-{amd64,arm64}.tar`, all
from a single Bazel invocation (`bazel build //:package_all`), under
fully-explicit filenames (each with a `.sha256`). Every v2 bundle carries the
same `strimserver-container.tar` image. The arm64 bundles are the same tar
graph rebuilt under `//tools/bazel:linux_arm64` via a platform transition. The
CLI tars contain only the bare musl-static `strimserver-cli` executable (mode
`0755`) for their architecture.
There are three ways to produce and publish them, depending on how you want
consumers to fetch them (each shown as the `make` facade and the underlying
`bazel` command it runs):

```bash
# A) Build all eight redistributable deployment tars + SHA-256s locally (no upload).
#    Output: bazel-bin/strimserver-deployment-go-amd64.tar(.sha256)
#            bazel-bin/strimserver-deployment-go-arm64.tar(.sha256)
#            bazel-bin/strimserver-deployment-c-amd64.tar(.sha256)
#            bazel-bin/strimserver-deployment-c-arm64.tar(.sha256)
#            bazel-bin/strimserver-deployment-rust-amd64.tar(.sha256)
#            bazel-bin/strimserver-deployment-rust-arm64.tar(.sha256)
#            bazel-bin/strimserver-deployment-cli-amd64.tar(.sha256)
#            bazel-bin/strimserver-deployment-cli-arm64.tar(.sha256)
make package-all
bazel build //:package_all
# amd64 alone: bazel build //:package   | arm64 alone: bazel build //:package_arm64
# CLI amd64: bazel build //:package_cli | CLI arm64: bazel build //:package_cli_arm64

# B) Build, then attach all eight deployment tars + checksums to an existing
#    GitHub release. Requires the GitHub CLI (`gh auth login`) and a pushed annotated
#    tag; make release runs --config=release for strict stamped provenance.
make release GIT_TAG=v1.0.0
bazel run --config=release //:release   # reads GIT_TAG from the environment

# C) Build and upload all eight single-tenant deployment tars + checksums to S3 (the
#    default goal).
export S3_BUCKET="s3://your-bucket-name"
make publish-strimserver
bazel run //:publish_strimserver   # reads S3_BUCKET from the environment
```

The Stream Deck plugin ships as its own distributable,
published **alongside** the deployment tars — never inside them:

- `make release` / `bazel run //:release` attach all eight deployment tars
  (`strimserver-deployment-{go,c,rust}-{amd64,arm64}.tar` and
  `strimserver-deployment-cli-{amd64,arm64}.tar`), all eight `.sha256` files,
  and the Stream Deck plugin bundles
  (`com.chroniccmposer.strimserver.sdPlugin.zip` + `.tar.gz`) to the GitHub
  release.
- `make publish-strimserver` / `bazel run
  //:publish_strimserver` also upload the plugin bundles to
  `$S3_BUCKET/strimserver-streamdeck-plugin.zip` and
  `$S3_BUCKET/strimserver-streamdeck-plugin.tar.gz`, alongside the sixteen
  deployment keys (`strimserver-deployment-{go,c,rust,cli}-{amd64,arm64}.tar`
  and each `.sha256`).
- `make publish-all` / `bazel run //:publish_all` publishes
  **everything** to S3 in a single bazel run (one
  server/analysis pass): all eight strimserver deployment tars
  (`strimserver-deployment-{go,c,rust}-{amd64,arm64}.tar` and
  `strimserver-deployment-cli-{amd64,arm64}.tar`), all eight
  `.sha256` checksums, the Stream Deck plugin bundles (both
  `strimserver-streamdeck-plugin.zip` and `.tar.gz`), and the
  iperf3 bundle (`iperf3-deployment.tar`). Requires AWS
  credentials and `S3_BUCKET`.
- `make publish-streamdeck` / `bazel run
  //tools/streamdeck-plugin:publish_streamdeck` upload **only**
  the plugin bundles (both .zip and .tar.gz), to the same
  `strimserver-streamdeck-plugin.zip` / `.tar.gz` keys. This
  mirrors `make publish-iperf3`.
- `make package` / `bazel build //:package` builds only the
  deployment tar (+ checksum; the Rust v2 amd64 bundle); the plugin bundles are a
  separate artifact produced by `bazel build
  //tools/streamdeck-plugin:streamdeck_plugin_bundle` and
  `//tools/streamdeck-plugin:streamdeck_plugin_tar_gz`.

Every deployment path builds the same single v2 image,
`strimserver:latest`, from `//core/v2:strimserver_image_tar_file` (the
`oci_load` raw tar, not the docker-load wrapper). It is assembled natively by
Bazel (`rules_oci`) on the pinned `debian:trixie-slim` glibc base and packages
the binary, the baked offline clip, and the `libstdc++6`/`libgcc-s1` donor
libraries. The Rust v2 bundles are first-class (`strimserver-deployment-rust-
{amd64,arm64}.tar`), and the legacy `{go,c}-{amd64,arm64}` bundle names are
retained for migration; every variant carries this same image.

`make package` and `make release` also produce `.sha256` checksums for the tars
they build (consumers verify them via `DEPLOYMENT_SHA256`; see *AWS EC2
deployment target*) and require `TWITCH_STREAM_KEY` to be empty and DDNS
disabled (`ENABLE_DDNS="false"`, `DDNS_DOMAIN=""`) in `core/strimserver.env`;
`make publish-strimserver` does not, and bakes whatever key and DDNS settings
are present. The experimental OpenSSH RPM is baked into the AMI rather than
shipped in the deployment bundles: the bundle targets do not include it. It is
fetched from the pinned `@openssh_dist` (amd64) / `@openssh_dist_arm64`
(aarch64) artifacts (built out-of-band by `tools/openssh/publish.sh`).

The v2 image contains no base OS tooling, no bundled NVIDIA driver (the driver
is injected at runtime via CDI), no `ffmpeg`, and no MediaMTX or controller
process, so the bundle stays small and EC2 setup stays fast.

The `{rust,go,c}-{amd64,arm64}` deployment bundle contains:

- `strimserver-container.tar`
- `strimserver.service` — the generated systemd unit from `deploy/aws/strimserver.service.template`, running the `strimserver:latest` image with CDI and the env/passphrase mounts
- `deploy.sh`, `setup-gpu.sh`, `stackctl-setup.sh`, `transcode.sh`, `notify`
- `containerd-config.toml`, `containerd-nvme.conf`, `fish-deploy.sh`, `imdslib.sh`, `prompt_login.fish`, `strimserver.env`, `mediamtx.yaml.template`, `strim-ddns-verify.service.template`
- `lib/nvidia.sh` (driver floor/upgrade mechanics), `lib/deploy.sh` (pure deploy helpers sourced by `deploy.sh`)
- no `openssh-experimental.rpm` member (the RPM is baked into the AMI, not the bundle)
- `strim-ddns-container.tar`, `strim-ddns.service`, and `strim-ddns.timer` (carried in every bundle; `deploy.sh` imports and enables them only when DDNS is enabled)

The standalone CLI deployment tar (`strimserver-deployment-cli-{amd64,arm64}.tar`)
contains only the single bare `strimserver-cli` binary at the tar root, mode
`0755`, statically linked against musl for its architecture.

Other useful targets:

```bash
bazel build //core/v2:strimserver   # the v2 binary
bazel test //core/v2:all            # v2 unit and FFI tests
make generate          # regenerate strimserver.env.example + Stream Deck wire types
make check-generated   # fail if those generated files are stale in git
make publish-iperf3    # bazel run //tools/bandwidth-test:publish_iperf3 -- build and publish the iperf3 bandwidth-test bundle to S3
```

### Versioning and releases

Git tags (`vX.Y.Z`) are the source of truth for the release
version — there is no `VERSION` file. `make release` /
`bazel run //:release` reads the current tag via `git describe
--tags --exact-match`, so a release is always attached to an
existing, pushed tag.

Bump the latest tag and push it in one step with the thin
`bump_version` wrapper, which resolves the pinned workspace-tools binary
from Bazel runfiles and supplies `--branch dev --message-prefix strimserver`:

```bash
bazel run //:bump_version -- patch    # v1.0.3 -> v1.0.4
bazel run //:bump_version -- minor    # v1.0.3 -> v1.1.0
bazel run //:bump_version -- major    # v1.0.3 -> v2.0.0
```

The shared tool uses the workspace-tools in-process Git bridge (no external
`git` process or `BUMP_VERSION_GIT` override), validates the level
(`major|minor|patch`, default `patch`), finds the highest existing `vX.Y.Z`
tag, and refuses to run unless:

- the working tree is clean (`git status --porcelain` is empty);
- you are on the `dev` branch;
- every configured remote's `dev` branch matches local `HEAD`;
- the highest `vX.Y.Z` tag is reachable from `HEAD`.

It creates an annotated `strimserver vX.Y.Z` tag and pushes it without force
to every configured remote. Caller flags such as an explicit `--branch` or
`--message-prefix` are forwarded after the wrapper defaults.

The very first tag must be created manually — there is nothing
to bump from yet:

```bash
git tag v1.0.0 && git push origin v1.0.0
```

Then create an **annotated** tag and push it (and the branch) to every
configured remote before building/deploying, for example:

```bash
git tag -a v1.0.0 -m "strimserver v1.0.0"
git push origin dev v1.0.0
git push github dev v1.0.0
```

Then `make release GIT_TAG=v1.0.0` (or
`bazel run --config=release //:release`) attaches all eight deployment tars +
checksums (and the Stream Deck plugin bundles) to the GitHub release.

`bazel test //core/v2:all` runs the v2 unit and FFI tests,
including config/env parsing, timer transitions, the HTTP/WS
route contract, epoll transport, timestamp/discontinuity
handling, PAT/PMT parsing, NVENC option construction, FLV
`codecpar`/sequence headers, SRT lifecycle, and redaction. The
generated-file staleness check covers `strimserver.env.example`
and the Stream Deck wire types.

### OpenCode release tools

Project-local OpenCode content under `.opencode/` is generated and git-ignored
from committed sources in `tools/dot-opencode/` via
`bazel run //tools/dot-opencode:stage`. The release plugin exposes the routine
operations directly as durable tools, so the agent does not have to rediscover
the repository commands:

- `strimserver_commit` — commit all working-tree changes and push the current
  branch without force to every configured remote.
- `strimserver_bump_patch` — create and push the next annotated patch tag
  through `bazel run //:bump_version -- patch`.
- `strimserver_release_build` — build all `RELEASE_TARGETS` from
  `deploy/aws/.env` with `BAZEL_RELEASE_CONFIG`, bootstrapping
  `workspace_status` and defaulting S3 env to `strimserver.cvbn.cc` /
  `us-east-2`.
- `strimserver_release_deploy` — run the release build first, then
  `bazel run --config=<config> //deploy/aws:stackctl -- -y deploy`.

The plugin source lives at
`tools/dot-opencode/plugins/strimserver-release/` and stages to
`.opencode/plugins/strimserver-release/`. A matching workflow skill lives at
`tools/dot-opencode/skills/strimserver-release-workflow/` and stages to
`.opencode/skills/strimserver-release-workflow/`; it documents the required
tool sequence, prerequisites, and failure handling for future agents. The
plugin's durable call state and full logs are stored under
`$XDG_STATE_HOME/opencode/strimserver-release/<project-hash>/<call-key>/`
(fallback `$HOME/.local/state`). Verify it with
`bazel test //tools/dot-opencode/plugins/strimserver-release:node_test //tools/dot-opencode/plugins/strimserver-release:bundle_test`.

### Version provenance and mismatch troubleshooting

The v2 binary's semver and commit are generated from the same two inputs as
the Go/C controller: `STABLE_GIT_TAG` (a `vX.Y.Z` release tag) and
`STABLE_GIT_COMMIT` (the full 40-hex SHA), read from Bazel's stable-status file
(`ctx.info_file`) by `//rules:build_info.bzl` and the stdlib-only Go generator
`//tools/build_info:build_info_writer`. It is the single source of validation
and formatting; it strips the leading `v` from a valid tag and emits identical
values for the Go source, C header, Rust `build_info.rs`, and Stream Deck
outputs.

A valid `STABLE_GIT_TAG` of `v1.2.3` yields version `1.2.3`; an empty tag or a
tag that is not exactly `vX.Y.Z` yields the dev fallback `0.0.0`. An empty
`STABLE_GIT_COMMIT` yields the 40-zero placeholder
`0000000000000000000000000000000000000000`.

Bazel obtains `STABLE_GIT_TAG` / `STABLE_GIT_COMMIT` from the workspace status
command configured in `.bazelrc` (the pinned `workspace_status` binary from
`third_party/workspace-tools`), not from action environment variables. Bootstrap
it once after checkout or a pin bump with `make bootstrap-workspace-status`.
Ordinary dev/test/package targets run unstamped on the default status path
(version `0.0.0`, 40-zero commit). `make release` and every `make publish-*`
use `--config=release`, whose status command runs the strict stamped preflight
(`--stamped --branch dev`): an annotated `vX.Y.Z` tag on `HEAD` on `dev`. The
Makefile's `require-build-info` guards retain `GIT_TAG`/`GIT_COMMIT` only for
non-Bazel release selection/asset naming and fail if either is empty.

`strimserver` stamps this provenance onto **all** HTTP
responses, including `404`/`405` and the WebSocket `101` upgrade:

```text
X-Strimserver-Version: <vX.Y.Z without the v, or 0.0.0>
X-Strimserver-Commit: <full 40-hex sha, or 40 zeroes>
```

The headers are always present (dev builds included). The binary also
logs `control listening addr=<addr> version=<v> commit=<sha>` at
startup and supports `--version`, which prints
`strimserver <semver> (<commit>)` — for example
`strimserver 1.2.3 (<full 40-hex sha>)`, or
`strimserver 0.0.0 (0000000000000000000000000000000000000000)` for a build with
no injected provenance.

The Stream Deck plugin logs its own version+commit at init. On each
WebSocket connect it probes the server (`GET /healthz`, falling back
to `GET /status`) and logs the server's version+commit at INFO. If
either side is a dev build (version `0.0.0` or `unknown`) it logs INFO
only; if both are real and their `major.minor.patch` differ it logs a
WARNING (repeated on each reconnect); the same semver with a different
commit logs INFO.

## Dependency check

`tools/check-deps` inventories **every pinned dependency** in the
repo — Bazel modules, Go modules, npm packages, container base
images, downloaded artifacts, toolchain versions, CI actions, and
script pins — resolves the latest upstream version, and emits a
tiered report so stale or drifting pins are noticed instead of
silently rotting. It never modifies a pin. `--strict` is **on by
default**, so a run exits non-zero when a pin's status cannot be
determined (or an extraction unknown remains) unless
`deps-ignore.json` records a reviewed exception; updates alone never
fail a run.

Run it locally (the `make` facade and the underlying `bazel`
command are equivalent):

```bash
make check-deps                                  # console report (default)
bazel run //tools/check-deps:check-deps -- --json   # JSON report to stdout
bazel run //tools/check-deps:check-deps -- --fresh  # bypass the cache, refetch
bazel run //tools/check-deps:check-deps -- --ignore # apply deps-ignore.json
```

The console report lists T1 and T2 findings individually and
collapses T3 into a count; `--json` emits the full structured
report (`{ "findings": [...], "inventory": [...], "integrity": [...],
"unknowns": [...], "counts": {...} }`).

Each dependency is classified into a **tier** (review priority)
and a **status** (current state):

| Tier | Meaning |
|------|---------|
| T1 (security) | Security-critical surface: network services, base images, media/emulation parsers. Listed individually, highest priority. |
| T2 (review) | Build graph, toolchain, and supply chain. Listed individually. |
| T3 (minor) | Everything else. Collapsed into a count in the console report. |

| Status | Meaning |
|--------|---------|
| update | A newer upstream version exists; the pin should be reviewed. |
| unknown | The latest version could not be determined. |
| ok | The pin is current (or properly pinned with no tag to float). |
| hygiene | The pin is valid but floats upstream (a rolling tag, no digest). |
| skipped | Resolution was deliberately not attempted (an `--offline` run leaves network and native pins unrun). |

### Ignore file (`deps-ignore.json`)

Intentional pins that a plain run would flag as updates can be
collapsed with `--ignore`. The file sits at the repo root and each
rule is `{ "id", "reason", "until" }`, where `id` is
`category/name` (e.g. `npm/@rollup/rollup-linux-arm64-gnu`) and
`until` (`YYYY-MM-DD`, optional) expires the rule:

```json
[
  {
    "id": "npm/@rollup/rollup-linux-arm64-gnu",
    "reason": "Upstream publishes this platform binary as an exact tag; no newer tag expected.",
    "until": "2026-12-31"
  }
]
```

A rule with no `until` never expires, and a rule must carry a
non-empty `reason` to be honored. Expired rules no longer match, so
an intentional pin that outlives its grace period surfaces again
(as `update`, or as an `unknown` that fails a `--strict` run). A
live rule is also the escape hatch that satisfies `--strict` for an
unresolvable pin.

### Cache

Network-backed resolvers cache upstream results under
`tools/check-deps/.cache/deps-cache.json` for 24 hours, so
repeated runs are fast and offline-friendly. Use `--fresh` to
bypass the cache and refetch. The cache is git-ignored and only
network resolvers are cached — native resolvers (`go list -u`,
`pnpm outdated`) resolve live online and are reported `skipped` on
an `--offline` run.

### CI

Two workflows cover it:

- **`.github/workflows/deps-strict.yml`** — the required PR check.
  It runs `--strict --offline --native-tools=false`, so no network
  resolver and no native toolchain shell-out runs and the check is
  hermetic and reproducible on any runner. `--strict` fails the job
  when a pin cannot be determined or an extraction unknown remains,
  unless `deps-ignore.json` records a reviewed exception (an ignored
  unknown satisfies strict), so a new unaccounted pin cannot land
  silently.
- **`.github/workflows/deps-check.yml`** — the advisory weekly job.
  It runs every Monday at 03:00 UTC (and on demand via
  `workflow_dispatch`) with `--strict=false --ignore`, so intentional
  pins are collapsed and updates never fail the job; it uploads
  `deps-report.json` and the console log as the `deps-check`
  artifact.

A local `make check-deps` inherits the strict default (it passes
`--ignore` only), so it fails on an undeterminable pin too; pass
`--strict=false` for an advisory run. The check-deps unit tests run
on every PR via the `controller-ci` workflow.

### Exit codes

- `0` — the tool ran successfully (updates may exist; check the report).
- `1` — operational failure (repo root unresolvable, JSON serialization failed).
- `1` — a `--strict` violation (on by default: an extraction unknown or an
  undeterminable pin remains and no live `deps-ignore.json` rule covers it).
  The report is written before the non-zero exit.

### Detailed reference

The full tool reference — every audited source, the report schema (schema v2:
`findings` / `inventory` / `integrity` / `unknowns` / `counts`), the tier table,
all flags (`--json`, `--console`, `--fresh`, `--ignore`, `--all`, `--offline`,
`--strict`, `--native-tools`), and the "how to add a dependency source"
contract — lives in
[`tools/check-deps/README.md`](tools/check-deps/README.md). The ignore-file
schema and policy are in
[`tools/check-deps/docs/deps-ignore.md`](tools/check-deps/docs/deps-ignore.md).

## AWS EC2 deployment target

The intended deployment target is an AWS EC2 GPU instance
running an Amazon Linux 2023 Deep Learning AMI (DLAMI), with
the instance's NVMe ephemeral storage mounted at `/mnt/nvme`.
Under the default `AMI_POLICY=baked`, every runtime instance launches
from whatever `/strimserver/ami/baked/latest` publishes, so a fresh
bake becomes the runtime AMI without pinning an instance id. Image
Builder bakes that AMI from the parent fixed by
`IMAGE_BUILDER_PARENT_IMAGE` = `ami-0eb917ce8b21a5a71` (us-east-2
AL2023 NVIDIA DLAMI 20261120); the parent pins the bake input, not the
installed driver. Pick an instance whose GPU matches the FFmpeg
`-gencode` target (see the build note above) or adjust the target
accordingly.

Expected target characteristics:

- AMI family: latest Amazon Linux 2023 DLAMI. The amd64 AMI is pinned for
  determinism, but the pin covers the **image**, not the installed GPU driver.
- GPU/container runtime: NVIDIA container tooling supplied by the DLAMI; the
  installed driver is brought to the `nvidia-open 620.70.06` floor (CUDA 13.5,
  `sm_75`, GSP firmware required) by `deploy/aws/setup-gpu.sh` via
  `deploy/aws/lib/nvidia.sh`, which fails closed if the floor cannot be met. A
  below-floor host is upgraded from an offline-staged, signature-verified RPM
  closure, with GPU holders drained, the module reloaded and verified against
  `/proc/driver/nvidia/version` (no reboot); an interrupted swap leaves a resume
  marker for the next `setup-gpu.sh` run. The staged-version validator covers
  `nvidia-*`, `libnvidia-*`, and `kmod-nvidia-open*` and requires `%{VERSION}`
  `620.70.06` (release/epoch not asserted); `nvidia-driver-selinux` is the only
  exact-name, `noarch`, policy-only exemption, and a zero-driver, unreadable, or
  nonzero-`rpm` stage fails closed, restoring versionlock with no
  `.nvidia-upgrade.*` backup. Optional fabricmanager/persistenced
  packages are availability-gated and may be omitted with a warning; a staged
  prebuilt kmod must carry `nvidia.ko` while a staged `kmod-nvidia-open-dkms`
  must carry a factory `dkms.conf` under either the `nvidia-<floor>` or the
  legacy `nvidia-open-<floor>` source layout, with `dkms` and the running
  kernel's build tree present (AL2023 6.12:
  `kernel6.12-devel`/`kernel6.12-headers`). The DKMS identity
  (`nvidia/620.70.06` or legacy `nvidia-open/620.70.06`) comes from that
  `dkms.conf`; variant detection, stale-build cleanup, and post-install
  verification accept both. See `deploy/aws/README.md` §1.1, *DKMS source
  layout and identity* and *Kernel build prerequisites*.
  Restore touches only units that were active before the drain (a fabricmanager
  start failure is non-fatal; persistenced failure is fatal). The root-owned
  `mktemp` stage and all of its parent components must be readable/traversable by
  the deploying user; a missing stage parent is created `0755`, an existing mount
  root is only checked for traversal, and a DNF `0` exit alone does not prove
  staging succeeded. Verify it with the read-only stage-only mode
  (`NVIDIA_STAGE_ONLY=1` / `setup-gpu.sh --stage-only`) **on the host** from an
  extracted candidate bundle before any drain or install — exporting it locally
  before `setup_strimserver` is not forwarded. An in-place rollback needs a
  verified pre-upgrade 595 `.run`/RPM artifact preserved off-host (the
  instance-store stage closure is lost on stop); otherwise the instance is
  replaced. See `deploy/aws/README.md` §1.1 (*Staged-version validation*,
  *Staging directory access*) and §6 (*Rollback*).
- Storage: the NVMe instance-store device is selected by model
  (`Amazon EC2 NVMe Instance Storage`; numeric first match when
  several exist), safety-checked, then reused or formatted `ext4`
  and mounted at `/mnt/nvme` by `deploy/aws/setup_strimserver`.
  `/dev/nvme1n1` is not a default, and root/mounted/partitioned/
  swap disks are refused (see `deploy/aws/README.md` §4.4).
- Runtime: containerd with its root and state directories
  moved under `/mnt/nvme`. `/mnt/nvme` is instance-store scratch:
  containerd state, `video-files`, logs, the staged `nvidia-rpm`
  closure, the bundle, and the SRT passphrase are lost on
  stop/terminate; a new host generates a new passphrase and the
  encoder must be reconfigured.
- Network access:
  - inbound SSH from the operator machine;
  - inbound SRT ingest, default UDP port `9000`, from the
    local encoder;
  - inbound controller HTTP/WebSocket, default TCP port
    `4000`, from the operator machine (used by `/control`,
    `/status`, and the Stream Deck `/subscribe` stream);
  - outbound access to wherever the bundle is hosted (a
    GitHub release over HTTPS, or S3) for artifact
    retrieval;
  - outbound RTMP to the configured Twitch ingest server.
- IAM permissions to read the deployment bundle from S3
  **only when** it is delivered via an `s3://` source; an
  HTTPS release asset or a locally uploaded file needs no
  instance IAM for retrieval. The machine used for `make
  publish-strimserver` needs S3 write permission; `make
  package` / `make release` do not.

Durable infrastructure — a security group and an IAM
instance profile, with an optional self-contained
VPC/subnet/internet gateway — is provisioned once from the
CloudFormation template at
`deploy/aws/strimserver-infra.yaml`. The `launch` helper
reads that stack's outputs and creates instances
imperatively with `ec2 run-instances`; there is **no EC2
launch template**. `terminate` tears down instances by their
`Project` tag.

Deploy (or update) the infrastructure stack first.
`deploy/aws/deploy-infra` shows the call; at minimum
supply your operator CIDR (set `DeploymentBucketName` only
when you deliver the bundle from S3 — omit it for an HTTPS
release asset or a local file):

```bash
OPERATOR_CIDR="203.0.113.4/32" \
S3_BUCKET_NAME="" \
deploy/aws/deploy-infra
```

`deploy-infra` is run with administrator credentials. It deploys the stack,
then rotates the `strimserver` IAM service account's access key into the local
`[strimserver]` profile in `~/.aws/credentials` (never `[default]`), backing the
file up first with a timestamp and asserting the fresh key authenticates as
`arn:...:user/strimserver`. The stack attaches a single project-scoped
`strimserver-operator` policy to that account: S3 read/write and object-ACL on
the deployment bucket, EC2 describe (including `ec2:DescribeImages` for the
check-deps DLAMI metadata resolver)/run/terminate plus `CreateTags`,
`cloudformation:DescribeStacks` on `stack/strimserver/*` (read-only — the stack
lifecycle itself is admin-run by `deploy-infra`), `ssm:GetParameter` on the
x86_64 and arm64 DLAMI parameters (so the check-deps AMI resolver can float the
arm64 AMI), self access-key rotation, and `iam:PassRole` on `role/strimserver*`
conditioned on `iam:PassedToService` = `ec2.amazonaws.com` — no account-wide IAM
administration. All strimserver AWS tooling pins `--profile
"${AWS_PROFILE:-strimserver}"` and refuses to run unless the caller is
`...:user/strimserver` (the identity guard). It also writes
`[profile strimserver]` with the resolved `region` into `~/.aws/config` (backed
up first, every other section preserved).

Then configure `.env` and launch. `launch` resolves the
security group, instance profile, and (when the stack
manages networking) the public subnet from the stack
outputs, forces a public IP, enforces IMDSv2, and uses a
spot instance by default (`--no-spot` for on-demand):

```bash
cp deploy/aws/.env.example deploy/aws/.env
$EDITOR deploy/aws/.env          # set KEY_NAME, SSH_IDENTITY, DEPLOYMENT_SRC, TWITCH_STREAM_KEY, ENABLE_DDNS, DDNS_HOST, DDNS_DOMAIN, etc.
set -a
. deploy/aws/.env
set +a

# Launching is now handled by stackctl; see
# deploy/aws/STACKCTL_MIGRATION.md for the launch procedure.
```

`DEPLOYMENT_SRC` in `.env` selects where the box fetches the
bundle from: an `https://` URL (e.g. a GitHub release asset
— no AWS credentials needed), an `s3://` URI (the instance
role needs S3 read), or a local path (uploaded over scp).
Point it at the asset for the instance's architecture and
retained bundle label — the Go-labelled bundle is the default
(`strimserver-deployment-go-amd64.tar` for amd64,
`strimserver-deployment-go-arm64.tar` for arm64); the C-labelled
bundles use
`strimserver-deployment-c-{amd64,arm64}.tar` (`launch` defaults
the unset arm64 vars to the Go arm64 asset, so an arm64 launch
never silently fetches the amd64 tar). The on-box filename is
derived from the selected source's basename (so
`.../strimserver-deployment-c-amd64.tar` lands as
`/mnt/nvme/strimserver-deployment-c-amd64.tar`); `DEPLOYMENT` is
the legacy `$S3_BUCKET/$DEPLOYMENT` basename and an explicit
override of that on-box name. Set `DEPLOYMENT_SHA256`
to verify the download against the checksum produced by
`make package` / `make release` (each bundle publishes one).
Your Twitch stream key is supplied here via `TWITCH_STREAM_KEY`
(or `TWITCH_STREAM_KEY_FILE`) and transferred to the
instance as a `0600` file at deploy time — it is never baked
into the bundle. The Dynamic DNS settings are propagated the
same way: set `ENABLE_DDNS` / `DDNS_HOST` / `DDNS_DOMAIN` in
`.env` and `setup_strimserver` transfers them as a `0600` file;
`deploy.sh` writes them into the on-box `strimserver.env` before
it runs. The redistributable bundle ships DDNS disabled, so
these operator settings are what enable it.

Once deployed, the box is exposed for SSH, the local encoder,
and the Stream Deck plugin as `strim.example.com`, kept current
by Namecheap Dynamic DNS (`deploy/aws/ddns-setup.md` covers
the one-time setup). Supply the DDNS password via
`DDNS_PASSWORD` (or `DDNS_PASSWORD_FILE`) in `.env`; `launch`
bootstraps by the box's raw public IP because the hostname
does not resolve until `deploy.sh` registers it. `deploy.sh`
verifies that registration in-container via the `strim-ddns`
container's `check` subcommand — a direct authoritative query
to the domain's nameservers (the container's c-ares DNS client
discovers the NS via the resolver, then queries the NS
directly for the A record) — so the check is authoritative
ground truth, cache-independent, and the box needs no
bind-utils/dnsutils.

After the instance is reachable over SSH, run the setup
script from the local machine:

```bash
deploy/aws/setup_strimserver
```

`setup_strimserver` selects the NVMe instance-store device by model
(`Amazon EC2 NVMe Instance Storage`) and does not prompt. Multiple
instance-store disks are resolved numerically to the lowest device and
a warning names the others; `/dev/nvme1n1` is not a default. The
default auto path is non-destructive — it reuses an existing ext4
filesystem, formatting only when the selected blank device has none —
and it refuses any target that backs the root filesystem, is mounted,
has partitions, or is in use as swap. Use `NVME_DEVICE=/dev/nvmeXn1`
(absolute preferred; bare names normalized; empty means unset) to
override selection; the override is still safety-checked. Run
`deploy/aws/setup_strimserver --select-only` to print the selected
device, model, size, and safety verdict without touching the host.
Only `--format` prompts and is destructive. See `deploy/aws/README.md`
§4.4 for the full refusal list and exact failure texts.

`/mnt/nvme` is instance-store scratch: containerd root/state,
`video-files`, logs, the staged `nvidia-rpm` closure, the bundle, and
the SRT passphrase are lost when the instance is stopped or
terminated. A new host generates a new passphrase, so the encoder
must be reconfigured. The auto path never migrates: a mounted
EBS-backed `/mnt/nvme` is kept unless you explicitly migrate it.
`setup_strimserver` is obtained from the git tag, not a deployment
tar.

It then places the deployment bundle on the box (HTTPS
download, S3 pull, or scp upload, per `DEPLOYMENT_SRC`),
unpacks it, and runs `deploy.sh`, which stages config/video-file directories
under `/mnt/nvme`, applies the containerd config (restarting only on change) and
ensures containerd is running, then
**imports the `strimserver` OCI image**
(`strimserver-container.tar`, plus `strim-ddns-container.tar` when DDNS is
enabled) into the `strimserver` containerd
namespace. After the imports, it installs the generated systemd unit from the
bundle
(`install -D -m 644 strimserver.service /etc/systemd/system/strimserver.service`,
then `systemctl daemon-reload` and `systemctl enable strimserver.service` —
the first start stays an operator action), generates the SRT passphrase, and
creates the logs and video-files directories. The offline clip is baked into
the image, not shipped as a separate bundle member.

`deploy.sh` reports two milestones: `M1: service ready (<Xs>)` as the last line
before the blocking DDNS stages (a 60s target that only warns on overrun), and
`M2: DDNS verified, deploy complete (<Ys>)` (or
`M2: deploy complete (DDNS disabled)`) as the literal last line before exit `0`.
Its exit code is meaningful: `0` M2 reached; `1` pre-M1 failure; `3` DDNS stage
failed (message names refresh or verify); `4` DDNS backstop timeout; `5` another
deploy holds the lock; `129`/`130`/`143` signalled; `255` ssh connection lost
(`setup_strimserver` only). The deploy log and last exit code are on the host at
`/mnt/nvme/logs/deploy-<UTC>.log` and `/mnt/nvme/logs/deploy-last.rc`; see
`deploy/aws/README.md` for recovery.

When setup completes, it prints the generated SRT passphrase
inside a ready-to-run local encoder configuration command. The
same value remains on the host in `/mnt/nvme/srt-passphrase`
(`0600`) for re-runs and backups. Start
and stop the systemd service with:

```bash
deploy/aws/start_strimserver
deploy/aws/stop_strimserver
```

The systemd unit is generated from
`deploy/aws/strimserver.service.template` and ships inside the deployment tar
as `strimserver.service`; every bundle carries the same v2 unit. `deploy.sh`
installs the unit to `/etc/systemd/system/strimserver.service`, runs
`systemctl daemon-reload` and `systemctl enable strimserver.service`, and
defers the first start to the operator. The unit runs the imported
`strimserver:latest` image through `ctr` in the `strimserver` namespace, with
host networking and `CAP_SYS_NICE`, the CDI GPU device (`nvidia.com/gpu=0`),
and bind-mounts `strimserver.env` and the read-only SRT passphrase. It has no
`CAP_SYS_ADMIN`, no containerd socket, no `/tmp`, and no `/dev` mount; the
single process owns the media pipeline and control plane.

**Upgrade note:** v2 replaces the three v1 stage images with one
`strimserver:latest` image. A fresh bundle imports `strimserver-container.tar`
and installs the v2 unit. The v2 deploy does not prune images; on a host
upgraded from v1 the old controller/ffmpeg/mediamtx images remain in containerd
for rollback (a fresh v2 host has none). See the rollback procedure in
`deploy/aws/README.md`.

## Local encoder setup

Create a local encoder env file:

```bash
cp tools/local-encoder/local-encoder.env.example ~/.strimserver-local-encoder.env
$EDITOR ~/.strimserver-local-encoder.env
export LOCAL_ENCODER_ENV="$HOME/.strimserver-local-encoder.env"
```

Make sure the env file contains valid `FFMPEG_CMD`,
`INPUT_SOCKET`, `SRT_PASSPHRASE`, and `FFMPEG_NICE` values,
along with the SRT tuning and bitrate settings shown in the
example (`SRT_LATENCY_US`, `SRT_INPUT_BW_BYTES_PER_SEC`,
`SRT_PB_KEY_LEN`, `VIDEO_BITRATE`, `AUDIO_BITRATE`, and so
on). The local encoder script validates these and fails fast
if any are missing.

Use the command printed by the EC2 deploy script to set the
remote host and generated passphrase:

```bash
configure-local-encoder.zsh --strimserver-host strim.example.com --passphrase <generated-passphrase>
```

`--strimserver-host` is required — pass the operator's Dynamic
DNS hostname (e.g. `strim.example.com`), which resolves the box
through public DNS — nothing edits `/etc/hosts`, and the former
`set-strimserver-host.zsh` helper is gone. The script writes
`STRIMSERVER_HOST` into the local env file, derives
`STRIMSERVER_URL` as `http://$STRIMSERVER_HOST:4000` (the
controller HTTP port, `CONTROLLER_HTTP_PORT` — not the SRT
ingest port, 9000), and invokes `set-srt-passphrase.zsh` for
the passphrase. After writing the env file it offers an
interactive relaunch prompt: press **Enter** to relaunch the
Elgato Stream Deck app (launching it directly if it isn't
already running), or **skip** to print the manual relaunch
command. The one-time Namecheap setup for the `strim` Dynamic
DNS host is documented in `deploy/aws/ddns-setup.md`.

### Stream Deck plugin controller URL

The Stream Deck plugin reads `process.env.STRIMSERVER_URL` at
runtime (falling back to `http://localhost:4000`) and inherits
its environment from the Elgato Stream Deck app, so the app
must be started with `STRIMSERVER_URL` exported for the plugin
to reach the controller on the operator's real hostname.
`configure-local-encoder.zsh` writes that variable; two helpers
make sure the app picks it up:

- `tools/local-encoder/launch-streamdeck.zsh` sources
  `$LOCAL_ENCODER_ENV` and launches the Elgato Stream Deck app
  with `STRIMSERVER_URL` exported. Install it to `/usr/local/bin`
  (the location the LaunchAgent and `configure-local-encoder.zsh`
  expect), then relaunch manually with:

  ```bash
  install -m 0755 tools/local-encoder/launch-streamdeck.zsh /usr/local/bin/
  /usr/local/bin/launch-streamdeck.zsh
  ```

- `tools/local-encoder/com.chroniccmposer.strimserver.streamdeck.plist`
  is a login LaunchAgent that runs the wrapper at login, so the
  app always starts with the URL set. Its `ProgramArguments`
  points at `/usr/local/bin/launch-streamdeck.zsh`, so install
  the wrapper first, then the plist with:

  ```bash
  install -m 0755 tools/local-encoder/launch-streamdeck.zsh /usr/local/bin/
  sed "s/USERNAME/$USER/g" tools/local-encoder/com.chroniccmposer.strimserver.streamdeck.plist \
    > ~/Library/LaunchAgents/com.chroniccmposer.strimserver.streamdeck.plist
  plutil -lint ~/Library/LaunchAgents/com.chroniccmposer.strimserver.streamdeck.plist
  launchctl bootstrap gui/$UID ~/Library/LaunchAgents/com.chroniccmposer.strimserver.streamdeck.plist
  ```

  (The plist's `LOCAL_ENCODER_ENV` and log paths contain a
  `USERNAME` placeholder; the `sed` above substitutes your macOS
  username from `$USER`.)

  and uninstall with:

  ```bash
  launchctl bootout gui/$UID/com.chroniccmposer.strimserver.streamdeck
  ```

Run the local encoder:

```bash
tools/local-encoder/local-encoder.zsh
```

The local encoder reads the OBS-provided Unix socket at
`INPUT_SOCKET` (for example `obs.nut.sock`), copies video
and audio without local re-encoding, wraps them as MPEG-TS,
and publishes to `srt://<host>:9000` in caller mode with
`streamid=publish:ingress0`.

## Stream Deck control

`tools/streamdeck-plugin/` is a TypeScript Stream Deck
plugin (`@elgato/streamdeck` v2, Node >= 24, built with
Rollup) that adds a **Toggle Egress** action. The action
subscribes to the controller's WebSocket status stream and
sends start/stop control commands, reflecting live stage
state on the button. It targets the operator's Dynamic DNS
hostname (e.g. `http://strim.example.com:4000`), injected via
the `STRIMSERVER_URL` environment variable (defaulting to
`http://localhost:4000`); the port must match
`CONTROLLER_HTTP_PORT`. The plugin's wire types in
`src/client/types.generated.ts` are produced by `make
generate` from the v2 configuration definitions.

When a timer is running, the button shows a warning state
with an `m:ss` countdown once 20 minutes or less remain and
raises one alert per warning window. The plugin only displays
the countdown and never stops egress itself; the controller is
the sole enforcement path. Against an older controller that
sends no `timer` object, the button renders as if the timer
were idle.

## Possible future enhancements

- Add first-class support for additional egress targets
  beyond Twitch, such as YouTube, Kick, custom RTMP
  endpoints, HLS, or SRT output.
- Add multi-destination simulcast with per-platform bitrate,
  resolution, and codec profiles.
- Record a separate VOD audio track alongside the live mix
  (e.g. a music-free or alternately-mixed AAC track) so
  archives/VODs can avoid muted segments and copyright
  strikes without affecting the live broadcast.
- Extend the supervisor with richer dashboards and alerting
  built on the existing `/metrics` endpoint and structured
  `health` object.
- Add alerting for missing ingest, failed Twitch egress, or
  full NVMe storage.
- Add a local `docker compose` or containerd development
  profile for non-AWS smoke tests.
- Add integration tests that emulate SRT ingest and verify
  decode/filter/encode and RTMP egress behavior.
- Add explicit version pinning for host tooling and
  distro-installed runtime packages.
- Parameterize the FFmpeg CUDA `-gencode` target to support
  additional NVIDIA architectures (e.g. `sm_89` for `g6`).
- Extend the parameterized build platform beyond
  amd64/arm64 (the two supported today) to further CPU/GPU
  combinations.
- Add safer secret handling for Twitch stream keys and SRT
  passphrases through AWS Secrets Manager or SSM Parameter
  Store.
- Add a documented path for updating FFmpeg, CUDA,
  nv-codec-headers, and Rust versions together.
- Extend the existing CloudFormation infrastructure
  (`deploy/aws/strimserver-infra.yaml`, which already
  provisions the security group, IAM instance profile, and
  optional VPC/subnet) toward a fuller end-to-end provision —
  or provide equivalent Terraform/CDK — covering S3, the
  instance lifecycle, and on-box configuration.
- Provide a packaged deployment for orchestrated
  environments — e.g. a Helm chart running the image as a
  Kubernetes pod with the NVIDIA device plugin / CDI.

## Contributing

Contributions are accepted through pull requests on GitHub:
https://github.com/ChronicCmposer/strimserver

Recommended workflow:

1. Fork the repository on GitHub.
2. Create a feature branch from the default branch:

   ```bash git checkout -b feature/your-change ```

3. Make the change with focused commits.
4. Test the affected path. Examples include building the
   `strimserver` image, running `bazel test //core/v2:all`
   and `make check-generated`, running shell scripts with a
   safe test configuration, validating the SRT test image, or
   testing EC2 deployment changes against a disposable
   instance.
5. Update documentation when behavior, configuration,
   deployment steps, or defaults change.
6. Open a pull request against `ChronicCmposer/strimserver`
with:
   - a summary of the change;
   - the motivation for the change;
   - the test/build/deployment commands that were run;
   - any compatibility or migration notes.

The repository ships a pre-commit guard (`.githooks/pre-commit`,
backed by `tools/check-no-infra-identifiers.sh`) that rejects
commits containing AWS-infra identifiers (a domain, an AWS host
IP prefix, an operator name, or an S3 bucket). The identifier
patterns are live infrastructure attributes and are intentionally
NOT committed; they are injected at runtime via the
`STRIMSERVER_INFRA_IDENTIFIERS` env var for the git hook and via
the `INFRA_IDENTIFIERS` repository secret in CI. Enable the hook
with:

```bash
git config core.hooksPath .githooks
```

Avoid committing secrets, Twitch stream keys, generated SRT
passphrases, local `.env` files, deployment artifacts,
container tarballs, or recorded video files.

## Related projects

Core dependencies:

- [FFmpeg](https://github.com/FFmpeg/FFmpeg) — the pinned
  libav libraries are linked directly into `strimserver`
  (demux, decode, filter, encode, mux); see *FFmpeg
  reproducibility and artifact pipeline*.
- [nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers)
  — NVIDIA codec headers enabling NVENC/NVDEC/CUVID in the
  FFmpeg build.
- [libsrt](https://github.com/Haivision/srt) — the vendored SRT
  library that backs the in-process listener.
- [containerd](https://github.com/containerd/containerd) —
  the container runtime that runs the single `strimserver`
  image.
- [Container Device Interface
  (CDI)](https://github.com/cncf-tags/container-device-interface)
  — the specification used to inject the NVIDIA GPU and
  driver libraries into the `strimserver` container at runtime.

Related / prior art:

- [OHMEED/stable-streaming](https://github.com/OHMEED/stable-streaming)
  — an all-in-one IRL streaming solution (Go backend + React
  frontend) covering multi-destination streaming,
  bitrate-based automatic scene switching, and real-time
  monitoring. A useful reference point for the broader
  "self-hosted streaming relay" problem space.

## License

This project is licensed under the MIT License. See
`LICENSE` for details.
