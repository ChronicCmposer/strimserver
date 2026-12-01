# libav (FFmpeg libav* family at commit 1a748fe)

Static `cc_library` targets for the FFmpeg `libav` family built from a pinned
source archive: `libavutil`, `libavcodec`, `libavformat`, `libavfilter`,
`libswresample`, `libswscale`. `libavdevice` is **not** built. There is no
`core/` consumer; this package is a buildable artifact with stable labels,
like `//third_party/libsrt` and `//third_party/libfdk_aac`.

## Pin

| Field | Value |
|-------|-------|
| Upstream | `https://github.com/FFmpeg/FFmpeg/archive/1a748fe2cd43e3ead22fafb1b5b7d77f153898a8.tar.gz` |
| Name / version | `FFmpeg` / `1a748fe2cd43e3ead22fafb1b5b7d77f153898a8` |
| SHA-256 | `519e42c103de98a34fc07c2a52c0d6d7b25031f2bd4e42d544bc409fe9fb6477` |
| Commit | `1a748fe2cd43e3ead22fafb1b5b7d77f153898a8` |
| Repo / package | `@libav` / `third_party/libav` |
| `strip_prefix` | `FFmpeg-1a748fe2cd43e3ead22fafb1b5b7d77f153898a8` |

The pin is the **commit archive** at `1a748fe`, which is the `FFMPEG_COMMIT`
`tools/ffmpeg-dist/build.sh` builds the shipped `ffmpeg` binary from. It is
not the `n8.1` release tarball (whose peeled commit is `9047fa1b`): the
vendored libraries and the shipped binary now come from the same tree. Because
the archive contains the NVENC SDK 13.1 compatibility change, no nvcc/nvenc
source patch is needed.

`pin.json` `name` is `FFmpeg` and `version` is the commit SHA, so the drift
guard's `strip_prefix == "<name>-<version>"` invariant holds
(`FFmpeg-1a748fe...`). The Bazel repo and package are `libav`.

One small source patch is applied (see `third_party/libav/patches/`):

* `fdk_aac_include.patch` — the vendored `@libfdk_aac` exposes headers as
  `aacenc_lib.h` / `aacdecoder_lib.h` at the include root, whereas the Debian
  `libfdk-aac-dev` package used by `build.sh` installs them under `fdk-aac/`.
  The patch drops that prefix in the two FFmpeg AAC wrapper sources; the
  headers still come from `@libfdk_aac//:fdk_aac`.

## License / nonfree posture

The libav* sources are LGPL-2.1-or-later; upstream `COPYING.LGPLv2.1` and
`COPYING.LGPLv3` are committed here. This build reproduces
`tools/ffmpeg-dist/build.sh`: it enables `--enable-nonfree` and
`--enable-libfdk_aac`, so FFmpeg classifies the combined work as **nonfree and
unredistributable**. See `NOTICE`. No GPL components are enabled.

## Build shape

`MODULE.bazel` fetches the pinned archive through the `libav_archive` repository
rule from `third_party/libav/overlays.bzl` (`libav_archive(name = "libav",
build_file = "//third_party/libav:BUILD.libav", patch_strip = 1,
patches = [...], ...)`). The wrapper applies the 22-entry `LIBAV_OVERLAYS` map
from `third_party/libav/overlays.bzl`, which overlays the committed per-arch
configure trees into the fetched repo. `BUILD.libav` is the fetched repo's
`BUILD.bazel`. It defines six
static C libraries (`linkstatic = True`, `features =
["-supports_dynamic_linker"]`) through the shared `av_library` factory in
`third_party/libav/libav.bzl`, with explicit per-library source lists derived
from FFmpeg's own build:

1. Configure the pinned tree with the exact `build.sh` enable list plus
   `--disable-asm` (see below).
2. Run `make -n`; every `... -c -o <obj> <src>` line is the authoritative
   object set for this configuration.
3. Group those sources by `libav*` directory, and transitively add the `.c`
   files textually `#include`d (the `*_template.c` fragments, plus
   `libswscale/filters.c`, which `libavfilter/scale_filters.c` includes) as
   `textual_hdrs`. The configure-generated `*_list.c` fragments live in the
   committed `gen/` trees instead.

