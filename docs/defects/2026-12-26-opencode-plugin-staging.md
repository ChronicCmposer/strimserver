# Defect Log — OpenCode plugin source relocation and staging (2026-12-26)

Scope reviewed: `tools/dot-opencode/stage.go`, `stage_test.go`, `stage.bzl`,
`bundle.bzl`, `BUILD.bazel`, `tools/dot-opencode/plugins/strimserver-release/`,
`.gitignore`, `README.md`, and plugin documentation/versioning references.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|-------------------------|
| OS-1 | Medium | build tooling | fixed | `bazel build //tools/dot-opencode:stage //tools/dot-opencode/plugins/strimserver-release:index` initially failed with `Invalid build flag: "--external=@opencode/plugin"`; after changing the argument to `--external:`, the build passed. | `opencode_bundle` passed esbuild external patterns using `--external=<pattern>`, but esbuild requires the `--external:<pattern>` form for repeated/colon-delimited flags. | Changed `tools/dot-opencode/bundle.bzl` to pass `--external:<pattern>`; verified build and `bazel test //tools/dot-opencode/...` (3/3 tests pass). |
| OS-2 | Low | verification | fixed | Updated `bundle_test.go` and `plugins/strimserver-release/BUILD.bazel`; `bazel test //tools/dot-opencode/...` passed after the change. | `bundle_test` previously re-ran esbuild on the source entry instead of reading the Bazel-generated `:index` bundle, duplicating build arguments and not verifying the actual generated artifact. | Pointed `bundle_test` at `$(rootpath :index)` and removed its duplicate esbuild invocation; the test now asserts the Bazel-produced bundle externalizes host packages and contains all four tools. |
| OS-3 | Info | layout | fixed | `git status` shows `.opencode/plugins/strimserver-release/*` renamed to `tools/dot-opencode/plugins/strimserver-release/*`; `.opencode/` is ignored and recreated by `bazel run //tools/dot-opencode:stage`; runtime tree contains `.opencode/{plugins,commands,skills,agents}`. | The release plugin source was previously committed directly under ignored/previously tracked `.opencode/plugins/strimserver-release/`, while the new design requires committed source under `tools/dot-opencode/` and generated runtime content under `.opencode/`. | Moved the full plugin package to `tools/dot-opencode/plugins/strimserver-release/`, added `opencode_stage`/`opencode_bundle` rules and the Go stager, added placeholder category directories, and updated README paths. |
| OS-4 | Medium | behavior | fixed | `.opencode/plugins/strimserver-release` is now a relative symlink to `../../bazel-out/aarch64-fastbuild/bin/tools/dot-opencode/plugins/strimserver-release/`; `opencode plugin list` lists `strimserver-release` and the log records `loading plugin ... entrypoint=.../strimserver-release/index.js`. | Staging the file as `.opencode/plugins/strimserver-release/index.ts` symlink failed OpenCode discovery: it silently skips a symlinked `index.ts` inside a plugin directory. | Changed the staging entry to `plugins/strimserver-release/` (trailing slash links the target's containing directory); verified `bazel test //tools/dot-opencode/...` and `bazel run //tools/dot-opencode:stage`. After `bazel clean` or switching output configurations, rerun `stage` to repair the link. |

No Critical or Major defects remain.

Verification summary:

- `bazel build //tools/dot-opencode:stage //tools/dot-opencode/plugins/strimserver-release:index` — passed.
- `bazel test //tools/dot-opencode/...` — passed (3/3 tests: `stage_test`, `node_test`, `bundle_test`).
- `bazel run //tools/dot-opencode:stage` — recreated `.opencode/plugins/strimserver-release` as a relative symlink to the Bazel bundle directory; all four category directories were created.
- `git status --porcelain=v1` — plugin files recorded as renames from `.opencode/plugins/strimserver-release/` to `tools/dot-opencode/plugins/strimserver-release/`; `.opencode/` ignored, no tracked `.opencode` entries remain.
