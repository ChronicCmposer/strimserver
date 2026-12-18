# Phase 13 defect log — verify Go stackctl wrapper, commit loop changes, push

Date: 2026-12-18
Scope: `MODULE.bazel`, `MODULE.bazel.lock`, stackctl version docs/pin
fixtures, wrapper verification, and commit/push of loop changes in strimserver.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| DEF-13-1 | Medium | Version pin regression | Fixed | `git show 70ea746 -- MODULE.bazel` bumped stackctl from `0.3.4` (`f4c33748`) to `0.4.0` (`74cbc685`) | An earlier loop commit accidentally shipped a stackctl version bump and matching lock/version-doc/fixture updates. | Restored `MODULE.bazel`, `MODULE.bazel.lock`, `deploy/aws/.env.example`, `deploy/aws/README.md`, `AGENTS.md`, and `tools/check-deps/testdata/expected-pins.{json,md}` to stackctl `0.3.4` / `f4c33748cdda5e6874ba16f05a2f6d86dca0214e` in a follow-up commit; historical defect log left intact. |
| DEF-13-2 | Low | Pre-existing dirty file | Open (excluded) | `git status --short`: ` M tools/bazel/musl_tool_transition.bzl` | Unrelated pre-existing modification was present before this work. | Left untouched and excluded from the commit; report only. |

## Verification evidence

- Stackctl pin after restoration: `bazel_dep(name = "stackctl", version = "0.3.4")`,
  `git_override` commit `f4c33748cdda5e6874ba16f05a2f6d86dca0214e`.
- Go wrapper: `deploy/aws/stackctl.sh` remains removed; `//deploy/aws:stackctl`
  is a `rules_go` `go_binary` with parity wrapper `stackctl_wrapper.go`, wrapper
  tests, and updated docs.
- `bazel build --workspace_status_command=/bin/true //third_party/workspace-tools:workspace_status`
  — PASS (bootstrap).
- `bazel test //deploy/aws/... --test_output=errors` — PASS, 11/11 test targets.
- `bazel run //deploy/aws:stackctl -- --version` → `stackctl 0.3.4 (spec rev 9)`.
- `bazel test //core/v2:all --//core/v2:software_build=true --local_test_jobs=1 --test_output=errors`
  — PASS, 30/30 test targets.
- `git diff --check` — clean; only intended loop changes plus pre-existing
  `tools/bazel/musl_tool_transition.bzl` remain.

## Commit and push result

- Committed in this phase on branch `dev` with message
  `Restore stackctl v0.3.4 pin and verify Go wrapper`; excluded
  `tools/bazel/musl_tool_transition.bzl`.
- Pushed branch `dev` to configured remotes `origin` and `github`; remote refs
  verified to match local HEAD.
