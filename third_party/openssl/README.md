# openssl

Static `libcrypto` and `libssl` targets built from the pinned OpenSSL source
archive. `libssl` depends on `libcrypto`; consumers link `@openssl//:ssl`
and/or `@openssl//:crypto`, or the stable in-repo labels
`//third_party/openssl:libssl` and `//third_party/openssl:libcrypto`.

## Pin and wiring

`pin.json` is the single source of truth for the archive name, version, upstream
URL, SHA-256, and strip prefix. `MODULE.bazel` wires the OpenSSL module
extension in `openssl-module-extension.bzl`, which validates those fields,
downloads and extracts the pinned archive, applies the committed
generated-config patch, and writes `BUILD.openssl` as the fetched repository's
root `BUILD.bazel`.

## Build shape

`BUILD.openssl` defines private `headers` and `internal_headers` header
targets, then `cc_library` targets `crypto` and `ssl` with the object lists
derived from OpenSSL's own Makefile for the configured option set. Both
libraries are `linkstatic = True`, use `-fPIC -pthread`, and compile with the
same `OPENSSL_BUILDING_OPENSSL`, `OPENSSL_USE_NODELETE`, `OPENSSL_PIC`,
`L_ENDIAN`, `NDEBUG`, and install-directory defines. `textual_hdrs` carries the
`.c` and `.inc` fragments that OpenSSL includes textually.

The libraries are configured with `no-shared no-asm no-tests no-docs no-apps`.
Disabling assembly keeps the generated configuration portable across Linux
amd64, Linux arm64, and the later macOS arm64 build; the accepted trade-off is
lower raw crypto speed than an assembly build.

## Generated configuration patch (`patches/`)

OpenSSL generates public headers, internal config headers, DER OID tables,
`crypto/params_idx.c`, and `crypto/buildinf.h` from `.in` templates during its
configure/build step. Those outputs are committed as
`patches/openssl_generated_config.patch` and applied by the module extension
with strip level 1, and the same patch can be reused unchanged for the macOS
arm64 build.

To regenerate, extract the pinned tarball, run OpenSSL's `Configure` with
`no-shared no-asm no-tests no-docs no-apps` and a fixed `SOURCE_DATE_EPOCH`,
generate the files through the generated Makefile and `util/mkbuildinf.pl`,
and encode the same paths relative to the archive root in
`patches/openssl_generated_config.patch`.
