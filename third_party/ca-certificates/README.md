# third_party/ca-certificates: Mozilla NSS trust store (PEM CA bundle)

Pinned copy of Mozilla's NSS `certdata.txt` (the root store that ships with
Firefox) plus a small Go converter that emits a trust-filtered PEM bundle for
the runtime images' `/etc/ssl/certs/ca-certificates.crt`.

Both `strim-ddns` and the `strimserver` v2 runtime images link libcurl with
`CURL_CA_BUNDLE="/etc/ssl/certs/ca-certificates.crt"`, so their FROM-scratch
images must ship the bundle at that exact path. The bundle is produced by
`//third_party/ca-certificates:ca-certificates.crt` and installed at
`/etc/ssl/certs/ca-certificates.crt` (mode `0644`) by each image's rootfs.

## Pin

`pin.json` is the single source of truth. It pins the raw file at the frozen
gecko-dev commit `bc977a80f4fcf465681209d431c9dfe549f224cf`:

- upstream:
  `https://raw.githubusercontent.com/mozilla/gecko-dev/bc977a80f4fcf465681209d431c9dfe549f224cf/security/nss/lib/ckfw/builtins/certdata.txt`
- asset: `certdata.txt`
- sha256: `579f336ace2e5717b8ecc06002ce0cce96f70623d188e1999c34b0f77696d3e9`

This is a raw file pin, not a source tarball, so it has no `source_only` or
`strip_prefix`. `binary_sha256` equals `sha256` because the pinned asset is a
plain text file with no executable bit.

The module extension `ca-certificates-module-extension.bzl` downloads the file
into `@ca_certificates//:certdata.txt`; `MODULE.bazel` wires it with
`use_extension` / `certdata(name = "ca_certificates")` / `use_repo`.

## Trust filter

`convert.go` parses the `CKO_CERTIFICATE` and `CKO_NSS_TRUST` objects and joins
them on their `CKA_ISSUER` + `CKA_SERIAL_NUMBER` bytes. A certificate is written
as an X.509 PEM block only when all of these hold:

1. A matching trust object exists and `CKA_TRUST_SERVER_AUTH` is
   `CKT_NSS_TRUSTED_DELEGATOR`. `CKT_NSS_NOT_TRUSTED` and
   `CKT_NSS_MUST_VERIFY_TRUST` are excluded, so explicitly distrusted roots and
   email-only / code-signing-only roots do not enter the TLS server store.
2. The certificate has no `CKA_NSS_SERVER_DISTRUST_AFTER` date; such a cert is
   marked as no longer valid for server authentication.
3. The certificate parses as X.509 and `BasicConstraints` asserts `CA:TRUE`;
   non-CA leaf entries are dropped.

Output is pure, concatenated PEM (`BEGIN/END CERTIFICATE`) blocks.

## Build and test

```sh
bazel build //third_party/ca-certificates:ca-certificates.crt
bazel test //third_party/ca-certificates:convert_test
```

`convert.bzl` defines the `certificate_bundle` rule: it declares the output
file, runs the converter with the source and output paths as arguments, and
returns that file in `DefaultInfo`.

`//third_party/ca-certificates:convert_test` builds small certificates at test
time and renders them into an inline certdata fixture covering an included
trusted CA, an explicitly distrusted CA, an email-only CA, a non-CA leaf, and a
server-distrust-after CA.
