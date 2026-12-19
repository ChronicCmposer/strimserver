# Phase 01 defect log — Strimserver CLI per-step compact [stats] format

Date: 2026-12-19
Scope: compact `[stats]` formatting for per-step assistant/tool output in `core/cli/src/stats.rs` and `core/cli/src/session.rs`, plus `core/cli/tests/stats_test.rs` and `core/cli/tests/session_integration_test.rs`.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked assistant/tool line shapes and field order, optional-field omission, money 4-decimal trimming and `$0` cost, total/reasoning fallbacks, newline termination without headers or extra blank lines, removal of `first_token`/ttft and post-step `renderer.blank_line()` calls, unchanged summary behavior, clean `git diff --check`, and preservation of unrelated files. |
| 01-01 | Minor | Test coverage | fixed | Read-only review (`defiant-harlequin-starfish`) found the `reasoning_tokens == 0` fallback to `opencode.tokens.reasoning` was not exercised by per-step tests | A regression in `effective_reasoning` fallback would not be caught. | Added `assistant_step_reasoning_falls_back_to_opencode_tokens` to `core/cli/tests/stats_test.rs`; reran `bazel test //core/cli:stats_test //core/cli:session_integration_test` (2/2 pass). |
| 01-02 | Minor | Test coverage | fixed | Read-only review found integration assertions used `contains` and would not catch a reintroduced post-step `renderer.blank_line()` | Extra blank lines after per-step stats could return without a failing test. | Added `!out.contains("req=resp-0\n\n\n")` and `!out.contains("ok\n\n\n")` assertions in `multi_turn_tool_loop_streaming_stats_and_reasoning_replay`; reran both test targets (2/2 pass). |

## Phase 02 defect log

Date: 2026-12-19
Scope: compact `[stats]` session summary, quota usage, and per-tool aggregate output in `core/cli/src/stats.rs`, summary write paths in `core/cli/src/session.rs`, and summary/usage/tools expectations in `core/cli/tests/stats_test.rs` and `core/cli/tests/session_integration_test.rs`.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked summary key names/order and zero-session values, 4-decimal trimmed cost/allowance with `$0` cost and absent `allowance`/`billing` omission, `[stats] usage` percent/status/reset layout and `unavailable (<reason>)` fallback, `[stats] tools` aggregate/none format, newline termination with no indentation or `──` headers, single newline in `finish_without_client` (regression test `aborted_startup_summary_has_single_trailing_newline` added for the review test-gap note), preserved leading blank line in `finish_graceful`, unchanged `renderer.stats()` TTY/off-TTY behavior, unchanged phase-01 per-step format, clean `git diff --check`, and untouched unrelated files. |

## Phase 03 defect log

Date: 2026-12-19
Scope: regression sweep and final verification of the complete compact `[stats]` output across `core/cli/src/stats.rs`, `core/cli/src/session.rs`, `core/cli/src/render.rs`, and `core/cli/tests/{stats_test,session_integration_test,render_test}.rs`.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Swept the live repo (excluding `.ralph` artifacts and historical defect logs) for stale old-format references (`── assistant step`, `── tool step`, `── session summary`, `tokens  in`, `turns .* assistant steps`, `usage   rolling`, `tools   `); only intentional negative assertions remain (`core/cli/tests/session_integration_test.rs:695-696`). Verified exact assistant/tool/summary/usage/tools line shapes and field order, optional-field omission, always-present `cost`, 4-decimal money trimming (`$0`, `$0.005`, `$0.0055`), zero-session summary values, newline termination with no headers/indentation/extra post-step blank lines, preserved leading blank line in `finish_graceful`, single trailing newline in `finish_without_client`, unchanged `renderer.stats()` TTY/off-TTY behavior, and clean `git diff --check`. `bazel test //core/cli/...` → `17 tests pass`, exit 0; `bazel test --nocache_test_results //core/cli/...` → `Executed 17 out of 17 tests: 17 tests pass.`, exit 0. Independent read-only review (`industrial-apricot-gibbon`, `code-review` all 4 layers): **APPROVE**, no Critical/Major findings. |
| 03-01 | Minor | Style / maintainability | logged open (non-defect) | Independent review noted duplicated optional allowance/billing append pattern (`core/cli/src/stats.rs:217-232` and `core/cli/src/stats.rs:276-283`) | A small shared helper could prevent the step and summary paths from drifting; current behavior matches both target formats. | No code change in this verification sweep (no real defect, scope constraint); noted for future cleanup. |
| 03-02 | Minor | Test coverage | logged open (non-defect) | Independent review noted multi-turn integration assertions at `core/cli/tests/session_integration_test.rs:687-704` reject double blank lines but rely on unit tests for exact per-step framing | Integration test does not directly assert single-newline termination of each per-step line; exact line shapes are asserted in `core/cli/tests/stats_test.rs`. | No code change in this verification sweep; unit exact-string tests cover the format while integration tests cover the loop, shutdown, TTY, and aborted-startup paths. |
