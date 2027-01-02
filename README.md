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
separate controller process. The binary exposes an HTTPS/WebSocket control surface with
mutual TLS used by the Stream Deck plugin, the OBS plugin, and
the CLI, plus a Prometheus `/metrics` endpoint and a structured
`health` object.

The project is designed around a macOS OBS plugin plus an AWS
GPU instance. The OBS plugin encodes HEVC/AAC locally and sends
MPEG-TS over SRT to the EC2 host; the host uses NVIDIA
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

The v2 deployment bundles are `strimserver-deployment-rust-{amd64,arm64}.tar`,
each carrying the `strimserver-container.tar` image and the deployment files.
The standalone CLI is shipped separately as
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
bound to `CONTROLLER_BIND_ADDR`, default `0.0.0.0`) with HTTPS
and mutual TLS, using `CONTROLLER_TLS_CERT_FILE`,
`CONTROLLER_TLS_KEY_FILE`, and `CONTROLLER_TLS_CA_FILE`
(defaults `/run/secrets/tls/server.crt`, `server.key`, and
`ca.crt`). Every route below, including `/healthz`, `/metrics`,
`/telemetry`, and `/subscribe`, requires a client certificate
signed by that CA; plaintext connections are rejected before
HTTP processing begins. When `CONTROLLER_AUTH_TOKEN` is set it
is an additional `Authorization: Bearer` check after mTLS,
never a substitute for the client certificate.

The wire contract:

- `POST /event` — legacy path-readiness events
  (`ingress0`/`normalized` becoming `ready`/`not-ready`). v2
  logs them and returns `200 {"accepted":true}`, but they are
  non-authoritative: the SRT listener owns `ingress0`
  readiness.
- `POST /control` — `egress` `start`/`stop` and `timer`
  `arm`/`clear`, with an optional `durationSec` on egress
  `start` (see *Egress stream timer* below). Success is `204`
  with an empty body.
- `POST /ingest/credentials` — returns the server-owned SRT
  publisher descriptor. The body is `{schema_version: 1,
  probe: {sent, received, min_rtt_us, median_rtt_us,
  max_rtt_us}}`: malformed input returns `400`, a probe with
  `received == 0` returns `422`, and a valid client certificate
  whose CN is not in `INGEST_CREDENTIAL_CLIENT_CNS` (default
  `streamer-mac`, empty denies all) returns `403`. The response
  carries `Cache-Control: no-store` and `{schema_version: 1,
  srt: {port, streamid, passphrase, pbkeylen, latency_ms,
  packet_size}}`. `latency_ms` is
  `clamp(ceil(max_rtt_ms * 4 + 20), 60, 1000)`, built from
  `LATENCY_FORMULA_MULTIPLIER`, `LATENCY_FORMULA_OFFSET_MS`,
  `LATENCY_FORMULA_MIN_MS`, and `LATENCY_FORMULA_MAX_MS`; the
  SRT listener never runs below `SRT_LATENCY_FLOOR_MS` (default
  `20`, valid `1..8000`). The passphrase is never logged.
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
  close-delimited (no `Content-Length`). Every trace is also appended losslessly to
  `TELEMETRY_DIR/telemetry.ndjson`; rotated files use literal UTC ISO-8601
  start stamps (e.g. `telemetry-2026-12-11T18:00:00Z.ndjson.gz`) and are
  gzipped in-process. Each 5 s summary is appended to
  `TELEMETRY_DIR/telemetry-summary.log` (rotated at 64 MiB to
  `telemetry-summary-<UTC>.log`). `/status` is unchanged.

The stateless UDP latency probe listens on `UDP_PROBE_PORT`
(default `9001`). It echoes each valid datagram back to its sender
with the same payload, preserving the fixed magic header, nonce, and
sequence number, within bounded datagram size and rate limits.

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

#### Telemetry fields

Every trace keeps its existing fields and stage list and adds
optional fields: per-trace `unix_ns`; per-stage `wait_ns` and
`gpu_enter_ns`/`gpu_exit_ns`; the SRT stage transport fields
`first_srctime`, `last_srctime`, `first_pktseq`, `last_pktseq`,
`first_msgno`, `last_msgno`, `recv_msgs`, `recv_start_ns`, and
`recv_end_ns` from `SRT_MSGCTRL`; and per-frame `encode_output_ns`,
`encode_latency_ns`, `encode_wait_ns`, and `residence_ns`. A trace
whose video frame carried the OBS HEVC SEI `user_data_unregistered`
payload (UUID `OBS_SEI_UUID`, default
`73747269-6d73-6572-7665-720000000001`) also carries
`obs_session_id`, `obs_frame_id`, `obs_timeline_ns`, `obs_unix_ns`,
and `obs_clock_offset_ns`; malformed or missing SEI data never
interrupts media processing. A periodic
`{"schema_version":1,"type":"clock_anchor","unix_ns":...,
"mono_ns":...}` record is written every
`TELEMETRY_CLOCK_ANCHOR_SECONDS` (default 10 s), and
`TELEMETRY_CLOCK_STEP_WARN_MS` (default 500) logs a warning when a
clock step exceeds it. Each 5 s summary keeps the existing `stages`
block and adds `window_start_unix_ns`, `residence` and `gpu`
statistic blocks, and the `srt` and `rtmp_tcp` timing blocks.

