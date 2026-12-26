# @opencode/plugin (third_party/opencode-plugin-sdk)

This package pins the OpenCode V2 host plugin SDK, `@opencode/plugin`, at
version **2.6.7** (MIT), matching the OpenCode v2.6.7 host.

## Pin

`third_party/opencode-plugin-sdk/pin.json` is the single source of truth:

- upstream: `https://registry.npmjs.org/@opencode/plugin/-/plugin-2.6.7.tgz`
- sha256: `d70e33bc070696ed6d53cc11bcc4de796068fadca490e706d84f48a815ed75d5`
- license: MIT (package.json; the tarball ships no LICENSE file, so
  `LICENSE` is the MIT text from the upstream opencode repository at `v2.6.7`)
- strip prefix: `package` (npm tarball layout)

`MODULE.bazel` fetches it with `http_archive(name = "opencode_plugin_sdk", ...)`
and overlays `BUILD.opencode_plugin_sdk`, which exposes `package.json` plus the
complete published `dist/**` ESM entries and declarations as the
`opencode_plugin_sdk` filegroup. The in-repo target
`//third_party/opencode-plugin-sdk:opencode_plugin_sdk` aliases it.

## Usage and dependency boundary

```python
deps = ["@opencode_plugin_sdk//:opencode_plugin_sdk"]
```

The package.json `exports` map provides the Promise API at
`dist/promise/index.js`, the Effect API at `dist/effect/index.js`, the host
loader at `dist/host.js`, TUI entrypoints at `dist/tui/index.js`, and generated
`gui-experimental/*` authoring files.

Its runtime dependencies (`effect` 4.1.0, `@ai-sdk/provider` 3.0.19,
`@opencode/ai`, `@opencode/client`, `@opencode/protocol`, `@opencode/schema`,
and `@opencode/util` at 2.6.7) are supplied by the OpenCode v2.6.7 host when
loading a plugin; they are not vendored here. Per the upstream package README,
do not bundle `effect` or `@opencode/plugin` into a plugin: OpenCode resolves
those imports to the host's runtime module instances.

## Compatibility

`@opencode/plugin` 2.6.7 is the SDK shipped with and consumed by OpenCode
v2.6.7. The older v1 SDK (`@opencode-ai/plugin` 1.19.x) uses a different plugin
entry shape and tool API and is not loadable by OpenCode v2.6.7.

## Bumping

Update `name`, `version`, `upstream`, and `sha256` in
`third_party/opencode-plugin-sdk/pin.json`, then update the matching `url` and
`sha256` in `MODULE.bazel`. `tools/deps-pins/third_party_npm_pins_test.go`
guards that the two stay in sync; `check-deps` resolves the npm registry
tarball URL to the latest published version.
