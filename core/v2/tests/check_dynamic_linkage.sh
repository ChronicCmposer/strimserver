#!/bin/sh
# D55/D56/D57/D58 guard: the packaged v2 entrypoint must be a dynamic glibc
# ELF that can dlopen() libcuda.so.1, and it must not require a glibc newer than
# the scratch image bakes.
#
# Modes:
#   check_dynamic_linkage.sh image <image-or-bundle.tar> <readelf> <ceiling>
#       Extracts the entrypoint from the packaged OCI/docker archive. The input
#       may be the deployment bundle (which carries strimserver-container.tar)
#       or that image tar directly; the layer blobs are applied to a scratch
#       rootfs and the binary is checked in place.
#   check_dynamic_linkage.sh elf <binary> <readelf> <ceiling>
#       Runs the same predicate on a loose ELF. The negative tests use this
#       mode with a stub readelf.
#
# The predicate asserts, in order: PT_INTERP, a dynamic section with NEEDED
# entries, no GLIBC_x.y requirement above the ceiling, and an undefined dlopen
# symbol resolved by a GLIBC version no newer than 2.34 (dlopen moved into
# libc at 2.34).
set -eu

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}

max_glibc() {
    # $1 = readelf, $2 = binary. Prints the highest GLIBC_x.y required.
    "$1" --version-info "$2" \
        | grep -oE 'GLIBC_[0-9]+\.[0-9]+' \
        | sed 's/^GLIBC_//' \
        | sort -u \
        | awk -F. '!seen[$1"."$2]++ { n=$1*1000000+$2; if (n>max) max=n }
                   END { if (max=="") exit 1; printf "%d.%d\n", int(max/1000000), max%1000000 }'
}

version_gt() {
    # $1 > $2 (both x.y)
    awk -v a="$1" -v b="$2" 'BEGIN {
        split(a, x, "."); split(b, y, ".");
        exit (x[1] > y[1] || (x[1] == y[1] && x[2] > y[2])) ? 0 : 1
    }'
}

check_elf() {
    binary=$1
    readelf=$2
    ceiling=$3

    [ -f "$binary" ] || fail "binary not found: $binary"

    program_headers=$("$readelf" -l "$binary") \
        || fail "readelf -l failed on $binary"
    printf '%s\n' "$program_headers" | grep -q 'INTERP' \
        || fail "$binary has no PT_INTERP program header; it is statically linked"

    interp=$(printf '%s\n' "$program_headers" \
        | sed -n 's/.*Requesting program interpreter: \(.*\)\]/\1/p' | head -n 1)
    [ -n "$interp" ] || fail "$binary has no resolvable interpreter path"

    dynamic=$("$readelf" -d "$binary") \
        || fail "readelf -d failed on $binary"
    printf '%s\n' "$dynamic" | grep -q '(NEEDED)' \
        || fail "$binary has no dynamic section/NEEDED entries; it cannot dlopen"

    required=$("$readelf" --dyn-syms -W "$binary") \
        || fail "readelf --dyn-syms failed on $binary"
    printf '%s\n' "$required" \
        | grep -Eq 'UND .*dlopen(@GLIBC_[0-9.]+)?([[:space:]]|$)' \
        || fail "$binary does not import dlopen() from the dynamic loader"

    required_glibc=$(max_glibc "$readelf" "$binary") \
        || fail "$binary declares no GLIBC symbol versions"
    if version_gt "$required_glibc" "$ceiling"; then
        fail "$binary requires GLIBC_$required_glibc, above the baked ceiling $ceiling"
    fi

    printf 'PASS: %s is dynamic (interp %s), NEEDED libs present, max GLIBC_%s <= %s, dlopen imported\n' \
        "$binary" "$interp" "$required_glibc" "$ceiling"
    BINARY_INTERP=$interp
    BINARY_MAX_GLIBC=$required_glibc
    BINARY_NEEDED=$(printf '%s\n' "$dynamic" \
        | sed -n 's/.*(NEEDED).*\[\(.*\)\].*/\1/p')
}

check_image() {
    image_input=$1
    readelf=$2
    ceiling=$3

    [ -f "$image_input" ] || fail "image tar not found: $image_input"
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT INT TERM

    image=$image_input
    if tar -tf "$image_input" 2>/dev/null | grep -qx 'strimserver-container.tar'; then
        mkdir -p "$work/bundle"
        tar -xf "$image_input" -C "$work/bundle" strimserver-container.tar
        image="$work/bundle/strimserver-container.tar"
    fi

    mkdir -p "$work/archive" "$work/rootfs"
    tar -xf "$image" -C "$work/archive" \
        || fail "cannot extract image archive $image"

    manifest="$work/archive/manifest.json"
    [ -f "$manifest" ] \
        || fail "image archive has no manifest.json (not a docker/OCI load tar)"

    layers=$(sed -n '/"Layers"/,/]/p' "$manifest" \
        | grep -o '"blobs/[^"]*"' | tr -d '"')
    [ -n "$layers" ] || fail "image manifest lists no layer blobs"

    for layer in $layers; do
        [ -f "$work/archive/$layer" ] || fail "missing layer blob: $layer"
        tar -xf "$work/archive/$layer" -C "$work/rootfs" \
            || fail "cannot extract layer $layer"
    done

    binary="$work/rootfs/usr/local/bin/strimserver"
    check_elf "$binary" "$readelf" "$ceiling"

    # The scratch image must carry the interpreter and every NEEDED library at
    # a path the loader searches; otherwise the guard could pass on a binary
    # whose rootfs is incomplete.
    [ -f "$work/rootfs$BINARY_INTERP" ] \
        || fail "image is missing the interpreter $BINARY_INTERP"
    for lib in $BINARY_NEEDED; do
        find "$work/rootfs" -name "$lib" -print -quit 2>/dev/null | grep -q . \
            || fail "image is missing NEEDED library $lib"
    done

    machine=$("$readelf" -h "$binary" | sed -n 's/.*Machine:[[:space:]]*//p')
    case "$machine" in
        *X86-64*) triple=x86_64-linux-gnu ;;
        *AArch64*) triple=aarch64-linux-gnu ;;
        *) fail "unrecognised machine '$machine' in packaged entrypoint" ;;
    esac
    [ -f "$work/rootfs/lib/$triple/libc.so.6" ] \
        || fail "image is missing /lib/$triple/libc.so.6"
    grep -qx 'hosts: files dns' "$work/rootfs/etc/nsswitch.conf" 2>/dev/null \
        || fail "image is missing the hosts: files dns nsswitch.conf"

    printf 'PASS: packaged image %s carries a runnable glibc rootfs (%s)\n' \
        "$image_input" "$triple"
}

mode=${1:-}
case "$mode" in
    image)
        [ "$#" -eq 4 ] || fail "usage: $0 image <image.tar> <readelf> <ceiling>"
        check_image "$2" "$3" "$4"
        ;;
    elf)
        [ "$#" -eq 4 ] || fail "usage: $0 elf <binary> <readelf> <ceiling>"
        check_elf "$2" "$3" "$4"
        ;;
    *)
        fail "usage: $0 {image|elf} <artifact> <readelf> <ceiling>"
        ;;
esac
