# Phase 13 defect log — update stackctl binary across repos, commit loop changes, and push

Date: 2026-12-18
Scope: `MODULE.bazel`, `MODULE.bazel.lock`, stackctl version-pin fixtures
(`tools/check-deps/testdata/expected-pins.json`, `expected-pins.md`), and
version-pin docs (`deploy/aws/README.md`, `deploy/aws/.env.example`,
`AGENTS.md`) in strimserver; final commit/push of all Phase 01–13 work.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked stackctl v0.4.0 tag commit (`74cbc6856fb9d1f02ad4e75755c71868c3bec9fd`), MODULE.bazel pin/comment, refreshed MODULE.bazel.lock (`bazel mod deps --lockfile_mode=update`), expected-pin fixtures/table, and version docs; all stackctl version references in maintained files now read 0.4.0/v0.4.0. |

## Upgrade and verification evidence

- Stackctl source: `/var/lib/opencode/dev/stackctl`; `VERSION` = `0.4.0`,
  `git rev-parse v0.4.0^{commit}` =
  `74cbc6856fb9d1f02ad4e75755c71868c3bec9fd`.
- `bazel run //deploy/aws:stackctl -- --version` → `stackctl 0.4.0 (spec rev 9)`.
- `bazel test //tools/check-deps:expected_pins_values_test
  //tools/check-deps:check_deps_test //deploy/aws/... --test_output=errors`
  — 13/13 test targets pass.
- `MODULE.bazel.lock` refreshed; new `@@stackctl+` workspace-tools extension
  entry and updated libaws usages digest recorded.
- `git diff --check` — clean; pre-existing unrelated dirty file
  `tools/bazel/musl_tool_transition.bzl` left uncommitted and untouched.

## Commit and push result

- Committed all loop-produced Phase 01–13 changes (including the Go stackctl
  wrapper, GPU timing fix, Rust test relocation, and stackctl v0.4.0 upgrade);
  excluded `tools/bazel/musl_tool_transition.bzl`.
- Pushed branch `dev` to configured remotes `origin` and `github` (verified
  remote refs match local HEAD).
