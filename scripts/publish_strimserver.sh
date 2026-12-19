#!/usr/bin/env bash
# `bazel run //:publish_strimserver` -- replaces `make publish-strimserver`.
# Uploads the EIGHT deployment bundles (Go + C + Rust + CLI, amd64 + arm64)
# with their checksums and the Stream Deck plugin bundles to S3. Does NOT gate on
# check-no-twitch-key: this is the private, single-tenant S3 build path that
# intentionally bakes the operator's own key. The tars come from the UNCHECKED
# targets (byte-identical to the gated ones).
set -euo pipefail

# --- project-scoped operator profile (decision 11b) ---------------------------
# The aws-profile contract (pin [strimserver], reject other identities) lives in
# ONE shared library so no call site re-implements it. Find the repo root the
# same way the Go tooling does: BUILD_WORKSPACE_DIRECTORY when `bazel run` set
# it, otherwise walk up from this script's directory.
_ss_root="${BUILD_WORKSPACE_DIRECTORY:-$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)}"
while [[ ! -f "$_ss_root/deploy/aws/lib/aws_profile.sh" && "$_ss_root" != "/" ]]; do
  _ss_root="$(dirname "$_ss_root")"
done
. "$_ss_root/deploy/aws/lib/aws_profile.sh"
unset _ss_root
# ------------------------------------------------------------------------------

go_tar_amd64="$1"
go_tar_arm64="$2"
c_tar_amd64="$3"
c_tar_arm64="$4"
go_sha256_amd64="$5"
go_sha256_arm64="$6"
c_sha256_amd64="$7"
c_sha256_arm64="$8"
rust_tar_amd64="$9"
rust_tar_arm64="${10}"
rust_sha256_amd64="${11}"
rust_sha256_arm64="${12}"
cli_tar_amd64="${13}"
cli_tar_arm64="${14}"
cli_sha256_amd64="${15}"
cli_sha256_arm64="${16}"
streamdeck="${17}"
streamdeck_gz="${18}"
bucket="${S3_BUCKET:?Set S3_BUCKET, e.g. S3_BUCKET=s3://your-bucket-name bazel run //:publish_strimserver}"

require_strimserver_identity || exit 1
aws_strim s3 cp "$go_tar_amd64" "$bucket/strimserver-deployment-go-amd64.tar"
aws_strim s3 cp "$go_tar_arm64" "$bucket/strimserver-deployment-go-arm64.tar"
aws_strim s3 cp "$c_tar_amd64" "$bucket/strimserver-deployment-c-amd64.tar"
aws_strim s3 cp "$c_tar_arm64" "$bucket/strimserver-deployment-c-arm64.tar"
aws_strim s3 cp "$go_sha256_amd64" "$bucket/strimserver-deployment-go-amd64.tar.sha256"
aws_strim s3 cp "$go_sha256_arm64" "$bucket/strimserver-deployment-go-arm64.tar.sha256"
aws_strim s3 cp "$c_sha256_amd64" "$bucket/strimserver-deployment-c-amd64.tar.sha256"
aws_strim s3 cp "$c_sha256_arm64" "$bucket/strimserver-deployment-c-arm64.tar.sha256"
aws_strim s3 cp "$rust_tar_amd64" "$bucket/strimserver-deployment-rust-amd64.tar"
aws_strim s3 cp "$rust_tar_arm64" "$bucket/strimserver-deployment-rust-arm64.tar"
aws_strim s3 cp "$rust_sha256_amd64" "$bucket/strimserver-deployment-rust-amd64.tar.sha256"
aws_strim s3 cp "$rust_sha256_arm64" "$bucket/strimserver-deployment-rust-arm64.tar.sha256"
aws_strim s3 cp "$cli_tar_amd64" "$bucket/strimserver-deployment-cli-amd64.tar"
aws_strim s3 cp "$cli_tar_arm64" "$bucket/strimserver-deployment-cli-arm64.tar"
aws_strim s3 cp "$cli_sha256_amd64" "$bucket/strimserver-deployment-cli-amd64.tar.sha256"
aws_strim s3 cp "$cli_sha256_arm64" "$bucket/strimserver-deployment-cli-arm64.tar.sha256"
aws_strim s3 cp "$streamdeck" "$bucket/strimserver-streamdeck-plugin.zip"
aws_strim s3 cp "$streamdeck_gz" "$bucket/strimserver-streamdeck-plugin.tar.gz"
