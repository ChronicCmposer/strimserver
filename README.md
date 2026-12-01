# strimserver

`strimserver` is a GPU-accelerated live-stream relay and
transcoding appliance for running a cloud-side streaming
endpoint. It accepts an encrypted SRT contribution feed,
routes it through MediaMTX, normalizes video/audio timing
and format with FFmpeg, records the normalized stream, and
publishes a Twitch-compatible RTMP egress stream.

A small Go **controller** (`strimserver-controller`)
orchestrates the whole pipeline. Rather than baking
everything into one container, the controller drives the
containerd API directly to create, start, stop, and
supervise the individual pipeline stages, reconciling their
actual state toward a desired state and exposing an
HTTP/WebSocket API for status and control.

The project is designed around a local encoder plus an AWS
GPU instance. A local OBS/FFmpeg workflow sends MPEG-TS over
SRT to the EC2 host; the EC2 host uses NVIDIA
CUDA/NVENC/NVDEC to normalize the input into low-latency
HEVC Main10, scale it to an egress resolution, encode
H.264/AAC, and forward the result to Twitch. Deployment
scripts package the container images, configuration,
transcode scripts, systemd service, and offline fallback
media into a deployment bundle that can be attached to a
GitHub release, uploaded to S3, or used directly as a local
file.

## Architecture

> **strimserver depends directly on
> [containerd](https://github.com/containerd/containerd).**
> There is no Docker, Kubernetes, or higher-level orchestrator
> in the loop. The controller links the `containerd/v2` client
> library and drives the containerd API directly to create,
> snapshot, start, stop, and supervise stage containers.
> containerd is a hard requirement on the EC2 runtime host,
> which the controller drives directly. Every OCI image is
> assembled by Bazel (`rules_oci`) from pinned inputs.

The runtime is split across three independent OCI images,
all managed by the controller:

| Image | Source target | Role |
| --- | --- | --- |
| `strimserver-controller-go:latest` | `core/controller/BUILD.bazel` (rules_oci from `debian:trixie` snapshot apt packages via the `@trixie` apt extension in `MODULE.bazel`) | Go control plane: drives containerd, reconciles stages, serves the HTTP/WebSocket API |
| `mediamtx:latest` | `core/BUILD.bazel` (rules_oci from `@mediamtx_dist` + the static musl `/entrypoint` binary) | MediaMTX media server: SRT ingest, RTSP routing, Unix MPEG-TS source, recording |
| `ffmpeg:latest` | `core/BUILD.bazel` (rules_oci from the pinned `@ffmpeg_dist` S3 artifact, `s3_http_archive`) | FFmpeg + NVIDIA HW accel; the same image backs both ffmpeg stages |

Each bundle carries exactly one controller image — the Go default
`strimserver-controller-go:latest`, or `strimserver-controller-c:latest` in the
C bundles — alongside the `ffmpeg` and `mediamtx` images.

The controller supervises **three pipeline stages**, each a
container whose desired/actual state it reconciles:

- `mediamtx` — the MediaMTX server (the `ffmpeg` image is *not* used here).
- `normalize` — the `ffmpeg` image running `transcode.sh normalize`.
- `scale_and_egress` — the `ffmpeg` image running `transcode.sh scale_and_egress`.

The media-plane images are built `FROM scratch`. The ffmpeg
image ships busybox plus a minimal set of copied shared
libraries; the mediamtx image is fully static — the
mediamtx binary and a static musl C `/entrypoint` binary,
with no busybox, glibc (loader, libc set, or nsswitch.conf),
nice, envsubst, or CA certs. Debian and the CUDA toolchain
appear only in intermediate build stages. NVIDIA driver
libraries and the GPU are injected into the ffmpeg stages at
runtime via CDI (`nvidia.com/gpu`), not baked into the image.

### NVIDIA GPU access via CDI

The ffmpeg images deliberately ship **without** any NVIDIA
driver libraries. Instead, the GPU is attached at
container-creation time using the **Container Device
Interface (CDI)** — a runtime-agnostic specification
(originally modeled on CNI) that lets a device vendor
describe, in a JSON/YAML spec under `/etc/cdi` or
`/var/run/cdi`, exactly which device nodes, host driver
libraries/sonames, and environment edits a container needs
in order to use a device. The NVIDIA container toolkit
generates that spec from the host's installed driver, and
containerd applies it when the controller requests
`nvidia.com/gpu=0`. This keeps the image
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

### Controller API and behavior

The controller listens on `CONTROLLER_HTTP_PORT` (default
`4000`) and exposes:

- `POST /event` — path-readiness events
  (`ingress0`/`normalized` becoming `ready`/`not-ready`),
  posted by MediaMTX hooks through the `notify` binary.
- `POST /control` — start/stop commands for controllable
  components (currently `egress`), plus `timer` `arm`/`clear`
  commands and an optional `durationSec` on egress `start`
  (see *Egress stream timer* below).
- `GET /status` — current paths, per-stage desired/actual
  state, and the egress `timer` object as JSON.
- `GET /subscribe` — WebSocket stream of controller status,
  including the `timer` object, consumed by the Stream Deck
  plugin.
- `GET /healthz` — liveness probe.

Internally the controller serializes all state changes
through a single actions channel, learns actual stage state
from containerd `TaskStart`/`TaskExit` events, runs a
periodic reconcile ticker, re-issues stage operations that
exceed an in-flight timeout, and tears down running stages
gracefully on shutdown.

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
for egress to actually run, not counting), `running`
(counting down), or `expired` (the controller has committed a
stop; `remainingSec` is `0` and `targetSec` retains the
expired target). `remainingSec` counts down while egress
runs. Arming while egress is already running restarts the
countdown from now.