`libav.bzl` also holds the shared `copts` / `local_defines` / `linkopts` so the
six targets do not repeat them. `copts` mirrors FFmpeg's optimization and
floating-point flags (`-O3 -fno-math-errno -fno-signed-zeros`); FFmpeg's
`-Werror` set is intentionally omitted because it is a property of the
upstream build's strictness, not of the artifact.

### Feature set (frozen configure contract)

`--disable-everything --disable-autodetect --disable-doc --disable-debug
--disable-ffplay --disable-ffprobe --disable-avdevice --disable-indevs
--disable-outdevs --enable-network --enable-pthreads --enable-swresample
--enable-swscale --enable-nonfree --enable-libfdk_aac --enable-ffnvcodec
--enable-nvenc --enable-nvdec --enable-cuda-nvcc --enable-cuvid
--enable-decoder=hevc_cuvid --enable-hwaccel=hevc_nvdec
--enable-filter=hwupload_cuda --enable-filter=scale_cuda
--enable-protocol=tcp --enable-protocol=unix --enable-protocol=rtmp
--enable-demuxer=rtsp --enable-demuxer=rtp --enable-demuxer=mpegts
--enable-muxer=flv --enable-muxer=mpegts --enable-decoder=hevc
--enable-decoder=aac --enable-encoder=hevc_nvenc --enable-encoder=h264_nvenc
--enable-encoder=libfdk_aac --enable-parser=hevc --enable-parser=aac
--enable-bsf=hevc_mp4toannexb --enable-bsf=aac_adtstoasc
--enable-filter=fps --enable-filter=setpts --enable-filter=format
--enable-filter=scale --enable-filter=aresample --disable-asm`

(configure resolves transitive dependencies, so a few more demuxers/muxers
such as `mov`, `asf`, `rtp`, `udp`, `http` appear enabled; their sources are
included. `--enable-ffmpeg` from `build.sh` is omitted because this package
builds libraries, not the `ffmpeg` binary.)

## Generated headers (`gen/{amd64,arm64}`)

`config.h`, `config_components.h`, `libavutil/avconfig.h`,
`libavutil/ffversion.h` and the `*_list.c` fragments are configure outputs, not
source. They are committed under `third_party/libav/gen/{amd64,arm64}/` and
overlaid into `@libav` by the `LIBAV_OVERLAYS` map in `overlays.bzl` (applied
by the `libav_archive` repo rule) at `gen/<arch>/...`. `BUILD.libav`'s `gen_headers` library selects the tree and
puts it on the include path, so `#include "config.h"`,
`#include "libavutil/avconfig.h"` and the textual
`#include "libavcodec/codec_list.c"` resolve.

### True per-arch provenance (not arch-neutral)

Each tree is a genuine `./configure` result from the `1a748fe` source:

* **arm64** — configured natively on this aarch64 host with the host C
  compiler.
* **amd64** — configured using a static x86_64 sysroot and qemu/binfmt so
  configure's probe programs actually execute and record real x86_64 feature
  results. `--arch`/`--target-os` are **not** passed: configure detects the
  architecture from the qemu-reported `uname` (`machine=x86_64`), and this is
  not a cross build.

`--disable-asm` still forces `arch=c` (so all `ARCH_*` macros are 0), but the
probes are not neutralized: the arm64 tree records `HAVE_NEON_INLINE=1`,
`HAVE_NEON_EXTERNAL=1`, `HAVE_ARMV8_*`, while the amd64 tree records
`HAVE_INLINE_ASM_DIRECT_SYMBOL_REFS=1`, `HAVE_FAST_CMOV=1`, `HAVE_MM_EMPTY=1`.
The two trees are therefore **not byte-identical** (they also differ in
`CC_IDENT` and a few host-header probes). No feature macro is hand-edited.

The committed `FFMPEG_CONFIGURATION` string records **only the `configure` argv
subset**: `--prefix=/usr/local` plus the `--disable-*`/`--enable-*` list below
and `--disable-asm`. The compiler and flags are supplied through the environment
(`CC`, `CFLAGS`, `NVCC`, `NVCCFLAGS`, `EXTRA_LIBS`), which `configure` does not
record in that string, so the arm64 and amd64 strings are byte-identical even
though the probes and `CC_IDENT` differ. Because `--prefix` is the fixed
`/usr/local`, no scratch absolute path appears in the recorded string.

