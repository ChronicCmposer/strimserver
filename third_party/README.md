# third_party: Vendored C infrastructure (Phase 3a)

The ARM64 assembly controller (`core/controller/alternate/asm/`, built by a parallel
task) drives this vendored C layer for protocol work. There are two exceptions
to the **arm64-only** rule below: the header-only `nv-codec-headers` and the
prebuilt, proprietary, dual-arch `cuda` redistributables (both have no
`target_compatible_with` on CPU, at most a Linux-OS guard). Every other C
target carries `target_compatible_with = ["@platforms//cpu:aarch64"]`: the
controller rewrite is ARM-only. The default amd64 platform (repo `.bazelrc`)
skips them as incompatible — the existing amd64 Go controller never links the C
layer and its production build stays green.

| Package | Target | What it is |
|---------|--------|------------|
| `//third_party/protobuf-c:runtime` | `cc_library` | Pure-C protobuf-c v1.5.2 runtime (`protobuf-c.c`), no protoc, no libprotobuf |
| `//third_party/protobuf-c:protoc_gen_c` | `cc_binary` | The protoc plugin that generates `.pb-c` codecs (codegen tooling) |
| `//third_party/containerd-api:codecs` | `cc_library` | Generated containerd API codecs (23 proto files -> 46 committed `.pb-c` files) |
| `//third_party/containerd-api:codecs_roundtrip_test` | `cc_test` | protobuf-c encode->decode->compare round trip |
| `//third_party/libwebsockets:libwebsockets_static` | `filegroup` | Static server-only libwebsockets.a (H1 + WS roles) |
| `//third_party/libwebsockets:lws_smoke_test` | `cc_test` | Starts the LWS server, hits `/healthz`, echoes a WebSocket |
| `//third_party/libsrt:libsrt` | `filegroup` | Static Haivision SRT library (mbedTLS crypto backend) |
| `//third_party/libsrt:srt_smoke_test` | `cc_test` | SRT startup/version + encrypted loopback smoke test |
| `//third_party/libfdk_aac:libfdk_aac` | `filegroup` | Static Fraunhofer FDK AAC library (classic `cpp/` only) |
| `//third_party/libfdk_aac:fdk_aac_smoke_test` | `cc_test` | FDK AAC encoder/decoder roundtrip smoke test |
| `//third_party/libav:libav` | `filegroup` | Static FFmpeg libav* family at commit 1a748fe (six libraries, pure C; per-arch configure trees) |
| `//third_party/libav:libav_smoke_test` | `cc_test` | libav version/registry, AAC ADTS parse, and avfilter/swresample/swscale link smoke test |
| `//third_party/nv-codec-headers:nv_codec_headers` | `filegroup` | FFmpeg ffnvcodec/NVENC/NVDEC headers (header-only; arch-neutral) |
| `//third_party/nv-codec-headers:nv_codec_headers_smoke_test` | `cc_test` | Header include + pinned NVENC API version (13.1) check |
| `//third_party/cuda:cuda_nvcc` | `filegroup` | Inert pinned `nvcc`/`ptxas`/`nvlink`/`cudafe++` archive contents (not runnable) |
| `//third_party/cuda:cuda_cudart` | `cc_library` | Composed CUDA runtime headers + shared `crt/` headers |
| `//third_party/cuda:cuda_cudart_libs` | `cc_library` | Same composition plus the prebuilt runtime archives |
| `//third_party/cuda:cuda_crt` | `cc_library` | Shared `crt/` headers (header-only) |
| `//third_party/cuda:libnvvm` | `cc_library` | NVVM shared library (SONAME `libnvvm.so.4`) + `<nvvm.h>` |
| `//third_party/cuda:libnvvm_headers` | `cc_library` | Header-only `<nvvm.h>` view |
| `//third_party/cuda:cuda_headers_smoke_test` | `cc_test` | Header include + `CUDART_VERSION` 13.5 check (header-only) |
| `//third_party/debian:pin.json` | pin manifest | Pinned Debian trixie donor `.deb` table (snapshot URL/version/SHA-256 per package/arch) for `@debian_donors` |
| `//third_party/glib:glib` | `cc_library` | Pinned hermetic static GLib closure (`libglib-2.0.a` + `libpcre2-8.a` + `libsysprof-capture-4.a`), headers/config, and flags |
| `//third_party/glib:glib_headers` | `cc_library` | Header-only GLib view (`include` + `glibconfig` roots; `GLIB_STATIC_COMPILATION`) |
| `//third_party/glib:glib_smoke_test` | `go_test` | Static aarch64 GLib smoke test built with `--config=hermetic_llvm` |
| `//third_party/glib:pin.json` | pin manifest | Pinned arm64 Debian trixie GLib/PCRE2/sysprof `.deb` table for `@glib_arm64` |
| `//third_party/qemu:qemu-x86-64` | `hermetic_llvm_tool_transition` wrapper | Pinned hermetic QEMU 11.0.4 `x86_64-linux-user` static aarch64 emulator (`buildkit-direct-execve`), usable as an exec tool |
| `//third_party/qemu:qemu_smoke_test` | `go_test` | Static ELF, `safe_execve`, `--version` 11.0.4, and x86_64 guest fixture smoke test |
| `//third_party/qemu:pin.json` | pin manifest | QEMU 11.0.4 source archive pin and overlay source lists |
| `//third_party/esbuild:esbuild` | `filegroup` | Pinned esbuild 0.28.2 JS API (`@esbuild` npm package) |
| `//third_party/esbuild:esbuild_binary` | `filegroup` | Pinned native esbuild executable selected by target arch (`@esbuild_linux_{arm64,x64}`) |
| `//third_party/opencode-plugin-sdk:opencode_plugin_sdk` | `filegroup` | Pinned `@opencode/plugin` 2.6.7 OpenCode v2 ESM SDK (`package.json` + `dist/**`) |

