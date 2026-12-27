# expected-pins.md — RED oracle for the check-deps extractor wave

Human-readable companion to `expected-pins.json`. It enumerates every pin token
the **new extractors** are expected to surface, grouped by source and derived
from the **actual working tree** (no invented values).

## How to read this

- `kind=version` → `version` holds a version / tag / commit / date / AMI-id /
  epoch.
- `kind=integrity` → `version` holds a sha256/sha digest. For `http_archive` and
  `http_file` rows the digest name carries a `:sha256` suffix (e.g.
  `cares:sha256`) so `(source,file,name)` stays unique; `oci.pull` digest rows
  keep the base image name (e.g. `alpine`) with the `sha256:` digest in
  `version`.
- `tracked_now=yes` → the **current committed-baseline** check-deps pipeline
  already surfaces this pin (the `extractorimpl` extractors plus the native
  `go list -u` / `pnpm outdated` batch resolver in `main.go`).
- `tracked_now=no` → a new extractor must surface it (MODULE.bazel custom rules,
  extra shell-script pins, `.env`, Stream Deck manifest fields, CI `with:`
  inputs, lockfile-transitive inventory, `third_party/*/pin.json`).

> Secrets in `.env` (Twitch keys, DDNS password) are deliberately **not**
> enumerated.

## Summary counts

| Metric | Count |
|---|---|
| Total pin tokens | **220** |
| Currently tracked (`tracked_now=yes`) | **112** |
| Newly to track (`tracked_now=no`) | **108** |
| Distinct sources | **28** |

### Counts by source

| Source | Entries |
|---|---|
| MODULE.bazel:http_archive | 35 |
| MODULE.bazel:http_file | 4 |
| MODULE.bazel:bazel_dep | 14 |
| MODULE.bazel:single_version_override | 3 |
| MODULE.bazel:oci.pull | 1 |
| MODULE.bazel:tarball_strip_symlinks | 2 |
| MODULE.bazel:deb_extract | 6 |
| MODULE.bazel:amd64_sysroot | 6 |
| MODULE.bazel:s3_http_archive | 4 |
| MODULE.bazel:s3_http_file | 6 |
| deploy/aws/fish-deploy.sh | 2 |
| deploy/aws/.env.example | 1 |
| third_party/cuda/manifest.json | 16 |
| third_party/pin.json | 31 |
| .env | 14 |
| streamdeck manifest | 4 |
| package.json | 10 |
| CI with inputs | 6 |
| CI uses | 8 |
| toolchain | 3 |
| lockfile transitive inventory | 4 |

## Full inventory

