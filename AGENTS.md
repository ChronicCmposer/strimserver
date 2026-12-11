# AGENTS.md

Deploy with `bazel run //deploy/aws:stackctl -- -y deploy` (never pass `--tag`, which in stackctl v0.3.1 selects rollback mode and requires the release to already exist in S3) after building the exact `RELEASE_TARGETS` listed in `deploy/aws/.env`, so bare `deploy` resolves the annotated `vX.Y.Z` tag on HEAD and builds/publishes it.
