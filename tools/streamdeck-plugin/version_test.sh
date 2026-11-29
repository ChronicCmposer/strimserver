#!/usr/bin/env bash
# Runs the pure client-helper unit tests under Node's built-in test runner.
# The node binary is supplied as $1 by the sh_test (selected for the host arch;
# see the host_node filegroup in BUILD.bazel); the remaining arguments are one
# or more test files.
set -euo pipefail

if [ "$#" -lt 2 ]; then
    echo "usage: version_test.sh <node> <test-file>..." >&2
    exit 2
fi

NODE="$1"

exec "${NODE}" --test "${@:2}"
