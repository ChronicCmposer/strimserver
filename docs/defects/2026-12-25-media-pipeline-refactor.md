# Media pipeline refactor defect log — SourceSegment and OutputTimeline

Date: 2026-12-25

Scope: `core/v2/src/runtime.rs` and its split child modules,
`core/v2/src/runtime_test.rs` and its split child test modules,
`core/v2/src/media/output_timeline.rs`, `core/v2/src/media/output_timeline_test.rs`,
`core/v2/BUILD.bazel`, and `core/v2/tests/discontinuity_test.rs`.

| ID | Severity | Category | Location | Status | Evidence | Fix / Next action |
|----|----------|----------|----------|--------|----------|-------------------|
| 01 | Medium | Build environment (pre-existing) | rules_rust `process_wrapper` exec tool | Open (pre-existing; outside repo scope) | Host libc is 2.36; the repository-cache `process_wrapper` tool requires `GLIBC_2.39`, so Bazel Rust actions fail at exec time before the refactor. Verification used the repository-local donor libc with a cache-local `process_wrapper` wrapper; the repository cache was restored afterward. | Rebuild `process_wrapper` against the host libc or replace it with a repository-owned toolchain wrapper. No `/tmp/opencode` shim is kept or added to the repo. |
| 02 | Medium | Test flakiness (pre-existing) | `core/v2/src/runtime/software_pipeline_test/group_1.rs:308` (`d138_run_media_adopts_and_retains_a_live_publisher`) | Open (pre-existing) | Unmodified HEAD also failed this test at `runtime_test.rs:900:17` (`a retained publisher must be reusable, not rejected (D138)`). Refactor verification produced both outcomes: full `//core/v2:all` runs recorded 29/30 failing D138 and 30/30 passing; a final `--nocache_test_results` run recorded 98 passed, 1 failed (D138) after the test file split. | Investigate the retained-publisher timing/handshake race separately. Excluded from this refactor. |
| 03 | Minor | Naming cleanup | `core/v2/src/media/output_timeline.rs`, `core/v2/src/runtime.rs`, `core/v2/src/runtime_test.rs` | Fixed | Renamed `media/rebase.rs` to `media/output_timeline.rs` with matching `OutputTimeline` API references; `rg -n -i "epoch"` over the runtime and timeline files is clean after segment terminology updates. | No further action. |
| 04 | Medium | Maintainability | `core/v2/src/runtime.rs` (2,930 lines / 2,733 SLOC before), `core/v2/src/runtime_test.rs` (5,016 lines / 4,619 SLOC before) | Fixed | Split runtime into `pipeline.rs` (562), `supervisor.rs` (653), `segment.rs` (117), `media_loop.rs` (737), `trace_support.rs` (211), `drain.rs` (349), plus root `runtime.rs` (134 SLOC). Split tests into `runtime_test.rs` (146), `software_pipeline_test.rs` helpers (820), five test groups (589–683 each), and timer test modules (14 and 451). Largest SLOC file is now 820. | No further action. |

## Verification evidence

- `git diff --check` — clean.
- `bazel build //core/v2:all --//core/v2:software_build=true` — build completed successfully after the module and test-file split (59 targets).
- `bazel test //core/v2:v2_lib_test --//core/v2:software_build=true` — passes.
- `bazel test //core/v2:discontinuity_test --//core/v2:software_build=true` — passes.
- `bazel test //core/v2:strimserver_main_test --//core/v2:software_build=true` — 98 passed, 1 failed (`d138_run_media_adopts_and_retains_a_live_publisher`, pre-existing flake above).
- `bazel test //core/v2:all --//core/v2:software_build=true --local_test_jobs=1` — reported 29/30 and later 30/30 across runs because of D138; all other targets pass.
- Source checks: no added comments in the refactor diff; telemetry JSON field names and schema preserved; `SourceSegmentId` reuses the internal generation counter; telemetry continues to emit the existing `generation` field.
