# Defect Log — strimserver-release plugin and bump_version integration (2026-12-25)

Scope reviewed: `.opencode/plugins/strimserver-release/`, its Go/Rust-free
Bazel verification package, `third_party/workspace-tools/`, root `BUILD.bazel`,
`.bazelrc`, `Makefile`, `README.md`, and the workspace-tools pin bumps in
`cboyle.dev`, `harness`, `linters`, and `stackctl`.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|-------------------------|
| D-1 | Info | layout | fixed | `tools/opencode-release-plugin/` removed; `.opencode/plugins/strimserver-release/{BUILD.bazel,node_test.go,bundle_test.go,helpers_test.go,*.test.ts}`; `bazel test //.opencode/plugins/strimserver-release:node_test //.opencode/plugins/strimserver-release:bundle_test` passed. | Plugin verification/build tooling initially lived in a top-level `tools/opencode-release-plugin` directory instead of with the plugin. | Moved all verification sources and the Bazel package into the plugin directory; no top-level `tools/opencode-release-plugin` remains. OpenCode discovery sees the directory as one plugin rooted at `index.ts`; host logs confirm only `index.ts` is loaded. |
| D-2 | Medium | release tooling | fixed | `workspace-tools` commit `6a4242e` tagged `v0.1.2`; archive assets uploaded to GitHub; `bazel build //:bump_version //third_party/workspace-tools:workspace_status //third_party/workspace-tools:publish` passed; `bazel run //:bump_version -- patch` rejected the dirty tree with exit 1. | `scripts/bump-version.sh` was a shell script and the pinned workspace-tools `v0.1.1` archive only supplied `workspace_status` and `publish`. | Added the C hermetic `bump_version` binary to workspace-tools `v0.1.2`, updated strimserver pins/overlay/materialized target, replaced the root `sh_binary` with a `//:bump_version` alias, deleted `scripts/bump-version.sh`, removed the Makefile `bump-version` target, and bumped the four consumer repo pins. |
| D-3 | Info | build_config | fixed | `.bazelrc` diff removes only `build --disk_cache=~/.cache/strimserver-bazel-cache`; no `--repository_cache` line was present. | The repository used a local disk cache even though builds should use remote cache/execution. | Removed the local disk-cache line; remote cache/execution remains via the user `~/.bazelrc.remote` try-import. |
| D-4 | Low | verification (pre-existing) | deferred | `//tools/check-deps:extractorimpl_test` (`TestExtractVendoredPinsRealRepo`) expects 72 pins; `third_party/rust/pins.json` no longer contains `ra_ap_rustc_lexer`, `unicode_properties`, or `unicode_xid` (removed in `e98a222`), so extraction reports 69. | Stale test expectation unrelated to the plugin/pin work; only the two new npm pin expectations were added by this task. | Deferred; update `vendored_test.go` expected map to the current `pins.json` content in a separate hygiene change. |
| D-5 | Info | verification environment | noted | `cboyle.dev`: `bazel test //third_party/workspace-tools:pin_contract_test` cannot analyze because the repo auto-configures host gcc and this container has no gcc. `harness`/`linters` `bazel build //third_party/workspace-tools:all` and `stackctl` `pin_test` passed. | Consumer-pin test blocked by pre-existing cboyle.dev Bazel C-toolchain auto-configuration in the host environment. | Pin JSON was checked manually against the pincontract rules (keys, arch/name, v0.1.2 URL convention, lowercase sha256, empty strip_prefix); rerun the Bazel test in an environment with cboyle.dev's intended toolchain. |

Verification summary:

- `workspace-tools`: `bazel test //...` — 13/13 passed (recorded in `docs/defects/2026-12-25-bump-version.md`).
- `strimserver`: plugin `node_test` and `bundle_test` passed; `//:bump_version`,
  `//third_party/workspace-tools:workspace_status`, and `:publish` built from the
  v0.1.2 archives.
- `strimserver` pin/check tests passed with `--strategy=TestRunner=local`
  (required for the `no-sandbox` live-workspace tests): `//tools/deps-pins:pins_test`,
  `//tools/check-deps:expected_pins_values_test`,
  `//tools/hermetic-baseline:hermetic_baseline_test`, and `//tools/check-deps`
  tests other than the pre-existing D-4 failure.
- Consumer repos: `harness` and `linters` workspace-tools builds passed;
  `stackctl //third_party/workspace-tools:pin_test` passed; `cboyle.dev`
  blocked by D-5.
- Workspace-tools `v0.1.2` release body and both architecture archives were
  published to GitHub before the strimserver pins were fetched successfully.