## Gate builds

```sh
bazel build //third_party:phase3a_gate --platforms=//tools/bazel:linux_arm64
bazel test  //third_party:phase3a_tests --platforms=//tools/bazel:linux_arm64
```

## Codegen (regenerating the containerd codecs)

The committed codecs in `third_party/containerd-api/codecgen/` are generated
by the pinned `protoc` 36.2 + the vendored `protoc-gen-c` plugin over the
pinned `containerd_api` v1.12.0 protos (all pins + sha256s live in
MODULE.bazel). To regenerate after bumping those pins:

```sh
bazel run //third_party/containerd-api:write_codecs \
    --platforms=//tools/bazel:linux_arm64
```

This runs `//third_party/containerd-api:codegen` (a genrule) and copies the
bazel-bin outputs back into the source tree. The genrule is deterministic —
pinned protoc + plugin + protos — so committed == regenerated byte-for-byte.

### Why the two patches on protobuf-c?

1. `protobuf_c_protobuf34_compat.patch` — upstream commit d39f001b. Replaces
   the 8 `FieldDescriptor::label()` call sites (removed in libprotobuf >= 34)
   with a `FieldLabel()` helper. Mandatory for libprotobuf >= 34; applied
   unconditionally (the helper is a no-op re-derivation for older versions).
2. `protobuf_c_proto3_optional_feature.patch` — declares
   `FEATURE_PROTO3_OPTIONAL` in `GetSupportedFeatures()` so protoc permits
   containerd protos using the proto3 `optional` keyword (images.proto,
   fieldpath.proto). protobuf-c encodes those fields with `LABEL_NONE`
   semantics, wire-compatible with proto3 optional presence.

### Build-time protobuf dev debs

