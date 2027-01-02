# strimserver-release OpenCode plugin

Project-local OpenCode plugin (Effect API, durable tools) for the routine
strimserver release operations:

- `strimserver_commit` — commit all working-tree modifications and push the
  current branch to every configured remote without force.
- `strimserver_bump_patch` — create and push the next annotated patch tag via
  `bazel run //:bump_version -- patch`; the thin wrapper resolves the pinned
  workspace-tools binary and supplies `--branch dev --message-prefix
  strimserver`.
- `strimserver_release_build` — build every `RELEASE_TARGETS` entry from
  `deploy/aws/.env` with the configured `BAZEL_RELEASE_CONFIG`, explicitly
  downloading release artifacts with `--remote_download_outputs=all` so the
  stackctl freshness check sees every prerequisite output.
- `strimserver_release_deploy` — run that build first, then
  `bazel run --config=<config> //deploy/aws:stackctl -- -y deploy`.

The plugin modules stay free of host imports except `index.ts`. Durable call
state and full logs live under
`$XDG_STATE_HOME/opencode/strimserver-release/<project-hash>/<call-key>/`
(falling back to `$HOME/.local/state`), with 7-day opportunistic pruning.

The committed plugin source lives in this directory. The runtime plugin tree
under `.opencode/plugins/strimserver-release/` is generated and git-ignored;
stage it with `bazel run //tools/dot-opencode:stage`.

Verification tooling lives in this directory as well:

```sh
bazel test //tools/dot-opencode/plugins/strimserver-release:node_test \
           //tools/dot-opencode/plugins/strimserver-release:bundle_test
```

`node_test` runs the pure TypeScript modules under the pinned Stream Deck
Node 26 runtime; `bundle_test` checks the esbuild import graph with OpenCode
host packages kept external. Test files are not loaded as plugins: OpenCode
discovers the directory as one plugin whose entry is `index.ts`.
