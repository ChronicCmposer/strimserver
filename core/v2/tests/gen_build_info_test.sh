#!/usr/bin/env bash
# Regression tests for the single build-info generator shared by the C
# controller and the Rust v2 binary. Verifies the tag/commit rules and that
# both language outputs agree for the same inputs.
#
# Usage: gen_build_info_test.sh <path-to-gen-build-info.sh>
set -euo pipefail

GEN="${1:?usage: gen_build_info_test.sh <path-to-gen-build-info.sh>}"
TMP="$(mktemp -d)"
trap 'rm -rf "${TMP}"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

rust_field() { # <file> <VERSION|COMMIT>
    sed -n "s/^pub const $2: &str = \"\\(.*\\)\";$/\\1/p" "$1"
}

c_field() { # <file> <BUILD_VERSION|BUILD_COMMIT>
    sed -n "s/^#define $2 \"\\(.*\\)\"$/\\1/p" "$1"
}

run_case() { # <label> <tag> <commit> <expected-version> <expected-commit>
    local label="$1" tag="$2" commit="$3" want_version="$4" want_commit="$5"
    local rust="${TMP}/${label}.rs" c="${TMP}/${label}.h"

    GIT_TAG="${tag}" GIT_COMMIT="${commit}" "${GEN}" rust "${rust}"
    GIT_TAG="${tag}" GIT_COMMIT="${commit}" "${GEN}" c "${c}"

    local got
    got="$(rust_field "${rust}" VERSION)"
    [[ "${got}" == "${want_version}" ]] || fail "${label}: Rust VERSION ${got} != ${want_version}"
    got="$(c_field "${c}" BUILD_VERSION)"
    [[ "${got}" == "${want_version}" ]] || fail "${label}: C BUILD_VERSION ${got} != ${want_version}"

    got="$(rust_field "${rust}" COMMIT)"
    [[ "${got}" == "${want_commit}" ]] || fail "${label}: Rust COMMIT ${got} != ${want_commit}"
    got="$(c_field "${c}" BUILD_COMMIT)"
    [[ "${got}" == "${want_commit}" ]] || fail "${label}: C BUILD_COMMIT ${got} != ${want_commit}"

    if ! diff -q <(rust_field "${rust}" VERSION; rust_field "${rust}" COMMIT) \
                 <(c_field "${c}" BUILD_VERSION; c_field "${c}" BUILD_COMMIT) >/dev/null; then
        fail "${label}: C and Rust build info disagree"
    fi
}

# Valid release tag: strip the leading v.
run_case tagged v9.9.9 deadbeefcafe 9.9.9 deadbeefcafe

# No inputs: dev fallbacks.
run_case no_inputs "" "" 0.0.0 unknown

# Commit without a tag: version falls back, commit is still carried.
run_case commit_only "" 1111111111 0.0.0 1111111111

# Tags that are not exactly vX.Y.Z are not release tags -> 0.0.0.
for invalid in 9.9.9 v9.9 v9.9.9-rc1 v9.9.9.9; do
    run_case "invalid_${invalid//[^A-Za-z0-9]/_}" "${invalid}" deadbeef 0.0.0 deadbeef
done

# Unknown output language fails loudly.
if GIT_TAG=v9.9.9 GIT_COMMIT=deadbeef "${GEN}" nope "${TMP}/bad" 2>/dev/null; then
    fail "unknown language unexpectedly succeeded"
fi

echo "gen-build-info: all cases passed"
