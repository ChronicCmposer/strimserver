# Thin facade over the Bazel build (see MODULE.bazel/BUILD.bazel). Kept for
# muscle memory; `bazel` is the real build system now -- run its targets
# directly for anything not covered here.
# Note: on non-x86_64 hosts, `make test-controller` requires qemu-user
# binfmt (`qemu-user` + `qemu-user-binfmt`) to be installed/registered.

S3_BUCKET ?=s3://<bucket-name>

# The GitHub mirror for the pinned FFmpeg artifact is intentionally
# unpublished, so package/release/publish must fetch it from S3. Exporting the
# same bucket/region for upload and fetch means one set of env vars configures
# both sides.
#
# Existing STRIMSERVER_S3_* values win; otherwise derive the repo-rule values
# from the upload-side names. `:=` (not a recursive `=`) is deliberate: the RHS
# reads the pre-existing environment/command-line value before this assignment
# shadows it. Placeholder values starting with `<` count as unset.
# Only strip the prefix when it is actually there; leave other values alone so
# the placeholder/bare-name guards above still see them unchanged.
S3_BUCKET_BARE := $(if $(filter s3://%,$(strip $(S3_BUCKET))),$(patsubst s3://%,%,$(strip $(S3_BUCKET))))

STRIMSERVER_S3_BUCKET := $(strip $(if $(filter-out <%,$(strip $(STRIMSERVER_S3_BUCKET))),$(strip $(STRIMSERVER_S3_BUCKET)), \
	$(if $(filter-out <%,$(strip $(S3_BUCKET_NAME))),$(strip $(S3_BUCKET_NAME)), \
	$(if $(filter-out <%,$(S3_BUCKET_BARE)),$(S3_BUCKET_BARE)))))

STRIMSERVER_S3_REGION := $(strip $(if $(strip $(STRIMSERVER_S3_REGION)),$(strip $(STRIMSERVER_S3_REGION)), \
	$(if $(strip $(AWS_REGION)),$(strip $(AWS_REGION)), \
	$(if $(strip $(AWS_DEFAULT_REGION)),$(strip $(AWS_DEFAULT_REGION)), \
	$(shell aws configure get region --profile "$${AWS_PROFILE:-strimserver}" 2>/dev/null)))))

# Omit empty flags entirely: Bazel must never receive `--repo_env=NAME=`.
# The region is only meaningful alongside a bucket, so emit it nested inside
# the bucket conditional -- never as a lone region flag.
REPO_ENV := $(if $(STRIMSERVER_S3_BUCKET), \
	--repo_env=STRIMSERVER_S3_BUCKET=$(STRIMSERVER_S3_BUCKET) \
	$(if $(STRIMSERVER_S3_REGION),--repo_env=STRIMSERVER_S3_REGION=$(STRIMSERVER_S3_REGION)))

.DEFAULT_GOAL := package

# Build provenance stamped into the controller binaries: the full commit SHA
# (GIT_TAG, the release tag, is resolved next to `release` below). Both reach
# the Bazel actions via --action_env.
GIT_COMMIT ?= $(shell git rev-parse HEAD)

# v2 provenance. `core/v2/src/main.rs` reads the commit at compile time via
# option_env!("STRIMSERVER_COMMIT"), so it must reach the rustc action (an
# --action_env value, not a genrule input). GIT_TAG is still passed for the
# Go/C build-info genrules. The v2 semver comes from the rust_binary `version`
# attribute in core/v2/BUILD.bazel (CARGO_PKG_VERSION), so `strimserver
# --version` is no longer 0.0.0.
STRIMSERVER_COMMIT ?= $(GIT_COMMIT)
V2_STAMP = --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT)

.PHONY: prepare generate check-generated controller test-v2 strimserver package package-rust package-arm64 package-all release \
	bump-version require-build-info check-no-twitch-key check-deps check-deps-json \
	check-ffmpeg-dist-deps check-openssh-dist-deps \
	publish-all publish-strimserver publish-iperf3 publish-streamdeck publish-ffmpeg-dist publish-openssh-dist

# Bootstrap: copy the example env into place for the first local checkout
# (never overwrite an existing, possibly customized, core/strimserver.env).
prepare:
	if [ ! -f core/strimserver.env ]; then cp core/strimserver.env.example core/strimserver.env; fi

generate:
	bazel run $(REPO_ENV) //core/controller:generate

check-generated:
	bazel test $(REPO_ENV) //core/controller:generate_test

controller:
	bazel build $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) //core/controller:strimserver-controller

