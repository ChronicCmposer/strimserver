# third_party/qemu: pinned hermetic QEMU x86_64-linux-user

This package provides QEMU 11.0.4's `x86_64-linux-user --static` emulator as
the Bazel target `//third_party/qemu:qemu-x86-64` (a hermetic-LLVM tool
wrapper around `@qemu//:qemu-x86-64`). The built binary is an aarch64 executable carrying
the `buildkit-direct-execve` patch series so it can run x86_64 guests and
intercept guest `execve` calls without `binfmt_misc`. The target is built with
the phase-02 hermetic `--config=hermetic_llvm` toolchain, the pinned
`@arm64_sysroot`, and the phase-03 hermetic GLib closure; no host `pkg-config`,
`gcc`, `g++`, `clang`, `curl`, `tar`, `meson`, `ninja`, or `patch` is used by
the Bazel fetch or build.

## Pin and provenance

- `pin.json` pins QEMU `11.0.4` from
  `https://download.qemu.org/qemu-11.0.4.tar.xz` with SHA-256
  `b099a10abe4a98ac1a53a4f52cb2367651ad9fcd1c0531beb14921f1524ca9ae` and
  `strip_prefix` `qemu-11.0.4`.
- `patches/` contains the seven `buildkit-direct-execve` patches as strict
  git unified diffs (preserving `diff --git` headers). They are derived from
  `tools/qemu/qemu-patches-11.0/` using
  `//tools/qemu-patch-convert:qemu-patch-convert`; patch `0004` has the
  QEMU 11.0.4 `loader_exec` context (`struct image_info` argument list) and
  clean-source hunk context adjustments. The converter strips mail headers
  and signatures while keeping the unified diff body; the raw converter test
  is `//tools/qemu-patch-convert:qemu_patch_convert_test`.
- `gen/` holds the committed configure/codegen outputs overlaid into `@qemu`:
  `config-host.h`, `config-poison.h`, `qemu-version.h`, `qemu-options.def`,
  `qemu-img-cmds.h`, `x86_64-linux-user-config-target.h`,
  `decode-insns.c.inc`, `syscall_64_nr.h`, `vdso.c.inc`, `gdbstub/gdbstub-xml.c`,
  `qapi/**`, `trace/**`, and `ui/shader/texture-blit-*.h`.
- `overlays.bzl` maps each generated destination in `@qemu` to its
  `//third_party/qemu:gen/...` label and also maps `sources.bzl` to
  `//third_party/qemu:sources.bzl`. `qemu_archive` in `qemu.bzl` downloads,
  extracts, applies `patches/` with Bazel `ctx.patch`, and writes every
  overlay with `ctx.file`/`ctx.read`; it never compiles or executes a host
  tool.
- `sources.bzl` holds the exact 293-source closure for `qemu-x86-64`, grouped
  by QEMU's meson libraries (`common`, `event_loop`, `hwcore`, `qemuutil`,
  `qom`, `user`, `target`). `BUILD.qemu` compiles those lists with the hermetic
  toolchain and explicit include/define sets, links `libglib-2.0.a` +
  `libpcre2-8.a` + `libsysprof-capture-4.a`, and produces a static aarch64 ELF.
- `guest-fixture` is a tiny static x86_64 ELF built from `guest-fixture.S`
  with the hermetic LLVM clang/lld (`--target=x86_64-linux-gnu -nostdlib
  -static -fuse-ld=lld -Wl,--build-id=none`) and used by the smoke test.

## Labels and commands

| Label | Meaning |
| --- | --- |
| `//third_party/qemu:qemu-x86-64` | Hermetic-LLVM platform-transition wrapper for `@qemu//:qemu-x86-64` (usable as an exec tool) |
| `@qemu//:qemu-x86-64` | The static aarch64 QEMU x86_64-linux-user binary |
| `//third_party/qemu:qemu_smoke_test` | Go smoke test: static aarch64 ELF, `safe_execve` marker, `--version` `11.0.4`, and x86_64 guest fixture execution |
| `//third_party/qemu:guest-fixture` | x86_64 test guest ELF |
| `//third_party/qemu:pin.json` | QEMU source archive pin |
| `//third_party/qemu:overlays.bzl` | Generated overlay destination map |
| `//third_party/qemu:sources.bzl` | Generated explicit source lists |
| `//tools/qemu-overlay:qemu-overlay` | Maintenance tool that regenerates `gen/`, `overlays.bzl`, `sources.bzl` |
| `//tools/qemu-patch-convert:qemu-patch-convert` | Maintenance tool that converts git format-patch mail files to Bazel unified diffs |

