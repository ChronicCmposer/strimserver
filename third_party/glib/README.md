# third_party/glib: pinned hermetic GLib static inputs

This package provides the minimal pinned GLib compile and static-link closure
for QEMU 11.0.4's `x86_64-linux-user --static --disable-system --disable-docs
--disable-tools --disable-guest-agent --disable-werror` build on the hermetic
aarch64 LLVM toolchain. It never invokes host `pkg-config`, `gcc`, `g++`, or
`clang`, and it uses no host archive or extraction tools.

## Pinned closure

The pins live in [`pin.json`](pin.json) and point at the same Debian trixie
snapshot (`20261104T000000Z`) used by `//third_party/debian` and the
`@arm64_sysroot` cross sysroot:

| Debian package | Version | What is used |
| --- | --- | --- |
| `libgio-2.0-dev` | `2.84.4-3~deb13u5` | GLib headers, `glibconfig.h`, `libglib-2.0.a` |
| `libpcre2-dev` | `10.46-1~deb13u2` | `pcre2.h`, `libpcre2-8.a` |
| `libsysprof-capture-4-dev` | `48.0-2` | sysprof capture headers, `libsysprof-capture-4.a` |

Why this is the closure:

- QEMU's `--static` build sets `prefer_static`, which disables modules and
  rejects plugins, so QEMU requires only `glib-2.0 >= 2.66` (`meson.build`'s
  `glib_pc`); `gmodule` is `not_found`. With no system target, `have_system`
  is false and the `gio` probe is skipped, so `gio-2.0`/`gobject-2.0` are not
  part of the linux-user build.
- Debian's `glib-2.0.pc` has `Requires.private: sysprof-capture-4 >= 3.38.0,
  libpcre2-8 >= 10.32` and `Libs.private: -latomic -lm -pthread`.
  `libglib-2.0.a` references `pcre2_*_8` from `gregex.c.o` and
  `sysprof_clock`/`sysprof_collector_*` from `gmain.c.o`, `gthread.c.o`,
  `gspawn-posix.c.o`, and `gtrace.c.o`, so both static archives are required.
- The remaining link inputs (`libc.a`, `libm.a`, `libatomic.a`, `libgcc.a`,
  CRT objects, and kernel/glibc headers) come from
  `//tools/bazel:arm64_sysroot` (`@arm64_sysroot`). The target is aarch64, so
  the arm64 Debian packages are pinned.

`libglib2.0-dev` is a Debian metapackage; the actual headers and static
archives are shipped by `libgio-2.0-dev`. Only `libglib-2.0.a` is exposed from
that package; the unused gobject/gio/gmodule/gthread archives are discarded at
fetch time.

## Repository rule and layout

`glib.bzl` defines the `glib` repository rule, wired in `MODULE.bazel` as:

```starlark
glib = use_repo_rule("//third_party/glib:glib.bzl", "glib")
glib(name = "glib_arm64")
```

The rule reads and validates `pin.json` (snapshot prefix, URL basename
`<pkg>_<version>_arm64.deb`, 64-lowercase-hex SHA-256), downloads each `.deb`
with `ctx.download`, and extracts it with Bazel's native `ctx.extract` on the
ar archive and its `data.tar.*` member. It writes a generated `BUILD.bazel` and
verifies the expected files exist. There is no `ctx.execute`, host shell,
compiler, or `pkg-config` probe anywhere in the fetch or build path.

Generated layout:

- `include/` — GLib headers (`glib.h`, `glib/`, `gobject/`, `gio/`, `gmodule/`)
- `glibconfig/` — `glibconfig.h`
- `pcre2/include/` — PCRE2 headers
- `sysprof/include/` — sysprof capture headers
- `lib/` — `libglib-2.0.a`, `libpcre2-8.a`, `libsysprof-capture-4.a`
- `licenses/<package>/copyright` — Debian copyright files

## Exposed labels and flags

| Label | Meaning |
| --- | --- |
| `//third_party/glib:glib` | Main `cc_library`: GLib headers + `libglib-2.0.a` + transitive pcre2/sysprof static archives |
| `//third_party/glib:glib_headers` | Header-only GLib view (`include` + `glibconfig` include roots) |
| `//third_party/glib:pcre2_8` | `libpcre2-8.a` + PCRE2 headers |
| `//third_party/glib:sysprof_capture_4` | `libsysprof-capture-4.a` + sysprof capture headers |
| `//third_party/glib:static_archives` | The three pinned static `.a` files |
| `//third_party/glib:licenses` | Extracted Debian copyright files |

The `//third_party/glib:glib` target propagates everything a consumer needs
without `pkg-config`:

- compile include roots: `include` (`-I.../include`) and `glibconfig`
  (`-I.../glibconfig`)
- compile definition: `GLIB_STATIC_COMPILATION` (QEMU's static pkg-config
  workaround)
- static archives in dependency order: `libglib-2.0.a`, then
  `libpcre2-8.a` and `libsysprof-capture-4.a`
- link flags: `-latomic -lm -pthread` (the `glib-2.0.pc` `Libs.private` set)

For a static aarch64 binary built with the phase-02 hermetic toolchain, depend
on `//third_party/glib:glib` **and** `//tools/bazel:arm64_sysroot`, set
`linkstatic = True` and `linkopts = ["-static"]`, and mark the targets
`target_compatible_with = ["@llvm//constraints/libc:gnu.2.41"]` (built/tested
with `--config=hermetic_llvm`). `//third_party/glib:glib_smoke` is the
reference example; `//third_party/glib:glib_smoke_test` checks it is a static
aarch64 executable and runs it.

```sh
bazel build --config=hermetic_llvm //third_party/glib:glib_smoke
bazel test  --config=hermetic_llvm //third_party/glib:glib_smoke_test
```

## Provenance and licenses

The package retains Debian's license terms; see [`NOTICE`](NOTICE) for the
summary and `//third_party/glib:licenses` for the extracted copyright files.
GLib is LGPL-2.1-or-later (some files carry other terms), PCRE2 is
BSD-3-Clause with the binary library-like packages exception, and sysprof
carries the GPL/LGPL/BSD/public-domain terms listed in its Debian copyright.

## Refreshing the pin

Update the package versions, snapshot URLs, and SHA-256 values in `pin.json`
(all URLs must remain under the snapshot URI) and rebuild
`//third_party/glib:glib`. The repository rule fails loudly if the manifest or
extracted layout no longer matches what the generated `BUILD.bazel` expects.