# The v2 Rust binary alone, with the commit stamped in (see V2_STAMP above).
strimserver:
	bazel build $(REPO_ENV) $(V2_STAMP) //core/v2:strimserver

# The whole v2 crate test suite (unit + native).
test-v2:
	bazel test $(REPO_ENV) $(V2_STAMP) //core/v2:all

test-controller:
	bazel test $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) //core/controller:all

# Explicit C controller test labels (as opposed to test-controller's whole
# //core/controller:all suite). Non-x86_64 hosts need qemu-user binfmt, as
# noted at the top of this file.
test-controller-c:
	bazel test $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) \
		//core/controller/c/core:controller_test \
		//core/controller/c/core:spec_test \
		//core/controller/c/http:http_lib_test \
		//core/controller/c/containerd:containerd_client_test \
		//core/controller/c/containerd:cdi_test \
		//core/controller/c:codecs_roundtrip_test

check-no-twitch-key:
	bazel build $(REPO_ENV) //:check_no_twitch_key

# Phase 1 stub: list every pinned dependency in the repo (Bazel modules,
# toolchain versions, downloaded artifacts, CI actions, and script pins).
check-deps:
	AWS_PROFILE=strimserver bazel run $(REPO_ENV) //tools/check-deps:check-deps -- --ignore

# LLM/automation-readable form: JSON report to stdout (the console report and
# bazel INFO logs both go to stderr, so stdout stays pure JSON).
check-deps-json:
	@AWS_PROFILE=strimserver bazel run $(REPO_ENV) //tools/check-deps:check-deps -- --json --ignore

package:
	bazel build $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) //:package

# The Rust v2 deployment bundle (+ checksum): strimserver-container.tar plus
# the shared unit/deploy members. `//:package` is the Rust amd64 variant of the
# deployment matrix; this alias makes the intent explicit.
package-rust:
	bazel build $(REPO_ENV) $(V2_STAMP) //:package

# The arm64 bundle alone (the same tar graph rebuilt under
# //tools/bazel:linux_arm64 via a platform transition).
package-arm64:
	bazel build $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) //:package_arm64

# ALL FOUR deployment bundle names (+ checksums): the retained Go/C labels for
# amd64 + arm64, all carrying the single v2 image. Equivalent to
# `bazel build //:package_all` (a single analysis pass produces all four).
package-all:
	bazel build $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) //:package_all

# Attach the bundles + checksums to an existing tag's GitHub Release.
# Requires the GitHub CLI (`gh auth login`).
# NOTE: the release/publish targets wrap the Bazel targets, which now produce
# ALL FOUR bundles (strimserver-deployment-{go,c}-{amd64,arm64}.tar, each with
# its .sha256) in one invocation -- no Makefile logic change was needed.
# Release/publish builds must be stamped with real provenance: a vX.Y.Z tag
# (GIT_TAG) and a commit SHA (GIT_COMMIT). Shared prerequisite for release and
# every publish-* target.
# aspect_rules_js js_run_binary runs with use_default_shell_env=False and only
# receives explicit --action_env=NAME=VALUE entries. Pass-through
# --action_env=NAME reaches genrules but NOT the rollup action, so release and
# every publish-* recipe MUST pass the values explicitly.
require-build-info:
	@if [ -z "$(GIT_TAG)" ]; then \
	  echo "ERROR: GIT_TAG is empty; release/publish requires a vX.Y.Z tag." >&2; \
	  echo "Run from the tagged commit (git describe --tags --exact-match)." >&2; \
	  exit 1; \
	fi
	@if [ -z "$(GIT_COMMIT)" ]; then \
	  echo "ERROR: GIT_COMMIT is empty; release/publish requires a commit SHA." >&2; \
	  exit 1; \
	fi