Build and test with the hermetic LLVM configuration (the target carries
`target_compatible_with = ["@llvm//constraints/libc:gnu.2.41"]` and depends on
the arm64-only GLib/sysroot targets):

```sh
bazel build --config=hermetic_llvm //third_party/qemu:qemu-x86-64
bazel test  --config=hermetic_llvm //third_party/qemu:qemu_smoke_test
```

Equivalent platform/toolchain labels are
`//tools/bazel:linux_arm64_hermetic_llvm` and
`@llvm//toolchain:linux_aarch64_to_linux_aarch64` with
`@arm64_sysroot`; GLib inputs are `//third_party/glib:glib` (which propagates
`GLIB_STATIC_COMPILATION`, include roots, the three static archives, and
`-latomic -lm -pthread`) and `//tools/bazel:arm64_sysroot`.

## Feature set and QEMU configure parity

The overlay was generated from a throwaway out-of-tree QEMU configure with the
existing feature flags:

```
--target-list=x86_64-linux-user --static --disable-system --disable-docs \
--disable-tools --disable-guest-agent --disable-werror
```

The build script's 8.2.2-only `sched_attr` source edit is not applicable to
11.0.4 and is not applied. QEMU's configure unconditionally asks pkg-config
for `zlib`, although the `x86_64-linux-user` link closure does not include any
zlib source or archive (zlib is only used by block/migration/ui modules that
are not built); the throwaway generation environment supplied configure-only
metadata for that probe. The generated `config-host.h` and source lists are
committed so the Bazel build needs neither meson, ninja, python, pkg-config,
nor a compiler probe.

## Regenerating the overlay

This is an out-of-band maintenance procedure; nothing below runs during a
Bazel fetch or build:

1. Extract the pinned QEMU 11.0.4 source archive (verify the `pin.json`
   SHA-256) into a throwaway directory and apply `third_party/qemu/patches/`
   in filename order with `patch -p1` or equivalent.
2. Configure out of tree with the exact flags above plus the hermetic LLVM
   clang and pinned GLib/sysroot inputs, then run `ninja qemu-x86_64` so the
   configured tree contains the generated QAPI/trace/version/decodetree/vdso
   files and objects. (QEMU configure needs a Python 3 with its vendored meson
   wheel and a working ninja.)
3. Regenerate the committed overlay and source lists:

   ```sh
   bazel run //tools/qemu-overlay:qemu-overlay -- \
     -qemu-build /path/to/qemu-build \
     -qemu-source /path/to/qemu-11.0.4 \
     -ninja /path/to/ninja \
     -out third_party/qemu
   ```

   Add `-check` to verify the committed `gen/`, `overlays.bzl`, and
   `sources.bzl` match the configured tree without writing. The tool derives
   the 293-source closure from `ninja -t commands qemu-x86_64`, copies the
   generated files, and writes the deterministic overlay map.
4. To refresh the patch series from `tools/qemu/qemu-patches-11.0/`, run
   `bazel run //tools/qemu-patch-convert:qemu-patch-convert -- -in-dir
   tools/qemu/qemu-patches-11.0 -out-dir /tmp/qemu-patches`, rebase any
   version-specific hunk as done for `0004` on 11.0.4, and copy the result to
   `third_party/qemu/patches/`. Verify the series applies cleanly with Bazel
   `ctx.patch` by fetching `@qemu`.

## Provenance and licenses

See [`NOTICE`](NOTICE). QEMU's upstream `COPYING` and `COPYING.LIB` remain in
the fetched source tree; generated overlay files retain QEMU's source
licenses, and the GLib/PCRE2/sysprof Debian copyright notices are exposed by
`//third_party/glib:licenses`.
