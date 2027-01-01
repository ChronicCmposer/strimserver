# libobs

This package pins the OBS Studio 33.1.0 source archive and exposes only the
`libobs` public headers needed to compile an OBS output plugin. Nothing in
`libobs` is compiled or linked here, and the package does not expose or link
the FFmpeg libraries bundled with the OBS source tree.

`pin.json` is the single source of truth for the archive URL, SHA-256, and
strip prefix. `MODULE.bazel` wires the `libobs` module extension in
`libobs-module-extension.bzl`, which downloads and extracts the archive,
applies `patches/obsconfig.patch`, and writes `BUILD.libobs` as the fetched
repository root `BUILD.bazel`.

`//third_party/libobs:headers` is a stable alias for the fetched `@libobs//:headers`
header-only C library. Its include root is the `libobs` directory, so plugin
sources include `<obs-module.h>` and `<obs-output.h>` as on a normal OBS build.

The patch adds the configure-generated `libobs/obsconfig.h`. The pinned
headers are GPL-2.0-or-later; see `NOTICE`.