#### Egress stream timer

The controller can bound an egress run with a timer whose
deadline it enforces itself. Three `/control` commands drive
it. Every request uses HTTPS with the mTLS client credentials
installed under `$HOME/.config/strimserver/pki` (see *Client PKI,
OBS plugin, and macOS installer*):

```bash
PKI="$HOME/.config/strimserver/pki"

# Arm a 2-hour target (durationSec is 1..604800 seconds).
curl -sS --cert "$PKI/client.crt" --key "$PKI/client.key" \
  --cacert "$PKI/ca.crt" -X POST https://strim.example.com:4000/control \
  -d '{"component":"timer","action":"arm","durationSec":7200}'

# Clear the timer (idempotent; durationSec is ignored).
curl -sS --cert "$PKI/client.crt" --key "$PKI/client.key" \
  --cacert "$PKI/ca.crt" -X POST https://strim.example.com:4000/control \
  -d '{"component":"timer","action":"clear"}'

# Arm and start egress in one request.
curl -sS --cert "$PKI/client.crt" --key "$PKI/client.key" \
  --cacert "$PKI/ca.crt" -X POST https://strim.example.com:4000/control \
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
PKI="$HOME/.config/strimserver/pki"
curl -sS --cert "$PKI/client.crt" --key "$PKI/client.key" \
  --cacert "$PKI/ca.crt" -X POST https://strim.example.com:4000/control \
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
- HTTPS/WebSocket control surface with mutual TLS for live status,
  manual egress start/stop, `/healthz` readiness, `/metrics`,
  `/telemetry`, `/ingest/credentials` SRT credential delivery,
  latency-probe echo on UDP `9001`, and legacy path-readiness
  eventing.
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
- Deployment packaging through `bazel build //:package` (build a
  redistributable bundle plus SHA-256 checksum locally),
  `bazel run --config=release //:release` (attach the bundle and checksum
  to a GitHub release via the GitHub CLI), and
  `bazel run //:publish_strimserver` (build and upload a single-tenant
  bundle to S3). The Stream Deck plugin is published alongside the
  deployment tar as its own distributable and is never included inside
  the server deployment tar. A separate arm64 macOS bundle
  (`bazel build //:strimserver_deployment_tar_macos_arm64`) carries the
  `strimserver-deploy` installer, the OBS plugin, and the Stream Deck
  plugin for the operator Mac.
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
  SRT passphrase (`0600`; never printed — the OBS plugin fetches it over
  mTLS), and preparing
  config/log/video directories (logs `0755`/`0640` root:root). The
  on-box `deploy.sh` sources pure helpers from `lib/deploy.sh` for
  the passphrase, containerd root/state, and log-directory work.
- macOS arm64 OBS output plugin (`strimserver-output.plugin`,
  output `strimserver_output`, display name `Strimserver Output`)
  that captures OBS video/audio directly, encodes HEVC Main10 with
  VideoToolbox and AAC-LC with AudioToolbox, injects the per-frame
  timing SEI, muxes MPEG-TS in-process, probes the server's UDP echo
  port, fetches SRT credentials over mTLS, and publishes to SRT.
- `strimserver-deploy` operator tool: `pki init`, `pki issue-client`,
  `pki publish-server` (SSM SecureString), and the macOS `install`
  command that installs the OBS and Stream Deck plugins, validates and
  installs client PKI, maintains `streamer.json`, migrates Stream Deck
  profiles, retires the legacy local-encoder artifacts, and offers to
  restart OBS and Stream Deck.
- Offline "be right back" screen generation helpers for
  1080p60, 1440p60, and 2160p60 HEVC files.
- Optional `iperf3` bandwidth-test container and deployment
  scripts.

## Build dependencies and versions

### Pinned or declared repository dependencies