### Regeneration recipe (Linux aarch64 host, from commit 1a748fe)

Prerequisites: the `@cuda_nvcc_linux_sbsa`, `@cuda_cudart_linux_sbsa`,
`@cuda_crt_linux_sbsa`, `@libnvvm_linux_sbsa` and `@nv_codec_headers` external
repos fetched by Bazel, a build of `@libfdk_aac`, `qemu-x86_64` registered in
`/proc/sys/fs/binfmt_misc`, and `@amd64_sysroot` (build
`@amd64_sysroot//:sysroot`). Set `SYSROOT` to the sysroot directory and
`EXT` to `bazel info output_base`/external.

```sh
# Source tree + the fdk include patch
curl -L -o ffmpeg.tar.gz \
  https://github.com/FFmpeg/FFmpeg/archive/1a748fe2cd43e3ead22fafb1b5b7d77f153898a8.tar.gz
tar xf ffmpeg.tar.gz && cd FFmpeg-1a748fe2cd43e3ead22fafb1b5b7d77f153898a8
patch -p1 < /path/to/third_party/libav/patches/fdk_aac_include.patch

# External repo directories are named after the rule/extension that created
# them: CUDA is +cuda_redist+<component>_<arch> (cuda_redist module extension),
# @libav is +libav_archive+libav, and the remaining http_archive repos are
# +http_archive+<name>. List `$(bazel info output_base)/external` to confirm.
NVCC_DIR=$EXT/+cuda_redist+cuda_nvcc_linux_sbsa
CUDART=$EXT/+cuda_redist+cuda_cudart_linux_sbsa
CRT=$EXT/+cuda_redist+cuda_crt_linux_sbsa
LIBNVVM=$EXT/+cuda_redist+libnvvm_linux_sbsa
NV_CODEC=$EXT/+http_archive+nv_codec_headers

# fdk-aac probe shim: a fdk-aac.pc whose Cflags expose fdk-aac/aacenc_lib.h and
# whose Libs point at the matching per-arch libfdk-aac.a. ffnvcodec.pc has
# Version: 13.1.15.0.1 and includedir=$NV_CODEC/include.
export PKG_CONFIG_PATH=/path/to/pc-$arch
export CICC_PATH=$LIBNVVM/nvvm/bin
export PATH=$NVCC_DIR/bin:$PATH

# The compiler and flags are passed through the ENVIRONMENT (not argv), which is
# why they do not appear in the recorded FFMPEG_CONFIGURATION string.
# arm64: CC=cc (native).
# amd64: CC=/path/to/x86_64-clang wrapper that runs
#   clang --target=x86_64-linux-gnu --sysroot=$SYSROOT \
#     -isystem $SYSROOT/include -B/usr/bin -static \
#     -fuse-ld=lld --ld-path=/usr/bin/ld.lld "$@"
#   (do not add $SYSROOT/lib/gcc/.../14/include: it shadows clang's stdatomic.h)
#   No --arch/--target-os: configure reads the qemu-reported uname
#   (machine=x86_64). Not a cross build.
export CC=cc                    # amd64: the x86_64-clang wrapper above
export CFLAGS="-I$CUDART/include \
  -I$CRT/include \
  -I$NV_CODEC/include"
export NVCC=$NVCC_DIR/bin/nvcc
export NVCCFLAGS="-gencode arch=compute_75,code=sm_75 -O2 --dont-use-profile \
  --libdevice-directory=$LIBNVVM/nvvm/libdevice \
  -I$NVCC_DIR/include \
  -I$CUDART/include \
  -I$CRT/include \
  -I$NV_CODEC/include"
export EXTRA_LIBS="-lpthread -lm"

# argv is exactly --prefix, then --disable-asm, then the frozen enable/disable
# list above in the same order (its trailing --disable-asm is omitted here
# because it is already first). This ordering is what the committed
# FFMPEG_CONFIGURATION string records.
./configure --prefix=/usr/local --disable-asm <the frozen list above, minus its trailing --disable-asm>

make -n -j1 > make_n.txt                # authoritative object/source set
make libavutil/ffversion.h              # generates ffversion.h
```

