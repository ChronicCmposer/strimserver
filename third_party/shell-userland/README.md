# third_party/shell-userland: pinned test-only static userland

This directory pins the static shell and utility bundle that hermetic deploy
tests use in place of host `bash`, host coreutils, and host command shims. The
bundle contains only the pinned Bash and BusyBox executables extracted from
Debian snapshot packages for `amd64` and `arm64`.

This bundle is **test-only**: do not add it to deployment tarballs,
`//:package_all`, or production runtime paths.

## Pins

Snapshot: `20261104T000000Z`
(`https://snapshot.debian.org/archive/debian/20261104T000000Z`).

| Package | Version | Extracted binary | amd64 SHA-256 | arm64 SHA-256 |
| --- | --- | --- | --- | --- |
| `bash-static` | `5.3-4` | `usr/bin/bash-static` | `95fcd8c7ad1adf50b2ef891cbd3def36df341ff3df4b0c599bf457ff5db9965d` | `5fa20b66b866e2c24c82081a47773104fda049a8110ae9d18300ec4f0bbc33cc` |
| `busybox-static` | `1.38.0-3+b1` | `usr/bin/busybox` | `26801f17e6c88e813be104effc0ea3b43d912bd59ca6295fcd1260528ebb4d41` | `968d1aa8f579fa1ac59c26afa365454369e13cf29848e6400b50028fed0ffda0` |

`pin.json` is the single source of truth for the exact package URLs, versions,
extracted binary paths, and SHA-256 checksums. The repository rule validates
the manifest before downloading anything and fails closed on a missing package,
a bad URL basename, an invalid checksum, a missing `data.tar` member, or a
missing expected binary.

Both extracted binaries have no `PT_INTERP` program header and no `DT_NEEDED`
entries, so they run without a host dynamic loader or host shared libraries.

## Exposed targets

`MODULE.bazel` creates the external repository `@shell_userland`:

```starlark
shell_userland = use_extension("//third_party/shell-userland:shell_userland.bzl", "shell_userland")
use_repo(shell_userland, "shell_userland")
```

- `@shell_userland//bash-static/amd64:bin` and
  `@shell_userland//bash-static/arm64:bin` expose the extracted
  `usr/bin/bash-static` file.
- `@shell_userland//busybox-static/amd64:bin` and
  `@shell_userland//busybox-static/arm64:bin` expose the extracted
  `usr/bin/busybox` file.
- `//third_party/shell-userland:bin` is the arch-selecting staging target for
  tests. Its runfiles tree is the package's `bin/` directory:
  - `bin/bash` — pinned static Bash.
  - `bin/busybox` — pinned static BusyBox.
  - `bin/sh` — symlink to `bin/bash`.
  - `bin/<applet>` — symlink to `bin/busybox` for the bundled applets below.

Bundled BusyBox applets:

```text
awk basename cat chmod chown cmp cp cut date dirname env find grep head
hostname id install ln ls mkdir mktemp mv od realpath rm rmdir sed seq
sha256sum sleep sort stat tail tar tee test timeout touch tr uname wc which xz
```

- `//third_party/shell-userland:shell_userland_smoke_test` — Go smoke test.
  It checks the pin metadata, staged layout, static ELF properties, and runs
  staged Bash and representative applets with `PATH` containing only the
  staged `bin/` directory and temporary `HOME` and `TMPDIR`.

Example test wiring:

```starlark
go_test(
    name = "my_deploy_test",
    srcs = ["my_deploy_test.go"],
    data = ["//third_party/shell-userland:bin"],
)
```

Resolve the runtime directory from `TEST_SRCDIR` and `TEST_WORKSPACE` at
`third_party/shell-userland/bin`. Do not resolve a host shell or host utility.

## Deliberate gaps

The bundle prefers the smallest common static utility set. It intentionally
does not cover fake/system boundary commands or shell-harness shims; the
hermetic deploy tests supply or stub these through `//tools/deploytest` and its
Go fake-command binary instead:
`sudo`, `systemctl`, `journalctl`, `ctr`, `containerd`, `runc`, `nvidia-*`,
`rpm`, `dnf`, `curl`, `wget`, `openssl`, `python3`, `fish`, `aws`, `ssh`, `ip`,
`ss`, `flock`, `pgrep`, `pkill`, `fuser`, `mountpoint`, `blkid`, `findmnt`,
`mkfs.ext4`, `mount`, `umount`, `lsblk`, `swapon`, `setpriv`, `cpio`,
`rpm2cpio`, `lsmod`, `modprobe`, `rmmod`, `modinfo`, and `depmod`.

Current production scripts also use GNU options that BusyBox 1.38.0 does not
implement. Hermetic tests avoid them or route the command through a compatible
handler in `//tools/deploytest` without changing deployed behavior:

- `realpath -m` / `realpath -e` / `realpath --` (`deploy/aws/lib/deploy.sh`,
  `deploy/aws/stackctl-setup.sh`). The bundled `realpath` works only for an
  existing path without options; `//tools/deploytest` provides a
  GNU-compatible `realpath` handler.
- `tee --output-error=warn` (`deploy/aws/deploy.sh`). The bundled `tee`
  supports `-a`, `-i`, and output files only.
- `sha256sum --check` (`deploy/aws/fish-deploy.sh`). The bundled `sha256sum`
  verifies checksum files through `-c`/`-s` only, not the GNU long option.
- `swapon --show` and `lsblk -dnrno` / `lsblk -P` (`deploy/aws/stackctl-setup.sh`).
  Their applets are not bundled.
- `xz` compression and `tar -cJf` (the Debian BusyBox applet only decompresses
  `.xz`); tests that need an `.xz` fixture provide a prebuilt archive or
  generate it in Go.

Basic `find -P`, `grep`, `sed -E`, `awk`, `stat -c`, `mktemp`, `timeout`,
`tar -cf`/`tar -xf`/`tar -xJf`, `xz -d`/`xz -t`, `sha256sum`, `tee -a`,
`od -An -v -tx1`, and the Bash features used by the deploy scripts are
available.

## Refreshing a pin

Edit `pin.json`, keep all URLs under the snapshot prefix and every package
filename in the form `<pkg>_<version>_<arch>.deb`, then run:

```bash
bazel test //third_party/shell-userland:shell_userland_smoke_test
```

See `NOTICE` for the package license notices.
