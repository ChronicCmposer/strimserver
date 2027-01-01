# openssl (OpenSSL 3.5.10)

Static `libcrypto` and `libssl` targets built from the pinned OpenSSL 3.5 LTS
source archive. `libssl` depends on `libcrypto`; consumers link
`@openssl//:ssl` and/or `@openssl//:crypto`, or the stable in-repo labels
`//third_party/openssl:libssl` and `//third_party/openssl:libcrypto`.

## Pin

| Field | Value |
|-------|-------|
| Upstream | `https://github.com/openssl/openssl/releases/download/openssl-3.5.10/openssl-3.5.10.tar.gz` |
| Name / version | `openssl` / `3.5.10` |
| SHA-256 | `809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03` |
| `strip_prefix` | `openssl-3.5.10` |
| Repo / package | `@openssl` / `third_party/openssl` |

`MODULE.bazel` fetches the archive through a standard `http_archive` rule whose
`patches` list applies the committed generated-file patch and `BUILD.openssl`.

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
`patches/openssl_generated_config.patch` and applied by the `http_archive`
`patches` list (`patch_strip = 1`), and the same patch can be reused unchanged
for the macOS arm64 build.

To regenerate, extract the pinned tarball, run OpenSSL's `Configure` with
`no-shared no-asm no-tests no-docs no-apps` and a fixed `SOURCE_DATE_EPOCH`,
generate the files through the generated Makefile and `util/mkbuildinf.pl`,
and encode the same paths relative to the archive root in
`patches/openssl_generated_config.patch`.
