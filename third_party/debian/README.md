# third_party/debian: pinned Debian donor packages

The FROM-scratch OCI images consume Debian trixie runtime packages from the
fixed snapshot `20261104T000000Z`. The packages are pinned directly in
[`pin.json`](pin.json): every entry records the Debian package version, and for
both `amd64` and `arm64` the exact `snapshot.debian.org` URL and SHA-256.
There is no apt/dpkg dependency and no rules_distroless manifest; the repository
rule in [`debian_donors.bzl`](debian_donors.bzl) downloads each pinned `.deb`,
verifies its SHA-256, and extracts it with Bazel's native archive extractor
(`ctx.extract` on the `.deb` ar archive, then on its `data.tar.*` member). No
host `ar`, `tar`, `xz`, `gzip`, `cp`, `grep`, or apt tool is invoked.

`MODULE.bazel` wires the rule as:

```starlark
debian_donors = use_repo_rule("//third_party/debian:debian_donors.bzl", "debian_donors")
debian_donors(name = "debian_donors")
```

## Snapshot and package table

Snapshot: `20261104T000000Z` (`https://snapshot.debian.org/archive/debian/20261104T000000Z`).
All kept packages are pinned for both architectures; `pin.json` carries the
authoritative URL and SHA-256 for each package/arch pair.

| Package | Version | Arches | Consumers |
| --- | --- | --- | --- |
| `binutils-x86-64-linux-gnu` | `2.44-3` | amd64, arm64 | `//core:amd64_strip_bin` (amd64 variant used by the cross-strip genrule) |
| `busybox-static` | `1.37.0-6+b9` | amd64, arm64 | `//core:busybox_bin` |
| `coreutils` | `9.7-3` | amd64, arm64 | `//core:nice_bin` |
| `dash` | `0.5.12-12` | amd64, arm64 | `//core/controller:dash_as_sh` |
| `libatomic1` | `14.2.0-19` | amd64, arm64 | `//tools/streamdeck-node:*` (Stream Deck plugin Node/Rollup closure) |
| `libbinutils` | `2.44-3` | amd64, arm64 | `//core:amd64_strip_libbfd` (amd64 variant) |
| `libc6` | `2.41-12+deb13u4` | amd64, arm64 | `//core:*_so`, `//core/controller:*`, `//core/controller/c:codegen_*`, `//core/v2:v2_*`, `//tools/streamdeck-node:*` |
| `libfdk-aac2t64` | `2.0.3-1` | amd64, arm64 | `//core:libfdk_aac_real` |
| `libgcc-s1` | `14.2.0-19` | amd64, arm64 | `//core:amd64_strip_libgcc_s` (amd64 variant), `//tools/streamdeck-node:*` |
| `libsframe1` | `2.44-3` | amd64, arm64 | `//core:amd64_strip_libsframe` (amd64 variant) |
| `libstdc++6` | `14.2.0-19` | amd64, arm64 | `//tools/streamdeck-node:*` (Stream Deck plugin Node/Rollup closure) |
| `libzstd1` | `1.5.7+dfsg-1` | amd64, arm64 | `//core:amd64_strip_libzstd` (amd64 variant) |
| `zlib1g` | `1:1.3.dfsg+really1.3.1-1+b1` | amd64, arm64 | `//core:amd64_strip_libz`, `//core/controller/c:codegen_libz_amd64` (amd64 variant) |

### Packages intentionally dropped from the former apt set

- `gettext-base` — no image consumes `envsubst`; the C controller (`envfile.c`)
  implements template expansion directly. The legacy v1 scratch image that
  once shipped it no longer accesses the package.
- `ca-certificates` — the v2 images ship the PEM bundle built from the pinned
  `third_party/ca-certificates` certdata pin, not the Debian package's files.

Everything else that was directly listed in the former `apt.install` set is
retained.

## Exposed targets

The single generated repository `@debian_donors` mirrors the former `@trixie`
label shape:

- `@debian_donors//<pkg>:data` — `alias` selecting `//<pkg>/amd64:data` on
  x86_64 targets and `//<pkg>/arm64:data` on aarch64 targets.
- `@debian_donors//<pkg>/<arch>:data` — a `filegroup` of the extracted package
  tree (paths relative to `/`, modes and symlinks preserved by Bazel's native
  extractor). `tools/bazel/deb_file.bzl` selects the requested member path from
  this filegroup and copies it with its mode preserved (via the pure-Go
  `//tools/deb_file:deb_file` tool).

The extraction rules `tools/bazel/deb_extract.bzl`, `tools/bazel/amd64_sysroot.bzl`
and `tools/bazel/tarball_strip_symlinks.bzl` also use Bazel-native extraction and
file deletion rather than host `ar`/`tar`/`grep`/`cp`/`find`.

## Refreshing a pin

Edit the affected package's `version`, `amd64`/`arm64` `url`, and `sha256` in
`pin.json` (all URLs must remain under the snapshot URI), then build the
affected targets. The repository rule validates the manifest (snapshot,
upstream prefix, URL basename, 64-hex SHA-256) before downloading anything.
