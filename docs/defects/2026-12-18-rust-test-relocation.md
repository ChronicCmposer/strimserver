# Phase 12 defect log — move inline Rust tests into sibling `_test.rs` files

Date: 2026-12-18
Scope: `core/v2/**/*.rs` inline `#[cfg(test)]` test modules moved to sibling
`_test.rs` files; existing separate test files (`runtime_test.rs`,
`main_tests.rs`, `core/v2/tests/*.rs`, third-party `*_test.rs`) left in place.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked all inline `#[cfg(test)]` modules under `core/v2` (39 modules across 37 files), verified production build and `//core/v2:all` software test suite pass, confirmed no inline test modules remain, and verified test-gated helpers in `log_bridge.rs`/`runtime.rs` remain production-safe compile-time-only hooks. |

## Verification evidence

- `bazel build //core/v2:v2_lib //core/v2:strimserver` — passes (after
  workspace-status bootstrap target build).
- `bazel test //core/v2:all --//core/v2:software_build=true --local_test_jobs=1 --test_output=errors`
  — passes (30/30 test targets).
- `bazel test //core/v2:v2_lib_test --//core/v2:software_build=true --test_arg=--list`
  — confirms test names/module paths for relocated modules.
- `rg -n '#\[cfg\(test\)\]|mod tests' --glob '*.rs' core/v2` — only `#[path]`
  module declarations and intentional test-gated helpers remain.
- `git diff --check` — clean; pre-existing dirty
  `tools/bazel/musl_tool_transition.bzl` untouched.

## Inventory notes

- All single-module files (`mod tests`) now use
  `#[cfg(test)] #[path = "<stem>_test.rs"] mod tests;`; `mod.rs` files use
  `<dir>_test.rs` (`config_test.rs`, `srt_test.rs`, `source_test.rs`,
  `supervisor_test.rs`).
- Single custom-named modules keep their original module name and file stem
  (`media/av.rs` → `media/av_test.rs` `mod wrapper_exercise_tests`;
  `media/mux_rtmp.rs` → `media/mux_rtmp_test.rs` `mod deadline_tests`).
- Multi-module files (`ffi/av/filter_graph.rs`, `src/control/metrics.rs`) place
  their modules inside the single sibling `_test.rs` under the `tests` module;
  test function names are unchanged.
- `core/v2/BUILD.bazel` needed no `srcs` edits: `v2_lib`'s `src/**/*.rs` and
  `ffi/**/*.rs` glob auto-includes the new files; explicit `strimserver` and
  `strimserver_main_test` targets do not reference relocated files.