`STREAM_TARGET_DURATION` sets an optional default target. It
is a Go duration, rounded **up** to whole seconds and limited
to `1..604800s`; `0s` (or leaving it unset) disables the
default, while a negative value or one over 7 days is a
startup error. With a positive value the controller starts
`armed`, and after a manual stop or expiry the next egress
start re-arms the default. `timer.clear` suppresses that
re-arm for the current run until an explicit `arm`, an
explicit egress `start`, or a manual egress stop. The value is
read at controller start only, so editing `strimserver.env`
mid-stream has no effect — use the API.

Expiry is checked once per reconcile tick (5 s by default), so
egress is stopped within one reconcile interval plus the
stage stop duration. Twitch may take additional time to show
the channel offline.

Defense in depth: when egress starts with a known target, the
controller writes the effective remaining seconds to
`/tmp/strimserver-egress-timeout`, and `transcode.sh` passes
that to ffmpeg as `-t`. The backstop has limits — it bounds
media duration, not wall-clock time, so a stalled input can
overrun; a mid-stream `arm` does not update an already-running
ffmpeg (the controller stops it instead); and it relies on the
host `/tmp` bind mount shared by the controller and ffmpeg
containers (a startup warning is logged if the path is not
writable). While the controller is alive, its timer is
authoritative.

Compatibility is additive: an older controller ignores the
extra `timer` field, and the current plugin treats a missing
`timer` as `idle`.

## Features and capabilities

- Encrypted SRT ingest on a configurable port, defaulting to
  `9000`.
- MediaMTX-based stream routing with separate `ingress0` and
  `normalized` paths.
- RTSP readback inside the media plane for FFmpeg
  processing, defaulting to port `8554`.
- Always-available fallback playback for `ingress0` using
  `strimserver-offline-2160p60.mp4` when the live source is
  not ready.
- Controller-managed, three-stage pipeline with
  desired/actual reconciliation:
  - `normalize`: reads `ingress0`, forces 60 fps constant
    frame-rate timing, uploads frames to CUDA, encodes HEVC
    Main10 with `hevc_nvenc`, resamples audio to 48 kHz
    stereo, and writes MPEG-TS to a Unix socket.
  - `scale_and_egress`: reads `normalized`, decodes HEVC on
    CUDA, scales to the configured output height, encodes
    H.264 with `h264_nvenc`, encodes AAC audio with
    `libfdk_aac`, and pushes RTMP/FLV to Twitch.
- HTTP/WebSocket control surface for live status and manual
  egress start/stop, including a `/healthz` endpoint and
  path-readiness eventing.
- Stream Deck plugin providing a "Toggle Egress" button
  backed by the controller's status stream.
- Optional bounded egress: a controller-owned timer stops the
  egress stage at a target duration set through `/control` or
  `STREAM_TARGET_DURATION`, with an in-container ffmpeg `-t`
  backstop and a Stream Deck countdown warning.
- Low-latency FFmpeg settings, including small probe/analyze
  windows, no B-frames, NVENC ultra-low-latency tuning,
  constant bitrate control, direct I/O flags, and short
  GOPs.