| Component | Version / source | Where used |
| --- | --- | --- |
| NVIDIA CUDA redistributables | `13.5.0` (`cuda_nvcc`, `cuda_cudart`, `cuda_crt`, `libnvvm`; per-component sha256 pinned via the `redistrib_13.5.0.json` manifest) | CUDA libraries linked by `//core/v2:strimserver` |
| [FFmpeg](https://github.com/FFmpeg/FFmpeg) | `8.1` at commit `1a748fe` (tip of `release/8.1`, 2026-08-28) | `libav*` libraries linked directly by `//core/v2:strimserver` |
| [nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers) | `n13.1.15.0` at commit `0a6fba9` | NVIDIA codec integration for `@libav` |
| Runtime Debian snapshot | `20261104T000000Z` | The single Debian snapshot for the `strimserver:latest` runtime image (`third_party/debian/pin.json` direct donor packages via `@debian_donors`) |
| Rust toolchain | GNU targets `x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu` (registered in `MODULE.bazel`) | Builds `//core/v2:strimserver` and its tests |
| Go toolchain | `go 1.27.5` (rules_go `go_sdk`) | Build-time repository and deployment tooling (for example `//deploy/aws:stackctl`, dependency checks, and release helpers) |
| [Bazel](https://bazel.build) | `9.4.0` (pinned in `.bazelversion`; launched via Bazelisk) | Build system for every target; downloads the pinned Rust, Go, Node.js, and other toolchains |
| Vendored SRT | pinned in `third_party/libsrt/pin.json` (`@libsrt` via the `libsrt` module extension, sha256 `017cd1e4…`) | Linked by `//core/v2:strimserver` for the in-process SRT listener |
| Vendored FDK AAC | `3.0.0` (`@libfdk_aac` `http_archive`, sha256 `8538ea8f…`) | Linked by `//core/v2:strimserver` for AAC encoding |
| Vendored libav | `1a748fe` (`@libav` commit archive, sha256 `519e42c1…`) | FFmpeg `libav*` family (avutil/avcodec/avformat/avfilter/swresample/swscale) linked directly by `//core/v2:strimserver` |
| Vendored serde | `1.0.229` (plus serde_json `1.0.154` closure; each crate is its own crates.io archive pinned in the single central `third_party/rust/pins.json` and fetched by `third_party/rust/rust_crate.bzl`, exposed through the split packages `third_party/serde`, `third_party/serde_core`, `third_party/serde_derive`, and `third_party/serde_json`) | Rust JSON/serialization rlibs for `//core/v2` |
| iperf3 | `3.19.1-r1` `.apk` (`@iperf3_apk` http_file) on alpine `3.23.3` (digest-pinned `@alpine_linux_amd64` oci.pull) | Optional bandwidth-test image |
| Node.js | `26.15.1` (from `tools/streamdeck-plugin/.nvmrc` via rules_nodejs `node_version_from_nvmrc`) | Stream Deck plugin build, run through the local hermetic launcher/runtime in `//tools/streamdeck-node` with `//toolchains:streamdeck_node_toolchain` |
| [pnpm](https://pnpm.io) | `12.31.0` (from `tools/streamdeck-plugin/package.json` `packageManager`) | Stream Deck plugin dependency install and build |
| [esbuild](https://esbuild.github.io) | `0.28.2` (npm package + `@esbuild/linux-arm64` / `@esbuild/linux-x64` binaries, pinned in `third_party/esbuild/pin.json` via the `esbuild` module extension) | Build-time bundler for the opencode plugin tooling; not linked into shipped images |
| [@opencode/plugin](https://www.npmjs.com/package/@opencode/plugin) | `2.6.7` (npm package pinned in `third_party/opencode-plugin-sdk/pin.json`, fetched as `@opencode_plugin_sdk`) | OpenCode v2.6.7 host plugin SDK (Promise/Effect APIs); not linked into shipped images |

> **Architecture: host-native by default, per-arch release
> bundles.** The `strimserver` targets build for the architecture of whatever
> host runs Bazel — amd64 on an x86_64 host, arm64 on an aarch64 host. C/C++
> targets use the registered hermetic zig toolchains, and the Rust v2 bundles
> use the zig-glibc `glibc_arch_transition`. On an aarch64 host,
> `bazel build //:package_all` builds the rust and CLI deployment tars in one
> invocation. *Running* cross-arch test binaries additionally requires
> `qemu-user` binfmt registered on the host (an OS-level setup, not a Bazel
> one).
>
> `//:package` is the amd64 primary bundle, `//:package_arm64` is the arm64
> bundle, `//:package_cli` / `//:package_cli_arm64` are the standalone CLI tars,
> and `//:package_all` builds all four deployment tars
> (`rust-{amd64,arm64}` and `cli-{amd64,arm64}`). With no config, tests run
> natively on the host, and the Stream Deck plugin builds and tests natively
> (it is architecture-independent JavaScript). The default amd64 deployment
> target is the **AMD EPYC 7R13** processor used in current-generation AWS GPU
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
guards these repository settings.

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

Remaining host assumptions are outside that Bazel fetch/build path and are not
claimed as hermetic: the `--config=release` preflight invokes host `git`/SSH to
check the branch, annotated tag, configured remotes, and clean worktree; the
out-of-band `tools/brb-screen` script still requires host POSIX shell/unix
utilities; and operator/AWS helper scripts use host `jq`, Python 3, `tar`,
`sudo`, OpenSSH, and standard shell tooling.

### Host build and deployment tools

These tools are required by the repository but are not
pinned by the source tree:

- **Bazel** (via [Bazelisk](https://github.com/bazelbuild/bazelisk);
  see `.bazelversion`) — the build system. It downloads and
  pins the Go and Node.js toolchains itself (see
  `MODULE.bazel`); you don't need either installed separately
  just to build.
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
- A normal `bazel build //:package` needs no CUDA toolchain; the CUDA
  redistributables used by the v2 build are fetched from their pins.

### Helper scripts (`scripts/`)

- `scripts/bucket-cidr-policy.sh` — scope HTTPS-only read
  access to the S3 bucket to an operator CIDR (the IP-scoped
  bucket policy that gates the published artifacts).

The old `check-env.sh` helper is gone. The v2 binary carries the
same self-check as a flag: build it with `bazel build
//core/v2:strimserver` and run `./strimserver --check-env` to
validate the required environment and exit. `--print-env-example`
emits the generated example file, and `--version` prints the
version and commit.

### Bazel S3 fetch rules (`STRIMSERVER_S3_BUCKET` / `STRIMSERVER_S3_REGION`)

`MODULE.bazel` fetches the offline fallback clip through
`tools/bazel/s3_download.bzl` (`@offline_segment_dist`, via `s3_http_file`).
When **both** `STRIMSERVER_S3_BUCKET` and `STRIMSERVER_S3_REGION` are set,
the S3 URL is used as the primary download source; when either is unset, the
rule falls back to `mirror_urls`:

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

Explicit `STRIMSERVER_S3_*` values configure both upload and fetch; an
unconfigured machine uses the mirrors.

## Build instructions

Clone the repository:

```bash
git clone https://github.com/ChronicCmposer/strimserver.git
cd strimserver
```

Create the runtime configuration file and fill in the
bitrate and media settings:

```bash
cp -n core/strimserver.env.example core/strimserver.env
$EDITOR core/strimserver.env
```

Bootstrap the pinned workspace status binary once after checkout (and after any
`third_party/workspace-tools` pin bump); `.bazelrc` points every Bazel build at
`./bazel-bin/third_party/workspace-tools/workspace_status`:

```bash
bazel build --workspace_status_command=/bin/true //third_party/workspace-tools:workspace_status
```

Leave `TWITCH_STREAM_KEY` **empty** for any bundle you intend
to redistribute (via `bazel build //:package` / `bazel run --config=release
//:release`): the key is a secret injected at deploy time by
`setup_strimserver` / `deploy.sh`, not baked into the bundle, and those
targets refuse to build if it is non-empty. A private, single-tenant S3
build (`bazel run //:publish_strimserver`) may bake your own key instead.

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
bazel run //core:write_env_example  # rewrites core/strimserver.env.example
bazel run //tools/streamdeck-plugin/src/client:write_ts_types  # rewrites types.generated.ts
bazel test //core:generate_test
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

No daemon or SSH tunnel is needed for any build: the `iperf3`
bandwidth-test image is assembled by rules_oci from the digest-pinned alpine
base plus the pinned `@iperf3_apk` layer. The main `bazel build //:package`
path — including the `strimserver` image, which is assembled by rules_oci from
the pinned binary and offline clip — needs no daemon and no `sudo`.

Shell deploy tests are hermetic Go tests: they run the production shell deploy
scripts through `//tools/deploytest` with a temporary sysroot and the pinned
test-only static userland (`//third_party/shell-userland:bin`) instead of host
tooling. Neither the shared test support nor the userland is included in a
deployment bundle. Run `bazel test //deploy/aws:all //deploy/aws/lib:all`; the
static audit `//tools/deploytest:deploy_audit_test` rejects absolute host
executable paths and unreviewed host-tool assumptions in deploy scripts. The
manual GPU acceptance gate is the standard-library-only Rust tool
`//deploy/aws:gpu_acceptance_test` (`deploy/aws/gpu_acceptance_test.rs`), run
with `bazel run //deploy/aws:gpu_acceptance_test` on GPU hardware; its hermetic
unit coverage is `bazel test //deploy/aws:gpu_acceptance_unit_test`. Both
targets are tagged `manual`, excluded from wildcards, and not included in
deployment bundles.

## Packaging and publishing

```bash
# A) Build all four redistributable deployment tars + SHA-256s locally.
bazel build //:package_all
# amd64 alone: bazel build //:package   | arm64 alone: bazel build //:package_arm64
# CLI amd64: bazel build //:package_cli | CLI arm64: bazel build //:package_cli_arm64

# B) Build, then attach the deployment tars + checksums to an existing
#    GitHub release. Requires the GitHub CLI (`gh auth login`) and a pushed
#    annotated tag.
bazel run --config=release //:release

# C) Build and upload the single-tenant deployment tars + checksums to S3.
export S3_BUCKET="s3://your-bucket-name"
bazel run //:publish_strimserver
```

The Stream Deck plugin ships as its own distributable, published **alongside**
the deployment tars — never inside them:

- `bazel run --config=release //:release` attaches the four deployment tars
  (`strimserver-deployment-rust-{amd64,arm64}.tar` and
  `strimserver-deployment-cli-{amd64,arm64}.tar`), their `.sha256` files, and
  the Stream Deck plugin bundles (`cc.cmposer.strimserver.sdPlugin.zip`
  + `.tar.gz`) to the GitHub release.
- `bazel run //:publish_strimserver` uploads the same tars and the plugin
  bundles to `$S3_BUCKET/strimserver-streamdeck-plugin.{zip,tar.gz}` and the
  deployment keys.
- `bazel run //:publish_all` publishes the deployment tars, plugin bundles, and
  the `iperf3-deployment.tar` bundle to S3. Requires AWS credentials and
  `S3_BUCKET`.
- `bazel run //tools/streamdeck-plugin:publish_streamdeck` uploads only the
  plugin bundles.
- `bazel build //:package` builds the amd64 deployment tar (+ checksum); the
  plugin bundles are produced separately by
  `bazel build //tools/streamdeck-plugin:streamdeck_plugin_bundle` and
  `//tools/streamdeck-plugin:streamdeck_plugin_tar_gz`.
- `bazel build //:strimserver_deployment_tar_macos_arm64` builds
  `strimserver-deployment-macos-arm64.tar.gz` (+ `.sha256` from
  `//:strimserver_deployment_sha256_macos_arm64`). The archive has one
  top-level directory, `strimserver-deploy-macos-arm64/`, holding the
  ad-hoc-signed arm64 `strimserver-deploy` binary, the arm64
  `strimserver-output.plugin` bundle, and the
  `cc.cmposer.strimserver.sdPlugin` bundle. Modes are `0755` for the
  deploy binary, OBS binary, and directories, `0644` otherwise; owner
  is `0:0` and mtimes are pinned to `2000-01-01`. No certificates,
  keys, `.env`, or `streamer.json` files are included.

Every deployment path builds the same single v2 image, `strimserver:latest`,
from `//core/v2:strimserver_image_tar_file` (the `oci_load` raw tar, not the
docker-load wrapper). It is assembled natively by Bazel (`rules_oci`) on the
pinned `debian:trixie-slim` glibc base and packages the binary, the baked
offline clip, and the `libstdc++6`/`libgcc-s1` donor libraries.

`bazel build //:package` and `bazel run --config=release //:release` also
produce `.sha256` checksums for the tars they build (consumers verify them via
`DEPLOYMENT_SHA256`; see *AWS EC2 deployment target*) and require
`TWITCH_STREAM_KEY` to be empty and DDNS disabled (`ENABLE_DDNS="false"`,
`DDNS_DOMAIN=""`) in `core/strimserver.env`; `bazel run
//:publish_strimserver` does not, and bakes whatever key and DDNS settings are
present.

The v2 image contains no base OS tooling, no bundled NVIDIA driver (the driver
is injected at runtime via CDI), no `ffmpeg`, and no MediaMTX or controller
process, so the bundle stays small and EC2 setup stays fast.

A `strimserver-deployment-rust-{amd64,arm64}.tar` bundle contains:

- `strimserver-container.tar`
- `strimserver.service` — the generated systemd unit from
  `deploy/aws/strimserver.service.template`, running the `strimserver:latest`
  image with CDI and the env/passphrase mounts
- `deploy.sh`, `setup-gpu.sh`, `stackctl-setup.sh`
- `containerd-config.toml`, `containerd-nvme.conf`, `fish-deploy.sh`,
  `imdslib.sh`, `prompt_login.fish`, `strimserver.env`
- `lib/nvidia.sh` (driver floor/upgrade mechanics), `lib/deploy.sh` (pure
  deploy helpers sourced by `deploy.sh`)
- `strim-ddns-container.tar`, `strim-ddns.service`, and `strim-ddns.timer`
  (carried in every bundle; `deploy.sh` imports and enables them only when
  DDNS is enabled)

The standalone CLI deployment tar
(`strimserver-deployment-cli-{amd64,arm64}.tar`) contains only the single bare
`strimserver-cli` binary at the tar root, mode `0755`, statically linked
against musl for its architecture.

Other useful targets:

```bash
bazel build //core/v2:strimserver   # the v2 binary
bazel test //core/v2:all            # v2 unit and FFI tests
bazel run //core:write_env_example  # regenerate core/strimserver.env.example
bazel run //tools/streamdeck-plugin/src/client:write_ts_types  # regenerate wire types
bazel test //core:generate_test  # stale check
bazel run //tools/bandwidth-test:publish_iperf3  # build and publish the iperf3 bundle
bazel test //deploy/aws:all //deploy/aws/lib:all  # hermetic deploy tests
```

### Versioning and releases

Git tags (`vX.Y.Z`) are the source of truth for the release
version — there is no `VERSION` file. `bazel run --config=release //:release` reads the current tag via `git describe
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

Then `bazel run --config=release //:release` attaches the four deployment tars +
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
it once after checkout or a pin bump with `bazel build
--workspace_status_command=/bin/true //third_party/workspace-tools:workspace_status`.
Ordinary dev/test/package targets run unstamped on the default status path
(version `0.0.0`, 40-zero commit). `--config=release` runs the strict stamped
preflight (`--stamped --branch dev`): an annotated `vX.Y.Z` tag on `HEAD` on
`dev`.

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

Run it locally:

```bash
bazel run //tools/check-deps:check-deps              # console report (default)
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

Continuous integration workflows are not currently configured in
`.github/workflows/`; run the dependency check locally with `bazel test
//tools/check-deps:all` and `bazel test //tools/deps-pins:all`.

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
  closure, the bundle, the SRT passphrase, and `/mnt/nvme/tls` are lost on
  stop/terminate; a new host generates a new passphrase, re-fetches the
  server TLS material from SSM, and the encoder must be reconfigured.
- Network access:
  - inbound SSH from the operator machine;
  - inbound SRT ingest, default UDP port `9000`, from the
    OBS plugin on the operator Mac;
  - inbound controller HTTPS/WebSocket with mTLS, default TCP
    port `4000`, from the operator machine (used by `/control`,
    `/status`, `/telemetry`, `/ingest/credentials`, and the
    Stream Deck `/subscribe` stream);
  - inbound UDP latency probe, default UDP port `9001`, from
    the operator machine only;
  - outbound access to wherever the bundle is hosted (a
    GitHub release over HTTPS, or S3) for artifact
    retrieval;
  - outbound RTMP to the configured Twitch ingest server.
- IAM permissions to read the deployment bundle from S3
  **only when** it is delivered via an `s3://` source; an
  HTTPS release asset or a locally uploaded file needs no
  instance IAM for retrieval. The machine used for
  `bazel run //:publish_strimserver` needs S3 write permission;
  `bazel build //:package` / `bazel run --config=release //:release` do not.
  The instance role also reads SSM SecureStrings
  `/strimserver/twitch-stream-key` and `/strimserver/tls/{server-cert,server-key,ca-cert}`
  (scoped to those parameters only) and writes them into `/mnt/nvme/` with
  private permissions before server start; no TLS keys are shipped in a bundle.
  The three TLS parameters are published by the operator with
  `strimserver-deploy pki publish-server` (see *Operator PKI and SSM
  publishing*).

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
Point it at the asset for the instance's architecture:
`strimserver-deployment-rust-amd64.tar` for amd64 or
`strimserver-deployment-rust-arm64.tar` for arm64. The on-box filename is
derived from the selected source's basename; `DEPLOYMENT` is an explicit
override of that on-box name. Set `DEPLOYMENT_SHA256` to verify the download
against the checksum produced by `bazel build //:package` /
`bazel run --config=release //:release`.
Your Twitch stream key is supplied here via `TWITCH_STREAM_KEY`
(or `TWITCH_STREAM_KEY_FILE`) and transferred to the
instance as a `0600` file at deploy time — it is never baked
into the bundle. The Dynamic DNS settings are propagated the
same way: set `ENABLE_DDNS` / `DDNS_HOST` / `DDNS_DOMAIN` in
`.env` and `setup_strimserver` transfers them as a `0600` file;
`deploy.sh` writes them into the on-box `strimserver.env` before
it runs. The redistributable bundle ships DDNS disabled, so
these operator settings are what enable it.

Once deployed, the box is exposed for SSH, the OBS plugin, and
the Stream Deck plugin as `strim.example.com`, kept current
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
terminated. A new host generates a new passphrase and re-fetches the
server TLS material from SSM, so the OBS plugin fetches fresh
credentials over mTLS on its next start. The auto path never migrates: a mounted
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

When setup completes, it prints on stderr a notice that the OBS
plugin fetches SRT credentials over mTLS. The generated passphrase
is never printed; it stays on the host in `/mnt/nvme/srt-passphrase`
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
and bind-mounts `strimserver.env`, the read-only SRT passphrase, and the
read-only `/mnt/nvme/tls` directory at `/run/secrets/tls` (the
`CONTROLLER_TLS_*_FILE` defaults). It has no
`CAP_SYS_ADMIN`, no containerd socket, no `/tmp`, and no `/dev` mount; the
single process owns the media pipeline and control plane.

**Upgrade note:** v2 uses one `strimserver:latest` image. A fresh bundle
imports `strimserver-container.tar` and installs the v2 unit. The v2 deploy
does not prune unrelated images. See the rollback procedure in
`deploy/aws/README.md`.

## Client PKI, OBS plugin, and macOS installer

The macOS operator clients are the OBS plugin, the Stream Deck plugin,
the OpenCode plugin, and the standalone CLI. They share two locations:

- `$XDG_CONFIG_HOME/strimserver/streamer.json` (fallback
  `~/.config/strimserver/streamer.json`) for non-secret settings;
- `$XDG_CONFIG_HOME/strimserver/pki/` (fallback
  `~/.config/strimserver/pki/`) for `client.crt`, `client.key`, and
  `ca.crt`.

`STRIMSERVER_PKI_DIR` overrides the client PKI directory for every
client. The controller URL is `https://<server.host>:<controller_port>`;
`server.host` is required in `streamer.json` (no default), the CLI
requires `strimserverBaseUrl` in `config.json`, and the OpenCode plugin
requires `controllerUrl`. There is no default controller URL, and
plaintext URLs are rejected by every client.

### Operator PKI and SSM publishing

`tools/strimserver-deploy` is the single operator binary. Its operator
PKI directory defaults to `$XDG_CONFIG_HOME/strimserver/operator-pki`,
falling back to `~/.config/strimserver/operator-pki`; `--pki-dir PATH`
overrides it on every `pki` subcommand. Directories are `0700` and
certificate/key files are `0600`.

```bash
strimserver-deploy pki init --hostname strim.cmposer.cc
strimserver-deploy pki issue-client streamer-mac --out ./client-pki
strimserver-deploy pki publish-server --profile strimserver --region us-east-2
```

- `pki init` creates the operator CA (`ca.crt`, `ca.key`) and the server
  certificate and key (`server.crt`, `server.key`). The hostname defaults
  to `strim.cmposer.cc`, validity defaults to 3650 days for the CA and
  825 days for the server certificate, and an existing CA is never
  overwritten.
- `pki issue-client NAME --out DIR` writes `client.crt`, `client.key`,
  and `ca.crt` into `DIR` with a `0700` directory and `0600` files, using
  `NAME` as the certificate CN. The server allowlist
  `INGEST_CREDENTIAL_CLIENT_CNS` defaults to `streamer-mac`: an empty
  list denies every client, and a valid certificate with an unlisted CN
  receives HTTP `403` from `/ingest/credentials`.
- `pki publish-server` writes `/strimserver/tls/server-cert`,
  `/strimserver/tls/server-key`, and `/strimserver/tls/ca-cert` as SSM
  `SecureString` parameters. The profile defaults to `strimserver`; the
  region comes from `--region`, `AWS_REGION`, or `AWS_DEFAULT_REGION`;
  the credentials file comes from `AWS_SHARED_CREDENTIALS_FILE` or
  `~/.aws/credentials`. Existing parameters are never replaced without
  `--overwrite`, and no key or certificate contents are printed.

### macOS deployment tar and install

```bash
bazel build //:strimserver_deployment_tar_macos_arm64 --jobs=1
tar -xzf bazel-bin/strimserver-deployment-macos-arm64.tar.gz
./strimserver-deploy-macos-arm64/strimserver-deploy install --pki-dir ./client-pki --host controller.example.test
```

`install` runs on arm64 macOS only and fails on any other host with
`install is only supported on macOS`. It:

- verifies form, architecture, and the ad-hoc signature of the OBS
  bundle beside the deploy binary, and rejects a wrong-architecture or
  incompatible bundle before writing anything;
- validates the client PKI (`client.crt` matches `client.key`, chains to
  `ca.crt`, and carries the clientAuth EKU). `--pki-dir DIR` supplies
  `client.crt`, `client.key`, and `ca.crt` from `DIR`; without it the
  installed `~/.config/strimserver/pki` is reused. Installed PKI is
  written `0600` inside a `0700` directory;
- creates or updates `~/.config/strimserver/streamer.json` (`0600`),
  adding only missing keys with their defaults and preserving existing
  values. `server.host` is required with no default: an existing
  non-empty `server.host` is preserved; otherwise `--host HOST` supplies
  it, or on a first install (no `streamer.json`) a valid
  `STRIMSERVER_HOST` from a legacy `local-encoder.env` or
  `.strimserver-local-encoder.env` becomes `server.host`. If none is
  available, `install` fails before writing any files;
- installs `strimserver-output.plugin` under
  `~/Library/Application Support/obs-studio/plugins/` and
  `cc.cmposer.strimserver.sdPlugin` under
  `~/Library/Application Support/com.elgato.StreamDeck/Plugins/`, and
  removes the old `com.chroniccmposer.strimserver.sdPlugin` bundle;
- rewrites Stream Deck profiles (`ProfilesV3`, `ProfilesV2`, `Profiles`)
  from the old plugin and action IDs to `cc.cmposer.strimserver` and
  `cc.cmposer.strimserver.egress`, writing a `0600` `<file>.bak` copy
  beside each changed file and warning about files it cannot parse;
- retires the legacy `com.chroniccmposer.strimserver.streamdeck.plist`
  LaunchAgent, the `launch-streamdeck.zsh` wrapper, both legacy env
  files, and the empty `~/.config/local-encoder` directory. OBS profile
  and scene files are never modified;
- strips the `com.apple.quarantine` attribute from both installed
  bundles;
- offers an interactive restart: OBS is quit and relaunched, Stream Deck
  is stopped (including orphaned `com.elgato.StreamDeck/Plugins/`
  processes) and relaunched. Non-interactive runs and declined prompts
  print the exact manual commands instead.

### OBS plugin

The plugin is `tools/obs-plugin/strimserver-output.plugin`: bundle ID
`cc.cmposer.strimserver.output`, installed binary
`Contents/MacOS/strimserver-output` (arm64), output ID
`strimserver_output`, display name `Strimserver Output`. After OBS loads
the plugin it creates the configured output and starts it; unloading the
plugin stops and releases it. OBS built-in streaming is not used.

The plugin reads `streamer.json` and the client PKI (`client.crt`,
`client.key`, `ca.crt`). Defaults:

| key | default |
|---|---|
| `schema_version` | `1` |
| `server.host` | required (no default) |
| `server.controller_port`, `server.request_timeout_ms` | `4000`, `5000` |
| `video.codec`, `profile`, `pixel_format` | `hevc`, `main10`, `p010le` |
| `video.width`, `height`, `fps`, `bitrate_kbps` | `3840`, `2160`, `60`, `40000` |
| `video.constant_bit_rate`, `gop_size`, `bframes`, `realtime` | `true`, `120`, `0`, `true` |
| `video.colorspace`, `color_primaries`, `color_trc`, `color_range` | `bt709`, `bt709`, `bt709`, `tv` |
| `audio.codec`, `sample_rate`, `channels`, `bitrate_kbps` | `aac-lc`, `48000`, `2`, `320` |
| `mux.program_number`, `transport_stream_id`, `pmt_pid`, `video_pid`, `audio_pid` | `1`, `1`, `4096`, `256`, `257` |
| `sei.uuid`, `sei.flags` | `73747269-6d73-6572-7665-720000000001`, `0` |
| `probe.port`, `probe.count`, `probe.timeout_ms` | `9001`, `5`, `500` |
| `srt.input_bw_bytes_per_sec`, `max_bw_bytes_per_sec`, `overhead_bw_percent`, `timeout_ms`, `tlpktdrop` | `5040000`, `0`, `25`, `320`, `true` |
| `egress_interface` | `auto` |
| `reconnect.initial_backoff_ms`, `max_backoff_ms`, `multiplier`, `max_retries` | `500`, `8000`, `2`, unset |

Values are validated on load; an invalid `streamer.json` fails the
plugin load with a clear error. Behavior:

- Captured OBS video is encoded as HEVC Main10 at the configured size,
  fps, and constant bitrate with VideoToolbox, and audio as 48 kHz
  stereo AAC-LC anchored to video with AudioToolbox.
- Each video frame carries one 50-byte SEI `user_data_unregistered`
  payload with the session ID, frame ID, OBS timeline, and Unix time
  that appears in the telemetry `obs_*` fields (see *Telemetry fields*).
- MPEG-TS is muxed in-process and published over SRT with stream ID
  `publish:ingress0` to the server's ingest port from the credential
  descriptor.
- Before publishing, the plugin sends `probe.count` UDP probes to
  `probe.port` and posts the RTT summary to `POST /ingest/credentials`
  over mTLS. SRT publishing starts only after a successful credential
  response; the passphrase stays in memory and is never written to
  `streamer.json` or logs.
- `egress_interface` `auto` prefers wired Ethernet over Wi-Fi and skips
  loopback and helper interfaces; an explicit interface that is missing
  or has no address is an error. Probe, credential, and SRT sockets bind
  to the selected interface and rebind when its address changes.
- Probe and credential failures retry indefinitely with backoff from
  500 ms to 8 s, report through the OBS output last-error text, and
  reconnects force a fresh IDR keyframe.

Build and test the plugin from Linux:

```bash
bazel build --config=macos_arm64 //tools/obs-plugin:strimserver_output_plugin --jobs=1
bazel test //tools/obs-plugin:all --jobs=1
```

## Stream Deck control

`tools/streamdeck-plugin/` is a TypeScript Stream Deck
plugin (`@elgato/streamdeck` v2, Node >= 24, built with
Rollup) that adds a **Toggle Egress** action. The action
subscribes to the controller's WebSocket status stream and
sends start/stop control commands, reflecting live stage
state on the button. The plugin bundles as
`cc.cmposer.strimserver.sdPlugin` with action UUID
`cc.cmposer.strimserver.egress`, the same bundle layout the
macOS installer places under the Stream Deck plugins
directory.

The plugin reads its non-secret controller settings from the
shared `streamer.json` in the strimserver config directory
(`$XDG_CONFIG_HOME/strimserver/streamer.json`, falling back
to `~/.config/strimserver/streamer.json`): `server.host`
(required) and `server.controller_port`
(default `4000`, matching `CONTROLLER_HTTP_PORT`). Client
credentials come from `client.crt`, `client.key`, and
`ca.crt` in the sibling `pki/` directory, or in
`STRIMSERVER_PKI_DIR` when that override is set. Every
control, status, and WebSocket subscription request uses
HTTPS/WSS with those client certificates and CA verification;
plaintext URLs are rejected, and there is no environment
variable URL override. The plugin's wire types in
`src/client/types.generated.ts` are produced by `make
generate` from the v2 configuration definitions.

When a timer is running, the button shows a warning state
with an `m:ss` countdown once 20 minutes or less remain and
raises one alert per warning window. The plugin only displays
the countdown and never stops egress itself; the controller is
the sole enforcement path. Against an older controller that
sends no `timer` object, the button renders as if the timer
were idle.

## Standalone CLI

The standalone `strimserver-cli` reaches the controller over HTTPS
with mutual TLS. Its settings live in
`$XDG_CONFIG_HOME/strimserver/config.json`, falling back to
`~/.config/strimserver/config.json`:

- `opencodeApiToken` (required): bearer token for the inference API.
- `strimserverBaseUrl` (required): controller base URL. Plaintext `http`
  URLs are rejected.
- `strimserverAuthToken` (optional): bearer token sent to the
  controller alongside the client certificate.

Client credentials come from `client.crt`, `client.key`, and `ca.crt`
in `$XDG_CONFIG_HOME/strimserver/pki`, falling back to
`~/.config/strimserver/pki`, or in `STRIMSERVER_PKI_DIR` when that
override is set. The CLI validates all three files before the first
request and names the missing or non-PEM file in the error. Every
controller request presents the client certificate and verifies the
controller against `ca.crt`; handshake and certificate failures are
reported as transport errors, never retried as plaintext.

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
   and `bazel test //core:generate_test`, running
   `bazel test //deploy/aws:all //deploy/aws/lib:all` for the hermetic
   deploy tests, validating the SRT test image, or testing EC2
   deployment changes against a disposable instance.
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