| source | file | name | version | kind | tracked_now |
|---|---|---|---|---|---|
| MODULE.bazel:http_archive | `MODULE.bazel` | curl | 8.24.0 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | curl:sha256 | 879678355aba249bff88332d297dae28c606dbd435720faa52d166c2abf15ef4 | integrity | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | mbedtls | 3.6.7 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | mbedtls:sha256 | a7e8bcbec0e6f761b4af24f25677626b35f762f68eef79c08677a363212d11f6 | integrity | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | cares | 1.34.9 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | cares:sha256 | 9364b70a12eb59a06830fb488d9357f90100dff0d98b23ea3593a183d43e6f2f | integrity | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | yyjson | 0.13.0 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | yyjson:sha256 | 34e0f62a2bc11ab20d601e8ca1cc2b2079503aa45119a19133d89d19b94a0fae | integrity | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | libsrt | 1.5.7 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | libsrt:sha256 | 017cd1e437ef2073a4dd10ddf7b55e86bc3d6ebac0393d13bd22f6a57055d32b | integrity | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | libfdk_aac | 3.0.0 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | libfdk_aac:sha256 | 8538ea8f0f9915e460c106a13e1866a9e13c7ee48c1b67d0b2cf7b4e8159bd1a | integrity | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | libav | 519e42c103de98a34fc07c2a52c0d6d7b25031f2bd4e42d544bc409fe9fb6477 | integrity | no |
| MODULE.bazel:http_archive | `MODULE.bazel` | nv_codec_headers | 13.1.15 | version | yes |
| MODULE.bazel:http_archive | `MODULE.bazel` | nv_codec_headers:sha256 | 2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7 | integrity | yes |
| MODULE.bazel:http_file | `MODULE.bazel` | iperf3_apk | 3.19.1-r1 | version | yes |
| MODULE.bazel:http_file | `MODULE.bazel` | iperf3_apk:sha256 | c8fa78ac30761d2dc47d5db7b9056a3b5cfdd565af173a4be1e4449a6b7fd664 | integrity | yes |
| MODULE.bazel:http_file | `MODULE.bazel` | iperf3_apk_arm64 | 3.19.1-r1 | version | yes |
| MODULE.bazel:http_file | `MODULE.bazel` | iperf3_apk_arm64:sha256 | da2a7b7eaaa0fc1427897999578cef7deb9b283fe220ac0ae38f80e1fc584199 | integrity | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | platforms | 1.1.0 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | bazel_skylib | 1.9.2 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | rules_shell | 0.10.0 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | rules_cc | 0.2.31 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | hermetic_cc_toolchain | 4.3.0 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | rules_go | 0.66.0 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | gazelle | 0.54.0 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | aspect_bazel_lib | 2.22.5 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | rules_oci | 2.3.5 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | rules_pkg | 1.4.0 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | aspect_rules_js | 3.6.1 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | aspect_rules_ts | 3.10.1 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | rules_nodejs | 6.7.7 | version | yes |
| MODULE.bazel:bazel_dep | `MODULE.bazel` | stackctl | 0.4.0 | version | yes |
| MODULE.bazel:single_version_override | `MODULE.bazel` | aspect_bazel_lib | 2.22.5 | version | yes |
| MODULE.bazel:single_version_override | `MODULE.bazel` | bazel_lib | 3.9.0 | version | yes |
| MODULE.bazel:single_version_override | `MODULE.bazel` | rules_cc | 0.2.31 | version | yes |
| MODULE.bazel:oci.pull | `MODULE.bazel` | alpine | sha256:25109184c71bdad752c8312a8623239686a9a2071e8825f20acb8f2198c3f659 | integrity | yes |
| MODULE.bazel:amd64_sysroot | `MODULE.bazel` | amd64_sysroot:libc6 | 2.41-11cross1 | version | no |
| MODULE.bazel:amd64_sysroot | `MODULE.bazel` | amd64_sysroot:libc6:sha256 | 54ef8425cbc7c45888981e6ef23529df4d056688a6c71a415fcc95a404522b9f | integrity | no |
| MODULE.bazel:amd64_sysroot | `MODULE.bazel` | amd64_sysroot:libgcc | 14.2.0-19cross1 | version | no |
| MODULE.bazel:amd64_sysroot | `MODULE.bazel` | amd64_sysroot:libgcc:sha256 | c6642e5d83ad232573c2a45efb5b407b06eb61af2220eb1c922d0380dd446286 | integrity | no |
| MODULE.bazel:amd64_sysroot | `MODULE.bazel` | amd64_sysroot:linux_libc | 6.12.38-1cross1 | version | no |
| MODULE.bazel:amd64_sysroot | `MODULE.bazel` | amd64_sysroot:linux_libc:sha256 | da463ddd3ee96b37c33f16da99c47b03b4e514888d3d853e73253ee73bd0d7d8 | integrity | no |
| MODULE.bazel:s3_http_file | `MODULE.bazel` | offline_segment_dist | — | version | no |
| MODULE.bazel:s3_http_file | `MODULE.bazel` | offline_segment_dist:sha256 | 05ff15e41a61e9478b005135699a130e21a7efab21b6a1bcae1aa30bd3182f7d | integrity | no |
| deploy/aws/fish-deploy.sh | `deploy/aws/fish-deploy.sh` | fish | 4.10.0 | version | no |
| deploy/aws/fish-deploy.sh | `deploy/aws/fish-deploy.sh` | fish-4.10.0-linux-x86_64.tar.xz:sha256 | 94536e26ee0edfc849ca6fa51dd43250365d3f26f17340a1d54af1749c8ffae6 | integrity | no |
| deploy/aws/.env.example | `deploy/aws/.env.example` | dlami | ami-0eb917ce8b21a5a71 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_nvcc_linux_x86_64 | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_nvcc_linux_x86_64:sha256 | ac41262734f3c62cd75a502081cfae093b03b846d7f9274d8b1eb41f83209b96 | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_nvcc_linux_sbsa | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_nvcc_linux_sbsa:sha256 | 0c6756fdda5a4c5159dc5181788bd68c9d261e71d6f299ebb241185e113254a3 | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_cudart_linux_x86_64 | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_cudart_linux_x86_64:sha256 | 26ca1b8963ce1b73e0e77113c711730545cacaaee7233c0526477d96d4c621fe | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_cudart_linux_sbsa | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_cudart_linux_sbsa:sha256 | 9da80d6aa87f5bc46971c1343024f30a850aca9aac03da95219880aaf854154f | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_crt_linux_x86_64 | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_crt_linux_x86_64:sha256 | 0df5c0ca27392152f370751c82b27ff1ab67661e4810cfc7248e2e03479c9ae0 | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_crt_linux_sbsa | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | cuda_crt_linux_sbsa:sha256 | 65d373eead42f1544363027c9ee3e6e6eb223c27743749e84ce1e9595bc71b33 | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | libnvvm_linux_x86_64 | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | libnvvm_linux_x86_64:sha256 | 8dd4866e387f0ce2259e8dcc91bebdbb59f84c6d4505b3bba46ae91b9a11dd16 | integrity | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | libnvvm_linux_sbsa | 13.5.37 | version | yes |
| third_party/cuda/manifest.json | `third_party/cuda/manifest.json` | libnvvm_linux_sbsa:sha256 | 6c79308860d5eb47c6dd3693652a4d7cd430050438d31d5f036aa0b19583f2ea | integrity | yes |
| third_party/pin.json | `third_party/yyjson/pin.json` | yyjson | 0.13.0 | version | no |
| third_party/pin.json | `third_party/yyjson/pin.json` | yyjson:sha256 | 34e0f62a2bc11ab20d601e8ca1cc2b2079503aa45119a19133d89d19b94a0fae | integrity | no |
| third_party/pin.json | `third_party/cares/pin.json` | c-ares | 1.34.9 | version | no |
| third_party/pin.json | `third_party/cares/pin.json` | c-ares:sha256 | c222b6d681096f9444d2c4863d2c1174019e27cacca0a4a5c114d36dd7d7bf78 | integrity | no |
| third_party/pin.json | `third_party/curl/pin.json` | curl | 8.24.0 | version | no |
| third_party/pin.json | `third_party/curl/pin.json` | curl:sha256 | 879678355aba249bff88332d297dae28c606dbd435720faa52d166c2abf15ef4 | integrity | no |
| third_party/pin.json | `third_party/mbedtls/pin.json` | mbedtls | 3.6.7 | version | no |
| third_party/pin.json | `third_party/mbedtls/pin.json` | mbedtls:sha256 | a7e8bcbec0e6f761b4af24f25677626b35f762f68eef79c08677a363212d11f6 | integrity | no |
| third_party/pin.json | `third_party/libsrt/pin.json` | srt | 1.5.7 | version | no |
| third_party/pin.json | `third_party/libsrt/pin.json` | srt:sha256 | 017cd1e437ef2073a4dd10ddf7b55e86bc3d6ebac0393d13bd22f6a57055d32b | integrity | no |
| third_party/pin.json | `third_party/libfdk_aac/pin.json` | fdk-aac | 3.0.0 | version | no |
| third_party/pin.json | `third_party/libfdk_aac/pin.json` | fdk-aac:sha256 | 8538ea8f0f9915e460c106a13e1866a9e13c7ee48c1b67d0b2cf7b4e8159bd1a | integrity | no |
| third_party/pin.json | `third_party/nv-codec-headers/pin.json` | nv-codec-headers | n13.1.15.0 | version | no |
| third_party/pin.json | `third_party/nv-codec-headers/pin.json` | nv-codec-headers:sha256 | 2255bc74d038b95aa4be30f5f66322c2176acbdb90ada1851db6993536fbeaf7 | integrity | no |
| third_party/pin.json | `third_party/cuda/pin.json` | cuda | 13.5.0 | version | no |
| third_party/pin.json | `third_party/cuda/pin.json` | cuda:sha256 | 401529e951b845788177f999c0756c520c4d0db1cd4cd05c0a295e331884b596 | integrity | no |
| third_party/pin.json | `third_party/libav/pin.json` | FFmpeg | 1a748fe2cd43e3ead22fafb1b5b7d77f153898a8 | version | no |
| third_party/pin.json | `third_party/libav/pin.json` | FFmpeg:sha256 | 519e42c103de98a34fc07c2a52c0d6d7b25031f2bd4e42d544bc409fe9fb6477 | integrity | no |
| third_party/pin.json | `third_party/debian/pin.json` | debian-donors | 20261104T000000Z | version | no |
| .env | `.env` | PROJECT_GO_VERSION_TAG | go1.27.5 | version | no |
| .env | `.env` | S3_BUCKET_NAME | strimserver.cvbn.cc | version | no |
| .env | `.env` | IPERF3_DEPLOYMENT_FILE_NAME | iperf3-deployment.tar | version | no |
| .env | `.env` | VPC_ID | vpc-0ac0b7b5d05c5d55c | version | no |
| .env | `.env` | OPERATOR_CIDR | 104.218.148.0/24 | version | no |
| .env | `.env` | INSTANCE_TYPE | g4dn.xlarge | version | no |
| .env | `.env` | CFN_STACK_NAME | strimserver | version | no |
| .env | `.env` | KEY_NAME | sd-experiment-key | version | no |
| .env | `.env` | ENABLE_DDNS | true | version | no |
| streamdeck manifest | `tools/streamdeck-plugin/com.chroniccmposer.strimserver.sdPlugin/manifest.json.template` | SDKVersion | 2 | version | no |
| streamdeck manifest | `tools/streamdeck-plugin/com.chroniccmposer.strimserver.sdPlugin/manifest.json.template` | Software.MinimumVersion | 6.6 | version | no |
| streamdeck manifest | `tools/streamdeck-plugin/com.chroniccmposer.strimserver.sdPlugin/manifest.json.template` | Nodejs.Version | 24 | version | no |
| streamdeck manifest | `tools/streamdeck-plugin/com.chroniccmposer.strimserver.sdPlugin/manifest.json.template` | OS.mac.MinimumVersion | 13 | version | no |
| package.json | `tools/streamdeck-plugin/package.json` | packageManager | pnpm@12.31.0 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | engines.node | >=26 | version | no |
| package.json | `tools/streamdeck-plugin/package.json` | dependencies:@elgato/streamdeck | ^2 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:@rollup/plugin-commonjs | 29.0.3 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:@rollup/plugin-node-resolve | ^16 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:@rollup/plugin-typescript | ^12 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:@types/node | 26.6.6 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:rollup | 4.64.5 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:tslib | ^2 | version | yes |
| package.json | `tools/streamdeck-plugin/package.json` | devDependencies:typescript | 6.0.3 | version | yes |
| toolchain | `.bazelversion` | Bazel | 9.4.0 | version | yes |
| toolchain | `tools/streamdeck-plugin/.nvmrc` | Node | 26.15.1 | version | yes |
| lockfile transitive inventory | `tools/streamdeck-plugin/pnpm-lock.yaml` | pnpm-lock:transitive-packages | 53 | version | no |
| lockfile transitive inventory | `MODULE.bazel.lock` | MODULE.bazel.lock:bcr-registry-modules | 49 | version | no |
| lockfile transitive inventory | `MODULE.bazel.lock` | MODULE.bazel.lock:bcr-registry-file-hashes | 281 | version | no |
