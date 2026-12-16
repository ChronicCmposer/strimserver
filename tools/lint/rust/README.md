# Rust no-comments lint

The lint tool, gate runner, rule constructor, and discovery repository rule are
now shipped by the shared precompiled `linters` archives (`@linters_rust_<arch>`).
This package is a thin gate that preserves the canonical
`//tools/lint/rust:no_comments` label and passes the archive-backed wrapper
labels from `//third_party/linters`.

This directory provides the repository's single gate for the settled policy that
**first-party Rust code contains no comment tokens**.

## Policy

- Every Rust comment token is a violation: line comments (`//`, `///`, `//!`),
  block comments (`/* ... */`, `/** ... */`, `/*! ... */`), whether or not they
  are terminated, and regardless of `SAFETY:` or similar text inside them.
- `#[doc = "..."]` attributes are **not** comments and are allowed. Doc comments
  written as comment tokens (`///`, `//!`) are violations.
- Only the **first** comment in each file is reported. After you remove it,
  rerun the gate to find the next one.
- The diagnostic format is `path:line:col: comments are not allowed`, with
  1-based line and column (column counts Unicode scalar values).

The gate is **expected to be red** until the external comment-cleanup work
removes the existing comments. A failing `bazel test
//tools/lint/rust:no_comments` is the correct state today; it is not a broken
build. See [Expected red baseline and cleanup contract](#expected-red-baseline-and-cleanup-contract).

## Coverage

Scope: the `srcs` of every first-party `rust_library`, `rust_binary`, `rust_test`,
and `rust_proc_macro` rule in the workspace, including this package's own
sources (self-lint).

| Metric | Value |
| --- | --- |
| Rust targets discovered | 29 (`core/v2` 23, `third_party` 3, `tools/lint/rust` 3) |
| Per-target `srcs` entries | 103 |
| Unique `.rs` files linted | 96 |
| Duplicate `srcs` entries deduplicated | 7 |
| Self-lint files (clean) | 3 (`tools/lint/rust/{lib,main,lib_test}.rs`) |

The three `third_party/{serde_core,serde,thiserror}/overlays/private.rs` files
are **intentionally excluded**: they are not referenced by any Rust rule
`srcs`, so they are outside the settled "first-party Rust rule `srcs`" scope.

## Stable interface

```python
load("@rust_no_comments_targets//:targets.bzl", "TARGETS")
load("//tools/lint/rust:lint.bzl", "no_comments_test")


no_comments_test(
    name = "no_comments",
    targets = TARGETS,
)
```

- Canonical gate label: `//tools/lint/rust:no_comments`
- Canonical command: `bazel test //tools/lint/rust:no_comments`
- `TARGETS` is **generated** by the repository rule. Do not hand-edit it and do
  not commit a `targets.bzl` to the source tree.
- The repository uses **exactly one gate**. The exported `no_comments_test` rule
  is the reusable constructor; the central gate above is the single integration
  point. Do not add a second gate without revisiting the settled single-gate
  decision.

## How discovery works

`discover.bzl` defines a Bazel repository rule that walks the workspace, reads
`BUILD.bazel` files as bytes, and emits `@rust_no_comments_targets//:targets.bzl`
containing `TARGETS` (sorted labels) and `KINDS`.

- **Live, no committed manifest.** Freshness is structural: every visited
  directory is read with `readdir(watch = "yes")` and every BUILD file is
  watched with `rctx.watch`. Adding, editing, or removing a Rust target is
  reflected on the next build/test. There is no manifest to drift.
- **Conservative scanner, not a Starlark parser.** It matches direct
  `rust_library(...)`, `rust_binary(...)`, `rust_test(...)`, and
  `rust_proc_macro(...)` calls, tracks parenthesis depth for nested `glob`/
  `select`, strips line comments quote-aware, and reads the literal
  `name = "..."`. A matched rule block without a literal `name` (for example a
  macro-generated target) **fails the fetch loudly** rather than being silently
  skipped. See the residual risks below.
- **No Bazel-in-Bazel, no `genquery`, no committed manifest.** Do not add any of
  these; discovery is the repository rule plus the aspect.

### Manual oracle (operator-run only)

The generated repository's external name is environment-dependent, so the oracle
globs the external directory. Run from the workspace root:

```sh
GEN=$(find "$(bazel info output_base)/external" -maxdepth 3 \
  -path '*rust_no_comments_targets*' -name targets.bzl | head -n1)
diff <(bazel query 'kind("rust_(library|binary|test|proc_macro) rule", //...)' \
        --output=label | sort) \
     <(sed -n '/^TARGETS = \[/,/^\]/p' "$GEN" \
        | grep -oE '"//[^"]+"' | tr -d '"' | sort)
```

An empty `diff` means discovery matches `bazel query` (currently 29/29 labels).
This comparison must stay a manual, operator-run check; do not automate it inside
Bazel.

## How the gate works

- `srcs_aspect` reads `ctx.rule.attr.srcs` for each target listed in `targets`,
  keeps `.rs` files, and returns them in a depset.
- `no_comments_test` unions the depsets, sorts by `short_path`, and declares one
  cached `NoComments` action per **unique** file. Shared sources (a file listed
  by several targets) produce one action.
- Output names are derived from the source path with an injective escape:
  `_` → `__` first, then `/` → `_s` (for example `core/v2/src/main.rs` →
  `core_sv2_ssrc_smain.rs`). There are no index-based names, so adding an
  unrelated file never renames an existing output.
- The tool runs in verdict mode and writes `_verdicts/<stem>.verdict` and
  `_verdicts/<stem>.log`.
- A TSV manifest (`verdictRel<TAB>logRel`, ordered by `short_path`) is delivered
  to the test through `RunEnvironmentInfo({"NO_COMMENTS_MANIFEST": ...})`.
- The test executable is a **rule-created symlink** of the target-config
  `gate_runner` (`gate_runner` in `BUILD.bazel`). A custom Bazel `test` rule must
  supply an executable it created itself, so the rule symlinks the runner to a
  rule-created output rather than returning `DefaultInfo(executable = ...)`
  directly (Phase 4 framework requirement P4-002).
- `gate_runner` resolves `$TEST_SRCDIR/$TEST_WORKSPACE/$NO_COMMENTS_MANIFEST`,
  reads each verdict, prints the log for verdict `1` (comment) or `2`
  (read/UTF-8 error), prints `checked N files, M violations`, and exits non-zero
  if there are any failures.
- Configuration split: `_tool` is `cfg = "exec"` because it runs inside the build
  action; `_runner` is `cfg = "target"` because the amd64/arm64 configs run tests
  on the target platform.

## Expected red baseline and cleanup contract

Current baseline (Phase 4 / Phase 5 start):

```
checked 96 files, 93 violations
```

93 unique files are flagged; the 3 self-lint files are clean. Each flagged file
reports only its first comment; after removing one, rerun to find the next.

The exact count is not the contract — it tracks the first-party sources present
in the tree. While unrelated in-progress `core/v2` work is landing, restoring a
previously deleted source or adding a new one changes the live count (for
example, restoring `core/v2/src/media/silence.rs` raised the Phase 5 closing run
to `97 files, 94 violations`). The gate stays red in either case; only the
policy and the per-file "first comment" behavior are fixed.

- **Verdict `2` is a read/UTF-8 error**, not a comment diagnostic; its log
  contains the raw error.
- The gate **must stay red** until comments are removed externally.
- There is **no** stripper, auto-fix, suppression, allowlist, or transition in
  this work. Do not add one.
- Do not modify `core/v2` or the Phase 2 sources to force the gate green.
- After the external cleanup removes the comments, the same gate turns green
  automatically with no further changes here.

## Adding or changing Rust targets

- Discovery is automatic for direct `rust_*` rule calls in `BUILD.bazel` files.
- Future first-party Rust targets outside `tools/lint/rust` must be
  `//visibility:public` (or otherwise grant the gate access), because the gate
  lives in `tools/lint/rust` and depends on every discovered target.
- Non-literal or macro-generated rule names are not discovered; discovery fails
  loudly. Revisit the discovery mechanism (DR-001/DR-002) before introducing such
  a target.
- Do not add a committed target list, a `filegroup` walk, or a per-package macro.

## Platform notes

- Supported configurations: Linux **amd64** and **arm64**.
- `_tool` builds for the exec platform; `_runner` and the test run on the target
  platform under `--config=amd64` / `--config=arm64`.
- The gate analyzes the targets' configured dependency graph. An incompatible
  target or a broken transitive dependency can skip or fail gate analysis on
  affected platforms (DR-019/DR-020); on the supported configs the gate runs.
- Windows is not supported: the test-executable symlink has no `.exe` suffix
  (accepted as P4-008).

## Troubleshooting

- **Gate skipped:** check `target_compatible_with` on the Rust targets and their
  dependencies.
- **Discovery failure:** look for a non-literal `name` or a macro-generated Rust
  target; the fetch reports the file and line.
- **Manifest/runner error:** confirm `NO_COMMENTS_MANIFEST` is set and that the
  manifest plus all verdict/log files are present in the test runfiles.
- **`TARGETS` looks stale:** rerun the build; freshness is live. To confirm, run
  the manual oracle above against `bazel query`.