Then copy `config.h`, `config_components.h`, `libavutil/{avconfig,ffversion}.h`
and the seven `*_list.c` files into `gen/<arch>/`. Because `--prefix=/usr/local`
is fixed, the recorded `FFMPEG_DATADIR`/`AVCONV_DATADIR`/`FFMPEG_CONFIGURATION`
strings contain no scratch paths and need no normalization. Re-derive the
`srcs`/`textual_hdrs` in `BUILD.libav` from `make_n.txt`.

The delta between the old `n8.1` tarball and `1a748fe` added exactly
`libavfilter/scale_filters.c` and `libswscale/filters.c` to the compiled
source set (and introduced the `libavfilter/scale_filters.c` textual include
of `libswscale/filters.c`); nothing was removed.

## `scale_cuda.cu` / PTX recipe

`libavfilter` needs one PTX blob: `vf_scale_cuda.cu` -> `.ptx` -> `.ptx.c`
via `bin2c`, compiled into the library (the C file `vf_scale_cuda.c` expects
`ff_vf_scale_cuda_ptx_data` / `_len`). There is **no merged CUDA_HOME, no
cuda_culibos, and no custom toolchain**. The only compiler binding is the
repository's **hermetic zig toolchain**, reached through our own declared
launcher. The custom `scale_cuda_ptx` rule (`libav.bzl`) invokes the
stdlib-only `//third_party/libav:scale_cuda_ptx_tool` Go binary, which:

* selects the CUDA tool repos by **EXEC** arch via
  `@//tools/bazel:is_x86_64_exec` (the aliases are consumed through
  `cfg = "exec"` attributes, so the select matches the execution platform:
  `linux-sbsa` on this aarch64 host, `linux-x86_64` on an x86_64 host);
* runs `@cuda_nvcc_linux_*//:bin/nvcc` **in place** with
  `--dont-use-profile`, `-ccbin <zig_ccbin_tool>`,
  `-D_NV_GLIBC_VERSION_GE_2_42=1`, env `CICC_PATH=<@libnvvm...>/nvvm/bin`,
  `--libdevice-directory=<@libnvvm...>/nvvm/libdevice`,
  `-I<cudart>/include -I<crt>/include -I<ffnvcodec>/include -I<libav root>`,
  and `-gencode <//third_party/libav:gencode> -O2` on the `.cu`;
* runs `@cuda_nvcc_linux_*//:bin/bin2c -n vf_scale_cuda_ptx -l` on the `.ptx`
  and rewrites `vf_scale_cuda_ptx[]` / `vf_scale_cuda_ptxLength` to FFmpeg's
  `ff_vf_scale_cuda_ptx_data[]` / `ff_vf_scale_cuda_ptx_len` in-process.

**Why `-ccbin` and `_NV_GLIBC_VERSION_GE_2_42=1`:** `nvcc -ptx` still requires a
host preprocessor. Rather than discover a host `gcc`/`clang` through `PATH`, the
action passes `-ccbin` pointing at our own declared launcher
`//third_party/libav:zig_ccbin_tool` (a `go_binary` built in the exec config).
The launcher execs the declared zig binary `@zig_sdk//:zig` (the host zig,
resolved by the toolchain extension) as `<zig> c++ -target <triple> "$@"`, with:

* `ZIG_LIB_DIR=<dir(zig)>/lib`,
* `ZIG_GLOBAL_CACHE_DIR` / `ZIG_LOCAL_CACHE_DIR` set to a cache directory
  created inside `TMPDIR` (the driver points `TMPDIR` at the action scratch
  directory), and
* only the driver-provided `HOME`/`TMPDIR`.

It never forwards the ambient environment and never touches a host path, so the
zig cache is action-local and fully hermetic.

The **preprocessing triple is the hermetic preprocessor target, not a
target-arch selector**: it is chosen from the launcher's own build (exec) arch —
`arm64` -> `aarch64-linux-gnu.2.41`, `amd64` -> `x86_64-linux-gnu.2.41` — so an
amd64 exec host preprocesses for x86_64 and an arm64 exec host for aarch64.
`LIBAV_ZIG_TARGET` overrides it for tests. The nvcc/bin2c exec tools are
selected separately from the exec platform, as described above. Version-probe
invocations (`--version`, `-dumpversion`, `-dumpmachine`) drop the `.2.41`
suffix because zig rejects it in that mode; the `-E`/PTX path keeps it.