`protoc-gen-c` links the trixie snapshot's static `libprotobuf.a` /
`libprotoc.a` (same snapshot.debian.org timestamp as the repo's
`third_party/debian` donor pin). They're extracted by `tools/bazel/deb_extract.bzl` into the
`@libprotobuf_dev_arm64` / `@libprotoc_dev_arm64` / `@protobuf_compiler_arm64`
repos, and `protobuf-c/protobuf-c.pb.cc` (the plugin's own options) is
generated by the matching 3.21.12 protoc so the generated C++ matches the
linked libprotobuf headers (protoc 36.2's C++ output would not).

### Debian donor packages (`//third_party/debian`)

The FROM-scratch OCI images use the pinned Debian trixie runtime debs in
`//third_party/debian:pin.json` (snapshot `20261104T000000Z`; exact URL,
version, and SHA-256 per package/arch for `amd64` and `arm64`). The
`debian_donors` repository rule (`third_party/debian/debian_donors.bzl`, wired
in `MODULE.bazel`) downloads each `.deb`, verifies its SHA-256, and extracts it
with Bazel's native archive extractor. Consumers use the same label shape as
the former apt repository: `@debian_donors//<pkg>:data` (arch-selecting alias)
and `@debian_donors//<pkg>/<arch>:data` (extracted package filegroup).
`tools/bazel/deb_file.bzl` extracts a single regular file from that filegroup
with its mode preserved. The former apt-extension donor mechanism and its
external module dependency were removed; `gettext-base` and `ca-certificates`
are intentionally no longer listed in the donor set (no consumer; see
`third_party/debian/README.md`).

### GLib static inputs (`//third_party/glib`)

QEMU 11.0.4's `x86_64-linux-user --static --disable-system --disable-docs
--disable-tools --disable-guest-agent --disable-werror` build needs only
`glib-2.0` (no `gmodule`, because `--static` disables modules and plugins; no
`gio`/`gobject`, because there is no system target). Its minimal static closure
is pinned in `third_party/glib/pin.json` from the same Debian trixie snapshot
`20261104T000000Z` as the donor/sysroot pins, all for `arm64`:

| Package | Version | Static inputs |
| --- | --- | --- |
| `libgio-2.0-dev` | `2.84.4-3~deb13u5` | GLib headers, `glibconfig.h`, `libglib-2.0.a` |
| `libpcre2-dev` | `10.46-1~deb13u2` | `pcre2.h`, `libpcre2-8.a` |
| `libsysprof-capture-4-dev` | `48.0-2` | sysprof capture headers, `libsysprof-capture-4.a` |

`glib-2.0.pc`'s `Requires.private` names `libpcre2-8` and `sysprof-capture-4`,
and `libglib-2.0.a` references both (`gregex.c.o`, `gmain.c.o`, `gthread.c.o`,
`gspawn-posix.c.o`, `gtrace.c.o`); `Libs.private` adds `-latomic -lm -pthread`.
The `glib` repository rule (`third_party/glib/glib.bzl`, wired in `MODULE.bazel`
as `@glib_arm64`) validates and downloads the debs, extracts them with Bazel's
native archive extractor (no host `pkg-config`, compiler, or tools), verifies
the layout, and writes a generated `BUILD.bazel`. `//third_party/glib:glib`
propagates the headers include roots, `GLIB_STATIC_COMPILATION`, the three
static archives in dependency order, and the `-latomic -lm -pthread` link
flags; `:glib_headers`, `:pcre2_8`, `:sysprof_capture_4`, `:static_archives`,
and `:licenses` expose the individual pieces. Static aarch64 consumers also
depend on `//tools/bazel:arm64_sysroot`, use `linkstatic = True` with
`-static`, and are compatible only with
`@llvm//constraints/libc:gnu.2.41` (`--config=hermetic_llvm`). See
`third_party/glib/README.md` and `NOTICE` for provenance and licenses.

### QEMU (`//third_party/qemu`)

QEMU 11.0.4 is pinned by `third_party/qemu/pin.json` (source
`https://download.qemu.org/qemu-11.0.4.tar.xz`, SHA-256
`b099a10a...ca9ae`) and fetched by the `qemu_archive` repository rule in
`third_party/qemu/qemu.bzl` (`@qemu`), wired in `MODULE.bazel`. The rule
downloads/extracts with Bazel-native APIs, applies the seven committed
`buildkit-direct-execve` patches via `ctx.patch`, and writes the committed
configure/codegen overlay (`third_party/qemu/gen/`) plus generated
`overlays.bzl` and `sources.bzl` with `ctx.file`/`ctx.read`; there is no
fetch-time compilation or host `curl`/`tar`/`patch`/`pkg-config`/`meson`/
`ninja`/`gcc`/`g++`. `BUILD.qemu` builds the exact 293-source closure as
static aarch64 `@qemu//:qemu-x86-64`, wrapped as
`//third_party/qemu:qemu-x86-64` under the hermetic LLVM platform, using the phase-02 hermetic LLVM toolchain
and `@arm64_sysroot` plus the phase-03 `//third_party/glib:glib` static
closure. `//third_party/qemu:qemu_smoke_test` checks static ELF, the
`safe_execve` marker, version `11.0.4`, and execution of a tiny committed
x86_64 guest fixture. Regenerate `third_party/qemu/gen/`, `overlays.bzl`, and
`sources.bzl` with `//tools/qemu-overlay:qemu-overlay` from a throwaway
configured QEMU tree (procedure in `third_party/qemu/README.md`); patch
conversion is reproducible with `//tools/qemu-patch-convert:qemu-patch-convert`.

### SRT (`//third_party/libsrt`)

SRT 1.5.7 is a pinned `http_archive` (`@libsrt`) built by
`third_party/libsrt/BUILD.srt` as a static C/C++ library with the **mbedTLS**
crypto backend (`cryspr-mbedtls`), no bonding and POSIX sync. The source list
comes from upstream `srtcore/filelist.maf` +
`haicrypt/filelist-mbedtls.maf`. `version.h` is normally configure/CMake
generated, so the committed `third_party/libsrt/version.h` is overlaid at the
fetched repo root (where `srtcore/srt.h`'s `#include "version.h"` finds it).

The `pin.json` `name` is **`srt`**, while the Bazel repo and package directory
are **`libsrt`**: the drift-guard test computes `strip_prefix` as
`pin.name + "-" + pin.version`, and the tarball extracts to `srt-1.5.7`, so the
pin name must be the upstream archive name. This mirrors `third_party/cares`
(directory `cares`, pin name `c-ares`).

Consumers link a **C++** library: the SRT core is C++, so a C consumer must
link through the C++ driver. SRT is MPL-2.0; the license text is committed at
`third_party/libsrt/LICENSE` and the smoke test verifies startup, the version
plumbing, and a real encrypted loopback round trip (the mbedTLS backend is
exercised at runtime, with `SRTO_KMSTATE` required to reach `SRT_KM_S_SECURED`).

### FDK AAC (`//third_party/libfdk_aac`)

Fraunhofer FDK AAC 3.0.0 is a pinned `http_archive` (`@libfdk_aac`) built by
`third_party/libfdk_aac/BUILD.libfdk_aac` as a static C++ library. Only the
**classic `cpp/` library** is built; v3.0.0 additionally ships a separate
`fdk-xhe-aac` library under `xhe-aac/`, and that is deliberately omitted
(the source and header globs are scoped to `cpp/`).

The `pin.json` `name` is **`fdk-aac`**, while the Bazel repo and package
directory are **`libfdk_aac`**: the drift-guard test computes `strip_prefix`
as `pin.name + "-" + pin.version`, and the tarball extracts to `fdk-aac-3.0.0`,
so the pin name must be the upstream archive name. This mirrors `libsrt`
(pin `srt`) and `cares` (pin `c-ares`).

There is no configure-generated header to overlay (unlike SRT's `version.h`
or wslay's `config.h`), so the archive needs no `files` map. Consumers link a
**C++** library, so a C consumer must link through the C++ driver.

The license is the custom Fraunhofer FDK AAC license, retained in
`third_party/libfdk_aac/NOTICE`; it is **not** MIT/LGPL, and Debian ships it
in `non-free`.

### libav (`//third_party/libav`)

The FFmpeg commit `1a748fe2cd43e3ead22fafb1b5b7d77f153898a8` (the
`FFMPEG_COMMIT` `tools/ffmpeg-dist/build.sh` builds the shipped binary from) is
a pinned commit fetched by the `libav_archive` repository rule in
`third_party/libav/overlays.bzl` (`@libav`) built by
`third_party/libav/BUILD.libav` as six static C libraries: `libavutil`,
`libavcodec`, `libavformat`, `libavfilter`, `libswresample`, `libswscale`
(`libavdevice` is not built). It reproduces the minimal configure enable list
from `tools/ffmpeg-dist/build.sh`, including `--enable-nonfree` +
`--enable-libfdk_aac` (the FDK AAC C++ library is linked from
`@libfdk_aac//:fdk_aac`), NVENC/NVDEC/CUVID via the header-only
`@nv_codec_headers//:ffnvcodec`, and `scale_cuda`. No GPL components.

The build is **pure C**: `--disable-asm` forces FFmpeg's configure to `arch=c`,
so the compiled libraries carry no `target_compatible_with`. The
configure-generated headers (`config.h`, `config_components.h`,
`libavutil/{avconfig,ffversion}.h`) and the `*_list.c` fragments are committed
per arch under `third_party/libav/gen/` and overlaid into `@libav` by the
`LIBAV_OVERLAYS` map in `third_party/libav/overlays.bzl`, applied by the
`libav_archive` repo rule wired in `MODULE.bazel`. Each tree is a real per-arch
`./configure`
result -- the arm64 tree on this aarch64 host, the amd64 tree against a static
x86_64 sysroot under qemu/binfmt -- so the trees are **not** byte-identical:
the probes still record NEON vs x86 inline-asm capabilities even though
`arch=c`. Source lists come from `make -n` on that configured tree.
`scale_cuda.cu` is the only nvcc step: the `scale_cuda_ptx` rule drives the
stdlib-only `//third_party/libav:scale_cuda_ptx_tool` Go binary, which runs the
pinned nvcc **in place** (selected by EXEC arch via
`@//tools/bazel:is_x86_64_exec`) with `CICC_PATH` and
`--libdevice-directory` from `@libnvvm_linux_*`, then `bin2c`s the PTX. The
only compiler binding is a hermetic zig `-ccbin`: our own declared launcher
execs the declared zig binary with an action-local cache, so there is no merged
CUDA_HOME, no cuda_culibos, no custom toolchain, no coreutils, and no
PATH-discovered host compiler in the action.

The pin `name` is `FFmpeg` and `version` is the commit SHA (the archive
extracts to `FFmpeg-1a748fe...`), while the Bazel repo and package are
`libav`. License posture is LGPL-2.1-or-later for the libav sources, but
`--enable-nonfree` + `libfdk_aac` makes the combined work nonfree; see
`third_party/libav/NOTICE`. The `libav_smoke_test` is in
`//third_party:phase3a_tests` but not the gate.

### nv-codec-headers (`//third_party/nv-codec-headers`)

FFmpeg/nv-codec-headers `n13.1.15.0` is a pinned `http_archive`
(`@nv_codec_headers`) that vendors the ffnvcodec / NVENC / NVDEC headers
FFmpeg's `--enable-nvenc` / `--enable-nvdec` configure checks probe for. It
corresponds to NVIDIA Video Codec SDK 13.1.15 (Linux driver 610.0 or newer).

It is **headers-only**: there is no compiled source and no linked NVIDIA
runtime, so `BUILD.nv-codec-headers` defines a header-only `cc_library`
(`ffnvcodec`) with `includes = ["include"]` so consumers write
`#include <ffnvcodec/nvEncodeAPI.h>`.

**Deliberate arch-neutral exception.** The rest of this C layer is arm64-only
because the Phase-3a controller rewrite is ARM-only. nv-codec-headers is one
of the two exceptions (the other is the dual-arch `cuda` package): the
out-of-band FFmpeg build (`tools/ffmpeg-dist/build.sh`)
consumes it on both amd64 and arm64, so this package carries **no**
`target_compatible_with`. It is intentionally **not** added to
`//third_party:phase3a_gate` or `//third_party:phase3a_tests`, and no `core/`
target links it.

The `pin.json` name is `nv-codec-headers` (matching the upstream archive, which
extracts to `nv-codec-headers-n13.1.15.0`), while the Bazel repo is
`@nv_codec_headers`. The pin records both the annotated tag `n13.1.15.0` and
the commit `0a6fba9a` it currently peels to, guarding against a force-moved
tag. The headers are MIT (NVIDIA and other copyright holders); upstream ships no top-level
LICENSE file, so each header embeds the license text and `NOTICE` reproduces
it.

### CUDA redistributables (`//third_party/cuda`)

`third_party/cuda` vendors four NVIDIA CUDA Toolkit redistributable
components: `cuda_nvcc` (nvcc/PTX/SASS codegen), `cuda_cudart` (runtime headers
+ libs), `cuda_crt` (shared `crt/` headers), and `libnvvm` (NVVM shared
library, cicc, libdevice). They are pinned from the CUDA redistrib manifest
`redistrib_13.5.0.json`; the manifest `release_label` is **13.5.0** while each
component archive is version **13.5.37**. `third_party/cuda/pin.json` records
the manifest as the bundle pin (name `cuda`, version `13.5.0`), and the manifest
itself is committed at `third_party/cuda/manifest.json`.

This package is a **pinned provenance/audit surface, not a wired Bazel
consumer and not a runnable CUDA toolchain/CUDA_HOME**. `bin/nvcc.profile`
expects `TOP/nvvm` and `TOP/lib` next to `bin/`, but those live in separate
repos (`@libnvvm_linux_*` and `@cuda_cudart_linux_*`), and no target assembles
them into one tree. The out-of-band `tools/ffmpeg-dist/build.sh` downloads the
manifest and merges the components into `/usr/local/cuda` directly; it
references no Bazel label. Nothing here is compiled into or linked against the
shipped controller, and none of it is part of `//third_party:phase3a_gate` or
`//third_party:phase3a_tests`.

`third_party/cuda/manifest.json` is the **single source of truth**. The
`cuda_redist` module extension (`third_party/cuda/cuda_redist.bzl`) derives one
repository per component per architecture from the manifest: the
`..._linux_x86_64` repo from the `linux-x86_64` entry and `..._linux_sbsa` from
`linux-sbsa`, with the archive URL, sha256, and strip_prefix all read from the
manifest (no version is duplicated in `MODULE.bazel`). `MODULE.bazel` only
declares the components and arches via `cuda_redist.archives(...)` and imports
the derived repos with `use_repo`. Each repo's `build_file` points at the
matching in-repo overlay (`BUILD.<component>`). `//third_party/cuda`'s stable
labels `select()` between the amd64 and sbsa repos, defaulting to sbsa (this
host is aarch64). Archive layouts after
`strip_prefix`: `cuda_nvcc` -> `bin/*`, `include/`; `cuda_cudart` ->
`include/**` (`.h`, `.hpp`, `cooperative_groups/`, extensionless headers),
`lib/libcudart*.{so,a}`, `lib/libcudadevrt.a`, `lib/stubs/libcuda.so`;
`cuda_crt` -> `include/crt/*.h[pp]`; `libnvvm` -> `nvvm/include/nvvm.h`,
`nvvm/bin/cicc`, `nvvm/lib64/libnvvm.so*`, `nvvm/libdevice/libdevice.10.bc`.

The committed **`third_party/cuda/LICENSE` is the authoritative NVIDIA CUDA
Toolkit EULA** (byte-identical to each archive's `LICENSE`); see `NOTICE` for
the release/manifest/sha facts. An offline drift guard
(`tools/deps-pins/third_party_cuda_pins_test.go`) checks the committed manifest
against `pin.json`, the `cuda_redist` extension wiring in `MODULE.bazel`
(component/arch tag lists and the eight derived `use_repo` names), and the
per-component `BUILD.<component>` files, so a manifest or wiring drift turns the
test red.

The stable `cuda_cudart` is a real **`cc_library` that composes the cudart
headers with the shared `crt/` headers**, so `#include <cuda_runtime.h>` (which
includes `"crt/host_config.h"`) compiles through that single label;
`cuda_cudart_libs` additionally pulls in the prebuilt runtime archives. The
libnvvm `cc_import` targets the SONAME-matching `nvvm/lib64/libnvvm.so.4`. Every
cc target in the package carries `target_compatible_with =
["@platforms//os:linux"]` so a musl/zig target cannot reach the prebuilt glibc
artifacts. `cuda_headers_smoke_test` stays header-only (deps `:cuda_cudart` +
`:libnvvm_headers`) and asserts `CUDART_VERSION` (13050 for CUDA 13.5) plus the
`nvvmVersion` declaration signature (libnvvm has no version macro).

### JavaScript packages (`//third_party/esbuild`, `//third_party/opencode-plugin-sdk`)

The repository pins two npm packages as `third_party` deps. Both are fetched
by Bazel-native `download_and_extract`/`http_archive` from
`registry.npmjs.org` tarballs (sha256-verified, `strip_prefix = "package"`),
not by host npm. They are build tooling only: nothing links them into the
shipped controller or images and neither is added to `//third_party:phase3a_gate`
or `//third_party:phase3a_tests`.

- **esbuild 0.28.2 (MIT).** `third_party/esbuild/pin.json` is the single source
  of truth for the JS package (`@esbuild`) and both Linux native binary
  packages (`@esbuild/linux-arm64`, `@esbuild/linux-x64`). The `esbuild` module
  extension (`third_party/esbuild/esbuild.bzl`, wired in `MODULE.bazel`)
  instantiates `@esbuild`, `@esbuild_linux_arm64`, and `@esbuild_linux_x64`
  from the pin; `//third_party/esbuild:esbuild` exposes the JS API and
  `//third_party/esbuild:esbuild_binary` selects the target-arch executable.
  Overlays `BUILD.esbuild` / `BUILD.esbuild_binary` export the fetched files.
- **@opencode/plugin 2.6.7 (MIT).** `third_party/opencode-plugin-sdk/pin.json`
  pins the OpenCode v2 host plugin SDK tarball matching OpenCode v2.6.7;
  `MODULE.bazel`'s `http_archive(name = "opencode_plugin_sdk", ...)` overlays
  `BUILD.opencode_plugin_sdk`, exposing `package.json` and `dist/**` as
  `//third_party/opencode-plugin-sdk:opencode_plugin_sdk`. Its runtime deps
  (`effect` 4.1.0, `@ai-sdk/provider`, and the `@opencode/*` 2.6.7 packages) are
  supplied by the OpenCode host's runtime module resolution, not vendored here.
  This is the SDK shipped with OpenCode v2.6.7; the older v1
  `@opencode-ai/plugin` 1.19.x package is not compatible with the v2.6.7 host.

`tools/deps-pins/third_party_npm_pins_test.go` checks both pins against the
MODULE.bazel wiring, and `check-deps` resolves their npm registry tarball URLs
through the registry `/latest` endpoint.

### Why a repo rule for libwebsockets instead of http_archive?

The libwebsockets v5.1.0 (v5.1-stable branch, pinned to the immutable commit
`ded49e2f`) upstream archive ships 12 self-referential `libwebsockets`
symlinks under `minimal-examples/embedded/` that loop back to the repo root.
Any whole-tree traversal (Bazel glob, cmake configure) hangs on them, and
Bazel's `patches` mechanism cannot delete a symlink. `tools/bazel/
tarball_strip_symlinks.bzl` extracts the archive, deletes the loops at fetch
time, and writes the fetched repo's BUILD file from the committed
`third_party/libwebsockets/BUILD.libwebsockets` (`build_file` attribute). Bazel
then compiles the static lib from the explicit v5.1 source list with the
control-plane config (static only, no SSL/HTTP2/zlib/client, H1 + WS roles).

Because the pin tracks the `v5.1-stable` **branch** via an immutable commit
(not a tag), the check-deps freshness resolver cannot see the branch advance.
To refresh: resolve the new `v5.1-stable` HEAD commit, then bump the commit in
the `url`, the archive `sha256`, the `strip_prefix` (`libwebsockets-<commit>`),
the `version` attribute in `MODULE.bazel`, and the matching `upstream`/`sha256`/
`version` fields in `third_party/libwebsockets/pin.json`.

### Rust crates (bzlmod)

Every Rust crate is fetched by one generic repo rule. Their single source of
truth is `third_party/rust/pins.json`; `MODULE.bazel` only names the
repositories (`rust_crate(name = "anyhow")`, ...). Each manifest entry records:

- `name` (logical Bazel repository), `crate` (crates.io name), `version`,
  `url` (https), `sha256`, `strip_prefix`, `license`;
- optional `dir` (the in-repo package holding the alias/overlay), `patches`,
  `overlays`, `patch_strip`, and `max_major`;
- either `build_file` (a reviewable in-repo `BUILD.<crate>` overlay) or inline
  `build_content` for tiny transitive crates.

**Version and patch tokens.** `third_party/rust/rust_crate.bzl` validates the
archive pin, then substitutes the single literal `{{version}}` token in the
overlay or inline build content with the manifest version before installing
`BUILD.bazel`. A missing or duplicated `{{version}}` fails the repository fetch
loudly, so a stale hand-written version cannot ship. Overlays may additionally
carry the optional `{{version_patch}}` token (the build-script `PRIVATE`
template's `__private<patch>` name); the rule derives the numeric patch from the
manifest version. After substitution the rule fails loudly if any `{{...}}`
token remains unresolved. There is no generator: overlays are static committed
files with a comment pointing at the upstream `build.rs` template, and the
manifest is the only place a version value lives.

**Bumping a crate.** Edit `version`, `url`, `sha256`, and `strip_prefix` in
`third_party/rust/pins.json`; leave the overlay's tokens alone. Then build the
affected `@crate//:crate` and `//third_party/<crate>:<crate>` targets. Adding a
crate means adding a manifest entry, a `rust_crate(name=...)` line, and (usually)
a small `third_party/<crate>/BUILD.<crate>` + alias package.

**Major-version ceilings.** An optional `max_major` on a manifest entry tells
`check-deps` not to compare a pin against a newer breaking major. `syn2`
(`max_major: 2`) and `syn3` (`max_major: 3`) share the `syn` crate name but are
deliberately different majors; without the ceiling `syn2` would be misreported
as syn 3.x.

**Guards.** `//tools/deps-pins:pins_test` checks the manifest (unique names,
https URLs, 64-lowercase-hex sha256, strip_prefix), that `MODULE.bazel` repeats
no version/url/sha256, that every build metadata file has exactly one
`{{version}}` token, that version-derived overlays use `{{version_patch}}` (never
a literal `__private<patch>`), and that no managed crate directory contains
copied upstream `src/`, `tests/`, `benches/`, `Cargo*`, or `build.rs` (including
the four serde packages). `//tools/check-deps` emits every manifest crate, so the
managed Rust crates stay in the freshness report.

**Non-obvious pins.** `typenum` is 1.20.1 rather than the older 1.17 because
1.20.1 is `build = false` (no generated sources) and still satisfies
`generic-array`/`crypto-common`. `libc` enables `extra_traits` because `nix`'s
`TimeVal` derives `Eq`/`Hash` over libc's `timeval`.

### serde (`@serde`, `@serde_core`, `@serde_derive`, `@serde_json`)

The serde closure is no longer a bespoke generated bundle: `serde`, `serde_core`,
`serde_derive`, and `serde_json` are normal central-manifest crates.io archive
entries, each with its own in-repo package:

| Repository | Package | Build overlay |
|---|---|---|
| `@serde` | `//third_party/serde` | `BUILD.serde` |
| `@serde_core` | `//third_party/serde_core` | `BUILD.serde_core` |
| `@serde_derive` | `//third_party/serde_derive` | `BUILD.serde_derive` |
| `@serde_json` | `//third_party/serde_json` | `BUILD.serde_json` |

The rest of the closure (`proc_macro2`, `quote`, `syn3`, `unicode_ident`,
`memchr`, `zmij`) is also in the central manifest; those tiny entries use inline
`build_content`. `itoa` is not duplicated: serde_json depends on the shared
`@itoa` manifest entry. `syn2` remains the 2.x pin for thiserror-impl, while
`syn3` is the 3.x pin for serde_derive.

**Build scripts are skipped.** serde, serde_core, and thiserror normally
generate `private.rs` in `OUT_DIR` and `include!` it. Committed patches redirect
the `include!` at `src/private_build.rs`, and static overlays
(`overlays/private.rs`) supply the build-script template with a
`{{version_patch}}` token. The cfg flags the build scripts would emit
(proc-macro2's `wrap_proc_macro`, quote's `no_diagnostic_namespace`, zmij's
selection cfgs, serde's `no_*` cfgs, serde_json's `fast_arithmetic`) are passed
explicitly as `rustc_flags`. No `cargo_build_script` target is used, and the old
`serde_vendor` rule, `third_party/serde/gen/` generator, `pin.json`, `deps.json`,
and `requirements.json` have been removed.

**License posture.** The serde workspace is MIT OR Apache-2.0; each dependency's
license is recorded in `pins.json` and `NOTICE`. serde_json, proc-macro2, quote,
and syn are MIT OR Apache-2.0; unicode-ident is `(MIT OR Apache-2.0) AND
Unicode-3.0`; memchr is `Unlicense OR MIT`; zmij is MIT.

`//third_party/serde:serde_smoke_test` derives `Serialize`/`Deserialize`,
round-trips through `serde_json`, and is the only target that links the rlibs;
the vendored layer is not yet consumed by a `core/` target.

## Hermetic build baseline

The build and repository-fetch paths use only Bazel-native repository rules,
pinned modules/toolchains, and repo-owned Go helpers under `tools/`
(`tools/build_tool`, `tools/deb_file`, `tools/build_info`, etc.). In particular:

- `//tools/bazel/patches/rules_cc_disable_host_autoconfig.patch` disables
  `rules_cc` host C/C++ toolchain autoconfiguration and the registered
  `@zig_sdk` glibc/musl toolchains serve all default C/C++ targets. The separate
  `--config=hermetic_llvm` platform `//tools/bazel:linux_arm64_hermetic_llvm`
  selects the registered `@llvm` 0.8.27 aarch64 toolchain plus the pinned
  `@arm64_sysroot` glibc 2.41 static sysroot (exposed as
  `//tools/bazel:arm64_sysroot`); its distinct constraint value keeps all
  existing zig toolchain selections unchanged.
- `.bazelrc` sets `common --@rules_go//go/config:pure`, so Go compilation and
  `GoStdlib` use `CGO_ENABLED=0` and need no host `cc`.
- Image/bundle file operations use `tools/bazel/hermetic_actions.bzl` and
  `tools/build_tool` (copy, sha256, env gate, apk layer, protoc and nanopb
  codegen, capture, write, strip) rather than shell genrules with host
  utilities.
- The `@debian_donors`, `deb_extract`, `amd64_sysroot`, `arm64_sysroot`,
  `@glib_arm64`, `@qemu`, `tarball_strip_symlinks`, `libav_archive`, and
  `rust_crate` repository rules use Bazel-native
  `ctx.download`/`ctx.download_and_extract`/`ctx.extract` plus `ctx.patch` or repo-owned
  helpers, not host archive tools.
- QEMU's fetch/build/link actions use only the `--config=hermetic_llvm`
  `@llvm` toolchain plus `@arm64_sysroot` and `@glib_arm64` inputs.
  `//core:mediamtx_bin_stripped` uses the pinned `@llvm//tools:llvm-strip`
  `StripBinary` action (no QEMU action); `//third_party/qemu:qemu-x86-64` is
  consumed by `//core/controller/c:codegen` on non-x86_64 exec hosts.
- `//tools/hermetic-baseline:hermetic_baseline_test` guards the hermetic
  configuration and rejects `/tmp/opencode` shims or host compiler/utility
  paths. The manual `//core/controller/c:codegen` rule (not part of
  verification or the package graph) uses the repo-owned `build_tool` helper
  rather than a host shell; its non-x86_64 branch runs the in-repo
  `//third_party/qemu:qemu-x86-64` target; the fetch-time `qemu_x86_64`
  repository rule has been retired.
  `tools/qemu/build-qemu.sh` is retained only for the out-of-band ffmpeg-dist
  and openssh artifact pipelines.
- Remaining host assumptions are outside the Bazel fetch/build path for these
  targets: the `--config=release` preflight uses host `git`/SSH for the
  clean-worktree/branch/tag/remote check, and the out-of-band
  `tools/qemu/build-qemu.sh`, `tools/ffmpeg-dist`, `tools/openssh`,
  `tools/brb-screen`, and AWS/operator scripts still use host POSIX shell,
  `curl`, `jq`, `tar`, `sudo`, OpenSSH, and (on non-amd64 hosts for
  `build-qemu.sh`) meson/ninja/python3/pkg-config/gcc/g++/libglib2.0-dev.
  See `README.md`.
