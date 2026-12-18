# Phase 08 defect log — replace stackctl.sh with a Go wrapper tool

Date: 2026-12-18
Scope: `deploy/aws/stackctl_wrapper.go`, `deploy/aws/stackctl_wrapper_test.go`,
`deploy/aws/BUILD.bazel`, removal of `deploy/aws/stackctl.sh`, and the stale
comment update in `tools/check-deps/extractorimpl/scripts.go`.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| — | — | — | — | — | No defects found. | Checked runfiles discovery (`RUNFILES_DIR` preference and sibling `.runfiles` fallback), leading `../` stripping, argv construction, `STACKCTL_BIN`/runfiles error messages and exit 1, `RUNFILES_DIR` export into the child env, `syscall.Exec` parity, and the `--version` integration path. |

## Review scope and verification evidence

- `bazel test //deploy/aws:stackctl_wrapper_test --test_output=errors` — passes (1/1).
- `bazel test //deploy/aws:all --test_output=errors` — passes (10/10, including existing `sh_test` targets).
- `bazel run //deploy/aws:stackctl -- --version` — prints `stackctl 0.3.4 (spec rev 9)`.
- `rg -n "stackctl\.sh" deploy/aws BUILD.bazel tools/check-deps` — only "former/replacing" comments remain; no live shell wrapper reference.
- `git diff --check` — clean; pre-existing dirty `tools/bazel/musl_tool_transition.bzl` left untouched.

## Phase 11 cross-repo consistency audit

Date: 2026-12-18
Scope: cross-repo audit of `deploy/aws/stackctl_wrapper.go` and
`stackctl_wrapper_test.go` in strimserver, movienight, and cboyle.dev.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|------------------------|
| DEF-11-1 | Low | Code review / dead code | Fixed | Unused `projectArgs` constant in `stackctl_wrapper.go` | The wrapper declared `projectArgs = "--project deploy/aws"` but `buildArgv` hard-coded the same literals, leaving a dead constant in all three repos. | Replaced with `projectFlag`/`projectValue` constants consumed by `buildArgv` in all three repos; wrappers remain byte-identical; wrapper tests re-run and pass. |
| DEF-11-2 | Low | Deferred migration | Open | `stackctl/docs/migration.md:85` still documents `deploy/aws/stackctl.sh` | Upstream stackctl migration doc still describes the removed shell wrapper (external repo, out of scope). | Deferred follow-up in the stackctl repo; not edited in phase 11. |

Audit result: wrapper sources and tests are byte-identical across all three
repos except BUILD wiring (strimserver `rlocationpath` of the musl-transitioned
alias; movienight `rootpath` of `@stackctl//...`; cboyle.dev `rlocationpath` of
`//third_party/stackctl:stackctl`). `bazel test //deploy/aws/...` passes in all
three repos (11/11 strimserver after workspace-status bootstrap, 9/9 movienight,
2/2 cboyle.dev including `//third_party/stackctl:stackctl_test`); `--version`
prints pinned output in all three. Note: the stage prompt's literal label
`//deploy/aws:...` is invalid Bazel syntax; `//deploy/aws/...` was used.