Because an action may run on either an amd64 or an arm64 exec host, the rule
declares **both** arch-specific `_all_files` subsets of the shared zig `lib/`
tree:
`@@hermetic_cc_toolchain++toolchains+zig_config//:x86_64-linux-gnu.2.41_all_files`
and `...//:aarch64-linux-gnu.2.41_all_files` (plus the `@zig_sdk//:zig`
binary), so the union of headers is available on either exec host. Those
filegroups transitively declare the zig `tools/` symlinks (`c++`/`ar`/`ld.lld`
via compiler-files), but the action never executes them: the real `-ccbin` is
the `zig_ccbin_tool` launcher, which execs the declared `@zig_sdk//:zig`.

The define makes CUDA's `crt` headers use `__THROW` for `rsqrt` so host
preprocessing matches the zig glibc 2.41 headers; it affects host preprocessing
only. A fail-loud `os.Stat` check in the driver turns a missing launcher or zig
binary into an explicit error instead of a silent fallback.

Scratch files use `os.MkdirTemp`; there is no external-coreutils dependency. The
driver sets a minimal environment for **both** nvcc and bin2c: only `HOME` and
`TMPDIR` (the action's scratch directory), plus `CICC_PATH`/`PATH`/`LIBAV_ZIG`
for nvcc and `PATH` (the bin2c `bin/` directory alone) for bin2c. It never
forwards the ambient `PATH`, `HOME`, or `TMPDIR`, and never puts `/usr/bin` or
`/bin` on `PATH`. Only `bin2c`'s stdout becomes the `.ptx.c` artifact; its
stderr is captured only to enrich a failure message. The
full cudart/crt header trees, the nvcc `bin/` tree, the libnvvm tools, the zig
binary and both arch-specific `_all_files` subsets of the shared zig `lib/` tree
are declared action inputs so nvcc's sibling tools and the host preprocessor
exist in the sandbox.

The `-gencode` value is a build setting: `//third_party/libav:gencode`
defaults to `arch=compute_75,code=sm_75` (the only supported GPU is the
g4dn.xlarge / Tesla T4 at compute capability 7.5) and can be overridden with
`--//third_party/libav:gencode=arch=compute_90,code=sm_90`. `-O2` is fixed.

NVENC/NVDEC/CUVID consume the header-only `@nv_codec_headers//:ffnvcodec` and
`dlopen` the driver at runtime; nothing links cudart. `hwupload_cuda` is pure
C. Only `scale_cuda` needs nvcc.

## Known limitations

* `libavdevice` is not built (explicitly excluded, matching `build.sh`).
* The libraries are static C; `libfdk_aac` is a C++ dependency, so a C consumer
  links through the C++ driver (same as the FDK AAC package).
* `--disable-asm` forces `arch=c`; the per-arch `config.h` files are real
  configure outputs but no arch-specific assembly is compiled.
* The `scale_cuda` action defaults to `-gencode sm_75` (the `g4dn.xlarge` /
  Tesla T4), matching the out-of-band `build.sh` contract; override with
  `--//third_party/libav:gencode=...`.
* The committed `gen/{amd64,arm64}/config.h` probes were produced against glibc
  (the native gcc on arm64, an amd64 clang sysroot under qemu), while
  `--config=amd64` compiles the library with the hermetic zig **musl** toolchain.
  The resulting probe/target-libc split is intentional and benign today: the
  glibc-only paths the probes select (valgrind, `CONFIG_LINUX_PERF`,
  `HAVE_SYMVER_ASM_LABEL`) are gated off or unused, and the amd64 build and smoke
  test pass. Regenerating against musl would require running `configure` with
  the zig musl `CC` and the musl sysroot headers (`zig cc -target
  x86_64-linux-musl` plus `--sysroot`/`-isystem` from `@zig_sdk`), rerunning the
  qemu/binfmt probes under that musl image, then re-copying the config headers;
  it is not done here to avoid changing the frozen feature macros.
* No `core/` target consumes these libraries yet.
