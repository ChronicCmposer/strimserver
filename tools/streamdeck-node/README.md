# tools/streamdeck-node: hermetic Stream Deck Node runtime

`//tools/streamdeck-plugin` runs the pinned official glibc Node 26.13.1 and the
published glibc Rollup addon, but neither may depend on runtime libraries from
the host filesystem. This package supplies their complete ELF runtime closure
through Bazel-declared inputs:

- The raw Node ELF comes from `@nodejs_linux_{amd64,arm64}//:node_bin`.
- The glibc loader and shared-library closure come from the pinned Debian donor
  snapshot in `third_party/debian/pin.json` (`libc6`, `libgcc-s1`,
  `libatomic1`, `libstdc++6`) via `deb_file`. The `node_runtime` rule lives in
  `rules/node_runtime.bzl`.
- `runtime_tree` assembles a single tree artifact containing `node`, the
  architecture loader at the root, and `lib/` with the loader plus `libc.so.6`,
  `libm.so.6`, `libpthread.so.0`, `libdl.so.2`, `libgcc_s.so.1`,
  `libatomic.so.1`, and `libstdc++.so.6`.
- `launcher` resolves the declared runtime directory from
  `STREAMDECK_NODE_RUNTIME` (runfiles-aware) and execs
  `ld-linux-<arch>.so.1 --inhibit-cache --library-path <runtime>/lib <runtime>/node <args...>`.
  It strips loader-control variables (`LD_*`, `GLIBC_TUNABLES`) and does not
  fall back to host libraries.

`//toolchains:streamdeck_node_toolchain` is a main-repo `nodejs_toolchain` passed directly to
`rollup_bin` (and inherited by `:build`); `version_test` receives the launcher
and runtime through Bazel `data`/args. The globally registered `rules_nodejs`
toolchains are left untouched.

`closure_test` reads the raw Node and Rollup `.node` ELF headers, asserts every
`DT_NEEDED` library and the interpreter exist in the declared runtime, then
runs the launcher under a clean-and-poisoned environment and checks Node
26.13.1's loaded shared objects all resolve inside that runtime directory.
