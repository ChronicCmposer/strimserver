# esbuild (third_party/esbuild)

esbuild is an extremely fast JavaScript/CSS bundler and minifier, used for the
opencode plugin tooling. This package pins the npm artifacts by SHA-256 and
fetches them through Bazel-native repository rules.

## Pins

`third_party/esbuild/pin.json` is the single source of truth (npm tarball URL,
SHA-256, version, license, and optional binary packages). It records three
artifacts, all version **0.28.2** (MIT):

| npm package | URL | SHA-256 |
| --- | --- | --- |
| `esbuild` | `https://registry.npmjs.org/esbuild/-/esbuild-0.28.2.tgz` | `e045f94c...e19959a88` |
| `@esbuild/linux-arm64` | `https://registry.npmjs.org/@esbuild/linux-arm64/-/linux-arm64-0.28.2.tgz` | `a96dbfa4...f06402a7ec931596` |
| `@esbuild/linux-x64` | `https://registry.npmjs.org/@esbuild/linux-x64/-/linux-x64-0.28.2.tgz` | `9573bb22...d66b17267f4db84488f6` |

The npm packages contain no bundled native executable on Linux; npm's
postinstall normally resolves the matching optional `@esbuild/linux-*`
dependency. Here the `esbuild` module extension (`esbuild.bzl`) reads `pin.json`
and instantiates three repositories from it:

- `@esbuild` — the JavaScript API (`package.json`, `lib/main.js`,
  `lib/main.d.ts`, `bin/esbuild`);
- `@esbuild_linux_arm64` — the aarch64 native binary `bin/esbuild`;
- `@esbuild_linux_x64` — the x86_64 native binary `bin/esbuild`.

All three tarballs extract under `package/`, so the extension uses
`strip_prefix = "package"` and overlays `BUILD.esbuild` (JS API) or
`BUILD.esbuild_binary` (native binary). No host npm/curl/tar is involved.

## Targets

```sh
bazel build //third_party/esbuild:esbuild
bazel build //third_party/esbuild:esbuild_binary
```

- `//third_party/esbuild:esbuild` → `@esbuild//:esbuild` (filegroup of the JS
  package).
- `//third_party/esbuild:esbuild_binary` → `@esbuild_linux_x64//:esbuild` on
  amd64 targets and `@esbuild_linux_arm64//:esbuild` on arm64 targets (filegroup
  over the native executable).

The JavaScript API can be pointed at the native executable with
`ESBUILD_BINARY_PATH=$(rootpath //third_party/esbuild:esbuild_binary)` when a
Bazel action consumes it. No shipped image links esbuild; it is a build-time
tool for the opencode plugin.

## Bumping

Edit `third_party/esbuild/pin.json` (top-level `version`, `upstream`, `sha256`,
and every `binaries.<platform>` entry), then update the module extension
declarations only if the set of repositories changes. `tools/deps-pins` checks
the pin against the `esbuild` extension wiring in `MODULE.bazel`; `check-deps`
treats the npm tarball URL via the registry resolver.