- Configurable normalized and egress video bitrate, maxrate,
  minrate, buffer size, audio bitrate, output height, Twitch
  ingest server, and Twitch stream key.
- Optional Twitch bandwidth-test mode via the
  `BANDWIDTH_TEST` environment variable.
- MPEG-TS recording of the normalized stream through
  MediaMTX, with 10-second recording parts, one-hour
  segments, 50 MB max part size, and no automatic deletion
  by default.
- Runtime configuration rendering by the static `/entrypoint`
  binary: it renders `/mediamtx.yaml` from
  `core/mediamtx.yaml.template` and `core/strimserver.env`,
  applies `MEDIAMTX_NICE` via `setpriority`, and execs
  mediamtx.
- containerd runtime: the controller container runs with
  host networking and `CAP_SYS_ADMIN`; the stage containers
  it creates run with host networking, `CAP_SYS_NICE`,
  elevated scheduling priority, GPU access via CDI (ffmpeg
  stages), and bind-mounted config, scripts, secrets, and
  video files.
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
  unit, importing the OCI images into containerd, generating the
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
- Experimental OpenSSH RPM, always bundled: built
  out-of-band by `tools/openssh/publish.sh` and fetched
  from the pinned `@openssh_dist` artifact.

## Build dependencies and versions

### Pinned or declared repository dependencies

