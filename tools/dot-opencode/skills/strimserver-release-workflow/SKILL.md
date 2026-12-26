---
name: strimserver-release-workflow
description: Use when running the strimserver release workflow or its strimserver_* release tools.
---

# strimserver release workflow

Run in order; end with deploy unless told otherwise.

1. `strimserver_commit({ message })`
2. `strimserver_bump_patch()`
3. `strimserver_release_build()`
4. `strimserver_release_deploy()`

- On failure, stop and report the error/log tail.
- Done: commit + `vX.Y.Z` tag pushed to all remotes, build OK, deploy reports the tag with `dirty: no`.
- Missing tools: `bazel run //tools/dot-opencode:stage`, reload OpenCode.
