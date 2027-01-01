# third_party

This directory holds every dependency that is vendored or pinned in the
repository. Each entry follows the same layout:

- `pin.json` — upstream version, source URL, and SHA-256 (where applicable);
- a repository-rule `.bzl` or archive overlay;
- a `BUILD.bazel` exposing the Bazel labels used by the build.

`MODULE.bazel` wires the repository rules; `third_party/BUILD.bazel` exposes
the common labels. `tools/check-deps` inventories these pins and
`tools/deps-pins` verifies their integrity.

## Native media and GPU libraries

| Package | Purpose |
| --- | --- |
| `third_party/libav` | Pinned FFmpeg `libav*` family linked statically by `//core/v2:strimserver` |
| `third_party/libsrt` | Vendored SRT library for encrypted ingest |
| `third_party/libfdk_aac` | Vendored AAC encoder for `libav` |
| `third_party/nv-codec-headers` | FFmpeg NVENC/NVDEC headers |
| `third_party/cuda` | CUDA redistributable headers and libraries pinned from the CUDA redistrib manifest |

## Runtime and network libraries

| Package | Purpose |
| --- | --- |
| `third_party/curl` | Hand-configured static curl build (`BUILD.curl`) |
| `third_party/mbedtls` | TLS library for curl and `strim-ddns` |
| `third_party/cares` | Asynchronous DNS resolver for curl |
| `third_party/yyjson` | JSON parser used by native helpers |
| `third_party/libobs` | Pinned OBS Studio 33.1.0 libobs headers for the macOS OBS output plugin |
| `third_party/puredarwin` | Pinned PureDarwin arm64 SDK inputs for the macOS cross-build |
| `third_party/ca-certificates` | Pinned CA bundle for the runtime image |
| `third_party/debian` | Pinned Debian donor packages for glibc and Stream Deck Node runtime |

## Rust crates

Rust crate pins live in `third_party/rust/pins.json` with version, URL,
SHA-256, strip prefix, and optional build/overlay overrides. The fetcher and
`rust_crate` rule generate the per-crate repositories under `third_party/`.

## Build and tooling dependencies

| Package | Purpose |
| --- | --- |
| `third_party/workspace-tools` | Static-musl release helpers (`workspace_status`, `publish`, and `bump_version`) |
| `third_party/esbuild` | Build-time bundler for the Stream Deck and OpenCode plugin tooling |
| `third_party/opencode-plugin-sdk` | Pinned `@opencode/plugin` SDK for the project-local release plugin |
| `third_party/linters` | Lint configuration and tooling assets |

## Verification

Run the dependency tests with the workspace-visible test runner arguments:

```bash
bazel test //tools/deps-pins:all //tools/check-deps:all \
  --strategy=TestRunner=local \
  --test_env=BUILD_WORKSPACE_DIRECTORY="$PWD"
```