| Component | Version / source | Where used |
| --- | --- | --- |
| NVIDIA CUDA redistributables | `13.5.0` (`cuda_nvcc`, `cuda_cudart`, `cuda_crt`, `libnvvm`; per-component sha256 pinned via the `redistrib_13.5.0.json` manifest) | Compile the FFmpeg artifact in `tools/ffmpeg-dist` (producer-only; not needed for a normal package build) |
| Prebuilt FFmpeg artifact | `ffmpeg-8.1-deb20261104-cuda13.5.0-sm75-1a748fe.tar.gz` (sha256 pinned in `MODULE.bazel` via `s3_http_archive(name = "ffmpeg_dist", ...)`) | The single `ffmpeg` binary the image ships; fetched once and assembled by rules_oci |
| [FFmpeg](https://github.com/FFmpeg/FFmpeg) | `8.1` at commit `1a748fe` (tip of `release/8.1`, 2026-08-28; pinned and baked into the prebuilt artifact) | Custom FFmpeg build with NVENC/NVDEC, CUDA filters, RTSP/SRT/RTMP-related muxing, and `libfdk_aac` |
| [nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers) | `n13.1.15.0` at commit `0a6fba9` (pinned in the artifact build) | NVIDIA codec integration for FFmpeg |
| FFmpeg CUDA `-gencode` | `arch=compute_75,code=sm_75` (Turing / T4 class) | Baked into the prebuilt artifact; see the EC2 note below |
| Runtime Debian snapshot | `20261104T000000Z` | The single Debian snapshot for both the prebuilt FFmpeg artifact (`DEBIAN_SNAPSHOT` in `tools/ffmpeg-dist/{build,publish}.sh`) and the scratch-image runtime debs (`@trixie` rules_distroless apt extension in `MODULE.bazel`); see FFmpeg reproducibility below |
| Go toolchain | `go 1.27.4` (rules_go `go_sdk` from `core/controller/go.mod`) | Controller build and test targets |
| [Bazel](https://bazel.build) | `9.3.3` (pinned in `.bazelversion`; launched via Bazelisk) | Build system for every target; downloads the pinned Go, Node.js, and other toolchains |
| [MediaMTX](https://github.com/bluenviron/mediamtx) | `v1.21.4`, Linux amd64 release tarball (`@mediamtx_dist` http_archive) | SRT ingest, RTSP routing, Unix MPEG-TS source, recording hooks, and process hooks |
| Vendored SRT | `1.5.7` (`@libsrt` `http_archive`, sha256 `017cd1e4…`) | Vendored for the ARM C controller's `third_party` layer (phase-3a gate); not yet linked by a `core/` target |
| Vendored FDK AAC | `3.0.0` (`@libfdk_aac` `http_archive`, sha256 `8538ea8f…`) | Vendored for the ARM C controller's `third_party` layer (phase-3a gate); not yet linked by a `core/` target |
| Vendored nv-codec-headers | `n13.1.15.0` (`@nv_codec_headers` `http_archive`, sha256 `2255bc74…`) | FFmpeg NVENC/NVDEC/ffnvcodec headers for the out-of-band FFmpeg build; not linked by a `core/` target |
| Vendored libav | `1a748fe` (`@libav` commit archive, sha256 `519e42c1…`) | FFmpeg `libav*` family (avutil/avcodec/avformat/avfilter/swresample/swscale) vendored for the ARM C controller's `third_party` layer (phase-3a gate); not linked by a `core/` target |
| `libfdk-aac` | `libfdk-aac2t64` (Debian trixie package from `@trixie`) | AAC encode support through FFmpeg (`libfdk-aac.so.2` in the ffmpeg image); distinct from the vendored `@libfdk_aac` build above |
| busybox / `gettext-base` (`envsubst`) | Debian trixie packages from `@trixie` | Shell + tools for the scratch ffmpeg runtime image |
| iperf3 | `3.19.1-r1` `.apk` (`@iperf3_apk` http_file) on alpine `3.23.3` (digest-pinned `@alpine_linux_amd64` oci.pull) | Optional bandwidth-test image |
| Node.js | `26.13.1` (from `tools/streamdeck-plugin/.nvmrc` via rules_nodejs `node_version_from_nvmrc`) | Stream Deck plugin build |
| [pnpm](https://pnpm.io) | `12.23.0` (from `tools/streamdeck-plugin/package.json` `packageManager`) | Stream Deck plugin dependency install and build |

> Note: the FFmpeg build currently compiles for `sm_75`
> (Turing, e.g. the T4 in `g4dn` instances). To run the
> ffmpeg stages on a different GPU family — for example the
> L4 (`sm_89`) in `g6` instances — adjust the `-gencode`
> target (`GENCODE`) in `tools/ffmpeg-dist` when rebuilding
> the artifact, or run on a matching instance type.

> **Architecture: host-native by default, dual-arch from any
> host.** The `strimserver` targets build for the architecture
> of whatever host runs Bazel — amd64 on an x86_64 host, arm64
> on an aarch64 host. Both the Go and C controller bundles are
> produced for **amd64 and arm64 from any host**, and
> cross-compiling needs no emulator: the Go controller
> cross-compiles, and the C controller uses the hermetic zig
> musl toolchains. `--config=amd64` / `--config=arm64` select
> the zig musl toolchain for C and set the target platform. On
> an arm64 host, for example, `--config=amd64` builds and tests
> the amd64 artifacts; *running* amd64 test binaries
> additionally requires `qemu-user` binfmt registered on the
> host (an OS-level setup, not a Bazel one).
>
> `//:package` is the amd64 primary bundle, `//:package_arm64`
> is the Go arm64 bundle, and `//:package_all` builds all four
> bundles (Go + C x amd64 + arm64). With no config, tests run
> natively on the host, and the Stream Deck plugin builds and
> tests natively (it is architecture-independent JavaScript).
> The default amd64 deployment target is the **AMD EPYC 7R13**
> processor used in current-generation AWS GPU instances.

### Host build and deployment tools

These tools are required by the repository but are not
pinned by the source tree:

- **Bazel** (via [Bazelisk](https://github.com/bazelbuild/bazelisk);
  see `.bazelversion`) — the build system. It downloads and
  pins the Go and Node.js toolchains itself (see
  `MODULE.bazel`); you don't need either installed separately
  just to build. `make` is kept as a thin facade over `bazel`
  for muscle memory — see `Makefile`.
- **containerd** — runs on the EC2 runtime host, which the
  controller drives directly. All bundled OCI images are
  assembled natively by Bazel (`rules_oci`) from pinned
  inputs.
- AWS CLI with credentials authorized to read and write the
  configured S3 bucket and launch/manage EC2 instances.
- `jq`, used by AWS helper scripts.
- Python 3, used by EC2 launch/setup helpers.
- `tar`, `sudo`, OpenSSH client, and standard POSIX shell
  tooling.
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

The old `check-env.sh` helper is gone (the controller image is
built by Bazel now), but the controller binary keeps the same
self-check as a flag: build it with `bazel build
//core/controller:strimserver-controller` and run
`./strimserver-controller -check-env` to validate the required
env vars and exit.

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

`core/strimserver.env.example` is generated from the
controller's environment spec. If you change that spec,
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

The pinned clip is bundled directly into the deployment tar as
`strimserver-offline-2160p60.mp4` (no local override flag); to ship a
new clip, regenerate and republish it via `tools/brb-screen/publish.sh`
and update the `s3_http_file` pin in `MODULE.bazel`.

No daemon or SSH tunnel is needed for any build: the
experimental OpenSSH RPM is a pinned, checksummed artifact
fetched through `@openssh_dist` (built out-of-band by
`tools/openssh/publish.sh`), and the `iperf3` bandwidth-test
image is assembled by rules_oci from the digest-pinned alpine
base plus the pinned `@iperf3_apk` layer. The main
`make package` / `bazel build //:package` path — including
the `ffmpeg` image, which is assembled by rules_oci from the
pinned `@ffmpeg_dist` artifact — needs no daemon and no
`sudo`.

## FFmpeg reproducibility and artifact pipeline

The `ffmpeg` image's binary is a pinned, checksummed prebuilt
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
Separately, the `qemu_x86_64` repo rule
(`tools/bazel/qemu_x86_64.bzl`) — the cross-strip tool the in-tree
genrule uses for the amd64 mediamtx binary — defaults to **qemu
11.0.4**, which is also a mapped/supported pin in
`tools/qemu/build-qemu.sh`. The `buildkit-direct-execve` patch series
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
the runtime image debs, through the `@trixie` rules_distroless apt
extension in `MODULE.bazel`. There is no split pin to reconcile: a
snapshot bump moves the artifact name, both `DEBIAN_SNAPSHOT`
defaults, the apt URI, and this README together.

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
`@trixie` apt URI in `MODULE.bazel`, and this README. A snapshot bump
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

Build the deployment bundle. The build produces **four** bundles — the Go
controller and the C controller, each for amd64 and arm64 — from a single Bazel
invocation (`bazel build //:package_all`), under fully-explicit names:
`strimserver-deployment-{go,c}-{amd64,arm64}.tar` (each with a `.sha256`).
The Go arm64 bundle is the same tar graph rebuilt under
`//tools/bazel:linux_arm64` via a platform transition; the C bundles rebuild
the tar graph with the C controller image via `//:c_controller_transition`.
There are three ways to produce and publish them, depending on how you want
consumers to fetch them (each shown as the `make` facade and the underlying
`bazel` command it runs):

```bash
# A) Build all four redistributable bundles + SHA-256s locally (no upload).
#    Output: bazel-bin/strimserver-deployment-go-amd64.tar(.sha256)  Go amd64
#            bazel-bin/strimserver-deployment-go-arm64.tar(.sha256)  Go arm64
#            bazel-bin/strimserver-deployment-c-amd64.tar(.sha256)   C amd64
#            bazel-bin/strimserver-deployment-c-arm64.tar(.sha256)   C arm64
make package-all
bazel build //:package_all
# Go amd64 alone: bazel build //:package   | Go arm64 alone: bazel build //:package_arm64

# B) Build, then attach all four bundles + checksums to an existing GitHub
#    release. Requires the GitHub CLI (`gh auth login`) and a pushed tag.
make release GIT_TAG=v1.0.0
bazel run //:release   # reads GIT_TAG from the environment

# C) Build and upload all four single-tenant bundles + checksums to S3 (the
#    default goal).
export S3_BUCKET="s3://your-bucket-name"
make publish-strimserver
bazel run //:publish_strimserver   # reads S3_BUCKET from the environment
```

The Stream Deck plugin ships as its own distributable,
published **alongside** the deployment tars — never inside them:

- `make release` / `bazel run //:release` attach all four deployment tars
  (`strimserver-deployment-{go,c}-{amd64,arm64}.tar`), all four
  `.sha256` files, and the Stream Deck plugin bundles
  (`com.chroniccmposer.strimserver.sdPlugin.zip` + `.tar.gz`) to the GitHub
  release.
- `make publish-strimserver` / `bazel run
  //:publish_strimserver` also upload the plugin bundles to
  `$S3_BUCKET/strimserver-streamdeck-plugin.zip` and
  `$S3_BUCKET/strimserver-streamdeck-plugin.tar.gz`, alongside the eight
  deployment keys (`strimserver-deployment-{go,c}-{amd64,arm64}.tar` and
  each `.sha256`).
- `make publish-all` / `bazel run //:publish_all` publishes
  **everything** to S3 in a single bazel run (one
  server/analysis pass): all four strimserver deployment tars
  (`strimserver-deployment-{go,c}-{amd64,arm64}.tar`), all four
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
  deployment tar (+ checksum; the Go amd64 bundle); the plugin bundles are a
  separate artifact produced by `bazel build
  //tools/streamdeck-plugin:streamdeck_plugin_bundle` and
  `//tools/streamdeck-plugin:streamdeck_plugin_tar_gz`.

All three deployment paths build the same controller-agnostic images per
architecture — `ffmpeg:latest` and `mediamtx:latest` — plus the bundle's own
controller image (`strimserver-controller-go:latest` for Go bundles,
`strimserver-controller-c:latest` for C bundles), all assembled natively by
Bazel (`rules_oci`) from pinned inputs — then package those images together
with the configuration, scripts, the generated systemd unit, and the offline
segment into the deployment tars.
`make package` and `make release` also produce `.sha256`
checksums for the tars they build (consumers verify them via
`DEPLOYMENT_SHA256`; see *AWS EC2 deployment target*) and
require `TWITCH_STREAM_KEY` to be empty and DDNS disabled
(`ENABLE_DDNS="false"`, `DDNS_DOMAIN=""`) in
`core/strimserver.env`; `make publish-strimserver` does not,
and bakes whatever key and DDNS settings are present. The experimental OpenSSH
RPM is always included: it is fetched from the pinned
`@openssh_dist` (amd64) / `@openssh_dist_arm64` (aarch64)
artifacts (built out-of-band by `tools/openssh/publish.sh`).

Thanks to the `FROM scratch` images (no base OS, no bundled
NVIDIA driver — the driver is injected at runtime via CDI)
and statically/minimally linked binaries, the bundle stays
small. This keeps download/transfer and EC2 setup fast and
makes the bundle cheap to rebuild and redeploy.

The deployment bundle contains:

- `controller-container.tar`, `ffmpeg-container.tar`, `mediamtx-container.tar`
- `strimserver-offline-2160p60.mp4`
- `deploy.sh`, `fish-deploy.sh`, `imdslib.sh`, `prompt_login.fish`
- `setup-gpu.sh`, `lib/nvidia.sh` (driver floor/upgrade mechanics),
  `lib/deploy.sh` (pure deploy helpers sourced by `deploy.sh`)
- `strimserver.service` — the per-bundle systemd unit generated from `deploy/aws/strimserver.service.template`, carrying the bundle's controller image and container name
- `strimserver.env`, `mediamtx.yaml.template`, `transcode.sh`, `notify` (the static `notify` binary, bind-mounted into the mediamtx container at `/mnt/nvme/bin/notify`)
- `openssh-experimental.rpm` (always included; from the pinned `@openssh_dist` artifact)

Other useful targets:

```bash
make controller        # bazel build //core/controller:strimserver-controller
make test-controller   # bazel test //core/controller:all (go test, lint, codegen staleness)
make generate          # bazel run //core/controller:generate -- regenerate strimserver.env.example + Stream Deck wire types
make check-generated   # bazel test //core/controller:generate_test -- fail if those files are stale in git
make publish-iperf3    # bazel run //tools/bandwidth-test:publish_iperf3 -- build and publish the iperf3 bandwidth-test bundle to S3
```

### Versioning and releases

Git tags (`vX.Y.Z`) are the source of truth for the release
version — there is no `VERSION` file. `make release` /
`bazel run //:release` reads the current tag via `git describe
--tags --exact-match`, so a release is always attached to an
existing, pushed tag.

Bump the latest tag and push it in one step:

```bash
make bump-version LEVEL=patch    # v1.0.3 -> v1.0.4
make bump-version LEVEL=minor    # v1.0.3 -> v1.1.0
make bump-version LEVEL=major    # v1.0.3 -> v2.0.0
```

(`bazel run //:bump_version -- patch` is the underlying command.)
The script validates `LEVEL` (`major|minor|patch`), finds the
highest existing `vX.Y.Z` tag, and refuses to run unless:

- the working tree is clean (`git status --porcelain` is empty);
- you are on the `dev` branch;
- local `dev` is synced with `origin/dev`;
- the tag being bumped from is on the `origin/dev` or
  `origin/release/*` line — so a release line can't be forked
  off an arbitrary branch.

The very first tag must be created manually — there is nothing
to bump from yet:

```bash
git tag v1.0.0 && git push origin v1.0.0
```

Then `make release GIT_TAG=v1.0.0` (or `bazel run //:release`)
attaches all four deployment bundles + checksums (and the Stream Deck
plugin bundles) to the GitHub release.

`make test-controller` runs natively on the host by default.
To build and test the amd64 artifacts on an arm64 host, pass
`--config=amd64`; *running* those amd64 test binaries also
requires `qemu-user`/`qemu-user-binfmt` registered on the host,
as described in *Host build and deployment tools*.

`bazel test //...` runs every test in the repo: controller unit tests,
lint, generated-file staleness, and the image smoke tests
(`//core/controller:image_smoke_test`, `//core:mediamtx_smoke_test`,
and `//core:ffmpeg_smoke_test` — the latter also asserts every
`DT_NEEDED` library is packaged in the image).

### Version provenance and mismatch troubleshooting

Build provenance comes from two environment variables, passed to
Bazel via `--action_env` (see the top of the `Makefile`):

- `GIT_TAG` — the git tag, normalized (`v1.2.3` -> `1.2.3`).
- `GIT_COMMIT` — the full 40-hex commit SHA.

Ordinary `make` targets supply them automatically; `make release`
and every `make publish-*` **require both** and fail if either is
empty. Untagged/dev builds report version `0.0.0` and commit
`unknown`.

The Go and C controllers stamp this provenance onto **all** HTTP
responses, including `404`/`405` and the WebSocket `101` upgrade:

```text
X-Strimserver-Version: X.Y.Z
X-Strimserver-Commit: <full 40-hex sha>
```

The headers are always present (dev builds included). Both
controllers also log `strimserver <version> (commit <short12>)` to
stderr at startup, on the normal run path and before `starting
control plane`.

The Stream Deck plugin logs its own version+commit at init. On each
WebSocket connect it probes the server (`GET /healthz`, falling back
to `GET /status`) and logs the server's version+commit at INFO. If
either side is a dev build (`0.0.0`/`unknown`) it logs INFO only; if
both are real and their `major.minor.patch` differ it logs a WARNING
(repeated on each reconnect); the same semver with a different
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
controller language — the Go controller is the default
(`strimserver-deployment-go-amd64.tar` for amd64,
`strimserver-deployment-go-arm64.tar` for arm64); the C
controller bundles use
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
unpacks it, and runs `deploy.sh`, which stages config/bin/video-file directories
under `/mnt/nvme`, applies the containerd config (restarting only on change) and
ensures containerd is running,
installs the generated systemd unit from the bundle
(`install -D -m 644 strimserver.service /etc/systemd/system/strimserver.service`,
then `systemctl daemon-reload` and `systemctl enable strimserver.service` —
the first start stays an operator action),
**imports the OCI images**
(`controller-container.tar`, `ffmpeg-container.tar`,
`mediamtx-container.tar`, plus `strim-ddns-container.tar` when DDNS is
enabled) into the `strimserver` containerd
namespace, generates the SRT passphrase, and creates the
logs and video-files directories.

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

The systemd unit is generated per bundle from
`deploy/aws/strimserver.service.template` and ships inside the deployment tar
as `strimserver.service`; every bundle carries exactly one unit matching its
controller — the Go bundles reference the image
`docker.io/library/strimserver-controller-go:latest` and the container
`strimserver-controller-go`, the C bundles reference
`docker.io/library/strimserver-controller-c:latest` and the container
`strimserver-controller-c`. `deploy.sh` installs the unit to
`/etc/systemd/system/strimserver.service`, runs `systemctl daemon-reload` and
`systemctl enable strimserver.service`, and defers the first start to the
operator. The unit runs the imported controller image through `ctr` in the
`strimserver` namespace, with host networking and `CAP_SYS_ADMIN`, and
bind-mounts the containerd socket, `/tmp`, the containerd root under
`/mnt/nvme`, the CDI directory, `/dev`, and `strimserver.env`. The controller
then creates and supervises the `mediamtx`, `normalize`, and
`scale_and_egress` stage containers, attaching the GPU to the ffmpeg stages
via CDI.

**Tag/upgrade note:** the Go controller image tag gained the `-go` suffix —
`strimserver-controller-go:latest` replaces the previous bare
`strimserver-controller` tag. Hosts deployed under the previous scheme imported
the old tag and must re-import the new one — deploying a fresh bundle
re-imports `controller-container.tar`, which carries the image under its new
`-go` tag and installs the matching generated unit.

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
generate` from the controller's Go definitions.

When a timer is running, the button shows a warning state
with an `m:ss` countdown once 20 minutes or less remain and
raises one alert per warning window. The plugin only displays
the countdown and never stops egress itself; the controller is
the sole enforcement path. Against an older controller that
sends no `timer` object, the button renders as if the timer
were idle.

## Possible future enhancements

- Wire up the automatic `normalized → scale_and_egress`
  route so egress can start without manual control, with the
  existing readiness prerequisite.
- Add first-class support for additional egress targets
  beyond Twitch, such as YouTube, Kick, custom RTMP
  endpoints, HLS, or SRT output.
- Add multi-destination simulcast with per-platform bitrate,
  resolution, and codec profiles.
- Record a separate VOD audio track alongside the live mix
  (e.g. a music-free or alternately-mixed AAC track) so
  archives/VODs can avoid muted segments and copyright
  strikes without affecting the live broadcast.
- Extend the controller's reconciliation with
  restart/backoff policies for repeated stage failures,
  building on the existing in-flight timeouts and `/healthz`
  probe.
- Add structured metrics and dashboards for ingest bitrate,
  dropped frames, encoder load, GPU utilization, RTMP
  reconnects, SRT latency, and recording status.
- Add alerting for missing ingest, failed Twitch egress,
  failed recordings, or full NVMe storage.
- Add automatic cleanup/retention policies for recorded
  segments, with configurable upload/archive to S3.
- Make the MediaMTX recording path configurable from
  `strimserver.env`.
- Add a local `docker compose` or containerd development
  profile for non-AWS smoke tests.
- Add integration tests that emulate SRT ingest and verify
  normalized stream creation, recording, and RTMP egress
  behavior.
- Add explicit version pinning for host tooling and
  distro-installed runtime packages.
- Parameterize the FFmpeg CUDA `-gencode` target to support
  additional NVIDIA architectures (e.g. `sm_89` for `g6`).
- Extend the parameterized build platform beyond
  amd64/arm64 (the two supported today) to further CPU/GPU
  combinations, along with the library copy paths, the
  `-gencode` target, and the upstream binary download URLs
  (MediaMTX, etc.).
- Add safer secret handling for Twitch stream keys and SRT
  passphrases through AWS Secrets Manager or SSM Parameter
  Store.
- Add a documented path for updating MediaMTX, FFmpeg, CUDA,
  nv-codec-headers, and Go versions together.
- Extend the existing CloudFormation infrastructure
  (`deploy/aws/strimserver-infra.yaml`, which already
  provisions the security group, IAM instance profile, and
  optional VPC/subnet) toward a fuller end-to-end provision —
  or provide equivalent Terraform/CDK — covering S3, the
  instance lifecycle, and on-box configuration.
- Provide a packaged deployment for orchestrated
  environments — e.g. a Helm chart running the stages as
  Kubernetes pods with the NVIDIA device plugin / CDI.

## Contributing

Contributions are accepted through pull requests on GitHub:
https://github.com/ChronicCmposer/strimserver

Recommended workflow:

1. Fork the repository on GitHub.
2. Create a feature branch from the default branch:

   ```bash git checkout -b feature/your-change ```

3. Make the change with focused commits.
4. Test the affected path. Examples include building the
   controller/ffmpeg/mediamtx images, running `make
   test-controller` and `make check-generated`, running
   shell scripts with a safe test configuration, validating
   the SRT test image, or testing EC2 deployment changes
   against a disposable instance.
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

- [MediaMTX](https://github.com/bluenviron/mediamtx) — the
  media server used for SRT ingest, RTSP routing, the Unix
  MPEG-TS source, and recording.
- [FFmpeg](https://github.com/FFmpeg/FFmpeg) — the normalize
  and scale/egress stages run a pinned prebuilt FFmpeg 8.1
  artifact (see *FFmpeg reproducibility and artifact
  pipeline*).
- [nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers)
  — NVIDIA codec headers enabling NVENC/NVDEC/CUVID in the
  FFmpeg build.
- [containerd](https://github.com/containerd/containerd) —
  the container runtime the controller drives directly via
  the `containerd/v2` client.
- [Container Device Interface
  (CDI)](https://github.com/cncf-tags/container-device-interface)
  — the specification used to inject the NVIDIA GPU and
  driver libraries into the ffmpeg stages at runtime.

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