GIT_TAG ?= $(shell git describe --tags --exact-match 2>/dev/null)
# Gate the release on the secret scan: a bundle that carries the Twitch stream
# key must never be published. check-no-twitch-key fails the build if the key
# reaches any packaged output.
release: require-build-info check-no-twitch-key
	GIT_TAG=$(GIT_TAG) GIT_COMMIT=$(GIT_COMMIT) STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) bazel run $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) //:release

# Bump the latest vX.Y.Z git tag and push it (tag-based versioning; git tags
# are the source of truth). Guards: clean tree, on `dev`, synced with
# origin/dev, and the tag must be on the origin/dev or origin/release/* line.
bump-version:
	@if [ -z "$(LEVEL)" ]; then \
	  echo "usage: make bump-version LEVEL=major|minor|patch" >&2; exit 1; \
	fi
	bazel run $(REPO_ENV) //:bump_version -- "$(LEVEL)"

# Publish everything to S3 in one bazel run: ALL FOUR strimserver deployment
# tars (Go + C, amd64 + arm64, each with its .sha256), the Stream Deck plugin
# bundle (.zip + .tar.gz), and the iperf3 bundle. Requires AWS credentials and
# S3_BUCKET. Runs a single bazel target rather than the individual publish-*
# targets (one server/analysis pass).
publish-all: require-build-info
	GIT_TAG=$(GIT_TAG) GIT_COMMIT=$(GIT_COMMIT) STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) S3_BUCKET=$(S3_BUCKET) bazel run $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) //:publish_all

publish-strimserver: require-build-info
# The offline fallback clip is bundled directly from MODULE.bazel's
# s3_http_file(offline_segment_dist); regenerate + republish a new clip via
# tools/brb-screen/publish.sh.
# Also uploads ALL FOUR deployment tars (strimserver-deployment-{go,c}-{amd64,arm64}.tar
# + .sha256) and the Stream Deck plugin bundle (strimserver-streamdeck-plugin.zip
# and .tar.gz).
	GIT_TAG=$(GIT_TAG) GIT_COMMIT=$(GIT_COMMIT) STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) S3_BUCKET=$(S3_BUCKET) bazel run $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) --action_env=STRIMSERVER_COMMIT=$(STRIMSERVER_COMMIT) //:publish_strimserver

publish-iperf3:
	S3_BUCKET=$(S3_BUCKET) bazel run $(REPO_ENV) //tools/bandwidth-test:publish_iperf3

# Publish ONLY the Stream Deck plugin bundle to S3 (same object keys as
# publish-strimserver). Publishes both the .zip and .tar.gz variants.
publish-streamdeck: require-build-info
	GIT_TAG=$(GIT_TAG) GIT_COMMIT=$(GIT_COMMIT) S3_BUCKET=$(S3_BUCKET) bazel run $(REPO_ENV) --action_env=GIT_TAG=$(GIT_TAG) --action_env=GIT_COMMIT=$(GIT_COMMIT) //tools/streamdeck-plugin:publish_streamdeck

check-ffmpeg-dist-deps:
	./tools/ffmpeg-dist/check-deps.sh

check-openssh-dist-deps:
	./tools/openssh/check-deps.sh

# Builds + uploads the pinned FFmpeg artifact (chroot+qemu), printing the MODULE.bazel s3_http_archive stanza.
publish-ffmpeg-dist: check-ffmpeg-dist-deps
	S3_BUCKET=$(S3_BUCKET) ./tools/ffmpeg-dist/publish.sh

# Builds + uploads the pinned OpenSSH RPM (chroot+qemu), printing the MODULE.bazel s3_http_file stanza.
publish-openssh-dist: check-openssh-dist-deps
	S3_BUCKET=$(S3_BUCKET) ./tools/openssh/publish.sh
