#!/bin/sh
# D58 negative tests: prove the packaged-entrypoint predicate fails for the two
# defects it must catch. Both cases drive the SAME `check_dynamic_linkage.sh`
# predicate (elf mode) with a stub readelf, so this exercises the real version /
# linkage logic rather than a copy.
set -eu

guard=$1
ceiling=$2

fail() {
    printf 'FAIL: %s\n' "$*" >&2
    exit 1
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
binary="$tmp/strimserver"
: >"$binary"

install_readelf() {
    # $1 = destination, $2 = case kind
    cat >"$1" <<'SHIM'
#!/bin/sh
kind=$FAKE_READELF_KIND
case "$1" in
  -l)
    if [ "$kind" = static ]; then
      printf 'There are no program headers in this file.\n'
    else
      printf '  INTERP        0x0000000000000318 0x0000000000000318 0x000000000000001c\n'
      printf '      [Requesting program interpreter: /lib64/ld-linux-x86-64.so.2]\n'
    fi
    ;;
  -d)
    printf ' 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]\n'
    ;;
  --version-info)
    printf 'Version needs section '\\'' .gnu.version_r '\\'' contains:\n'
    printf '  0x0010: Name: GLIBC_2.34  Flags: none  Version: 3\n'
    if [ "$kind" = newer_glibc ]; then
      printf '  0x0020: Name: GLIBC_2.99  Flags: none  Version: 4\n'
    fi
    if [ "$kind" = newer_glibc ]; then
      printf '  0x0030: Name: GLIBC_2.41  Flags: none  Version: 5\n'
    fi
    ;;
  --dyn-syms)
    printf '     1: 0000000000000000     0 FUNC    GLOBAL DEFAULT  UND dlopen@GLIBC_2.34\n'
    ;;
  -h)
    printf '  Machine:                           Advanced Micro Devices X86-64\n'
    ;;
  *)
    printf 'unsupported stub readelf argument: %s\n' "$*" >&2
    exit 2
    ;;
esac
SHIM
    chmod +x "$1"
}

run_case() {
    kind=$1
    dest="$tmp/readelf-$kind"
    install_readelf "$dest" "$kind"
    set +e
    FAKE_READELF_KIND=$kind sh "$guard" elf "$binary" "$dest" "$ceiling" \
        >"$tmp/$kind.out" 2>&1
    rc=$?
    set -e
    printf '%s' "$rc"
}

# (a) A static ELF has no PT_INTERP and must be refused.
static_rc=$(run_case static)
[ "$static_rc" -ne 0 ] || fail "static ELF passed the guard"
grep -q 'no PT_INTERP' "$tmp/static.out" \
    || fail "static ELF failed for the wrong reason: $(cat "$tmp/static.out")"

# (b) An ELF requiring a newer glibc than the ceiling must be refused.
newer_rc=$(run_case newer_glibc)
[ "$newer_rc" -ne 0 ] || fail "ELF requiring GLIBC_2.99 passed the guard"
grep -q "requires GLIBC_2.99, above the baked ceiling $ceiling" "$tmp/newer_glibc.out" \
    || fail "newer-glibc ELF failed for the wrong reason: $(cat "$tmp/newer_glibc.out")"

# Positive control: the same predicate accepts an ELF within the ceiling, so the
# failures above are attributable to the fixture, not a dead guard.
good_rc=$(run_case good)
[ "$good_rc" -eq 0 ] \
    || fail "known-good ELF was rejected: $(cat "$tmp/good.out")"

printf 'PASS: guard rejects static and over-ceiling ELFs; accepts a good one\n'
