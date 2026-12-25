#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 3 ]; then
    echo "usage: version_test.sh <node-launcher> <node-runtime> <test-file>..." >&2
    exit 2
fi

NODE="$1"
export STREAMDECK_NODE_RUNTIME="$2"
shift 2

for TEST_FILE in "$@"; do
    "${NODE}" --test --test-isolation=none "${TEST_FILE}"
done
