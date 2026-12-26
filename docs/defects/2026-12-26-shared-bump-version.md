# Defect Log — shared bump_version migration (2026-12-26)

Scope reviewed: `tools/bump_version/`, root `//:bump_version`, Strimserver
`third_party/workspace-tools/` pin/materialization, `.opencode/plugins/strimserver-release/`
docs and tool description, and `README.md` versioning/release guidance.

| ID | Severity | Category | Status | Evidence | Description | Resolution / next step |
|----|----------|----------|--------|----------|-------------|-------------------------|
| S-BUMP-1 | Info | release tooling | fixed | `third_party/workspace-tools/pin_*.json` now pin `v0.1.3` (`amd64` sha256 `92bd2baecabb5cb94a11144dc53e0d18ac12be65fbc0dd604bddc5c02eb71cb2`, `arm64` sha256 `8e4bdadbea716ef925d8017280a298c76afa57609dddd4832e7c49b87626d80e`); plugin `node_test`/`bundle_test` passed; `bazel run //:bump_version -- --help` reached the shared `v0.1.3` CLI. | Strimserver previously exposed the pinned binary directly, which now defaults to branch `main` and message prefix `Release`; Strimserver needs branch `dev` and prefix `strimserver`, and strict reachable-from-HEAD lineage. | Added the stdlib-only Go wrapper at `//tools/bump_version`, pointed `//:bump_version` at it, pinned `v0.1.3`, and updated plugin/README/versioning docs to the strict rule and wrapper defaults (no `BUMP_VERSION_GIT` or external git process). |
| S-BUMP-2 | Info | docs/plugin | fixed | `.opencode/plugins/strimserver-release/README.md`, `index.ts`, `config.test.ts`, and `README.md` diffs. | The old docs still described the materialized binary and the `*/release/*` remote-tracking fallback. | Updated the plugin description, plugin README, test label, and README versioning section to document the wrapper and strict highest-tag-reachable-from-HEAD preflight. |

No Critical, High, Medium, or Low defects were found in the Strimserver migration.
