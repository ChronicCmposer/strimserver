# Defect Log — OBS raw-output plugin, mTLS control/ingest, and end-to-end latency telemetry

Format: `D-<phase>-NN` entries with severity (Critical/Major/Minor/Nitpick), category, phase, date, evidence, root cause, fix or disposition, and regression test reference. Critical and Major defects must be closed before the next phase begins.

Categories: **Factual**, **Missing/Underspecified**, **Failure-mode/Edge**, **Risk/Privacy/Security**, **Process/Usability**, **Consistency**.

## Phase 1 — OpenSSL third-party package (Linux)

### D-01-01 — OpenSSL configure outputs are absent from the release tarball and need a committed overlay

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 1
- Date: 2027-01-01
- Evidence: The pinned OpenSSL release tarball ships `.in` templates but not `include/openssl/configuration.h`, the configured public headers such as `include/openssl/ssl.h`, `crypto/params_idx.c`, `crypto/buildinf.h`, or `providers/common/der/der_*_gen.{c,h}`. `third_party/openssl/patches/openssl_generated_config.patch` now carries the 51 generated files and the module extension applies them into the fetched `@openssl` repository.
- Root cause: OpenSSL generates those files during its configure/build phase from `configdata.pm` and Perl templates; a plain Bazel source fetch has no configure action, so the generated tree must be committed as a deterministic overlay.
- Fix or disposition: Closed. Generated the overlay from the pinned tarball with `no-shared no-asm no-tests no-docs no-apps` and a fixed `SOURCE_DATE_EPOCH`, added the committed generated-files patch and wired it into the OpenSSL module extension, and documented regeneration in `third_party/openssl/README.md`.
- Regression test: `bazel test //third_party/openssl:all --jobs=1` passes; `--config=amd64` and `--config=arm64` OpenSSL library builds pass.

### D-01-02 — OpenSSL textually included `.c` and `.inc` fragments need `textual_hdrs`

- Severity: Major
- Category: Failure-mode/Edge
- Phase: 1
- Date: 2027-01-01
- Evidence: Initial `bazel build //third_party/openssl:libcrypto //third_party/openssl:libssl --jobs=1` failed compiling `providers/implementations/macs/blake2s_mac.c`, then `providers/implementations/keymgmt/ec_kmgmt.c`, `engines/e_afalg.c`, and `crypto/o_dir.c` with missing `blake2_mac_impl.c`, `ec_kmgmt_imexport.inc`, `e_afalg_err.c`, and `LPdir_unix.c`. `third_party/openssl/BUILD.openssl` now lists `crypto/des/ncbc_enc.c`, `providers/implementations/macs/blake2_mac_impl.c`, and the `textual_hdrs` globs `crypto/LPdir_*.c`, `engines/*_err.c`, and `providers/**/*.inc`.
- Root cause: OpenSSL's object set is derived from its own Makefile, which does not declare the `.c` and `.inc` fragments pulled in by `#include` as separate compilation units; Bazel strict include checking requires them in `textual_hdrs`.
- Fix or disposition: Closed. Added the textual include set to the private `internal_headers` target and verified both Linux architectures compile and link.
- Regression test: `bazel test //third_party/openssl:all --jobs=1` passes; `bazel build --config=amd64 //third_party/openssl:libcrypto //third_party/openssl:libssl --jobs=1` and the arm64 config equivalent pass.

### D-01-03 — Embedded OpenSSL build metadata would vary with generation time

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 1
- Date: 2027-01-01
- Evidence: `util/mkbuildinf.pl` defaults `crypto/buildinf.h` `DATE` to the current time unless `SOURCE_DATE_EPOCH` is set; the committed generated `crypto/buildinf.h` in `third_party/openssl/patches/openssl_generated_config.patch` has a fixed date and fixed `zig cc -O2` platform string.
- Root cause: Build metadata is generated at configure time, and an unpinned timestamp makes the committed overlay and resulting library non-reproducible across regenerations.
- Fix or disposition: Closed. Generated the overlay with a fixed `SOURCE_DATE_EPOCH` matching the pinned release date and documented the requirement in the README; accepted trade-off is that the runtime version string carries the fixed build date rather than the actual build time.
- Regression test: `bazel test //third_party/openssl:all --jobs=1` checks the runtime version string matches `OPENSSL_VERSION_TEXT`; overlay regeneration uses the documented fixed epoch.

### D-01-04 — `--config=arm64` workspace-status lookup uses a missing opt-tree tool binary

- Severity: Minor
- Category: Process/Usability
- Phase: 1
- Date: 2027-01-01
- Evidence: `bazel build --config=arm64 //third_party/openssl:libcrypto //third_party/openssl:libssl --jobs=1` failed with `bazel-bin/third_party/workspace-tools/workspace_status: No such file or directory`; `bazel-bin` pointed at the `aarch64-opt` output tree where the materialized `workspace_status` file was absent. Passing `--workspace_status_command=/bin/true` for the arm64 opt build allowed the target build to complete (1087 actions).
- Root cause: Pre-existing repository workspace-status setup assumes the materialized `//third_party/workspace-tools:workspace_status` exists in the selected configuration's `bazel-bin`; switching to the opt arm64 configuration after a fastbuild invocation leaves the symlink pointing at an output tree without that file.
- Fix or disposition: Deferred as a pre-existing environment/repo-configuration finding outside Phase 1; the Phase 1 verification build used the harmless workspace-status bypass and no product or test code was changed.
- Regression test: `bazel build --config=arm64 --workspace_status_command=/bin/true //third_party/openssl:libcrypto //third_party/openssl:libssl --jobs=1` passes.

### D-01-05 — Strict check-deps reports pre-existing missing-workspace extraction unknowns

- Severity: Minor
- Category: Consistency
- Phase: 1
- Date: 2027-01-01
- Evidence: `bazel run //tools/check-deps:check-deps --jobs=1 -- --strict --offline --native-tools=false --ignore` recognized both new `openssl` pins as `[ignored]` but exited non-zero with 11 pre-existing extraction unknowns: missing `.github/workflows`, `scripts/upload-artifact.sh`, `third_party/linters/pin.json`, `third_party/workspace-tools/pin.json`, `tools/ffmpeg-dist/{build.sh,publish.sh}`, `tools/openssh/{build.sh,publish.sh}`, and `tools/qemu/build-qemu.sh`.
- Root cause: Those workflow/script/pin files are absent from the current branch checkout, and the check-deps extractors fail closed for each missing source; the new OpenSSL pin itself is fully accounted for by `third_party/openssl/pin.json` plus the `MODULE.bazel` ignore entries.
- Fix or disposition: Deferred as a pre-existing workspace/content finding outside Phase 1; no missing source or unrelated fixture was changed, and focused dependency tests pass.
- Regression test: `bazel test //tools/deps-pins:all //tools/check-deps:extractorimpl_test //tools/check-deps:check_deps_test //tools/check-deps:expected_pins_values_test --strategy=TestRunner=local --test_env=BUILD_WORKSPACE_DIRECTORY=$PWD --jobs=1 --test_output=errors` passes (4/4).

### D-01-06 — Existing libsrt smoke-test link is incompatible with the host glibc target

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 1
- Date: 2027-01-01
- Evidence: `bazel build //third_party/libsrt:all --jobs=1` reached the existing `//third_party/libsrt:srt_smoke_test` link step and failed with `error: libc of the specified target requires dynamic linking`; `third_party/libsrt/BUILD.bazel` sets `linkopts = ["-static"]` while the default host target uses zig glibc. `bazel build //third_party/libsrt:libsrt @curl//:curl --jobs=1` passed (195 actions).
- Root cause: Pre-existing mismatch between the libsrt test's hard-coded `-static` link option and the host glibc zig toolchain; the musl configurations are the intended static targets. Phase 1 did not touch libsrt or curl.
- Fix or disposition: Deferred as an out-of-scope pre-existing failure; Phase 1 confirms the existing library targets build unchanged.
- Regression test: `bazel build //third_party/libsrt:libsrt @curl//:curl --jobs=1` passes; the libsrt smoke-test link failure is logged, not masked by editing its BUILD file.

### D-01-07 — OpenSSL is built without assembly to keep the generated configuration portable

- Severity: Nitpick
- Category: Process/Usability
- Phase: 1
- Date: 2027-01-01
- Evidence: `third_party/openssl/README.md` records the `no-asm` configure option and the generated `include/openssl/configuration.h` in `third_party/openssl/patches/openssl_generated_config.patch` includes `OPENSSL_NO_ASM`; both Linux amd64 and arm64 static builds succeed with the same generated configuration.
- Root cause: The pinned generated configuration is shared by multiple target architectures and a later macOS arm64 build; architecture-specific assembly would require separate generated configurations and toolchain-specific files.
- Fix or disposition: Accepted trade-off documented in the package README; handshake crypto uses portable C implementations. Revisit only if Phase 6/7 latency measurements show OpenSSL is a bottleneck.
- Regression test: `bazel test //third_party/openssl:all --jobs=1` passes, exercising SHA-256 and TLS context creation through the portable implementation.

### D-01-08 — OpenSSL archive used a bespoke repo rule instead of the repository's `http_archive` convention

- Severity: Minor
- Category: Consistency
- Phase: 1
- Date: 2027-01-01
- Evidence: PR #45 review comment on `MODULE.bazel` line 353: "this is wrong - fix it to look like the other dependencies per repo convention please". Phase 1 shipped `third_party/openssl/overlays.bzl` with a custom `openssl_archive` repo rule, while every other archive in `MODULE.bazel` is a plain `http_archive` (libsrt already supplies its committed overlay through the built-in `files` label map). The custom rule also forced `openssl_archive` special cases into `tools/check-deps` and `tools/deps-pins`.
- Root cause: The 51 configure-generated files were wired through a per-package wrapper repo rule instead of the built-in `http_archive` `files` overlay map, adding a non-standard repo rule and matching extractor/test special cases.
- Fix or disposition: Superseded by D-01-09, then D-01-10. Replaced `openssl_archive` with a standard `http_archive`, deleted `third_party/openssl/overlays.bzl`, dropped the `openssl_archive` cases from the check-deps extractor and deps-pins test, and updated `third_party/openssl/BUILD.bazel`, `third_party/openssl/README.md`, and `deps-ignore.json`; review then rejected the inline `files` map in favor of the committed `patches` convention.
- Regression test: `bazel test //third_party/openssl:all //tools/deps-pins:all //tools/check-deps:extractorimpl_test //tools/check-deps:check_deps_test --workspace_status_command=/bin/true --strategy=TestRunner=local --test_env=BUILD_WORKSPACE_DIRECTORY=$PWD --jobs=1 --test_output=errors` passes; Linux native/amd64/arm64 OpenSSL builds pass.

### D-01-09 — OpenSSL overlay was inlined as a 51-entry `files` map instead of the repository's patch convention

- Severity: Minor
- Category: Consistency
- Phase: 1
- Date: 2027-01-01
- Evidence: PR #45 review comment on `MODULE.bazel` line 353 asked for the dependency to look like the others per repo convention. PR #45 head `d19e942` still inlined a 51-entry `files` map into `MODULE.bazel`, while the repository convention is a standard `http_archive` with `patches`/`patch_strip` for generated file sets (`cares`), a `files` map only for one tiny generated file (`libsrt`), and a documented custom wrapper only for `libav`'s large per-arch overlay map.
- Root cause: The 51 configure-generated OpenSSL files were committed under `third_party/openssl/overlay/` and wired through the built-in `http_archive` `files` map, which bloated `MODULE.bazel` instead of following the committed-patch pattern used by `cares`.
- Fix or disposition: Superseded by D-01-10. Added `third_party/openssl/patches/openssl_generated_config.patch` with all 51 generated files relative to the archive root, switched `@openssl` in `MODULE.bazel` to a plain `http_archive` with `build_file`, `patch_strip = 1`, `patches`, `sha256`, `strip_prefix`, and `url` (later superseded by the module extension in D-01-10), deleted `third_party/openssl/overlay/`, exported `patches/**` from `third_party/openssl/BUILD.bazel`, and updated `third_party/openssl/README.md`; no `openssl_archive` symbol or OpenSSL special case remains.
- Regression test: `bazel test //third_party/openssl:all --jobs=1 --test_output=errors` passes; native, `--config=amd64`, and `--config=arm64` OpenSSL library builds pass; focused `//tools/deps-pins:all` and check-deps tests pass.

### D-01-10 — OpenSSL archive bypassed the repository's module-extension pin convention

- Severity: Minor
- Category: Consistency
- Phase: 1
- Date: 2027-01-01
- Evidence: PR #45 review required OpenSSL to follow the libaws/workspace-tools module-extension pattern (`use_extension` with an `.archive` tag carrying `name` and `pin`, plus `use_repo`) with the archive pin in `third_party/openssl/pin.json`; the branch still wired `@openssl` as a direct `http_archive` in `MODULE.bazel`.
- Root cause: The generated-config patch was applied through the built-in `http_archive` rule, leaving OpenSSL as the only third-party archive outside the per-package pin extension convention and duplicating pin fields in `MODULE.bazel`.
- Fix or disposition: Closed. Added `third_party/openssl/openssl-module-extension.bzl` with the `openssl` module extension, the `archive` tag class, and a private repository rule that validates every `pin.json` field, downloads with sha256 and strip prefix, applies the committed generated-config patch through `ctx.patch` at strip level 1, and writes the fetched repository root BUILD from `BUILD.openssl`. Added `strip_prefix` to `pin.json`, replaced the `http_archive` block in `MODULE.bazel` with the extension call, exported the extension file, removed the stale MODULE ignore entry, scrubbed dependency version numbers from the README and this log, and updated `tools/deps-pins`. Supersedes D-01-08 and D-01-09.
- Regression test: `bazel test //third_party/openssl:all //tools/deps-pins:all //tools/check-deps:extractorimpl_test //tools/check-deps:check_deps_test --workspace_status_command=/bin/true --strategy=TestRunner=local --test_env=BUILD_WORKSPACE_DIRECTORY=$PWD --jobs=1 --test_output=errors` passes; native, `--config=amd64`, and `--config=arm64` OpenSSL library builds pass; `//third_party/openssl:all` runs the smoke test.
## Phase 2 — OpenSSL C bridge and Rust FFI for PKI

### D-02-01 — EKU check failed on certificates loaded from PEM because of an uninitialized extension index

- Severity: Major
- Category: Failure-mode/Edge
- Phase: 2
- Date: 2027-01-01
- Evidence: `bazel test //third_party/openssl:all --jobs=1` failed in `pki_test::ca_server_client_round_trip` at the loaded server certificate EKU assertion with `failed to parse extended key usage extension`. The same certificate passed EKU checks before the PEM round-trip. `strim_pki_cert_has_eku` called `X509_get_ext_d2i(cert->x509, NID_ext_key_usage, NULL, &index)` with an uninitialized `index`; `X509V3_get_d2i` treats `*idx` as the starting extension position, so stale stack data could skip the extension or report a parse failure.
- Root cause: The bridge passed a non-null, uninitialized search index to the OpenSSL extension decoder instead of requesting the first matching extension.
- Fix or disposition: Closed. `strim_pki_cert_has_eku` now checks extension presence with `X509_get_ext_by_NID(..., -1)` and decodes with a null index, so an absent EKU returns false and a present malformed extension still returns an error. Regression covered by the C bridge EKU checks and the Rust PEM round-trip EKU assertions.
- Regression test: `bazel test //third_party/openssl:all --jobs=1 --nocache_test_results --test_output=all` passes (2/2 tests).

### D-02-02 — Rust test binary linking the OpenSSL bridge embedded hermetic toolchain working-directory paths

- Severity: Major
- Category: Failure-mode/Edge
- Phase: 2
- Date: 2027-01-01
- Evidence: `bazel test //third_party/openssl:all --jobs=1` failed while compiling `//third_party/openssl:pki_test`: rules_rs `process_wrapper --check-output-for-working-dir` reported that the output binary embedded `/var/lib/nativelink/work/3a7c09ef-21f9-42fe-832e-84fbabf83fa8/work`. The path occurred in the binary's `.debug_info` and `.debug_str` sections, originating from debug info in the Zig glibc/unwind static archives pulled in when linking `@openssl//:crypto` into the Rust test.
- Root cause: The hermetic Zig support archives contain absolute build-directory debug paths, and the default fastbuild Rust link for a binary with the static OpenSSL dependency retained that debug info; rules_rs rejects outputs containing the working directory.
- Fix or disposition: Closed. `third_party/openssl/BUILD.bazel` sets `linkopts = ["-Wl,--strip-debug"]` on the `openssl_bridge` C library so consumers link without embedded native debug paths. Accepted trade-off: binaries linking the bridge have no native debug sections; opt configs already strip and the bridge is not a debug target. Revisit the linker flag when Phase 13 adds the macOS cross-build with an Apple linker.
- Regression test: `bazel test //third_party/openssl:all --jobs=1 --nocache_test_results --test_output=all` builds and passes (2/2 tests).

### D-02-03 — Hermetic baseline test fails when the remote test runner starts it outside the workspace

- Severity: Minor
- Category: Process/Usability
- Phase: 2
- Date: 2027-01-01
- Evidence: `bazel test //tools/hermetic-baseline:hermetic_baseline_test --jobs=1` failed all six tests with `no MODULE.bazel found from /`. The same test passes with `--strategy=TestRunner=local` (1/1). The target carries `external` and `no-sandbox` tags and its `repoRoot` helper locates the repository by walking up from the current working directory unless `BUILD_WORKSPACE_DIRECTORY` is set.
- Root cause: The pre-existing test assumes a workspace working directory; the remote test runner runs it from `/`.
- Fix or disposition: Deferred as a pre-existing test-harness limitation outside Phase 2; no code was changed. Phase 2 hermetic verification used the local TestRunner for this baseline guard alongside the default hermetic build and test run for `//third_party/openssl:all`.
- Regression test: `bazel test //tools/hermetic-baseline:hermetic_baseline_test --jobs=1 --strategy=TestRunner=local` passes (1/1).

### D-02-04 — Phase 2 bridge and wrapper sources were placed under core/ instead of third_party/openssl

- Severity: Minor
- Category: Consistency
- Phase: 2
- Date: 2027-01-01
- Evidence: PR #46 review comment: the Phase 2 OpenSSL C bridge and Rust FFI wrapper files were added under `core/openssl/`, while `third_party/openssl/` already holds the pinned OpenSSL package; `core/` is reserved for first-party application code.
- Root cause: The Phase 2 wrapper sources were created as a new package under `core/` rather than alongside the dependency package they wrap.
- Fix or disposition: Closed. Moved the bridge header, bridge source, bridge C test, Rust FFI library source, and Rust PKI test to `third_party/openssl/` (`openssl_bridge.h`, `openssl_bridge.c`, `openssl_bridge_test.c`, `src/lib.rs`, `tests/pki_test.rs`); deleted `core/openssl/`; merged the `openssl_bridge`, `openssl_bridge_test`, `strimserver_openssl`, and `pki_test` targets into `third_party/openssl/BUILD.bazel` next to the existing `openssl_smoke_test`, `libcrypto`, and `libssl` targets with unchanged target names, crate name, public API, and behavior. Updated the Phase 2 path references in this record to `//third_party/openssl`. Location-only change; no code logic was modified.
- Regression test: `bazel test //third_party/openssl:all --jobs=1 --nocache_test_results --test_output=all` passes (3/3 tests: `openssl_smoke_test`, `openssl_bridge_test`, `pki_test`); `bazel test //tools/hermetic-baseline:hermetic_baseline_test --jobs=1 --strategy=TestRunner=local` passes (1/1); `git grep -n 'core/openssl'` returns no matches.

## Phase 3 — `strimserver-deploy` skeleton and `pki init` / `pki issue-client`

### D-03-01 — Validity flag names, lifetimes, and client override contract are underspecified

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 3
- Date: 2027-01-01
- Evidence: The plan and issue #25 require `pki init` to validate all validity flags and `pki issue-client` to follow default validity rules, but list no flag names, default lifetimes, or allowed range; the only listed init options are `--pki-dir` and `--hostname`.
- Root cause: The Phase 3 CLI contract omitted the validity option details while the Phase 2 bridge enforces 1..36500 days.
- Fix or disposition: Closed with explicit CLI defaults and validation. `pki init` accepts `--ca-validity-days` (default 3650) and `--server-validity-days` (default 825), validates both as integers in 1..36500, and rejects server validity exceeding CA validity. `pki issue-client` keeps the fixed syntax with default client validity 825 days.
- Regression test: `pki_cli_test::init_supports_pki_dir_hostname_and_validity_overrides`, `pki_cli_test::init_rejects_invalid_validity_and_hostname_flags`, and `pki_cli_test::issue_client_writes_fixed_files_modes_and_verifiable_chain` pass.

### D-03-02 — Non-directory PKI path was reported as an existing CA

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 3
- Date: 2027-01-01
- Evidence: Review of `pki::entry_exists` showed `symlink_metadata(pki_dir/ca.crt)` returning `ENOTDIR` when `--pki-dir` points at a regular file; the non-`NotFound` error was classified as an existing entry and produced `refusing to overwrite existing CA in ...` instead of a directory creation failure.
- Root cause: All metadata errors except `NotFound` were treated as file presence.
- Fix or disposition: Closed. `entry_exists` now treats both `NotFound` and `NotADirectory` as absent, so directory creation reports `failed to create directory` for non-directory paths while permission errors still fail closed as existing entries.
- Regression test: `pki_cli_test::init_refuses_to_overwrite_existing_ca` covers a regular-file `--pki-dir` and asserts the directory failure wording.

### D-03-03 — Client issuance kept the read CA key PEM in a non-zeroized buffer

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 3
- Date: 2027-01-01
- Evidence: During Phase 3 review, `pki::issue_client` read `ca.key` into a `Vec<u8>`, parsed it with `Key::from_pem`, and left that copy zeroized only by process exit; Phase 2's `Pem` wrapper already zeroizes generated key material on drop.
- Root cause: The read path bypassed the Phase 2 `Pem` ownership type because the bridge has no file loader.
- Fix or disposition: Closed. `pki::issue_client` now parses the key first and zeroizes the CA key PEM buffer immediately after that parse attempt, including on the parse error path, using the existing in-repo `zeroize` crate.
- Regression test: `pki_cli_test::issue_client_reports_clear_errors_without_printing_secrets` and the output-redaction assertions in the PKI CLI tests pass; zeroization itself is not observable through CLI output.

### D-03-04 — Overwrite refusal is stricter than the explicit CA-only requirement

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 3
- Date: 2027-01-01
- Evidence: The plan explicitly requires refusing to overwrite an existing CA but does not define repeat behavior for existing `server.crt`/`server.key` during init or existing `client.crt`/`client.key`/`ca.crt` in `--out` during client issuance.
- Root cause: Reissue/rotation semantics are not part of Phase 3.
- Fix or disposition: Accepted trade-off and closed as strict refusal. `pki init` refuses existing CA and server files; `pki issue-client` refuses any existing fixed output file before writing, so failed or repeated runs never silently replace key material. Tests assert byte preservation of pre-existing files.
- Regression test: `pki_cli_test::init_refuses_to_overwrite_existing_ca` and `pki_cli_test::issue_client_reports_clear_errors_without_printing_secrets` pass.

### D-03-05 — Client lifetime is not bounded by the issuing CA lifetime

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 3
- Date: 2027-01-01
- Evidence: The Phase 2 `Certificate` FFI exposes common-name, key-match, chain-verify, and EKU checks only; it has no not-before/not-after accessor, so `pki issue-client` cannot compare its 825-day default against a shortened custom CA validity.
- Root cause: Phase 2's bridge interface has no certificate validity inspection API.
- Fix or disposition: Deferred as a Phase 2 contract gap; Phase 3 validates the init server/CA relationship (`server_validity_days <= ca_validity_days`) and relies on the bridge to validate CA certificate/key match for client issuance. No Phase 2 API was widened in this phase.
- Regression test: `pki_cli_test::init_rejects_invalid_validity_and_hostname_flags` covers the CA/server relationship, and `pki_cli_test::issue_client_writes_fixed_files_modes_and_verifiable_chain` covers client chain verification.

## Phase 4 — libaws SSM `PutParameter` API and repin

### D-04-01 — SSM error mapping lacked `ParameterAlreadyExists`

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 4
- Date: 2027-01-01
- Evidence: Reviewing the shared `libaws_ssm_status_to_errno` map while adding `libaws_ssm_put_parameter` showed `ParameterAlreadyExists` fell through to `LIBAWS_SSM_ERR_AWS_API` (121), so a non-overwrite duplicate write was indistinguishable from other AWS API failures for Phase 5's refusal path. The C test now asserts `ParameterAlreadyExists` maps to `EEXIST` and the Rust test asserts the same error code through the fake transport.
- Root cause: The original SSM client only implemented `GetParameter` and mapped only its missing-parameter and authorization errors.
- Fix or disposition: Closed. `libaws_ssm_status_to_errno` maps `ParameterAlreadyExists` to `EEXIST`; GetParameter behavior is otherwise unchanged, and all existing SSM tests still pass.
- Regression test: `test_put_parameter_errors`, `test_status_to_errno`, and `ssm_put_parameter_errors_with_fake_transport`.

### D-04-02 — `tools/release.sh` archive layout differs from the pinned GitHub tag archive

- Severity: Minor
- Category: Consistency
- Phase: 4
- Date: 2027-01-01
- Evidence: `tools/release.sh dist` produced `dist/libaws-0.1.5.tar.gz` (sha256 `b07d18e9f19c85062d497835cc282fe5df44b2605b54e5e8d6a99b39857a80bf`) whose entries are at the archive root (`BUILD.bazel`, `core/...`), while the GitHub tag archive used by every consumer pin (`https://github.com/ChronicCmposer/libaws/archive/refs/tags/v0.1.5.tar.gz`, sha256 `68fc7e4b15f737ae0164ddf289234232dc38d4ef3aeba86b5ce506eeeead7fc4`) has a top-level `libaws-0.1.5/` directory matching `strip_prefix`. The strimserver pin uses and verifies the GitHub tag archive.
- Root cause: The release script and README describe a root-layout source archive, while the established consumer pin mechanism uses GitHub's auto-generated tag archive with a `libaws-<version>/` prefix.
- Fix or disposition: Deferred as a pre-existing release-tooling inconsistency outside Phase 4's API and pin scope. Phase 4 pushed annotated tag `v0.1.5`, verified the GitHub tag archive checksum against `third_party/libaws/pin.json`, and did not alter `tools/release.sh` or the README archive-layout text.
- Regression test: Pinned archive checksum verified with `sha256sum` against the downloaded `v0.1.5` GitHub tag archive; consumer tests and `//core/v2:v2_lib` build pass against the pin.

### D-04-03 — Standalone libaws Bazel build and lint targets require an unavailable host C compiler

- Severity: Minor
- Category: Process/Usability
- Phase: 4
- Date: 2027-01-01
- Evidence: `bazel build //... --jobs=1` and `bazel test //tools/lint/c:no_comments //tools/lint/rust:no_comments //tools/lint/starlark:no_comments --jobs=1` in `/root/dev/libaws` failed during repository fetch with `Auto-Configuration Error: Cannot find gcc or CC; either correct your path or set the CC environment variable`. The libaws repository's `MODULE.bazel` has only `rules_cc` and `platforms` and relies on host C toolchain autodetection; this environment has no host `gcc`/`clang`.
- Root cause: Pre-existing repo configuration requires a host C compiler for standalone builds, while the actual C tests are exported files built by consumer workspaces with their own toolchain (the documented fixture pattern).
- Fix or disposition: Deferred pre-existing environment limitation; no libaws MODULE or toolchain configuration was changed. Verification ran the C and Rust test suites through a temporary consumer target in the strimserver hermetic workspace, and the existing strimserver consumer built against the new pin.
- Regression test: `bazel test //tmp_libaws_test:all --jobs=1 --test_output=all --nocache_test_results` (C: all 156 checks passed; Rust: 9/9 tests passed) and `bazel build //third_party/libaws:all //core/v2:v2_lib --jobs=1` passed against the v0.1.5 pin.

### D-04-04 — `SecureString` writes have no customer-managed KMS `KeyId` option

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 4
- Date: 2027-01-01
- Evidence: `libaws_ssm_put_parameter` and `SsmClient::put_parameter` accept `type = "SecureString"` and send `Type` with the request, but expose no optional `KeyId` field. The plan only requires SecureString publishing and does not specify a customer-managed key.
- Root cause: The Phase 4 scope calls for SecureString handling and overwrite support without defining KMS key selection.
- Fix or disposition: Accepted trade-off. `SecureString` parameters use the account's default AWS-managed SSM key; adding a `KeyId` parameter was left out to avoid speculative API surface until a later phase or operator requirement asks for a customer-managed key.
- Regression test: `test_put_parameter_secure_string` and `ssm_put_parameter_with_fake_transport` assert the `SecureString` request type and JSON encoding.

## Phase 5 — `pki publish-server`

### D-05-01 — Profile credential failures report `ENOENT` and look like a missing parameter

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 5
- Date: 2027-01-01
- Evidence: `publish_server` treats `rc == 2` from `GetParameter` as "parameter absent". The libaws profile provider also returns `ENOENT` when the profile is missing or incomplete, so `--profile absent` passes the pre-flight read and then fails on the first write with `failed to publish SSM parameter /strimserver/tls/server-cert in us-east-1 with profile absent (rc 2)`; the real cause is only visible in libaws's own stderr line `libaws: credential provider failed: profile not found or incomplete`.
- Root cause: libaws maps both SSM `ParameterNotFound` and profile-read `ENOENT` to errno 2, and its Rust wrapper exposes no distinct credential error code.
- Fix or disposition: Deferred as a libaws error-mapping gap outside Phase 5. The command still fails closed before any parameter is created, checks the credentials file path up front, and names the profile and region in the error. No libaws API change was made.
- Regression test: `publish_cli_test::publish_server_uses_default_profile_and_honours_profile_override` asserts the missing-profile run fails and leaves the parameter store empty.

### D-05-02 — A failing write leaves the earlier parameters published

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 5
- Date: 2027-01-01
- Evidence: The three `PutParameter` calls are independent, so a failure on the second or third write exits 1 after `server-cert` (and possibly `server-key`) were already written. Verified for a first-write failure: `publish_cli_test::publish_server_keeps_secret_values_out_of_output` returns exit 1 with `failed to publish SSM parameter /strimserver/tls/server-cert ... (rc 121)`.
- Root cause: SSM has no multi-parameter transaction, and the command performs one `PutParameter` per parameter.
- Fix or disposition: Accepted trade-off. A rerun with `--overwrite` converges all three parameters and prints the resulting versions, and SSM parameter versions make the mixed state visible. No rollback was added.
- Regression test: `publish_cli_test::publish_server_keeps_secret_values_out_of_output`.

### D-05-03 — `--overwrite` still reads the parameters, so publishing needs `ssm:GetParameter`

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 5
- Date: 2027-01-01
- Evidence: Every publish run, with or without `--overwrite`, issues three `GetParameter` (no decryption) requests before the three `PutParameter` requests; `publish_cli_test::publish_server_overwrite_replaces_existing_parameters` asserts that six-request sequence. The plan's Phase 5 scope defers IAM policy changes to Phase 6.
- Root cause: The existence check always runs so that a run either refuses before any write or writes all three parameters, keeping refusal and overwrite on one deterministic request sequence.
- Fix or disposition: Accepted trade-off. Phase 6 IAM work must grant `ssm:GetParameter` on the three parameters in addition to `ssm:PutParameter`. The write path itself never requests decrypted values.
- Regression test: `publish_cli_test::publish_server_overwrite_replaces_existing_parameters` and `publish_cli_test::publish_server_refuses_existing_parameters_without_overwrite`.

### D-05-04 — Region is not read from the AWS profile configuration

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 5
- Date: 2027-01-01
- Evidence: `publish_server` resolves the region from `--region`, then `AWS_REGION`, then `AWS_DEFAULT_REGION`, and otherwise fails with `no AWS region configured: set --region, AWS_REGION, or AWS_DEFAULT_REGION`. A region configured for the `strimserver` profile in `~/.aws/config` is not consulted, which matches the Phase 5 plan text but differs from SDK behavior that falls back to profile configuration.
- Root cause: libaws's profile provider reads credentials only, and the plan limits region resolution to the flag and the two environment variables.
- Fix or disposition: Accepted trade-off matching the plan; the error text names all three accepted sources so the fix is obvious to the operator.
- Regression test: `publish_cli_test::publish_server_requires_region_and_honours_region_sources`.

### D-05-05 — libaws request diagnostics go to the process stderr, outside the CLI error writer

- Severity: Minor
- Category: Consistency
- Phase: 5
- Date: 2027-01-01
- Evidence: `bazel test //tools/strimserver-deploy/... --jobs=1 --test_output=all` shows libaws lines such as `libaws: request ok service=ssm operation=none method=POST http_status=200 request_id=none body_len=31` and `libaws: SSM GetParameter failed: ParameterNotFound: parameter not found` on the real process stderr. The CLI tests capture the injected `err` writer, so those lines never appear in CLI stderr assertions.
- Root cause: Pre-existing libaws 0.1.5 C diagnostics call `fprintf(stderr, ...)` directly instead of routing through the caller's writer.
- Fix or disposition: Deferred as pre-existing libaws behavior outside Phase 5. The logged fields are service, status, request id and body length only; no parameter values or PEM material are emitted.
- Regression test: `publish_cli_test::publish_server_keeps_secret_values_out_of_output` asserts the CLI stdout and stderr carry no PEM material.

### D-05-06 — Fake SSM transport is an in-process HTTP endpoint, not the C transport hook

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 5
- Date: 2027-01-01
- Evidence: The plan asks for a "fake SSM transport". libaws's `libaws_ctx_set_request_transport` is declared only in `libaws/internal/aws_internal.h` and needs the private `libaws_ctx` pointer that the Rust wrapper does not expose, so `publish_cli_test` instead starts an in-process fake SSM HTTP server and points libaws at it through `PublishSettings { ssm_endpoint }` (the `endpoint_override` seam already used by `core/v2` `PreflightSettings`). `cli::run_with_settings` threads that setting; the production binary always passes the default and no environment variable exposes the override.
- Root cause: libaws's Rust wrapper has no transport injection API, and the repo's established fake-transport pattern is the loopback HTTP endpoint with an injected settings struct.
- Fix or disposition: Accepted trade-off. The fake server exercises the real libaws request encoding, SigV4 signing, credential profile selection, error mapping and response parsing, so the seam stays at the transport boundary without changing libaws.
- Regression test: All `publish_cli_test` tests run against `FakeSsm`; `publish_server_keeps_secret_values_out_of_output` also asserts the exact values the fake server received.

## Phase 6 — Server TLS/mTLS bridge and configuration

### D-06-01 — Env names for the probe port and latency formula constants are not fixed by the plan

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 6
- Date: 2027-01-01
- Evidence: Phase 6 asks for "UDP probe port (default `9001`)" and "latency-formula constants (`4`, `20`, `60`, `1000` defaults)" without naming the environment keys. The implementation uses `UDP_PROBE_PORT`, `LATENCY_FORMULA_MULTIPLIER`, `LATENCY_FORMULA_OFFSET_MS`, `LATENCY_FORMULA_MIN_MS`, and `LATENCY_FORMULA_MAX_MS`; `core/v2/tests/config_test.rs` pins those names and `core/strimserver.env.example` documents them.
- Root cause: The plan fixes defaults and the formula (`clamp(ceil(max_rtt_ms * 4 + 20), 60, 1000)`) but leaves the configuration surface names to implementation.
- Fix or disposition: Accepted trade-off. The names follow the repo's uppercase env convention and map one-to-one to the Phase 8 formula operands; Phase 7/8 should consume these `Config` fields without renaming them.
- Regression test: `tls_latency_probe_defaults`, `tls_latency_probe_overrides`, `env_example_lists_tls_and_latency_probe_configuration`.

### D-06-02 — A TLS timeout of zero means non-blocking, not "no timeout"

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 6
- Date: 2027-01-01
- Evidence: `strim_tls_session_handshake`, `read`, `write`, and `shutdown` treat `timeout_ms == 0` as immediate non-blocking operation returning `STRIM_TLS_WANT_READ` or `STRIM_TLS_WANT_WRITE`, while positive values bound each call to at most 600000 ms. `third_party/openssl/openssl_bridge_test.c` proves the zero-timeout `WANT_READ` path and the 50 ms handshake timeout error; `tls_test::reports_invalid_arguments_and_bounded_timeout_errors` covers the Rust wrapper.
- Root cause: The bridge supports both integration styles, non-blocking event-loop ownership by the server and polling ownership inside the wrapper, and the plan did not state which value represents unbounded waiting.
- Fix or disposition: Accepted trade-off. Zero never blocks indefinitely, callers must tolerate `WantRead`/`WantWrite`, and a 600001 ms timeout is rejected as invalid; Phase 7 must drive the handshake with a bounded deadline.
- Regression test: `openssl_bridge_test::test_tls_rejections`; `tls_test::reports_invalid_arguments_and_bounded_timeout_errors`.

### D-06-03 — Client TLS verification accepts DNS names only, not IP-literal server names

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 6
- Date: 2027-01-01
- Evidence: `TlsClientContext::new` passes the server name through the existing DNS-name validator, sets SNI with `SSL_set_tlsext_host_name`, and verifies the peer with `SSL_set1_host`; empty, whitespace-invalid, and NUL-containing names fail context creation. No IP-address verification call is exposed.
- Root cause: The existing PKI issuance validates and embeds DNS SANs, and the control API is reached through the operator's DDNS hostname rather than an IP literal.
- Fix or disposition: Accepted trade-off for Phase 6. Operators must configure a DNS name for the control server; adding IP-literal verification is deferred until a client requirement names it.
- Regression test: `tls_test::rejects_untrusted_ca_wrong_hostname_and_missing_client_cert`; `tls_test::reports_invalid_arguments_and_bounded_timeout_errors`.

### D-06-04 — Probe port configuration is not bound or opened until Phases 8 and 9

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 6
- Date: 2027-01-01
- Evidence: `udp_probe_port` is parsed and validated (`1..=65535`, default `9001`) but no UDP listener exists in this phase; `deploy/aws/.env.example` still opens only UDP `9000` in `INGRESS_UDP`, matching the Phase 6 "not in scope" list for the probe listener and the Phase 9 ingress task.
- Root cause: Phase 6 is configuration and bridge only; the stateless UDP echo listener is Phase 8 and the security-group ingress update is Phase 9.
- Fix or disposition: Deferred by plan. Phase 8 must bind the configured `udp_probe_port` and Phase 9 must add UDP `9001` to the operator ingress example and rendering tests; until then the config field is intentionally inert.
- Regression test: `latency_and_probe_bounds`; `tls_latency_probe_defaults`.


## Phase 7 — Control server mTLS-only integration

### D-07-01 — Connections over `MAX_CONNECTIONS` are closed before TLS instead of receiving 503

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 7
- Date: 2027-01-01
- Evidence: `control::server::accept_all` drops an accepted socket as soon as `connections.len() >= MAX_CONNECTIONS` (64), with only a debug log. The pre-Phase-7 plaintext path called `reject_over_capacity`, which wrote an HTTP `503` `service unavailable\n` response on the clear stream.
- Root cause: Completing a TLS+mTLS handshake requires a tracked connection slot and must not block the epoll accept loop; over-capacity rejection cannot be sent as plaintext HTTP anymore.
- Fix or disposition: Accepted trade-off. The bounded connection table remains the hard cap, the accepted socket is closed without entering HTTP processing, and clients retry. No new queued pre-handshake slot was added because it would duplicate the connection cap and add unauthenticated buffering.
- Regression test: Not directly covered; `missing_and_untrusted_client_certificates_are_rejected`, `control_server_e2e_serves_the_frozen_wire_contract`, and `ws_slow_reader_receives_latest_snapshot_after_flush_would_block` cover the normal accepted path and bounded blocked writes.

### D-07-02 — TLS handshake and control I/O share the fixed 5-second `HTTP_IO_TIMEOUT`

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 7
- Date: 2027-01-01
- Evidence: `accept_all` starts the TLS handshake with `Instant::now() + HTTP_IO_TIMEOUT` and resets the same 5-second deadline after handshake completion; `expire_deadlines` closes states without a completion timeout. There is no separate handshake-timeout configuration field from Phase 6.
- Root cause: Phase 6 added TLS certificate paths but no control-handshake timeout setting, and Phase 7 requires a bounded handshake without widening configuration.
- Fix or disposition: Accepted trade-off. The existing 5-second I/O bound closes stalled or partial handshakes, and the epoll loop remains non-blocking because the bridge runs with timeout `0`. A configurable handshake timeout can be added if operators need a different bound.
- Regression test: `stalled_tls_handshakes_are_closed_at_the_io_timeout`, `tls_partial_reads_and_mid_request_disconnects_are_bounded`.

### D-07-03 — Bearer authentication remains an additional per-route check, not a uniform gate

- Severity: Minor
- Category: Behavior/Compatibility
- Phase: 7
- Date: 2027-01-01
- Evidence: `control::http::authorize` still allows `/healthz` and `/telemetry` without checking a configured bearer token, while `/status`, `/control`, `/event`, and `/subscribe` apply the existing bearer/query/subprotocol token policy. Every connection now completes CA-verified TLS+mTLS before any route is reachable, so a bearer token alone no longer reaches HTTP on any route.
- Root cause: Phase 7 preserves the existing route bearer contract while making mTLS mandatory at the transport boundary; changing `/healthz` or `/telemetry` token requirements would alter existing response semantics.
- Fix or disposition: Accepted trade-off. `CONTROLLER_AUTH_TOKEN` is only an additional check after mTLS, never a substitute; clients and probes must present a CA-signed certificate on every route.
- Regression test: `bearer_token_is_only_an_additional_check_after_mtls`, `plaintext_control_request_is_rejected_before_http`, `missing_and_untrusted_client_certificates_are_rejected`.

### D-07-04 — Peer CN is carried per connection, but CN allowlist enforcement is deferred to Phase 8

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 7
- Date: 2027-01-01
- Evidence: `drive_tls_handshake` verifies the client certificate and stores `PeerIdentity { common_name }` on the connection after `peer_common_name()` succeeds. No route reads the peer CN yet, and `POST /ingest/credentials` does not exist; the configured `INGEST_CREDENTIAL_CLIENT_CNS` list remains in `Config` without a control-route consumer.
- Root cause: The Phase 7 plan explicitly excludes the credential route and the Phase 8 `403` allowlist behavior, while requiring the authenticated CN to be available for that phase.
- Fix or disposition: Deferred by plan. Phase 8 must compare the connection's stored peer CN against `INGEST_CREDENTIAL_CLIENT_CNS` before returning ingest credentials and return `403` on a mismatch.
- Regression test: `control_server_e2e_serves_the_frozen_wire_contract`, `missing_and_untrusted_client_certificates_are_rejected`, `bearer_token_is_only_an_additional_check_after_mtls` prove certificate acceptance/rejection and route behavior; CN allowlist behavior is explicitly out of scope.

### D-07-05 — Control TLS shutdown is a single best-effort non-blocking attempt

- Severity: Nitpick
- Category: Failure-mode/Edge
- Phase: 7
- Date: 2027-01-01
- Evidence: `TlsStream::shutdown` calls the bridge's non-blocking `session.shutdown()` once and ignores `WantRead`/`WantWrite`. Clean HTTP responses and shutdown tests complete, but a peer with a full socket receive buffer may not receive `close_notify` before the server drops the socket.
- Root cause: Connection cleanup runs inside the bounded epoll loop and cannot wait on a peer that is not draining TLS records.
- Fix or disposition: Accepted trade-off. Normal clients receive `close_notify`; stalled peers are closed by socket drop after best-effort shutdown, keeping shutdown bounded by `CONTROLLER_SHUTDOWN_TIMEOUT`.
- Regression test: `telemetry_sse_streams_a_framed_event_over_loopback`, `subscribe_initial_and_update_frames_carry_exact_instance_idle_shape`, and `tls_partial_reads_and_mid_request_disconnects_are_bounded` exercise clean shutdown and disconnect paths.

### D-07-06 — Test TLS clients poll with 1 ms sleeps instead of epoll

- Severity: Nitpick
- Category: Consistency
- Phase: 7
- Date: 2027-01-01
- Evidence: `core/v2/tests/test_tls.rs::TestClient` drives bridge sessions with timeout `0`, retries `WantRead`/`WantWrite` in 1 ms sleep loops, and enforces its own deadlines. The production server uses epoll and never sleeps for TLS readiness.
- Root cause: Test-only helper reuses the public non-blocking bridge API without adding a second epoll test harness; sleeps keep the helper small and deterministic.
- Fix or disposition: Accepted test-only trade-off. No production path depends on polling, and every test call carries an explicit deadline so failures stay bounded.
- Regression test: `control_server_e2e_serves_the_frozen_wire_contract`, `missing_and_untrusted_client_certificates_are_rejected`, `telemetry_sse_streams_a_framed_event_over_loopback`, `stalled_tls_handshakes_are_closed_at_the_io_timeout`.

## Phase 8 — UDP echo, ingest credentials, and SRT latency floor

### D-08-01 — UDP probe wire format is fixed by implementation, not by the plan

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 8
- Date: 2027-01-01
- Evidence: The plan requires a "fixed probe format: magic header, nonce, and sequence number" without naming bytes or byte order. `core/v2/src/probe.rs` defines `PROBE_MAGIC = *b"STRP"`, a 16-byte header with magic at bytes 0..4, an 8-byte big-endian nonce at bytes 4..12, and a 4-byte big-endian sequence at bytes 12..16, followed by an optional opaque payload; `MAX_PROBE_DATAGRAM_BYTES = 1316` bounds the whole datagram.
- Root cause: Phase 8 must define a wire format that Phase 14/16 plugin code can mirror, while the plan fixes only the field list.
- Fix or disposition: Accepted trade-off. The listener requires at least 16 bytes, the `STRP` magic, and at most 1316 total bytes, then echoes the received datagram unchanged in size and bytes; Phase 16 must use these exact constants.
- Regression test: `probe_echo_test::echo_preserves_bytes_nonce_sequence_and_size`; `probe::probe_test::probe_datagram_validation_checks_magic_and_bounds`.

### D-08-02 — UDP echo rate-limit policy and tracking bounds are implementation-chosen

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 8
- Date: 2027-01-01
- Evidence: The plan requires "rate limiting" without thresholds. `core/v2/src/probe.rs` uses a per-source-IP token bucket with `PROBE_RATE_LIMIT_BURST = 64` and `PROBE_RATE_LIMIT_PER_SECOND = 64`, tracks at most `MAX_TRACKED_SOURCES = 1024` sources, evicts sources idle for 5 seconds only when the table is full, and charges tokens for invalid datagrams before validation.
- Root cause: A stateless echo listener still needs bounded per-source state and a concrete threshold to stop reflection amplification.
- Fix or disposition: Accepted trade-off. The first 64 datagrams from a source are echoed, sustained traffic is capped at 64 per second, and new sources beyond the tracked cap are dropped until idle entries can be evicted.
- Regression test: `probe_echo_test::echo_listener_rate_limits_a_source`; `probe::probe_test::rate_limiter_enforces_burst_and_refills_over_time`; `probe::probe_test::rate_limiter_isolates_sources_and_bounds_tracking`.

### D-08-03 — Probe validation adds invariants and error precedence beyond `received == 0`

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 8
- Date: 2027-01-01
- Evidence: The plan fixes `400` for malformed data and `422` for `received == 0`, but not the remaining invariants. `core/v2/src/control/ingest.rs` additionally requires `schema_version == 1`, `sent > 0`, `received <= sent`, and `min_rtt_us <= median_rtt_us <= max_rtt_us`, returning `400` for violations; `received == 0` is checked first and always returns `422`.
- Root cause: The latency formula's all-loss branch needs a distinct response from a malformed summary, and impossible summaries must not produce a descriptor.
- Fix or disposition: Accepted trade-off. `received == 0` takes precedence so all-loss probes get `422` even when other fields are zero; ordering and count violations return `400` with a plain-text message.
- Regression test: `control::ingest::ingest_test::probe_validation_distinguishes_all_loss_from_malformed_summaries`; `http_test::ingest_credentials_rejects_malformed_requests_and_all_loss_probes`.

### D-08-04 — `POST /ingest/credentials` is authorized by mTLS peer CN only, not by `CONTROLLER_AUTH_TOKEN`

- Severity: Minor
- Category: Behavior/Compatibility
- Phase: 8
- Date: 2027-01-01
- Evidence: `control::http::authorize` exempts the new route alongside `/healthz` and `/telemetry`. `decide` rejects a missing peer or a CN absent from `INGEST_CREDENTIAL_CLIENT_CNS` with `403 Forbidden`, including when the allowlist is empty. With `CONTROLLER_AUTH_TOKEN` configured, `/status` still returns `401` without a bearer token while `POST /ingest/credentials` returns `200` for an allowlisted mTLS client.
- Root cause: The plan makes the client CN allowlist the credential-route gate, and the Phase 16 plugin credential client contract has no bearer-token step; requiring one would block an otherwise valid mTLS client.
- Fix or disposition: Accepted trade-off. The route remains mTLS-only and never reachable before CA-verified client authentication; the bearer policy stays unchanged for the existing control routes.
- Regression test: `http_test::ingest_credentials_authorizes_through_mtls_cn_not_a_bearer_token`; `http_test::ingest_credentials_enforces_the_client_common_name_allowlist`; `http_test::bearer_token_is_only_an_additional_check_after_mtls`.

### D-08-05 — `SRT_LATENCY_MS` remains accepted and validated but no longer drives listener latency

- Severity: Minor
- Category: Behavior/Compatibility
- Phase: 8
- Date: 2027-01-01
- Evidence: `runtime::supervisor::srt_listener_config` now passes `config.srt_latency_floor_ms` to `ListenerConfig::new` instead of `config.srt_latency_ms`. `Config` still parses, defaults, and validates `SRT_LATENCY_MS` (`200`, range `1..=8000`), and `core/strimserver.env.example` still lists it, so operators can set a value that has no listener effect.
- Root cause: Phase 6 added `SRT_LATENCY_FLOOR_MS` while preserving existing configuration meanings; Phase 8 replaces the fixed 200 ms listener latency with the floor without removing the legacy field.
- Fix or disposition: Accepted trade-off. `SRT_LATENCY_FLOOR_MS` (default `20`) now controls `SRTO_LATENCY` in the real SRT listener; removing or warning about `SRT_LATENCY_MS` is left to the documentation/config cleanup phase so existing env files do not fail validation.
- Regression test: `runtime_test::srt_listener_configuration_uses_the_configured_latency_floor`; `srt_lifecycle_test::listener_config_honors_the_configured_latency_floor_and_rejects_out_of_range`; `config_test::latency_and_probe_bounds`.

### D-08-06 — Descriptor `packet_size` and `pbkeylen` reuse server-side SRT constants

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 8
- Date: 2027-01-01
- Evidence: The descriptor schema requires `packet_size` and `pbkeylen` but names no source. `core/v2/src/control/ingest.rs` emits `SRT_PACKET_SIZE = 1316` (new constant in `media/ingest_srt.rs`) and `PBKEYLEN = 16` from the same module that configures the listener; `streamid` reuses `PUBLISH_STREAM_ID = "publish:ingress0"`.
- Root cause: The descriptor must match the listener's actual SRT parameters, which live in the media module rather than in `Config`.
- Fix or disposition: Accepted trade-off. Phase 16 must not hardcode different values; if the SRT listener's packet size or passphrase key length becomes configurable, the descriptor must read the same configuration.
- Regression test: `http_test::ingest_credentials_returns_server_descriptor_with_no_store_header` asserts `port`, `streamid`, `pbkeylen`, `packet_size`, and `latency_ms`.

### D-08-07 — Ingest settings keep a second copy of the SRT passphrase in memory

- Severity: Nitpick
- Category: Risk/Privacy/Security
- Phase: 8
- Date: 2027-01-01
- Evidence: `IngestSettings::from_config` copies `Config::srt_publish_passphrase` into its own `SecretString` so the control context does not borrow `Config`. `IngestSettings` and `IngestDescriptor` implement redacted `Debug` output, response error bodies never contain the passphrase, and the success response necessarily includes it under `Cache-Control: no-store`; `secret::SecretString` zeroizes the copied bytes on drop.
- Root cause: `ControlContext` is `Arc`-shared across server threads and cannot hold a reference to the stack-owned `Config`, so the credential descriptor needs an owned secret copy.
- Fix or disposition: Accepted trade-off. The passphrase is never logged, never returned on error, and is exposed only in the successful authenticated JSON response; a shared `Arc<SecretString>` refactor can remove the copy if secret lifetime auditing later requires one owner.
- Regression test: `control::ingest::ingest_test::ingest_settings_redact_the_passphrase_in_debug_output`; `http_test::ingest_credentials_descriptor_redacts_the_passphrase_in_debug_output`; `http_test::ingest_credentials_rejects_malformed_requests_and_all_loss_probes` asserts no passphrase in error bodies.

### D-08-08 — Malformed and rate-limited UDP probes are dropped without counters or logs

- Severity: Nitpick
- Category: Failure-mode/Edge
- Phase: 8
- Date: 2027-01-01
- Evidence: `probe::run_echo` and `drain_socket` silently skip datagrams that fail `valid_probe`, are denied by `RateLimiter`, or fail `send_to`; only socket receive errors and epoll failures log a warning. The listener exposes no metrics for accepted, malformed, rate-limited, or send-failed datagrams, and startup bind failure is reported as a daemon startup error only.
- Root cause: Phase 8 scope requires the echo loop and rate limiting, not new metrics or health fields, and the stateless path avoids unbounded logging from unauthenticated UDP traffic.
- Fix or disposition: Accepted trade-off. Dropping malformed or excess datagrams silently prevents log flooding from spoofed traffic; operators still see startup bind failures and receive failures from the probe tests. Metrics can be added when the telemetry phase assigns probe counters.
- Regression test: `probe_echo_test::malformed_and_oversized_datagrams_are_ignored`; `probe_echo_test::echo_listener_rate_limits_a_source`; `probe_echo_test::echo_stops_when_shutdown`.

## Phase 9 — Server deployment plumbing

### D-09-01 — Phase 9 policy changes make `deploy/stackctl-operator.yaml` differ from the vendored stackctl template

- Severity: Minor
- Category: Consistency
- Phase: 9
- Date: 2027-01-01
- Evidence: Before Phase 9, both operator and infra templates matched their vendored stackctl template copies (operator v0.3.3, infra v0.2.0) except for the header comment, and `deploy/aws/STACKCTL_MIGRATION.md` told operators to re-copy them verbatim. Phase 9 requires the instance role to read only `/strimserver/{twitch-stream-key, tls/*}` and the operator to publish `/strimserver/tls/*`; the template now carries a project-local policy delta (`OnboxSecretRead` scoped to two resource ARNs, `DdnsSecretRead` scoped to `${ProjectName}/ddns/password`, new `TlsSecretManage` statement).
- Root cause: The canonical stackctl v0.2.0 template predates the mTLS PKI SSM parameters and uses a project-wide SSM wildcard for on-box secret reads.
- Fix or disposition: Closed with documented local delta. Updated `deploy/aws/STACKCTL_MIGRATION.md` *Re-vendoring* to list the exact delta to re-apply after any stackctl pin move, and verified the edited template with `bazel run --jobs=1 @stackctl//deploy/check:template_check -- operator "$PWD/deploy/stackctl-operator.yaml"` (pass). `deploy/stackctl-infra.yaml` is unchanged and also checker-clean.
- Regression test: `deploy/aws:deploy_phase9_test` (`TestPhase9OperatorPolicyScopesTlsSsmParameters`) asserts the scoped secret resources, `TlsSecretManage`, and absence of project-wide `Resource: ...parameter/${ProjectName}/*` secret statements.

### D-09-02 — Server TLS private key is materialized on instance-store scratch

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 9
- Date: 2027-01-01
- Evidence: `deploy/aws/stackctl-setup.sh::fetch_tls_material` writes `/mnt/nvme/tls/server.key` as `root:root` `0600` under a `0700` directory from SSM SecureString decryption; the unit mounts `/mnt/nvme/tls` read-only at `/run/secrets/tls`. `/mnt/nvme` is EC2 instance-store, lost on stop/terminate, and the repository, image, and deployment tar still contain no certificate or key material.
- Root cause: The Phase 9 plan explicitly places fetched TLS material under `/mnt/nvme/tls`; instance-store volumes are ephemeral scratch not covered by EBS volume encryption settings.
- Fix or disposition: Accepted trade-off from the plan. File/directory permissions restrict host access to root, the mount is read-only in the container, and the key disappears with the instance store; a new instance re-fetches from SSM. Revisit if an operator requires encrypted-at-rest storage or KMS-backed parameter encryption for these values.
- Regression test: `deploy/aws:deploy_phase9_test` (`TestFetchTlsMaterialWritesPinnedFiles`) asserts `0600` files, `0700` directory, `root:root` ownership, and exact SSM parameter fetch order.

### D-09-03 — UDP probe port and `INGRESS_UDP` must be kept in sync manually

- Severity: Minor
- Category: Consistency
- Phase: 9
- Date: 2027-01-01
- Evidence: `deploy/aws/.env.example` sets `INGRESS_UDP=9000:<operator-cidr>,9001:<operator-cidr>`, while `core/strimserver.env.example` sets `UDP_PROBE_PORT="9001"`. No template or stackctl expansion derives the ingress rule from `UDP_PROBE_PORT`; an operator changing the server probe port must edit both files and re-deploy the infra stack.
- Root cause: stackctl expands comma-list `INGRESS_UDP` into indexed CloudFormation parameters independently of the server env file, and `UDP_PROBE_PORT` was introduced in Phase 6 with the default `9001`.
- Fix or disposition: Accepted trade-off with explicit documentation. `deploy/aws/README.md` and `deploy/aws/STACKCTL_MIGRATION.md` call out the matching `9001` values and operator-CIDR restriction, and a hermetic test pins both examples together.
- Regression test: `deploy/aws:deploy_phase9_test` (`TestPhase9DeployIngressConfigIncludesUdpProbe`) asserts `INGRESS_TCP`/`INGRESS_UDP` preserve the existing rules, add UDP `9001` from `OPERATOR_CIDR` only, and never expose a world CIDR; the same test asserts the env example carries `UDP_PROBE_PORT=9001`.

### D-09-04 — Host-generated SRT passphrase and local encoder print remain unchanged

- Severity: Minor
- Category: Behavior/Compatibility
- Phase: 9
- Date: 2027-01-01
- Evidence: `deploy/aws/deploy.sh` still generates `/mnt/nvme/srt-passphrase` (`root:root`, `0600`) and prints the `configure-local-encoder.zsh --strimserver-host ... --passphrase ...` command; `deploy/aws/stackctl-setup.sh` fetches only `/strimserver/twitch-stream-key` and `/strimserver/tls/*` from SSM. No SRT passphrase SSM parameter exists, and the Phase 8 `/ingest/credentials` descriptor already returns the runtime passphrase over mTLS.
- Root cause: Phase 9 scope keeps SRT passphrase runtime plumbing server-side and defers client plugin/CLI changes, including any future client credential flow; the legacy local-encoder print was not part of the obsolete SSM secret fetch list.
- Fix or disposition: Accepted disposition. Server-side passphrase generation and the read-only container mount stay intact so existing encoder setup continues to work; remove or replace the printed encoder command only when the OBS plugin/client CLI phases land.
- Regression test: `deploy/aws:stackctl_render_env_test`, `deploy/aws:deploy_helpers_test`, and `core/v2:tests/http_test` (`ingest_credentials_*`) continue to pass; Phase 9 did not alter deploy passphrase generation.

### D-09-05 — TLS fetch validates presence but not PEM syntax

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 9
- Date: 2027-01-01
- Evidence: `fetch_tls_material` fails closed when `ssm:GetParameter` fails or when a parameter yields an empty value, and writes decrypted bytes to `server.crt`, `server.key`, and `ca.crt`; it does not parse the PEM or verify the certificate/key pair before handing off to `deploy.sh`. A malformed or mismatched value is caught by the server's TLS loading at startup instead.
- Root cause: The setup script intentionally uses only the existing `curl`/`openssl` SigV4 SSM helper and `openssl` is available only for request signing, while the plan's verification asks for fetch failure, file modes, and pre-start failure when a file is missing, not certificate/key validation.
- Fix or disposition: Accepted trade-off. Missing and empty parameters fail before server start; malformed PEM fails closed when the control listener loads its certificate/key/CA from `/run/secrets/tls`, so bad material never serves plaintext or starts successfully.
- Regression test: `deploy/aws:deploy_phase9_test` covers fetch success, missing parameters for all three files, empty values, and `main` aborting before `deploy.sh`; server TLS load rejection is covered by the Phase 6/7 TLS tests.

### D-09-06 — Concrete operator CIDR appeared in committed documentation and example files

- Severity: Minor
- Category: Security
- Phase: 9
- Date: 2027-01-01
- Evidence: PR #54 review identified a concrete operator CIDR committed in `deploy/aws/.env.example` and `deploy/aws/STACKCTL_MIGRATION.md`; the value is operator-specific network information and must be populated by the operator.
- Root cause: Phase 9 copied the live operator CIDR from the migration inventory into example and documentation files instead of placeholders.
- Fix: Replaced committed operator CIDRs with `<operator-cidr>` placeholders in `deploy/aws/.env.example` and `deploy/aws/STACKCTL_MIGRATION.md`; operators now populate `OPERATOR_CIDR` and the ingress CIDRs themselves.
- Regression test: `deploy/aws:deploy_phase9_test` (`TestPhase9DeployIngressConfigIncludesUdpProbe`) continues to validate the example ingress rules against `OPERATOR_CIDR` and rejects world-open CIDRs.

## Phase 10 — libsrt OpenSSL EVP backend switch

### D-10-01 — Default host-config `srt_smoke_test` verification fails on pre-existing workspace-status and static-link setup

- Severity: Minor
- Category: Process/Usability
- Phase: 10
- Date: 2027-01-01
- Evidence: `bazel test --jobs=1 //third_party/libsrt:srt_smoke_test` failed before analysis with `bazel-bin/third_party/workspace-tools/workspace_status: No such file or directory`. With `--workspace_status_command=/bin/true`, the host glibc configuration failed at link time with `error: libc of the specified target requires dynamic linking` because `third_party/libsrt/BUILD.bazel` sets `linkopts = ["-static"]`. The same target passes under `bazel test --jobs=1 --config=arm64 //third_party/libsrt:srt_smoke_test` on the aarch64 musl configuration.
- Root cause: Pre-existing workspace-status materialization issue (D-01-04) and pre-existing `-static` smoke-test link mismatch with the host glibc toolchain (D-01-06); Phase 10 changes only the libsrt crypto backend.
- Fix or disposition: Deferred. No unrelated workspace-status or test link configuration was changed; the OpenSSL EVP smoke test passes in the musl target configuration and the amd64 and arm64 libsrt targets build.
- Regression test: `bazel test --jobs=1 --config=arm64 //third_party/libsrt:srt_smoke_test` passes; `bazel build --jobs=1 --config=amd64 --workspace_status_command=/bin/true //third_party/libsrt:srt_smoke_test` passes.

### D-10-02 — `//core/v2:strimserver` still contains mbedTLS symbols through libaws/curl

- Severity: Nitpick
- Category: Consistency
- Phase: 10
- Date: 2027-01-01
- Evidence: `bazel query 'somepath(//core/v2:strimserver, @mbedtls//:mbedtls)'` resolves `//core/v2:strimserver -> //core/v2:v2_lib -> //third_party/libaws:libaws_rs -> //third_party/libaws:libaws -> @curl//:curl -> @mbedtls//:mbedtls`. No path exists from `//core/v2:native_srt` or `@libsrt//:srt` to `@mbedtls//:mbedtls`; the built arm64 `libsrt.a` contains `crysprOpenSSL_EVP*` symbols and no `crysprMbedtls` or `mbedtls_*` symbols.
- Root cause: libaws's SSM client links curl with mbedTLS, which is a separate dependency from the SRT transport backend.
- Fix or disposition: Accepted. The SRT backend path is mbedTLS-free and uses `@openssl//:crypto`; mbedTLS remains required by curl/libaws and `//tools/ddns`, which Phase 10 intentionally leaves unchanged.
- Regression test: `bazel query 'somepath(//core/v2:native_srt, @mbedtls//:mbedtls)'` returns empty; `strings bazel-bin/external/+http_archive+libsrt/libsrt.a` shows OpenSSL EVP and no mbedTLS symbols.

### D-10-03 — Existing SRT ingest/lifecycle/drain tests exercise only passphrase-encrypted connections

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 10
- Date: 2027-01-01
- Evidence: `core/v2/tests/srt_ingest_test.rs` and `core/v2/tests/srt_drain_test.rs` set `SRTO_PASSPHRASE` on every listener and client; `core/v2/tests/srt_lifecycle_test.rs` starts and closes a socket and validates option construction but has no plaintext message flow. The smoke test asserts `SRTO_KMSTATE == SRT_KM_S_SECURED`, and all four core/v2 tests pass under the OpenSSL EVP backend.
- Root cause: Production `ListenerConfig` requires a non-empty passphrase and always configures `SRTO_PASSPHRASE` and `SRTO_PBKEYLEN`, so the existing tests mirror the only production configuration.
- Fix or disposition: Accepted. Phase 10 verifies the encrypted path end to end under OpenSSL EVP and does not change SRT protocol behavior or add a plaintext production path; plaintext coverage is deferred until such a path exists.
- Regression test: `bazel test --jobs=1 --config=arm64 --workspace_status_command=/bin/true //core/v2:srt_ingest_test //core/v2:srt_lifecycle_test //core/v2:srt_drain_test //core/v2:config_test` passes (4/4).

## Phase 11 — Telemetry clock anchoring, SRT transport timing, and SEI parsing

### D-11-01 — Default OBS SEI UUID is pinned before the Phase 14 writer exists

- Severity: Minor
- Category: Consistency
- Phase: 11
- Date: 2027-01-01
- Evidence: `core/v2/src/config/mod.rs::DEFAULT_OBS_SEI_UUID` and `core/v2/src/media/sei.rs::DEFAULT_OBS_SEI_UUID` pin `73747269-6d73-6572-7665-720000000001`; `OBS_SEI_UUID` is configurable and validated by `parse_uuid`. The Phase 14 SEI writer is not implemented yet, so no producer emits this UUID by default today. If an OBS plugin emits a different UUID, `parse_obs_sei` rejects it and the optional `obs_*` trace fields are absent (media processing still succeeds).
- Root cause: Phase 11 needs a configurable expected UUID and a deterministic default, but the OBS plugin's 50-byte SEI writer and its `streamer.json` default arrive in Phase 14.
- Fix or disposition: Accepted pending Phase 14/16 alignment. Set `OBS_SEI_UUID` to the plugin UUID if the plugin chooses a different default; the parser rejects UUID mismatches safely and all existing trace fields remain intact.
- Regression test: `core/v2/src/media/sei_test.rs` (`rejects_wrong_uuid_wrong_version_truncated_and_long_payloads`, `uuid_text_parsing_matches_the_default_and_rejects_malformed_values`); `core/v2/tests/config_test.rs` (`telemetry_clock_anchoring_and_obs_sei_uuid_defaults_are_configured`).

### D-11-02 — `obs_clock_offset_ns` includes media/transport age, not only clock offset

- Severity: Minor
- Category: Design
- Phase: 11
- Date: 2027-01-01
- Evidence: `core/v2/src/runtime/trace_support.rs::trace_base` computes `obs_clock_offset_ns` as `obs.unix_ns - trace.unix_ns`, where `trace.unix_ns` is captured when the server creates the receive-side trace after demuxing. The value therefore reflects OBS capture-to-server receive time (encoder, SRT transport, demux) plus any clock difference, while `obs_timeline_ns` and `clock_anchor` records provide the raw pair for drift analysis.
- Root cause: The server observes the OBS Unix timestamp only when the SEI reaches the media loop; no earlier server timestamp exists for the same frame in Phase 11 scope.
- Fix or disposition: Accepted additive field. Consumers should treat `obs_clock_offset_ns` as an end-to-end offset estimate and combine it with `clock_anchor` and `obs_timeline_ns`; no existing field meaning changed.
- Regression test: `core/v2/src/runtime/media_time_timer_test.rs` (`trace_base_attaches_srt_transport_and_obs_sei_fields`); `core/v2/src/telemetry_test.rs` (`trace_optional_anchoring_and_sei_fields_follow_presence`).

### D-11-03 — SRT transport timing aggregates only successful AVIO message reads

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 11
- Date: 2027-01-01
- Evidence: `core/v2/ffi/srt/session.rs` captures `SRT_MSGCTRL` only when `srt_recvmsg2` returns a message; `core/v2/ffi/srt/avio.rs` resets the aggregation per `av_read_frame` and merges successful message timings, so one demuxed packet can report `recv_msgs > 1`, while timed-out, cancelled, and closed reads report no transport block. No separate raw SRT read log is emitted.
- Root cause: The SRT stage rides the existing per-frame telemetry record and an AVIO read may span multiple SRT messages; failures do not produce a frame trace.
- Fix or disposition: Accepted per plan. `recv_msgs`, `recv_start_ns`/`recv_end_ns`, and first/last `srctime`/`pktseq`/`msgno` preserve the per-frame aggregate without adding a second log stream or unbounded buffering.
- Regression test: `core/v2/tests/srt_ingest_test.rs` (`live_publisher_passes_the_gate_and_reaches_the_session`, `timed_out_and_closed_reads_clear_srt_msgctrl_capture`); `core/v2/ffi/srt/srt_test.rs` (`recv_timing_single_and_merge_keep_first_and_last_boundaries`); `core/v2/src/telemetry_test.rs` (`srt_stage_serializes_transport_timing_only_when_present`).

### D-11-04 — Clock-step warning is log-only and observed at the next anchor sample

- Severity: Nitpick
- Category: Observability
- Phase: 11
- Date: 2027-01-01
- Evidence: `core/v2/src/telemetry.rs::emit_clock_anchor` compares consecutive `(unix_ns, mono_ns)` anchors and emits `log::warn!(target: "telemetry", ...)` when the absolute step exceeds `clock_step_warn_ns` (`TELEMETRY_CLOCK_STEP_WARN_MS`); no new SSE event or metric series was added. A step between anchor samples is reported at the next periodic anchor (default 10 s).
- Root cause: Phase 11's settled decision keeps `schema_version = 1` and existing fields/routes unchanged; the plan requests a configurable warning threshold, not new control metrics or SSE types.
- Fix or disposition: Accepted. Operators detect steps via telemetry logs; `clock_anchor` NDJSON records stay available for offline drift analysis.
- Regression test: `core/v2/src/telemetry_test.rs` (`clock_anchor_records_are_periodic_ndjson_with_the_v1_schema`, `clock_anchor_step_warning_uses_the_configured_threshold`, `clock_anchor_step_handles_zero_and_extreme_deltas`).

### D-11-05 — Pre-existing `v2_lib_test` log-bridge test flaked on the first run

- Severity: Minor
- Category: Process/Usability
- Phase: 11
- Date: 2027-01-01
- Evidence: The first `bazel test --jobs=1 //core/v2:v2_lib_test` run failed `ffi_av::log_bridge::tests::callback_drops_messages_more_verbose_than_the_configured_level` with `left: 4, right: 3` (`only info/warn/error may be forwarded at the info level`). An immediate rerun of the same target passed. Phase 11 did not modify `ffi/av/log_bridge.rs` or its test.
- Root cause: Pre-existing global libav log-level test ordering/race in the shared v2 library test binary; not caused by Phase 11 telemetry/SRT/SEI changes.
- Fix or disposition: Deferred as unrelated to Phase 11; no log-bridge code or test was changed. The target is rerun in the Phase 11 verification set.
- Regression test: `bazel test --jobs=1 //core/v2:v2_lib_test` rerun pass in the Phase 11 verification commands.

## Phase 12 — Telemetry media timing fields and summary blocks

### D-12-01 — Pre-existing Phase 11 software-test compile failure in `group_1`

- Severity: Minor
- Category: Consistency
- Phase: 11 (discovered in 12)
- Date: 2027-01-01
- Evidence: `bazel test --jobs=1 --//core/v2:software_build=true //core/v2:strimserver_main_test` fails to compile with `E0063: missing field obs_sei_uuid in initializer of pipeline::RuntimeConfig` at `core/v2/src/runtime/software_pipeline_test/group_1.rs:123` and `:208`. The field was added by Phase 11 in `core/v2/src/runtime/pipeline.rs`; the two direct `RuntimeConfig` literals in `group_1.rs` were not updated. The default `//core/v2:strimserver_main_test`, `//core/v2:v2_lib_test` with `software_build=true`, and `//core/v2:strimserver` targets compile and pass.
- Root cause: Phase 11 updated `software_startup_resources` but missed two direct test literals in the software-gated runtime tests.
- Fix or disposition: Closed in the Phase 11 follow-up commit `8e86fbc` by adding `obs_sei_uuid: strimserver_v2::media::sei::DEFAULT_OBS_SEI_UUID` to both `RuntimeConfig` literals in `group_1.rs`; the Phase 12 contract was unchanged.
- Regression test: `bazel test --jobs=1 --//core/v2:software_build=true //core/v2:strimserver_main_test` compiles and runs 101 tests (100 pass, the pre-existing D138 live-publisher test fails intermittently); `bazel test --jobs=1 --//core/v2:software_build=true //core/v2:v2_lib_test` and `bazel test --jobs=1 //core/v2:strimserver_main_test` pass.

### D-12-02 — `encode_latency_ns` is measured from submit completion, not the stored `encode.exit_ns`

- Severity: Minor
- Category: Consistency
- Phase: 12
- Date: 2027-01-01
- Evidence: `core/v2/src/runtime/trace_support.rs::attribute_span` computes `encode_latency_ns` as `encode_output_ns - submit_exit_ns`, where `submit_exit_ns` is the `STAGE_ENCODE.exit_ns` captured before output attribution. The existing `STAGE_ENCODE.exit_ns` is then extended to `span.receive_exit_ns` (encoder output-ready) to preserve the existing stage span meaning. Consumers that recompute `encode_output_ns - stages.encode.exit_ns` will get zero after the stage exit is extended.
- Root cause: The plan formula names `encode.exit_ns`, while Phase 11's existing stage span already uses `exit_ns` as the final observed output boundary for matched frames.
- Fix or disposition: Accepted. `encode_latency_ns` is the per-frame encoder latency from submit completion to output-ready; existing `stages.encode` fields and meanings are unchanged. The JSON field is authoritative for this measurement.
- Regression test: `core/v2/src/runtime/media_time_timer_test.rs` (`matched_frame_records_encode_output_latency_wait_and_residence`, `unmatched_packet_records_output_without_submit_latency_or_residence`); `core/v2/src/telemetry_test.rs` (`trace_emits_media_timing_fields_only_when_present`).

### D-12-03 — `encode_wait_ns` measures the submit-to-output queue wait, separate from stage `wait_ns`

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 12
- Date: 2027-01-01
- Evidence: `core/v2/src/runtime/trace_support.rs::attribute_span` sets `encode_wait_ns` to `receive_enter_ns - submit_exit_ns` for matched pending frames, while the existing `stages.encode.wait_ns` remains the receive-block duration `receive_exit_ns - receive_enter_ns`. Standalone and flushed frames without a submit anchor omit `encode_wait_ns`.
- Root cause: The plan names `encode_wait_ns` without fixing its start boundary against the existing stage `wait_ns` meaning.
- Fix or disposition: Accepted. The per-frame field records the encoder output queue wait between submit completion and output polling; existing stage `wait_ns` fields and meanings are unchanged.
- Regression test: `core/v2/src/runtime/media_time_timer_test.rs` (`matched_frame_records_encode_output_latency_wait_and_residence`, `unmatched_packet_records_output_without_submit_latency_or_residence`, `flushed_zero_packet_frame_has_no_output_or_residence_timing`).

### D-12-04 — Summary `gpu` block shape and elapsed-only GPU durations

- Severity: Nitpick
- Category: Missing/Underspecified
- Phase: 12
- Date: 2027-01-01
- Evidence: `core/v2/src/telemetry.rs::Summary::to_json` emits `"gpu":{"filter":<stats>,"encode":<stats>}` with the existing `StageStats` fields (`count`, `min_ns`, `mean_ns`, `max_ns`, `p50_ns`, `p95_ns`, `p99_ns`). Durations are `gpu_exit_ns - gpu_enter_ns`; the GPU-event contract stores elapsed time in `gpu_exit_ns` with `gpu_enter_ns = 0`, so the duration equals the reported elapsed nanoseconds. The existing `stages` block is unchanged, including sample limits and percentiles.
- Root cause: The plan specifies the `gpu` summary block and filter/encode GPU enter-to-exit durations but does not fix a nested key shape or explain the elapsed-only event encoding.
- Fix or disposition: Accepted. The shape follows existing summary stage conventions, omits zero-count or absent GPU samples, and leaves existing summary fields intact.
- Regression test: `core/v2/src/telemetry_test.rs` (`summary_serializes_residence_and_gpu_blocks_with_percentiles`, `summary_residence_and_gpu_ignore_missing_values`).

## Phase 13 — macOS arm64 cross-build foundation and OBS plugin skeleton

### D-13-01 — PureDarwin SDK lacks CommonCrypto headers; OpenSSL macOS build excludes Apple RNG and Linux AFALG engine

- Severity: Minor
- Category: Compatibility
- Phase: 13
- Date: 2027-01-01
- Evidence: `bazel build @openssl//:crypto --config=macos_arm64 --jobs=1` failed at `include/crypto/rand.h` with `'CommonCrypto/CommonCryptoError.h' file not found`; the PureDarwin image contains no `CommonCrypto` headers. After adding `OPENSSL_NO_APPLE_CRYPTO_RANDOM`, the same build failed at `engines/e_afalg.c` with `'linux/version.h' file not found`, and linking `//third_party/openssl:openssl_bridge_test --config=macos_arm64 --jobs=1` then failed with `undefined symbol: _engine_load_afalg_int`.
- Root cause: The shared pinned OpenSSL source list and generated configuration include Linux-only AFALG and Apple CommonCrypto sources that the PureDarwin SDK cannot compile; Linux also needs `e_afalg.c` and `engine_load_afalg_int`.
- Fix or disposition: Closed. `third_party/openssl/BUILD.openssl` now uses a macOS-only `srcs` list excluding `engines/e_afalg.c` and adds the macOS-only `local_defines` `OPENSSL_NO_AFALGENG` and `OPENSSL_NO_APPLE_CRYPTO_RANDOM`; the default Linux source list and defines are unchanged. `@openssl//:crypto` and `@openssl//:ssl` build for `--config=macos_arm64`, and `//third_party/openssl:openssl_bridge_test` links as an arm64 Mach-O executable. Accepted trade-off: macOS OpenSSL uses the generic Unix RNG path instead of CommonCrypto RNG, and has no AFALG engine; Phase 13 only needs the cross-build foundation, not Apple RNG acceleration.
- Regression test: `bazel build @openssl//:crypto @openssl//:ssl //third_party/openssl:openssl_bridge //third_party/openssl:openssl_bridge_test --config=macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed (1087 total actions).

### D-13-02 — OBS release source archive omits SIMDe headers required by libobs public headers on arm64

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 13
- Date: 2027-01-01
- Evidence: `bazel build //tools/obs-plugin:strimserver_output_plugin --jobs=1` failed while compiling `strimserver_output.c`: `libobs/util/sse-intrin.h` includes `<simde/x86/sse2.h>`, and the OBS Studio 33.1.0 sources tarball has no `simde` headers. `cmake/finders/FindSIMDe.cmake` confirms OBS expects an external SIMDe include tree.
- Root cause: The pinned OBS source archive excludes the separately distributed SIMDe header dependency; the libobs package needs it as a header-only build interface on non-x86 targets.
- Fix or disposition: Closed. `third_party/libobs/pin.json` pins SIMDe 0.8.4 alongside libobs, and `libobs-module-extension.bzl` downloads it into the fetched repository's `_simde` tree. `BUILD.libobs` exposes only `libobs/**/*.h` and `_simde/simde/**/*.h`; no libobs/FFmpeg library is compiled or linked. Updated `third_party/libobs/NOTICE` and `README.md`.
- Regression test: `bazel test //tools/obs-plugin:all //tools/darwin_sdk:all //tools/obs-plugin/bundle_tree:all --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed (3/3 tests).

### D-13-03 — Phase 2 OpenSSL bridge used GNU `--strip-debug` linker flag for macOS

- Severity: Minor
- Category: Compatibility
- Phase: 13
- Date: 2027-01-01
- Evidence: Phase 2 left `third_party/openssl/BUILD.bazel` with `linkopts = ["-Wl,--strip-debug"]` on `openssl_bridge` and noted that Phase 13 should revisit it for the Apple linker. With the macOS config, that flag is not a Darwin `ld64.lld` option.
- Root cause: The Phase 2 debug-strip workaround (D-02-02) was written for the Linux linker and needed a target-platform select.
- Fix or disposition: Closed. `openssl_bridge` now selects `-Wl,-S` for `//tools/bazel:is_macos_target` and keeps `-Wl,--strip-debug` elsewhere. `//third_party/openssl:openssl_bridge_test --config=macos_arm64` links successfully, `file` reports `Mach-O 64-bit arm64 executable`, and `strings` finds no embedded `/var/lib/nativelink` or `/cache/bazel` working-directory paths. Linux linkopts are unchanged.
- Regression test: `bazel build //third_party/openssl:openssl_bridge //third_party/openssl:openssl_bridge_test --config=macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `file bazel-bin/third_party/openssl/openssl_bridge_test` reports `Mach-O 64-bit arm64 executable`.

### D-13-04 — Local verification required bypassing the full remote store and host glibc prevents default OpenSSL runtime tests

- Severity: Minor
- Category: Process/Usability
- Phase: 13
- Date: 2027-01-01
- Evidence: Default Bazel invocation attempted NativeLink remote execution/cache and failed with `No space left on device (os error 28)` while storing the PureDarwin SDK tree. With local execution, the new macOS plugin build and tests pass; default host Rust/C++ test execution fails before tests with `process_wrapper: /lib/aarch64-linux-gnu/libc.so.6: version 'GLIBC_2.39' not found` and `openssl_bridge_test`/`openssl_smoke_test` with `GLIBC_2.38 not found`, while the host glibc is 2.36. The `--config=arm64` fallback for OpenSSL C tests hit Zig `ProcessFdQuotaExceeded` in this sandbox.
- Root cause: Pre-existing environment limits: the shared NativeLink store was full during the large PureDarwin SDK action, and the host glibc is older than the registered zig glibc toolchain baseline. Phase 13 code does not change host toolchain selection.
- Fix or disposition: Deferred environment limitation. Phase 13 verification used `--remote_executor= --remote_cache= --workspace_status_command=/bin/true` with `--jobs=1` for local builds/tests and cross-build checks; the new `//tools/obs-plugin:all`, `//tools/darwin_sdk:all`, and `//tools/obs-plugin/bundle_tree:all` tests pass. Linux `openssl_bridge`/`openssl_smoke_test` build outputs were produced, but runtime execution remains blocked by the host-glibc/remote-store issue; no Phase 13 change was made to hide or alter that.
- Regression test: `bazel test //tools/obs-plugin:all //tools/darwin_sdk:all //tools/obs-plugin/bundle_tree:all --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed (3/3); `bazel test //third_party/openssl:openssl_bridge_test //third_party/openssl:openssl_smoke_test --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` built the binaries but failed at runtime with the pre-existing GLIBC_2.38 mismatch.

### D-13-05 — macOS cross-build used the Zig C toolchain instead of the registered LLVM toolchain

- Severity: Minor
- Category: Compatibility
- Phase: 13
- Date: 2027-01-01
- Evidence: The Phase 13 macOS plugin registration selected `@zig_sdk//toolchain:aarch64-macos-none` even though `@llvm//toolchain:linux_aarch64_to_linux_aarch64` was already registered for host C/C++ builds. With the LLVM macOS toolchain, `cc_library` produces `pic_static_library` (`.lo`) instead of `static_library`, so `darwin_bundle` initially linked no archive and the plugin lacked `_obs_module_load`.
- Root cause: The macOS target should use the repository's registered LLVM toolchain; the custom `darwin_bundle` rule only inspected `static_library`, which Zig populated but the LLVM toolchain leaves empty in favor of `pic_static_library`.
- Fix or disposition: Closed. `MODULE.bazel` registers `@llvm//toolchain:linux_aarch64_to_macos_aarch64` for the macOS target, and `rules/darwin.bzl` selects `library.pic_static_library or library.static_library` when building `force_load` and archive arguments. Linux host toolchains are unchanged.
- Regression test: `bazel build @openssl//:crypto @openssl//:ssl //third_party/openssl:openssl_bridge //third_party/openssl:openssl_bridge_test --config=macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed (1,285 actions); `bazel build //tools/obs-plugin:strimserver_output_plugin --config=macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `bazel test //tools/obs-plugin:all //tools/darwin_sdk:all //tools/obs-plugin/bundle_tree:all //tools/deps-pins:all --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed (4/4).

## Phase 14

### D-14-01 — Bazel host execution of the new Rust unit tests is blocked by the sandbox environment

- Severity: Minor
- Category: Process/Usability
- Phase: 14
- Date: 2027-01-01
- Evidence: `bazel test //tools/obs-plugin:obs_components_test --jobs=1 --workspace_status_command=/bin/true` failed during the Rust compile action with `No space left on device (os error 28)` from the NativeLink filesystem store. With `--remote_executor= --remote_cache=`, the local `process_wrapper` failed before tests with `/lib/aarch64-linux-gnu/libc.so.6: version 'GLIBC_2.39' not found`. The `--host_platform=//tools/bazel:linux_arm64_musl --platforms=//tools/bazel:linux_arm64_musl` fallback reached Zig `ProcessFdQuotaExceeded` because this shell has a hard `ulimit -n` of 1024.
- Root cause: Pre-existing Phase 13 environment limits: the shared NativeLink store is full, host glibc is 2.36 while the registered host toolchain baseline requires 2.39, and the sandbox cannot raise the process file-descriptor hard limit for the Zig fallback. Phase 14 code does not alter toolchain selection or the remote store.
- Fix or disposition: Deferred environment limitation. The same Bazel-built `rustc` and Bazel-built `serde`/`serde_json` rlibs for `aarch64-unknown-linux-gnu` were invoked directly by `rustc` to compile `tools/obs-plugin/src/lib.rs` and `tools/obs-plugin/tests/obs_components_test.rs`; the resulting test binary passed all 40 tests. No code change hides or changes the toolchain issue.
- Regression test: `bazel test //tools/obs-plugin:obs_components_test --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` remains blocked before test execution by the host-glibc `process_wrapper` mismatch (and by the full remote store without local bypass); direct Rust test execution reported `test result: ok. 40 passed; 0 failed`.

### D-14-02 — Bazel cross-build of the new Rust library target for macOS is blocked by the same host toolchain issue

- Severity: Minor
- Category: Process/Usability
- Phase: 14
- Date: 2027-01-01
- Evidence: `bazel build //tools/obs-plugin:strimserver_obs --config=macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` reached the Rust actions but failed on the local `process_wrapper` with `GLIBC_2.39 not found`, the same pre-existing host limitation as D-13-04 and D-14-01.
- Root cause: The macOS Rust library target requires the rules_rs `process_wrapper` tool built for the host exec configuration; the host image provides glibc 2.36 but the registered toolchain baseline links the tool against glibc 2.39. Phase 14 pure Rust code is platform-independent and introduces no macOS API dependency.
- Fix or disposition: Deferred environment limitation for the Bazel action path. The C plugin cross-build still succeeds with `bazel build //tools/obs-plugin:strimserver_output_plugin --config=macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true`, reporting `bazel-bin/tools/obs-plugin/strimserver-output.plugin` and `Mach-O 64-bit arm64 bundle`. As a direct library check, the same Bazel `rustc` plus manually compiled `aarch64-apple-darwin` serde/serde_json/itoa/memchr/zmij rlibs from the pinned source trees produced `/tmp/opencode/macos/libstrimserver_obs.rlib` for target `aarch64-apple-darwin` with no compile errors or warnings.
- Regression test: `file bazel-bin/tools/obs-plugin/strimserver-output.plugin/Contents/MacOS/strimserver-output` reports `Mach-O 64-bit arm64 bundle, flags:<NOUNDEFS|DYLDLINK|TWOLEVEL>`; macos target Rust library build reported `MACOS_LIB_OK`.

### D-14-03 — In-plugin MPEG-TS muxer intentionally implements only the Phase 14 codec baseline

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 14
- Date: 2027-01-01
- Evidence: `tools/obs-plugin/src/muxer.rs` writes PAT/PMT with a single program, H.264 (`0x1b`) or HEVC (`0x24`) video stream plus optional AAC ADTS (`0x0f`) audio stream, PES with PCR-only adaptation fields on video, 5-byte PES headers, 33-bit PTS/DTS, continuity counters, random-access indicator, and configurable stream/PMT/PID/transport values. It does not implement PSI repetition scheduling, multi-program tables, PES length for large video payloads, descriptors, or codecs outside that baseline.
- Root cause: Phase 14 scope requests a small in-plugin muxer for the OBS HEVC/AAC publish path; Phase 15 owns the runtime integration and any scheduling policy.
- Fix or disposition: Closed as accepted scope. Missing table/descriptor/scheduling features are not exposed as configuration and remain out of scope for this phase.
- Regression test: `muxer_test` covers packet sizing, PAT/PMT stream types, H.264/HEVC PMT selection, PCR/random-access/PTS/DTS, continuity counters, multi-frame packetization, and oversized-audio rejection; all passed in the 40-test host run.

### D-14-04 — HEVC SEI NAL writer emits standard RBSP emulation-prevention bytes while the Phase 11 parser does not remove them

- Severity: Major
- Category: Compatibility
- Phase: 14
- Date: 2027-01-01
- Evidence: `tools/obs-plugin/src/sei.rs` now provides `HevcSeiWriter` with 50-byte OBS payload, SEI message framing (`payload_type=5`, `payload_size=50`, `0x80` trailing bits), HEVC prefix/suffix NAL headers, Annex-B start code support, and `escape_rbsp` prevention bytes. For the default UUID `73747269-6d73-6572-7665-720000000001`, the raw 50-byte payload contains `00 00 00 00 01`, so a standards-compliant HEVC NAL requires `0x03` prevention bytes. `core/v2/src/media/sei.rs::parse_obs_sei_from_hevc_payload` currently scans NAL start codes and passes bytes directly to `parse_obs_sei` without removing `0x03` prevention bytes, so it cannot parse the escaped default-UUID NAL.
- Root cause: Phase 11's parser and its tests assume unescaped RBSP bytes and do not test the default UUID through the HEVC NAL path; Phase 14's writer correctly applies HEVC RBSP byte stuffing. The two layers need an agreement on whether the parser de-escapes RBSP or the writer path is supplied unescaped payload.
- Fix or disposition: Open cross-phase finding, deferred to Phase 15/16 SEI injection integration. Phase 14 keeps the standard RBSP escaping in the HEVC NAL writer and preserves the raw 50-byte payload writer for layout/unit tests; Phase 11 was not modified because it is out of this phase's scope.
- Regression test: `sei_test` verifies the 50-byte little-endian layout, configurable UUID, prefix/suffix NAL framing, Annex-B start code, payload-type/size/trailing bits, and prevention-byte insertion for the default UUID; all passed in the 40-test host run.

### D-14-05 — PR #59 review: committed production host default in OBS plugin config

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 14
- Date: 2027-01-02
- Evidence: PR #59 review required removing the committed production controller hostname from the OBS plugin config. The branch defined `DEFAULT_SERVER_HOST = "strim.cmposer.cc"` in `tools/obs-plugin/src/config.rs`, used it as the `ServerConfig` default, inserted it through `default_config_value`/`fill_missing_keys`, and asserted it in `tools/obs-plugin/tests/config_test.rs`; `default_config_json` also emitted the production host.
- Root cause: The Phase 14 config module hardcoded a controller hostname instead of requiring the shared `streamer.json` value, risking shipping the production identifier and silently targeting an unintended controller when `server.host` was absent.
- Fix or disposition: Closed. Removed `DEFAULT_SERVER_HOST`; `ServerConfig::default` now has an empty host, `from_json_str` rejects a missing `server` object or `server.host` with `server.host is required in streamer.json`, and `validate` rejects empty or whitespace hosts with `server.host: must not be empty`. `default_config_value` and `fill_missing_keys` no longer synthesize `server.host`, so no code path inserts a compiled host default. Tests use `controller.example.test` and cover missing and empty hosts, `fill_missing_keys` omission, and default JSON round-trip after adding an explicit host; no `strim.cmposer.cc` remains in the OBS plugin code or tests.
- Regression test: `bazel test //tools/obs-plugin:obs_components_test --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 1 out of 1 test: 1 test passes.` (43 tests; `linux_arm64_glibc236` is introduced in Phase 15, so Phase 14 verification used a temporary equivalent platform target); `bazel build //tools/obs-plugin:strimserver_output_plugin --config=macos_arm64 --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `git diff --check` clean.

## Phase 15

### D-15-01 — HEVC SEI RBSP emulation-prevention mismatch resolved across the plugin writer and Phase 11 parser

- Severity: Major
- Category: Compatibility
- Phase: 15
- Date: 2027-01-01
- Evidence: Phase 14 left D-14-04 open because `tools/obs-plugin/src/sei.rs::HevcSeiWriter` escapes the default UUID payload with standard HEVC RBSP emulation-prevention bytes, while `core/v2/src/media/sei.rs::parse_obs_sei_from_hevc_payload` passed raw NAL bytes directly to `parse_sei_messages`. With Phase 15 SEI injection active per video frame, the server parser could not read the default-UUID prefix SEI.
- Root cause: The writer correctly performs RBSP byte stuffing; the existing parser assumed the NAL payload was already unescaped RBSP.
- Fix or disposition: Closed. `core/v2/src/media/sei.rs` now removes `00 00 03` prevention bytes before parsing SEI messages. Added parser regression coverage for the default UUID through an escaped prefix SEI NAL, while the plugin writer tests retain prevention-byte insertion and prefix/suffix framing coverage. D-14-04 is resolved by this change.
- Regression test: `rustc --test core/v2/src/media/sei.rs` -> `8 passed; 0 failed`; `bazel test //tools/obs-plugin:obs_components_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `1 test passes` (56 tests including `sei_test` and `runtime_test`).

### D-15-02 — macOS arm64 plugin link required PIC staticlib selection and macOS-specific libsrt defines

- Severity: Minor
- Category: Compatibility
- Phase: 15
- Date: 2027-01-01
- Evidence: The Phase 15 runtime path links `strimserver_obs_static` and `@libsrt//:srt` into the macOS bundle. `rules/darwin.bzl` originally consumed only `library.static_library` and ignored `pic_static_library`; the Rust staticlib on this toolchain supplies the PIC archive. `third_party/libsrt/BUILD.srt` also defined Linux-only `LINUX=1`, `SRT_ENABLE_BINDTODEVICE`, and `HAVE_PTHREAD_CONDATTR_SETCLOCK` for all targets, which do not apply to the PureDarwin arm64 build.
- Root cause: The Phase 13/14 cross-build foundation had not linked a Rust static library plus libsrt into the macOS bundle; the new Phase 15 dependency exposed those generic assumptions.
- Fix or disposition: Closed. `rules/darwin.bzl` selects `pic_static_library` when present, falling back to `static_library`, for both normal archives and `force_load`. `third_party/libsrt/BUILD.srt` now selects a macOS define set that keeps `USE_OPENSSL_EVP=1`, `CRYSPR2`, `SRT_ENABLE_ENCRYPTION`, and the POSIX platform defines while omitting `LINUX=1`, `SRT_ENABLE_BINDTODEVICE`, and `HAVE_PTHREAD_CONDATTR_SETCLOCK`; Linux defines remain unchanged.
- Regression test: `bazel build //tools/obs-plugin:strimserver_output_plugin //tools/obs-plugin:strimserver_output_plugin_repro --config=macos_arm64 --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; both arm64 Mach-O bundles built. `file` and the Mach-O bundle test verified arm64 `MH_BUNDLE`, plugin symbols, ad-hoc code signature, only `/usr/lib/libSystem.B.dylib` in `LC_LOAD_DYLIB`, no FFmpeg symbols, and byte-identical independent link outputs.

### D-15-03 — Bazel host test execution and macOS Rust compilation require the glibc 2.36 host platform workaround; Go plugin test cannot execute on Linux

- Severity: Minor
- Category: Process/Usability
- Phase: 15
- Date: 2027-01-01
- Evidence: `bazel test //tools/obs-plugin:obs_components_test --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` failed before tests with `process_wrapper: /lib/aarch64-linux-gnu/libc.so.6: version 'GLIBC_2.39' not found` (D-13-04/D-14-01). The macos Rust staticlib build likewise failed on the host `process_wrapper` without the workaround. Adding `--host_platform=//tools/bazel:linux_arm64_glibc236` made both pass: the 56-test host suite passed and the arm64 plugin rebuilt with the Rust staticlib. The `go_test` target `obs_plugin_test` cannot execute on Linux for a macOS target bundle (`No matching toolchain found for @bazel_tools//tools/test:default_test_toolchain_type`), so its pure-Go Mach-O checks were run directly with the Bazel Go toolchain on the built bundles and passed.
- Root cause: The host image has glibc 2.36 while the default rules_rs host `process_wrapper` is linked against glibc 2.39; macOS bundle `go_test` data requires a macOS execution platform.
- Fix or disposition: Closed with environment workaround. Added `//tools/bazel:linux_arm64_glibc236` as the documented host platform. Verification commands use `--host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true`; the direct Go test command is recorded in the verification log. No product code hides or changes the toolchain issue.
- Regression test: `bazel test //tools/obs-plugin:obs_components_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `1 test passes`; `GO111MODULE=off GOFLAGS= go test macho_test.go reproducibility_test.go -args ../../bazel-bin/tools/obs-plugin/strimserver-output.plugin ../../bazel-bin/tools/obs-plugin/strimserver-output-repro.plugin` -> `ok`.

### D-15-04 — Mach-O FFmpeg symbol guard falsely matched OpenSSL `coeff_` symbols

- Severity: Minor
- Category: Test reliability
- Phase: 15
- Date: 2027-01-01
- Evidence: After Phase 15 linked libsrt/OpenSSL into the arm64 plugin, `go test macho_test.go reproducibility_test.go` failed with `plugin contains forbidden FFmpeg symbol _coeff_from_three_bytes` and `_coeff_from_nibble_2`. Both symbols come from OpenSSL's ML-DSA code (`crypto/ml_dsa/ml_dsa_sample.c`); the test's `"ff_"` substring guard also matched the `coff_` in `coeff_`.
- Root cause: The Phase 14 forbidden-symbol check used substring matching for `"ff_"` instead of matching FFmpeg symbol prefixes.
- Fix or disposition: Closed. `tools/obs-plugin/macho_test.go` now checks forbidden symbol prefixes (`_avcodec`, `_avformat`, `_avutil`, `_swscale`, `_swresample`, `_libav`, `_ff_`) with `strings.HasPrefix`, which still rejects linked libav/FFmpeg symbols without matching legitimate OpenSSL symbols.
- Regression test: `GO111MODULE=off GOFLAGS= go test macho_test.go reproducibility_test.go -args ../../bazel-bin/tools/obs-plugin/strimserver-output.plugin ../../bazel-bin/tools/obs-plugin/strimserver-output-repro.plugin` -> `ok`.

### D-15-05 — Final OBS runtime pipeline validation remains the manual Mac smoke test

- Severity: Minor
- Category: Process/Usability
- Phase: 15
- Date: 2027-01-01
- Evidence: The Linux host has no OBS Studio process, VideoToolbox/AudioToolbox runtime frameworks, or live SRT peer, so Phase 15 verified lifecycle, queue bounds, drop accounting, forced IDR, timestamps, SEI injection, MPEG-TS muxing, SRT configuration, and error surfacing through deterministic host tests (56 tests) plus arm64 cross-build and Mach-O checks. Actual OBS raw-video/raw-audio callbacks, VideoToolbox HEVC Main10 encoding, AudioToolbox AAC-LC output, and libsrt publishing cannot be executed on this host.
- Root cause: Platform-only runtime dependencies are available only on macOS; the plan explicitly identifies final pipeline runtime validation as the manual Mac smoke test.
- Fix or disposition: Deferred to the manual Mac smoke test (Phase 22 acceptance). No product code claims runtime Mac validation was executed here.
- Regression test: Host deterministic tests and arm64 bundle checks above passed; manual Mac smoke test remains to be recorded in the final phase.

### D-15-06 — VideoToolbox runtime contract emits one encoded access unit per input; bframes > 0 is property-only configuration

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 15
- Date: 2027-01-01
- Evidence: `tools/obs-plugin/src/apple.rs::VtVideoEncoder` sets `AllowFrameReordering` when `video.bframes > 0` and sets `MaxFrameDelayCount`, but calls `VTCompressionSessionCompleteFrames` after each input and requires exactly one sample buffer in the callback (`VideoToolbox produced N frames for one input frame` otherwise). The Phase 15 runtime pipeline contract and SEI injection process one `EncodedVideo` per input video frame; the live-OBS default `video.bframes` is 0.
- Root cause: The Phase 14 pure component trait returns one `EncodedVideo` per input and the runtime pipeline is built around one access unit per input; true B-frame reordering requires delaying output and mapping SEI/frame IDs to reordered output access units.
- Fix or disposition: Accepted as a documented configuration limit for this phase. `video.bframes` remains configurable and wired to the VideoToolbox reordering property; the default live-OBS setting of 0 is verified by tests. Any nonzero B-frame configuration should be treated as unsupported until the trait/runtime scheduling contract changes.
- Regression test: `runtime_test::video_and_audio_errors_fault_the_pipeline_and_close_the_publisher`, `runtime_test::b_frame_timestamps_are_muxed_in_decode_order_and_invalid_order_faults`, and `config_test::defaults_mirror_live_obs_settings` passed in the 56-test host run.

### D-15-07 — SRT version literal duplicated in BUILD.srt; derive it from version.h

- Severity: Minor
- Category: Consistency
- Phase: 15
- Date: 2027-01-02
- Evidence: PR #60 review noted that `third_party/libsrt/BUILD.srt` hardcoded an `SRT_VERSION` compile define carrying the version string in both macOS and Linux define lists, duplicating the version also recorded in `third_party/libsrt/pin.json` and the committed `third_party/libsrt/version.h`.
- Root cause: The compile define carried the version string independently instead of consuming the overlaid configure-generated header already supplied by the package.
- Fix or disposition: Superseded by D-15-08. Removed the `SRT_VERSION` compile defines from `BUILD.srt` and made `version.h` define `SRT_VERSION` from `SRT_VERSION_STRING`, but the committed `third_party/libsrt/version.h` still carried the version literal; D-15-08 replaces that committed header with one generated from `pin.json` by the libsrt module extension.
- Regression test: `bazel build @libsrt//:srt //third_party/libsrt:libsrt --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `bazel build @libsrt//:srt --config=macos_arm64 --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` also passed.

### D-15-08 — libsrt version literal remained in committed version.h; generate it in a pin-driven module extension

- Severity: Minor
- Category: Consistency
- Phase: 15
- Date: 2027-01-02
- Evidence: PR #60 review objected to an SRT version literal in `third_party/libsrt/BUILD.srt`. The D-15-07 follow-up removed the compile define but left the version literal in the committed `third_party/libsrt/version.h`, so the version still lived outside `third_party/libsrt/pin.json` instead of being derived from the pin.
- Root cause: libsrt was still wired as a plain `MODULE.bazel` `http_archive` with a `files` overlay for a committed configure-generated `version.h`, unlike the OpenSSL/libobs/PureDarwin pin-driven module-extension convention.
- Fix or disposition: Closed. Added `third_party/libsrt/libsrt-module-extension.bzl` with the `libsrt` module extension and `archive` tag carrying `name` and `pin`. The private repository rule validates the required `pin.json` fields (`name`, `version`, `upstream`, `sha256`, `strip_prefix`), parses the version as `major.minor.patch`, downloads and extracts the archive, renders `version.h` from the extracted upstream `srtcore/version.h.in` by substituting the parsed version components and version string, replaces the `#cmakedefine SRT_VERSION_BUILD` line so no `#cmakedefine` remains, and adds the `SRT_VERSION` define from `SRT_VERSION_STRING`. It writes the fetched root `BUILD.bazel` from `BUILD.srt`. Added `strip_prefix` to `pin.json`, replaced the `MODULE.bazel` `http_archive` block with `use_extension` / `libsrt.archive` / `use_repo` wiring and refreshed `MODULE.bazel.lock`, exported the extension file in `third_party/libsrt/BUILD.bazel`, deleted the committed `third_party/libsrt/version.h`, removed the stale `MODULE.bazel` ignore entry and expected-pin rows, added `TestLibsrtModuleExtension` in `tools/deps-pins`, and scrubbed the remaining version literal from the smoke-test comment, probe comment, README table, and this log. `third_party/libsrt/pin.json` is now the only place the SRT version literal lives. Supersedes D-15-07.
- Regression test: `bazel build @libsrt//:srt //third_party/libsrt:libsrt --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `bazel build @libsrt//:srt --config=macos_arm64 --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `bazel build //tools/obs-plugin:strimserver_output_plugin --config=macos_arm64 --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; focused `//tools/deps-pins:all` and check-deps tests passed; `git diff --check` clean.

### D-15-09 — SRT sender used blocking `srt_sendmsg` with `in_order=0` and no `SRTO_SENDER`

- Severity: Major
- Category: Compatibility
- Phase: 15
- Date: 2027-01-02
- Evidence: `tools/obs-plugin/src/apple.rs::SrtPublisher` configured the libsrt socket with default blocking send (`SRTO_SNDSYN` true), capped send waits with `SRTO_SNDTIMEO = timeout_ms`, called `srt_sendmsg(..., -1, 0)` once per packet-sized chunk, and never set `SRTO_SENDER`. FFmpeg's `libsrt_write`/`libsrt_set_options_pre` uses the nonblocking epoll sequence: `SRTO_SNDSYN=0` and `SRTO_RCVSYN=0`, `SRTO_SENDER=1` for write sockets, `srt_epoll_wait` on `SRT_EPOLL_OUT | SRT_EPOLL_ERR` before each send, and `srt_sendmsg(..., -1, 1)`.
- Root cause: The Phase 15 SRT publisher was written directly against the blocking API instead of matching FFmpeg's nonblocking epoll write path; under send-buffer saturation the OBS worker blocked inside `srt_sendmsg` for up to `srt.timeout_ms` per chunk, and the sender option set diverged from FFmpeg.
- Fix or disposition: Closed. `SrtPublisher` now sets `SRTO_SENDER=1`, `SRTO_SNDSYN=0`, and `SRTO_RCVSYN=0` before connect and no longer sets `SRTO_SNDTIMEO`. It creates an epoll with `SRT_EPOLL_OUT | SRT_EPOLL_ERR`, waits for writability in 25 ms slices with `SRT_ETIMEOUT` treated as a slice timeout and a `srt.timeout_ms` deadline, and still calls `srt_sendmsg(..., -1, 1)`. `SRT_EASYNCSND` retries wait until the deadline; other errors are returned as before. The epoll is released on reconnect, failure, and close. `Publisher` now accepts the engine cancellation token, and `RuntimePipeline::set_cancel_token` propagates it so the epoll wait aborts promptly on OBS shutdown. Packet-size validation moved before socket creation so invalid descriptors cannot leak a socket.
- Regression test: `bazel test --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true //tools/obs-plugin:obs_components_test` -> `1 test passes` (including `pipeline_propagates_cancel_token_to_the_publisher`); `bazel build --config=macos_arm64 --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true //tools/obs-plugin:strimserver_output_plugin` -> `Build completed successfully`; the built bundle is `Mach-O 64-bit arm64 bundle`.

### D-15-10 — Host tests do not execute the libsrt epoll send path

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 15
- Date: 2027-01-02
- Evidence: The host `obs_components_test` suite compiles `SrtPublisher` but does not link `@libsrt//:srt` or open an SRT connection, so it verifies no epoll wait, nonblocking connect, `SRT_EASYNCSND` retry, or cancellation behavior against libsrt. The macOS arm64 cross-build links the plugin with libsrt and confirms compilation/linking, but the host cannot execute the macOS bundle or run a live OBS-to-SRT session.
- Root cause: The SRT publisher’s runtime path depends on macOS OBS plus a live SRT peer, consistent with the existing manual smoke-test boundary in D-15-05.
- Fix or disposition: Deferred to the manual Mac smoke test. The code-level probe for cancellation propagation is covered by the host unit test above; actual SRT epoll behavior and pacing must be confirmed on the Mac run. This defect does not claim live epoll behavior was executed on the Linux host.
- Regression test: Manual Mac smoke test remains required (D-15-05); build-level checks are the passing `//tools/obs-plugin:obs_components_test` and `//tools/obs-plugin:strimserver_output_plugin` macOS arm64 build.

## Phase 16

### D-16-01 — mTLS credential request initially omitted the HTTP body

- Severity: Major
- Category: Correctness
- Phase: 16
- Date: 2027-01-01
- Evidence: The first `MtlsTransport::exchange` implementation wrote only the request headers produced by `build_request` and never wrote the JSON body. The new real-mTLS integration test `client_test::mtls_transport_fetches_over_verified_client_certificate` failed with `TLS read timed out` because the test server waited for `Content-Length` bytes before replying.
- Root cause: Header serialization and body transport were handled in separate helpers, and only the header helper was passed to the TLS write path.
- Fix or disposition: Closed. `MtlsTransport::exchange` now writes the header block and then writes the body before reading the response. The integration test verifies the server receives `POST /ingest/credentials`, the `Host` header, the request body, and the response descriptor is parsed.
- Regression test: `client_test::mtls_transport_fetches_over_verified_client_certificate` and the full 77-test host run passed; `bazel test //tools/obs-plugin:obs_components_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true`.

### D-16-02 — macOS interface enumeration and socket source-address binding are compile-verified only on the Linux host

- Severity: Minor
- Category: Compatibility
- Phase: 16
- Date: 2027-01-01
- Evidence: The Linux host can execute deterministic tests for `select_egress_interface`, `EgressTracker`, credential probe protocol, mTLS exchange, retry/backoff, credential refresh, IDR forcing, redaction, and startup failures (77 tests). It cannot execute `getifaddrs`/`SIOCGIFMEDIA` media classification, `srt_bind` with a selected IPv4/IPv6 source address, or the actual macOS socket stack; those paths compile into the arm64 Mach-O plugin and passed the bundle checks.
- Root cause: macOS-only interface APIs, libsrt runtime, and OBS host callbacks are unavailable on the Linux build host.
- Fix or disposition: Accepted as the documented host limitation; manual Mac smoke validation in Phase 22 must confirm wired Ethernet preference over Wi-Fi, explicit missing-interface startup failure, SRT/credential socket binding, address-change rebinding, and `obs_output_set_last_error`/log output. No host test claims to have executed those macOS runtime paths.
- Regression test: 77 host tests, arm64 plugin build, and Mach-O/reproducibility checks passed; manual Mac smoke test remains pending.

### D-16-03 — Raw `libc` socket bind/poll dependency added for egress-address binding

- Severity: Minor
- Category: Design/Dependency
- Phase: 16
- Date: 2027-01-01
- Evidence: The plugin must bind the credential-fetch TCP socket and UDP probe socket to the selected interface address. The repository's Rust `std` surface does not expose source-address binding or connect polling with a timeout, and `TcpSocket` is unavailable on this toolchain. `tools/obs-plugin` now depends on `//third_party/libc:libc` and uses `socket`/`bind`/`connect`/`poll` in `interface::connect_tcp_socket`.
- Root cause: Required socket-level control is below the available standard-library API.
- Fix or disposition: Accepted with justification. The dependency is already vendored, used only for the bind/connect/poll path, and keeps the selected egress address as the source for credential HTTP; the UDP probe and SRT publisher bind with the standard library/libsrt respectively. No new third-party source was introduced and no `SRTO_BINDTODEVICE` dependency was added on macOS (omitted by D-15-02).
- Regression test: `client_test::mtls_transport_fetches_over_verified_client_certificate`, `client_test::mtls_transport_rejects_plaintext_server_and_reports_tls_failure`, and the 77-test host run passed; arm64 plugin rebuilt successfully.

### D-16-04 — Client PKI directory override and strict response-header policy

- Severity: Minor
- Category: Security/Contract
- Phase: 16
- Date: 2027-01-01
- Evidence: The settled design specifies fixed client filenames (`client.crt`, `client.key`, `ca.crt`) under the client PKI directory but does not name an override variable. The implementation resolves `STRIMSERVER_PKI_DIR`, then `$XDG_CONFIG_HOME/strimserver/pki`, then `$HOME/.config/strimserver/pki`, and rejects empty override/environment values. Credential responses are accepted only for HTTP 200 with `Content-Type: application/json` and `Cache-Control` containing `no-store`; other statuses map to unavailable retry errors.
- Root cause: Phase 20 installer/packaging must place files in the same directory and the server response must send both headers, so the client enforces the contract early.
- Fix or disposition: Accepted. `client_test::pki_resolution_prefers_override_then_xdg_then_home`, `credential_response_requires_no_store_and_parses_descriptor`, and status-mapping/redaction tests cover the policy. Phase 20 must use the same XDG path or set `STRIMSERVER_PKI_DIR`; server ingest responses must include `Cache-Control: no-store` and JSON content type. Passphrase values remain memory-only in `SrtDescriptor`, are excluded from logs/errors by redaction, and are not persisted to config.
- Regression test: `client_test` PKI/redaction/status tests and `credentials_test` passed in the 77-test host run.

## Phase 17

### D-17-01 — Stream Deck client certificate transport requires a custom HTTPS/WSS layer

- Severity: Minor
- Category: Design/Dependency
- Phase: 17
- Date: 2027-01-01
- Description: The Stream Deck plugin ran in Node 26 with built-in `fetch` and `WebSocket`, neither of which accepts client certificate options, and the plugin tree has no direct `undici` or `ws` dependency. `pnpm-lock.yaml` cannot be regenerated offline on this host.
- Evidence: Node 26.15.1 `new WebSocket(url, protocols)` exposes no TLS/dispatcher option; `require("internal/deps/undici/undici")` exposes only `fetch`/`WebSocket`/`EnvHttpProxyAgent`/dispatcher getters and no `Agent`; `ws` exists only as a transitive dependency of `@elgato/streamdeck` and is not resolvable from the plugin package. Regenerating `pnpm-lock.yaml` requires pnpm/network that this host lacks, so no new npm dependency was added.
- Root cause: Node's public HTTP/WebSocket clients cannot present a client certificate for the Phase 7 mTLS-only control API without a per-connection TLS agent.
- Fix or disposition: Accepted with justification. Added `tools/streamdeck-plugin/src/client/transport.ts` implementing HTTPS requests over `node:https` with a per-request `Agent` carrying `cert`/`key`/`ca` and `rejectUnauthorized: true`, plus a minimal RFC 6455 WSS client (handshake accept validation, masking, fragmentation, ping/pong, close) over the same TLS agent. Plaintext `http:`/`ws:` URLs are rejected before any socket is opened. `@elgato/streamdeck` already externalizes Node builtins, so the bundle adds no runtime dependency.
- Regression test: `bazel test //tools/streamdeck-plugin:all --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` (14 transport tests in `src/client/transport.test.ts`: accept key, masked frame encoding for 7/16/64-bit lengths, frame decoding, fragmentation, ping/close events, plaintext URL rejection).

### D-17-02 — WSS upgrade passed a `wss:` URL to `https.request`, throwing `ERR_INVALID_PROTOCOL`

- Severity: Major
- Category: Correctness
- Phase: 17
- Date: 2027-01-01
- Description: The first `connectWebSocket` implementation passed the validated `wss:` URL object directly to `node:https` `request()`, which rejects any protocol other than `https:`.
- Evidence: Manual mTLS verification script failed with `TypeError [ERR_INVALID_PROTOCOL]: Protocol "wss:" not supported. Expected "https:"` at `connectWebSocket` before any handshake occurred.
- Root cause: URL scheme validation kept the `wss:` scheme on the URL handed to the HTTPS client; the scheme check and the transport URL were not separated.
- Fix or disposition: Closed. `connectWebSocket` now validates `wss:` and then builds a copy of the URL with protocol `https:` for the underlying `https.request` call, preserving host, port, path, and query. The unit-only suite could not catch this because it has no real TLS endpoint.
- Regression test: Manual mTLS verification with the Phase 3 PKI CLI (`strimserver-deploy pki init --hostname localhost` + `pki issue-client streamer-mac`) and a local Node TLS server requiring client certificates. Script `/tmp/opencode/mtls_e2e.mjs` (not committed; no test certs or secrets in the repository) passed: peer CN `streamer-mac` observed, HTTPS `/status` 200 with version headers, HTTPS `/control` POST 204 with expected body, WSS `/subscribe` delivered both text frames across ping and closed with code 1000 `wasClean=true`, missing client certificate rejected, untrusted CA rejected. Command: `bazel build //tools/strimserver-deploy:strimserver-deploy --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` then `NODE_RT=$(realpath bazel-bin/tools/streamdeck-node/streamdeck_node_runtime); $NODE_RT/ld-linux-aarch64.so.1 --inhibit-cache --library-path $NODE_RT/lib $NODE_RT/node /tmp/opencode/mtls_e2e.mjs`.

### D-17-03 — Bazel remote cache unavailable and Rust host tools need the glibc 2.36 host platform

- Severity: Minor
- Category: Process/Usability
- Phase: 17
- Date: 2027-01-01
- Description: The default Bazel configuration routes actions to the local native-link remote cache/executor, which failed with `No space left on device (os error 28)` on `/var/lib/nativelink`. Building the Phase 3 Rust PKI CLI for the manual mTLS verification also hit the host glibc mismatch documented in D-15-03.
- Evidence: `bazel test //tools/streamdeck-plugin:all --jobs=1` failed during GoCompilePkg/GoLink with nativelink `No space left on device`; `bazel build //tools/strimserver-deploy:strimserver-deploy --jobs=1 ...` failed with `process_wrapper: /lib/aarch64-linux-gnu/libc.so.6: version 'GLIBC_2.39' not found`. Adding `--remote_executor= --remote_cache= --workspace_status_command=/bin/true` made plugin tests/build pass; adding `--host_platform=//tools/bazel:linux_arm64_glibc236` made the deploy CLI build pass.
- Root cause: Host environment limits (full nativelink store and glibc 2.36 host with a glibc 2.39-linked rules_rs process_wrapper), not Phase 17 product code.
- Fix or disposition: Closed as documented environment workaround. No product or build-file changes hide the toolchain condition. All Phase 17 Bazel verification ran with `--jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true`; the exact commands are recorded below.
- Regression test: `bazel test //tools/streamdeck-plugin:all --jobs=1 --nocache_test_results --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `1 test passes` (version 8, timer 12, idle 9, config 21, transport 14 tests). `bazel build //tools/streamdeck-plugin:build //tools/streamdeck-plugin:streamdeck_plugin_bundle //tools/streamdeck-plugin:streamdeck_plugin_tar_gz //tools/streamdeck-plugin:manifest --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success.

### D-17-04 — Committed tests do not perform a live mTLS handshake

- Severity: Minor
- Category: Process/Usability
- Phase: 17
- Date: 2027-01-01
- Description: The committed Node test target covers config loading defaults/validation, PKI path resolution, missing/invalid/non-PEM PKI files, TLS option construction, HTTPS/WSS URL derivation, secret redaction, WebSocket handshake-key/frame codec, and plaintext URL rejection. It does not start a TLS listener because Node 26 has no in-process X.509 certificate generation and the repository does not commit certificate/key fixtures for the plugin.
- Evidence: Live mTLS behavior was instead verified by the one-off script in D-17-02 using the Phase 3 PKI CLI. Bundle inspection confirmed `cc.cmposer.strimserver.sdPlugin` zip/tar top-level directory, manifest UUID `cc.cmposer.strimserver`, action UUID `cc.cmposer.strimserver.egress`, and no `STRIMSERVER_URL`, `localhost:4000`, `http://`, or old `com.chroniccmposer.strimserver` strings in the packaged `bin/plugin.js`.
- Root cause: Hermetic Node test sandbox intentionally excludes host tooling and generated PKI; adding the Rust PKI CLI as plugin test data would force the rules_rs glibc host workaround onto `bazel test //tools/streamdeck-plugin:all`.
- Fix or disposition: Accepted as a documented test boundary. Phase 22 manual Mac smoke test must confirm the new Stream Deck plugin loads as `cc.cmposer.strimserver.sdPlugin` and reaches the deployed mTLS controller with installed `streamer.json` and `pki/`.
- Regression test: Committed unit tests above plus recorded manual mTLS run in D-17-02; manifest/bundle inspection commands recorded here.

### D-17-05 — Bundle rename required check-deps manifest path and golden fixture updates; publish scripts carry no bundle ID

- Severity: Minor
- Category: Consistency
- Phase: 17
- Date: 2027-01-01
- Description: Renaming `com.chroniccmposer.strimserver.sdPlugin` to `cc.cmposer.strimserver.sdPlugin` moved the manifest template read by `tools/check-deps`, so the extractor path, its test fixture UUID, and the expected-pin goldens had to follow. The publish scripts (`tools/streamdeck-plugin/publish_streamdeck.sh`, `scripts/publish_all.sh`, `scripts/publish_strimserver.sh`) reference target labels and S3 object keys (`strimserver-streamdeck-plugin.{zip,tar.gz}`), not the bundle ID, so they needed no edit.
- Evidence: `tools/check-deps/extractorimpl/appmanifest.go` hardcodes the manifest template path; `testdata/expected-pins.{json,md}` records it in four entries; no old bundle ID appeared in the publish scripts or root packaging labels.
- Root cause: Path-coupled extractor and golden fixtures; S3 key names are intentionally independent of the Stream Deck bundle ID.
- Fix or disposition: Closed. Updated the extractor path and fixtures; kept S3 object keys unchanged so existing publish/install references remain valid. Publish script behavior unchanged.
- Regression test: `bazel test //tools/check-deps:extractorimpl_test //tools/check-deps:check_deps_test //tools/check-deps:expected_pins_values_test --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Executed 3 out of 3 tests: 3 tests pass.`

### D-17-06 — PR #62 review: committed production host default in Stream Deck config

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 17
- Date: 2027-01-02
- Evidence: PR #62 review comment on `tools/streamdeck-plugin/src/client/config.ts:4`: do not commit `DEFAULT_SERVER_HOST`; demand the server host from configuration with no default value. The branch committed a production controller hostname in `DEFAULT_SERVER_HOST`, fell back to it when `server.host` was omitted, returned default settings when `streamer.json` was missing, and used the production host in `config.test.ts`, `transport.test.ts`, and the `README.md` Stream Deck section.
- Root cause: The Phase 17 plugin inherited a hardcoded controller hostname and default-settings fallback instead of requiring the shared `streamer.json` configuration, which risks shipping the production identifier and silently targeting an unintended controller when configuration is absent.
- Fix or disposition: Closed. Removed `DEFAULT_SERVER_HOST` and all runtime fallback behavior: `parseStreamerConfig` now requires a `server` object with a non-empty `server.host`, and `loadStreamerSettings` raises `ConfigError` for a missing (`streamer.json is missing: ...`) or unreadable (`cannot read streamer.json: ...`) file instead of returning defaults. `server.controller_port` and `server.request_timeout_ms` retain their defaults. `README.md` now documents `server.host` as required; tests use `controller.example.test` and no longer commit a production hostname.
- Regression test: `bazel test //tools/streamdeck-plugin:all --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 1 out of 1 test: 1 test passes.` (config 23 tests, including missing/empty host and missing/unreadable file cases); `bazel build //tools/streamdeck-plugin:build //tools/streamdeck-plugin:streamdeck_plugin_bundle //tools/streamdeck-plugin:streamdeck_plugin_tar_gz //tools/streamdeck-plugin:manifest --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed; `git diff --check` clean.

### Phase 17 verification record

- `bazel test //tools/streamdeck-plugin:all --jobs=1 --nocache_test_results --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Executed 1 out of 1 test: 1 test passes.` (all five client test files).
- `bazel build //tools/streamdeck-plugin:build //tools/streamdeck-plugin:streamdeck_plugin_bundle //tools/streamdeck-plugin:streamdeck_plugin_tar_gz //tools/streamdeck-plugin:manifest --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success.
- `bazel test //tools/check-deps:extractorimpl_test //tools/check-deps:check_deps_test //tools/check-deps:expected_pins_values_test --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> 3 of 3 pass.
- Bundle inspection: zip and tar top-level directory is `cc.cmposer.strimserver.sdPlugin/`; generated manifest UUID is `cc.cmposer.strimserver`, version `0.0.0.0` for unstamped builds; action UUID is `cc.cmposer.strimserver.egress`; packaged `bin/plugin.js` contains none of `com.chroniccmposer.strimserver`, `STRIMSERVER_URL`, `process.env.STRIMSERVER_URL`, `localhost:4000`, or `http://`.
- Manual mTLS handshake check recorded in D-17-02.
- `bazel test //tools/check-deps:all --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Executed 1 out of 6 tests: 6 tests pass.`
- `git diff --check` and `git diff --cached --check` -> clean (no output).

## Phase 18 — `core/cli` mTLS

### D-18-01 — Concurrent in-process TLS handshakes corrupt the heap: curl's mbedTLS backend shares a process-global DRBG that is not thread-safe in this build

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 18
- Date: 2027-01-01
- Evidence: The first `bazel test //core/cli:...` run failed `//core/cli:tools_strimserver_test` with `malloc(): unsorted double linked list corrupted` while all 24 tests passed; direct reruns of `./bazel-bin/core/cli/curl_test` (default parallel test threads) crashed 1 time in 20 with `double free or corruption (out)` and `tcache_thread_shutdown(): unaligned tcache chunk detected`, while 20 serial reruns (`--test-threads=1`) of the same binary all passed. curl 8.24.0 `lib/vtls/mbedtls.c` keeps `static struct rng_context_t rng` (`mbedtls_entropy_context` + `mbedtls_ctr_drbg_context`, prediction resistance enabled) shared by every connection and calls `psa_crypto_init()` once per process; `@mbedtls` 3.6.7 is built from the stock `include/mbedtls/mbedtls_config.h`, where `MBEDTLS_THREADING_C` and `MBEDTLS_THREADING_PTHREAD` are commented out, and that header states PSA/DRBG calls from more than one thread require `MBEDTLS_THREADING_C`.
- Root cause: Pre-existing pin configuration of `@mbedtls` (`MODULE.bazel`, `third_party/mbedtls/BUILD.mbedtls`), owned before Phase 1 and shared with strim-ddns. Phase 18 is the first CLI work that exercises TLS handshakes, and the Rust test harness runs tests in parallel threads inside one process.
- Fix or disposition: Deferred as out of Phase 18 scope (a `third_party/mbedtls` configuration change, not `core/cli`). Product impact is bounded: `strimserver-cli` issues controller requests from its single session thread. Phase 18 serializes the four test targets that perform handshakes via `args = ["--test-threads=1"]` in `core/cli/BUILD.bazel` (`curl_test`, `strimserver_test`, `tools_strimserver_test`, `session_integration_test`); all four binaries were rerun 5 times serially with 0 failures. Recommended follow-up outside this phase: add `-DMBEDTLS_THREADING_C` and `-DMBEDTLS_THREADING_PTHREAD` copts to `third_party/mbedtls/BUILD.mbedtls` (`core/cli:curl_native` already links `-lpthread`), then drop the per-target `--test-threads=1` args; the alternative is serializing HTTPS requests inside `HttpClient`.
- Regression test: `core/cli/tests/curl_test.rs` mTLS cases (`https_request_with_client_certificate_succeeds`, missing/untrusted certificate and plaintext-listener cases) run under the serialized targets; `bazel test //core/cli:curl_test //core/cli:strimserver_test //core/cli:tools_strimserver_test //core/cli:session_integration_test ...` passes.

### D-18-02 — musl-static CLI packaging targets and `//core/cli:current_time_test` fail in this host shell for environmental reasons

- Severity: Minor
- Category: Process/Usability
- Phase: 18
- Date: 2027-01-01
- Evidence: `ulimit -Sn` and `ulimit -Hn` are both 1024 on this host. `bazel build //core/cli:strimserver_cli_amd64 --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` fails in the Zig musl static link with `error: sub-compilation of musl libc.a failed` / `unable to load '...': ProcessFdQuotaExceeded`, so the same failure hits `:strimserver_cli_arm64` and `:link_test`. `./bazel-bin/core/cli/current_time_test` fails 3 of 6 tests because `ls /usr/share/zoneinfo/America/New_York` reports `No such file or directory` and the zoned cases resolve to `+00:00`. Phase 18 does not touch `src/tools/current_time.rs`, `src/tools/current_time` tests, or the musl transition targets (`git diff --stat` lists only config/curl/pki/session/strimserver/help/BUILD and their tests).
- Root cause: Host sandbox limits (hard open-file limit 1024 versus Zig's descriptor demand, missing host tzdata), matching the environment class already recorded in D-15-03 and D-17-03.
- Fix or disposition: Closed as documented environment limitation; no build or product change masks it. Phase 18 verification runs the explicit `core/cli` test target list instead of the `//core/cli:...` wildcard, and `bazel build //core/cli:strimserver-cli` (host binary) passes.
- Regression test: Commands and results recorded in the Phase 18 verification record below.

### D-18-03 — Plaintext controller URLs are now rejected and `strimserverBaseUrl` defaults to the HTTPS mTLS controller

- Severity: Minor
- Category: Consistency
- Phase: 18
- Date: 2027-01-01
- Evidence: `Config::validate` rejects any non-`https` `strimserverBaseUrl` with `strimserverBaseUrl must use https (mTLS client certificates are required)`; `StrimserverClient::normalize_base_url` rejects non-`https` with `strimserver base URL must use https`; `strimserverBaseUrl` now has serde default `https://strim.cmposer.cc:4000` (`DEFAULT_STRIMSERVER_BASE_URL`); the bootstrap prompt became `strimserverBaseUrl [https://strim.cmposer.cc:4000]: ` and accepts empty input. Before Phase 18 the field was required and plaintext was allowed unless `strimserverAuthToken` was set.
- Root cause: Phase 18 requires mTLS-only controller transport with no insecure fallback; a plaintext base URL with no client certificate would bypass the mTLS requirement.
- Fix or disposition: Closed. Intentional breaking change: an existing config with `http://` now fails fast with the message above instead of downgrading. `README.md` gained a `Standalone CLI` section covering the config keys, default URL, PKI locations, `STRIMSERVER_PKI_DIR` override, and the required `client.crt`/`client.key`/`ca.crt` files; `--help` lists the default URL, PKI directories, override variable, and required files. `tools/local-encoder`'s `STRIMSERVER_URL` and the OpenCode/Stream Deck plugin defaults are untouched (Phases 19-22 own them).
- Regression test: `core/cli/tests/config_test.rs` (`plaintext_base_url_is_rejected`, `missing_token_is_rejected_and_base_url_defaults`, `bootstrap_blank_base_url_uses_default_controller`, prompt-text assertion), `core/cli/tests/cli_test.rs` (help text), `core/cli/tests/strimserver_test.rs` (`client_rejects_plaintext_base_url`), `core/cli/tests/session_integration_test.rs` (mTLS session parity).

### D-18-04 — Certificate and handshake failures reuse `ErrorClass::Transport` with `TransportKind::Tls` and a distinct message prefix

- Severity: Minor
- Category: Consistency
- Phase: 18
- Date: 2027-01-01
- Evidence: `StrimserverClient::transport_error` now emits `controller TLS handshake failed at <url>: <reason>` when `TransportKind::Tls` is set and keeps `controller unreachable at <url>: <reason>` for connect/DNS/reset/timeout. curl codes 35, 53, 54, 58, 59, 60, 64, 66, 77, 80, 82, 83, 90, 91, 98 (mbedTLS CA-file, client-cert, private-key, and X.509 verification failures) all classify as `TransportKind::Tls`. `fetch_status_with_retry` retries only `Timeout` and `Reset`, so TLS failures are never retried.
- Root cause: The CLI's existing error model has one transport class carrying a `transport_kind`; a separate error class would be a new taxonomy beyond Phase 18.
- Fix or disposition: Accepted as the Phase 18 classification: TLS failures are distinguishable by `transport_kind == Tls` (metadata and tool messages) and by the message prefix, are non-retryable, and the message never contains key material or the auth token (both are passed through `StrimserverClient::safe`). Missing or non-PEM PKI files fail earlier as `ErrorClass::InvalidRequest` naming the file.
- Regression test: `core/cli/tests/curl_test.rs` (`https_request_without_client_certificate_is_tls_error`, `https_request_with_untrusted_certificate_is_tls_error`, `https_request_to_plaintext_listener_is_tls_error`, `missing_client_certificate_file_is_tls_error`), `core/cli/tests/strimserver_test.rs` (`client_handshake_with_untrusted_pki_is_tls_transport_error`, `client_from_config_reports_missing_pki`, `client_new_reports_missing_pki`), `core/cli/tests/pki_test.rs`.

### D-18-05 — PR #63 review: committed production controller URL default in CLI config

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 18
- Date: 2027-01-02
- Evidence: PR #63 review on the Phase 18 commit: do not commit the controller URL default or its production identifier; require explicit configuration. The branch committed `DEFAULT_STRIMSERVER_BASE_URL = "https://strim.cmposer.cc:4000"`, applied it as the serde default for `strimserverBaseUrl`, offered it as the bootstrap prompt default and accepted blank input, documented the default in `README.md` and `--help`, and used the production URL in config tests. This supersedes the default-URL part of D-18-03.
- Root cause: The Phase 18 mTLS work carried over a hardcoded production controller URL from earlier CLI behavior instead of requiring the controller URL from explicit configuration, risking shipping the production identifier and silently targeting an unintended controller when configuration is absent.
- Fix or disposition: Closed. Removed `DEFAULT_STRIMSERVER_BASE_URL` and `default_strimserver_base_url`; `strimserverBaseUrl` is now a required JSON field with no serde default. The bootstrap prompt is `strimserverBaseUrl: ` (no bracketed default) and rejects blank input with `strimserverBaseUrl must not be empty` before writing the config file. `--help` explains that `strimserverBaseUrl` is required in `config.json`, and the `README.md` Standalone CLI section marks the key required with no default URL. Tests use `https://controller.example.test:4000` and assert missing-field and blank-bootstrap rejection.
- Regression test: `core/cli/tests/config_test.rs` (`missing_token_and_missing_base_url_are_rejected`, `bootstrap_blank_base_url_is_rejected_without_writing_file`, `bootstrap_writes_atomic_0600_file_and_returns_config` prompt assertion, `defaults_and_trailing_slash_are_applied`), `core/cli/tests/cli_test.rs` (`help_prints_usage`); `bazel test //core/cli:cli_test //core/cli:config_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results` passed; `git diff --check` clean.

### Phase 18 verification record

- `bazel test //core/cli:cli_test //core/cli:config_test //core/cli:curl_test //core/cli:pki_test //core/cli:strimserver_test //core/cli:tools_registry_test //core/cli:tools_strimserver_test //core/cli:session_integration_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results` -> `Executed 8 out of 8 tests: 8 tests pass.` (4, 16, 14, 11, 21, 6, 24, 14 test cases).
- `bazel test //core/cli:theme_test //core/cli:render_test //core/cli:signal_test //core/cli:build_info_test //core/cli:llm_request_test //core/cli:llm_stream_test //core/cli:llm_preflight_test //core/cli:stats_test //core/cli:current_time_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Executed 1 out of 9 tests: 8 tests pass and 1 fails locally.` The single failure is `//core/cli:current_time_test` (host tzdata absent, see D-18-02).
- Five serial reruns each of `./bazel-bin/core/cli/{curl_test,strimserver_test,tools_strimserver_test,session_integration_test} --test-threads=1` -> 0 failures (D-18-01).
- `bazel build //core/cli:strimserver-cli --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success.
- `bazel build //core/cli:strimserver_cli_amd64 --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> fails in the Zig musl static link with `ProcessFdQuotaExceeded` (D-18-02).
- `bazel test //tools/check-deps:all --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Executed 6 out of 6 tests: 6 tests pass.`
- `git diff --check` -> clean (no output).

## Phase 19 — OpenCode plugin mTLS

### D-19-01 — Node `fetch` has no client-certificate option, so the plugin uses a built-in `node:https` transport

- Severity: Minor
- Category: Design/Dependency
- Phase: 19
- Date: 2027-01-01
- Evidence: The Node global `fetch` and its `RequestInit` expose no `cert`/`key`/`ca` options, and `tools/opencode-plugin/package.json` has no runtime dependency beyond the host package. Adding `undici` or another TLS client would require network access and a lockfile update that this host cannot perform.
- Root cause: Phase 7 makes the controller mTLS-only, so every controller request must present the client certificate; the plugin's previous fetch path could not.
- Fix or disposition: Accepted with justification. `src/client.ts` now provides `createMtlsFetch`, implemented over built-in `node:https` with `agent: false` and explicit `cert`, `key`, `ca`, and `rejectUnauthorized: true` options. Plaintext controller URLs are rejected in configuration and again by the transport before any socket is opened. The accepted trade-off is no connection reuse across tool calls, which is negligible for low-frequency timer operations and avoids a shared TLS agent lifetime. Handshake and certificate failures classify as `transportKind: "tls"`, report `controller TLS handshake failed at <url>`, and are never retried.
- Regression test: `tools/opencode-plugin/test/client.test.ts` (`createMtlsFetch` certificate options and request forwarding, plaintext/invalid URL rejection before opening a request, 204 null-body response, TLS certificate and protocol error classification, TLS non-retry), plus the existing request construction and retry tests.

### D-19-02 — Plugin configuration now requires HTTPS and fixed PKI files; the optional token no longer substitutes for mTLS

- Severity: Minor
- Category: Consistency
- Phase: 19
- Date: 2027-01-01
- Evidence: `normalizeConfig` defaults `controllerUrl` to `https://strim.cmposer.cc:4000`, rejects any non-`https:` URL with `invalid controllerUrl: must be an absolute https: URL`, resolves PKI from `STRIMSERVER_PKI_DIR` or `$XDG_CONFIG_HOME/strimserver/pki` (fallback `~/.config/strimserver/pki`), and loads fixed `client.crt`, `client.key`, and `ca.crt`. Missing or unreadable files fail with `client <label> file is missing or unreadable: <path> (<code>)`; non-PEM files fail with `client <label> file is not PEM data: <path>`. `token` remains an optional additional `Authorization: Bearer` header but is always sent over mTLS.
- Root cause: Phase 19 removes plaintext and bearer-only assumptions and aligns the OpenCode plugin with the Phase 17 Stream Deck and Phase 18 CLI fixed PKI conventions.
- Fix or disposition: Closed intentional breaking change. Existing `http:` configurations fail fast instead of downgrading; configurations without PKI fail at plugin load instead of attempting a request. `tools/opencode-plugin/README.md` documents the HTTPS-only URL, PKI directory/files, `STRIMSERVER_PKI_DIR` override, and the mTLS-required token semantics.
- Regression test: `tools/opencode-plugin/test/config.test.ts` (HTTPS default, XDG/HOME/override PKI resolution, fixed filenames, missing/non-PEM file errors, https-only rejection including env and token cases, token preservation with mTLS, timeout and shape behavior), `test/handlers.test.ts` (all tool request URLs now HTTPS).

### D-19-03 — Certificate PEM contents and tokens are redacted from transport and HTTP error messages

- Severity: Minor
- Category: Security/Redaction
- Phase: 19
- Date: 2027-01-01
- Evidence: Error paths can include response bodies or Node error text. `redactText` now replaces PEM blocks (`-----BEGIN ...-----` through the matching `-----END ...-----`) with `***` before token replacement, and all transport/HTTP excerpts pass through `safe` (PEM/token redaction plus URL userinfo stripping). Configuration load errors include only labels, paths, and filesystem codes.
- Root cause: Loading key material into plugin memory makes error redaction a required Phase 19 boundary behavior rather than a token-only concern.
- Fix or disposition: Closed. Certificate and token values never reach tool results; PKI load errors never echo file contents.
- Regression test: `test/client.test.ts` (PEM/token redaction in transport errors, PEM/token redaction in 4xx excerpts, `redactText` PEM redaction without a token, URL userinfo stripping), `test/config.test.ts` (load errors omit certificate bytes).

### D-19-04 — Local plugin `node_modules` symlink is broken, no Bazel target exists, and the plugin directory was locally excluded from Git

- Severity: Minor
- Category: Process/Usability
- Phase: 19
- Date: 2027-01-01
- Evidence: `tools/opencode-plugin/node_modules/@opencode-ai/plugin` points to missing `/var/lib/opencode/.config/opencode/node_modules/@opencode-ai/plugin`, so `bun run build` failed with `Could not resolve: "@opencode-ai/plugin"`. `node` is not on PATH; `/bin/bun` 1.4.4 is available. `tools/opencode-plugin` has no `BUILD.bazel`, and `.git/info/exclude` locally excludes `tools/opencode-plugin/`, so the plugin sources were untracked at branch start.
- Root cause: Host environment and worktree-local Git exclude, not Phase 19 product code.
- Fix or disposition: Closed as documented environment limitation. The tests need no host package and ran with Bun. For bundle verification the ignored `node_modules` symlink was temporarily repointed to the available host `@opencode-ai/plugin` 1.19.6 package and then restored to its original target; `dist/index.js` is ignored. Phase 19 force-adds the plugin sources to the branch so the implementation is committed. No Bazel target exists for this plugin, so plugin verification used Bun tests and bundle build; no plugin Bazel command was run.
- Regression test: Commands and results in the Phase 19 verification record.

### D-19-05 — PR #64 review: committed production controller URL default in OpenCode plugin config

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 19
- Date: 2027-01-02
- Evidence: PR #64 review on `tools/opencode-plugin/src/config.ts`: do not commit the production controller URL default; require `controllerUrl` from explicit configuration with no default. The branch committed `DEFAULT_CONTROLLER_URL = "https://strim.cmposer.cc:4000"`, used it as the runtime fallback when both `options.controllerUrl` and `STRIMSERVER_CONTROLLER_URL` were empty, documented it as the default in `tools/opencode-plugin/README.md`, and used the production URL in `test/config.test.ts`. This supersedes the default-URL part of D-19-02.
- Root cause: The Phase 19 configuration carried over a hardcoded production controller URL from earlier plugin behavior instead of requiring explicit configuration, risking shipping the production identifier and silently targeting an unintended controller when configuration is absent.
- Fix or disposition: Closed. Removed `DEFAULT_CONTROLLER_URL` and the runtime fallback. `normalizeConfig` now throws `ConfigError("controllerUrl is required: set the controllerUrl option or STRIMSERVER_CONTROLLER_URL")` when neither the option nor the environment variable provides a non-empty value, before PKI loading. The `README.md` configuration table marks `controllerUrl` required with no default, the option bullet documents the required error, and the security boundary no longer names a production URL. Tests use `https://controller.example.test:4000` and cover absent and empty configuration rejection.
- Regression test: `cd tools/opencode-plugin && bun test test/*.test.ts` -> `158 pass, 0 fail, Ran 158 tests across 4 files.`; `bun run build` -> `Bundled 77 modules`; `dist/index.js` contains no `strim.cmposer.cc` or `DEFAULT_CONTROLLER_URL` (grep count 0) and contains `controllerUrl is required` (grep count 1); `git diff --check` clean.

### Phase 19 verification record

- `cd tools/opencode-plugin && bun test test/*.test.ts` -> `157 pass`, `0 fail`, `Ran 157 tests across 4 files.`
- `cd tools/opencode-plugin && bun run build` -> initially failed with `Could not resolve: "@opencode-ai/plugin"` (D-19-04); after temporarily repointing the ignored symlink to host package 1.19.6 -> `Bundled 77 modules in 21ms`, `dist/index.js 0.44 MB`, then symlink restored.
- Generated bundle inspection: `https://strim.cmposer.cc:4000` -> 1, `STRIMSERVER_PKI_DIR` -> 1, `client.crt` -> 1, `client.key` -> 1, `ca.crt` -> 1, `controller TLS handshake failed` -> 1, `insecure controller URL rejected` -> 2, `http://strim.cmposer.cc:4000` -> 0; remaining `http://` strings are schema/dependency constants from the inlined host package, not controller defaults.
- `git diff --check` -> clean (no output).

## Phase 20 — `strimserver-deploy install` core behavior

### D-20-01 — Installer config merging needs the OBS plugin's schema without linking libobs

- Severity: Minor
- Category: Consistency
- Phase: 20
- Date: 2027-01-01
- Evidence: `StreamerConfig`, `default_config_value`, and `fill_missing_keys` lived in `tools/obs-plugin/src/config.rs` behind the full `strimserver_obs` library, whose sources include the macOS VideoToolbox/AudioToolbox FFI and libobs bridge. `strimserver-deploy` must add only missing keys with those exact defaults, and duplicating the schema in the deploy binary would drift from the OBS plugin. Added `//tools/obs-plugin:streamer_config` with crate root `src/config_lib.rs` exposing the existing `config` and `sei` modules with only `serde`/`serde_json` dependencies; `//tools/strimserver-deploy:strimserver_deploy` now depends on it and uses `fill_missing_keys`, `default_config_value`, and `StreamerConfig::from_json_str`.
- Root cause: The shared `streamer.json` contract is defined by the OBS plugin crate, but the deploy binary must run without libobs or macOS media frameworks.
- Fix or disposition: Closed. The existing module layout is reused through a small library crate root; no defaults or validation rules were duplicated, and the config schema crate cross-builds for `//tools/bazel:macos_arm64`.
- Regression test: `tools/strimserver-deploy/tests/install_test.rs` (`first_install_validates_pki_writes_config_installs_bundles_and_retires_legacy`, `rerun_is_idempotent_and_reuses_installed_pki`, `complete_config_is_preserved_byte_for_byte_and_mode_is_tightened`, `config_preserves_existing_values_adds_only_missing_keys_and_skips_legacy_host`), plus `//tools/obs-plugin:obs_components_test`.

### D-20-02 — macOS-only paths need an explicit test seam and Linux rejection boundary

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 20
- Date: 2027-01-01
- Evidence: The plan requires macOS install behavior with fake home/app-support tests on Linux, but does not define the platform boundary. `InstallSettings` now carries `macos`, `app_support_dir`, `system_bin_dir`, and `source_root`; defaults use `cfg!(target_os = "macos")`, `$HOME/Library/Application Support`, `/usr/local/bin`, and the executable's parent directory. `cli::run_with_all_settings` passes publish and install settings separately so existing publish tests keep their `PublishSettings` shape. Default non-macOS settings fail before resolution with `install is only supported on macOS` and exit code 1; both `pki` and `install` remain present in the CLI help and dispatch on both builds.
- Root cause: Linux tests cannot rely on real macOS platform detection or real `/Applications`/`Library` paths, while `install` must still reject non-macOS hosts clearly.
- Fix or disposition: Closed. Accepted trade-off: production deployment bundles must keep `strimserver-output.plugin` and `cc.cmposer.strimserver.sdPlugin` beside the `strimserver-deploy` executable unless a later packaging phase supplies an explicit source root; Phase 21 owns that deployment layout and signing/packaging checks.
- Regression test: `install_test.rs` (`install_is_rejected_outside_macos_and_help_is_available`, `first_install_validates_pki_writes_config_installs_bundles_and_retires_legacy`, `library_install_validates_before_writing_and_reports_summary`).

### D-20-03 — Client PKI validation must verify key match, chain, and clientAuth EKU before any write

- Severity: Major
- Category: Risk/Privacy/Security
- Phase: 20
- Date: 2027-01-01
- Evidence: Parsing `client.crt`, `client.key`, and `ca.crt` alone would accept a mismatched private key, a certificate issued by another CA, or a serverAuth-only certificate copied from the operator PKI. `load_client_pki` now parses all three files, checks `Certificate::matches_key`, checks `Certificate::verify_chain` against `ca.crt`, and requires `Eku::ClientAuth`; failures return only labels and paths, never PEM or key text. The validation and source-bundle existence checks run before config, PKI, plugin, profile, or legacy-artifact writes.
- Root cause: The client PKI is the mTLS trust boundary for OBS credentials, Stream Deck, and CLI clients; installing unusable or wrong-purpose credentials would produce deferred runtime handshake failures and could leave a partially overwritten install.
- Fix or disposition: Closed. All PKI and input-validation failures leave the home config tree, app-support plugin/profile paths, and legacy artifacts unchanged; successful installs write PKI and config files atomically at `0600` inside `0700` directories.
- Regression test: `install_test.rs` (`pki_validation_failure_and_invalid_inputs_do_not_write` covers missing files, unparsable key, mismatched key, wrong CA, server cert missing clientAuth EKU, omitted PKI with no installed target, missing source bundle, and invalid existing `streamer.json`; `first_install_validates_pki_writes_config_installs_bundles_and_retires_legacy` asserts no certificate/key material appears in stdout/stderr).

### D-20-04 — Stream Deck profile discovery, migrations, backups, and warning behavior were underspecified

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 20
- Date: 2027-01-01
- Evidence: The plan names old-ID-to-new-ID profile migration with per-file backups and warnings for unparsable files but not the on-disk profile versions or backup convention. The installer scans `~/Library/Application Support/com.elgato.StreamDeck/{ProfilesV3,ProfilesV2,Profiles}` recursively for regular `.json` files, replaces `com.chroniccmposer.strimserver` with `cc.cmposer.strimserver` in both string values and object keys, writes a sibling `<file>.bak` at `0600` before atomically rewriting the profile at `0600`, ignores non-JSON and symlink entries, and emits a warning while preserving the original for unreadable or invalid JSON files. Already-migrated profiles are untouched on rerun.
- Root cause: Stream Deck profile storage and backup naming are not defined by the plugin API contract; differing profile versions coexist on operator Macs.
- Fix or disposition: Closed. Accepted trade-off: migration rewrites pretty JSON formatting for changed profiles and stores backups as `<file>.bak` next to each changed file; unchanged and skipped files remain byte-identical.
- Regression test: `install_test.rs` (`first_install_...`, `profile_migration_handles_nested_references_and_warns_per_bad_file`, `rerun_is_idempotent_and_reuses_installed_pki`).

### D-20-05 — Legacy `STRIMSERVER_HOST` migration must not override an existing config and must tolerate malformed legacy files

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 20
- Date: 2027-01-01
- Evidence: Legacy installs stored `STRIMSERVER_HOST` in `~/.config/local-encoder/local-encoder.env` or `~/.strimserver-local-encoder.env`; those files can be missing, malformed, or disagree with an existing `streamer.json`. On first install only (no `streamer.json`), a valid bare hostname from the first legacy file is written to `server.host`; an existing `streamer.json` always wins and is never modified from legacy env data. Invalid host values emit `warning: ignoring invalid STRIMSERVER_HOST ...` and fall back to the default host. The legacy LaunchAgent plist, `/usr/local/bin/launch-streamdeck.zsh` wrapper (or injected system-bin equivalent), both env files, and the now-empty local-encoder config directory are removed after install; OBS profile and scene trees are never touched.
- Root cause: The old local-encoder setup overlapped with the new shared config and Stream Deck plugin, and stale env values or wrapper processes would conflict with the mTLS installer.
- Fix or disposition: Closed. Accepted trade-off: legacy env is authoritative only when no shared config exists; users with an existing shared config must edit `server.host` themselves if they want to change it.
- Regression test: `install_test.rs` (`first_install_...`, `config_preserves_existing_values_adds_only_missing_keys_and_skips_legacy_host`, `invalid_legacy_host_warns_and_installs_default_config`; OBS basic profile/scene snapshot equality in the first test).

### D-20-06 — macOS arm64 cross-build of the full deploy binary is blocked by the pinned curl `explicit_bzero` compile error

- Severity: Major
- Category: Failure-mode/Edge
- Phase: 20
- Date: 2027-01-01
- Evidence: `bazel build //tools/strimserver-deploy:strimserver-deploy --host_platform=//tools/bazel:linux_arm64_glibc236 --platforms=//tools/bazel:macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` fails in `//tools/strimserver-deploy:strimserver-deploy` while compiling `external/+http_archive+curl/lib/curlx/strdup.c`: `error: call to undeclared function 'explicit_bzero'` expanded from `curl_setup.h` macro `curlx_memzero_low`. The same command without `--platforms=//tools/bazel:macos_arm64` builds and tests successfully, and `//tools/obs-plugin:streamer_config` builds for `//tools/bazel:macos_arm64` successfully.
- Root cause: The fetched curl target for the macOS arm64 toolchain/SDK configuration has `explicit_bzero` selected without a declaration available to the Zig macOS compiler headers; this is in the external dependency build configuration, not in the Phase 20 installer Rust code.
- Fix or disposition: Open and deferred to Phase 21 (macOS deployment packaging owns the macOS deploy binary build/packaging path; fixing the pinned curl/OpenSSL dependency configuration is outside Phase 20's installer core scope and would widen this phase's dependency surface). Phase 20 host tests, host binary build, and the shared config crate macOS compile all pass; do not treat the macOS deploy binary as buildable until this external curl configuration issue is resolved.
- Regression test: Exact commands and failure output recorded in the Phase 20 verification record; `streamer_config` macOS build passes separately.

### D-20-07 — PR #65 review: installer must require an explicit OBS `server.host` instead of relying on a default

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 20
- Date: 2027-01-02
- Evidence: PR #65 review propagated the PR #59 removal of the committed OBS controller host default into the installer. The Phase 20 branch created a fresh `streamer.json` without `server.host` when no legacy `STRIMSERVER_HOST` existed, relied on the shared OBS config default to fill it, accepted invalid legacy host values by falling back to the default host, and exposed no way to supply the host explicitly. This supersedes the default-host fallback part of D-20-05.
- Root cause: The installer delegated required `server.host` selection to the OBS plugin's compiled default instead of requiring an explicit value, so fresh installs silently wrote or targeted a default controller host.
- Fix or disposition: Closed. Removed reliance on the OBS default host: `install` now preserves a non-empty existing `server.host`, otherwise requires an explicit `--host HOST` option or a valid legacy `STRIMSERVER_HOST` on first install, and fails before any write with `server.host is required: pass --host HOST, provide a valid STRIMSERVER_HOST in a legacy env file, or set server.host in <path>` when neither provides one. `--host` is validated as a bare hostname and writes `server.host` into `streamer.json`; an existing valid `streamer.json` host is preserved even when `--host` is supplied, and legacy migration on first install is unchanged. CLI usage/help and installer README wording document `--host HOST`. No default `strim.cmposer.cc` host is inserted into `streamer.json`.
- Regression test: `tools/strimserver-deploy/tests/install_test.rs` (`install_requires_explicit_host_when_config_and_legacy_are_absent` covers missing-host failure, invalid `--host` rejection, and explicit `--host` creation; `rerun_is_idempotent_and_reuses_installed_pki` covers explicit `--host` creation and rerun preservation; `complete_config_is_preserved_byte_for_byte_and_mode_is_tightened` covers preservation when `--host` is supplied; `first_install_validates_pki_writes_config_installs_bundles_and_retires_legacy` covers legacy migration; `invalid_legacy_host_warns_and_requires_explicit_host` covers invalid legacy input plus explicit `--host`; help assertions cover `--host HOST`). `bazel test //tools/strimserver-deploy/... --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 3 out of 3 tests: 3 tests pass.` (`install_test` 10 test cases); `git diff --check` clean.

### Phase 20 verification record

- `bazel test //tools/strimserver-deploy/... //tools/obs-plugin:obs_components_test //tools/streamdeck-plugin:all //tools/check-deps:all --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 11 out of 11 tests: 11 tests pass.`
- `bazel test //tools/strimserver-deploy/... --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 3 out of 3 tests: 3 tests pass.` (`pki_cli_test`, `publish_cli_test`, `install_test`; `install_test` now has 10 test cases after the D-20-07 review fix).
- `bazel build //tools/strimserver-deploy:strimserver-deploy --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success.
- `bazel build //tools/obs-plugin:streamer_config --host_platform=//tools/bazel:linux_arm64_glibc236 --platforms=//tools/bazel:macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success.
- `bazel build //tools/strimserver-deploy:strimserver-deploy --host_platform=//tools/bazel:linux_arm64_glibc236 --platforms=//tools/bazel:macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> fails in `external/+http_archive+curl/lib/curlx/strdup.c` with undeclared `explicit_bzero` (D-20-06).
- `git diff --check` -> clean (no output).

## Phase 21 — Installer restart orchestration and macOS deployment packaging

### D-21-01 — Restart orchestration needs a deterministic process and timeout seam

- Severity: Minor
- Category: Design/Testability
- Phase: 21
- Date: 2027-01-01
- Evidence: `tools/strimserver-deploy/src/restart.rs` adds `RestartControl` with `check`, `execute`, `interactive`, `confirm`, and `sleep` methods. Production uses `/usr/bin/pgrep`, `/usr/bin/pkill`, `/usr/bin/osascript`, and `/usr/bin/open`; tests use a fake control and `RestartSettings::disabled()` for existing install fixtures. The plan is built from `ProcessState`: OBS quits via `osascript -e 'tell application "OBS" to quit'`, waits, and relaunches with `open -a OBS`; Stream Deck stops with `pkill -x "Stream Deck"`, `pkill -f "Elgato Stream Deck"`, and `pkill -f "com.elgato.StreamDeck/Plugins/"` (orphan plugin cleanup included), waits, and relaunches with `open -a "Elgato Stream Deck"`. Waits are bounded to 20 attempts at 250 ms each. Non-interactive runs and declined prompts print the exact commands to stderr without executing them.
- Root cause: Automated tests cannot inspect or kill host OBS/Stream Deck processes, and the retired `configure-local-encoder.zsh` behavior must be preserved without carrying the wrapper/LaunchAgent into the new installer.
- Fix or disposition: Closed. Accepted trade-off: display strings are shell-quoted for manual copy/paste while execution passes argv directly to the child process, avoiding shell interpretation; prompt accepts Enter/`y`/`yes`, while EOF or skipped input prints manual commands. Timeout expiry warns and relaunches anyway, matching the retired script's bounded-wait behavior.
- Regression test: `tools/strimserver-deploy/tests/restart_test.rs` (`plan_kills_streamdeck_and_orphan_plugins_before_relaunch`, `plan_stops_orphan_plugins_without_launching_streamdeck`, `plan_quits_and_relaunches_obs_and_streamdeck_in_order`, `plugin_matcher_handles_node_app_bundle_paths_and_orphans`, `interactive_restart_executes_stop_wait_and_launch`, `declining_restart_prints_manual_commands_without_executing`, `non_interactive_restart_prints_exact_manual_commands`, `idle_processes_do_not_prompt`, `wait_is_bounded_and_relaunches_after_timeout_with_warning`, `launch_failure_is_reported`).

### D-21-02 — macOS arm64 deploy cross-build blocked by pinned curl defines and rules_rust `-oso_prefix` (closes D-20-06)

- Severity: Major
- Category: Failure-mode/Edge
- Phase: 21
- Date: 2027-01-01
- Evidence: The Phase 20 failure was `external/+http_archive+curl/lib/curlx/strdup.c` rejecting undeclared `explicit_bzero` under the PureDarwin SDK. `third_party/curl/BUILD.curl` now selects macOS-only copts/defines (`CURL_OS="darwin"`, macOS CA paths, no `HAVE_EXPLICIT_BZERO`) while keeping Linux defines unchanged; `MODULE.bazel` adds `rules_rust_skip_indirect_oso_prefix.patch` so `-oso_prefix` is emitted only for the direct linker driver. After these corrections, `bazel build //tools/strimserver-deploy:strimserver-deploy --host_platform=//tools/bazel:linux_arm64_glibc236 --platforms=//tools/bazel:macos_arm64 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` succeeds and the deployment packaging target builds.
- Root cause: Pinned external build configuration assumed Linux `explicit_bzero` availability and rules_rust emitted `-oso_prefix` to an indirect linker driver.
- Fix or disposition: Closed. `//:strimserver_deployment_tar_macos_arm64` now compiles, links, signs, and packages the arm64 deploy binary, OBS plugin bundle, and Stream Deck bundle. Regression test: packager `archive_test` verifies the built package; `bazel test //tools/strimserver-deploy/...` passes.
- Regression test: `tools/strimserver-deploy/packager/archive_test.go` (`TestBuiltMacOSArchive`), plus the Phase 21 verification record commands.

### D-21-03 — macOS deployment packaging needs deterministic archive and Mach-O signature checks without host `codesign`

- Severity: Minor
- Category: Design/Build
- Phase: 21
- Date: 2027-01-01
- Evidence: The Linux host has no `codesign` or Mach-O inspection utility for the package gate. `tools/strimserver-deploy/packager` is a pure-Go packager invoked by `//tools/strimserver-deploy/packaging.bzl` and `//:strimserver_deployment_tar_macos_arm64`. It writes fixed mtime `2000-01-01`, uid/gid `0`, directory mode `0755`, file modes `0755` for deploy/OBS binary and `0644` otherwise, sorted entries, gzip level best; verifies arm64 Mach-O `MH_EXECUTE`/`MH_BUNDLE`, ad-hoc `LC_CODE_SIGNATURE` CodeDirectory SHA-256 page hashes (including lld's 16 KB page size and linker-signed flag), identifiers, OBS plugin symbols and allowed `libSystem` linkage, Stream Deck manifest UUID/action/CodePath, absence of secret filenames and concrete PEM blocks, and stable ownership/modes in `verify`. `//:strimserver_deployment_tar_macos_arm64` includes `strimserver-deploy`, `strimserver-output.plugin`, and `cc.cmposer.strimserver.sdPlugin` beside each other for the installer's default source root.
- Root cause: The packaging gate must run on the Linux host while producing an arm64 macOS archive that the installer can extract and use directly; invoking macOS-only tools is not available in automated tests.
- Fix or disposition: Closed. Accepted trade-off: a focused Go Mach-O parser/signer replaces an external `codesign` dependency; it verifies existing lld signatures and ad-hoc signs unsigned deploy/OBS binaries, and rejects fat/universal Mach-O binaries because the package is arm64-only. Secret scanning rejects certificate/key-like filenames and concrete PEM blocks; source-map regex text is not treated as a secret.
- Regression test: `tools/strimserver-deploy/packager/main_test.go` (deterministic rebuild byte equality, archive contents/modes, wrong architecture, unsigned OBS signing, secret filename/content rejection, manifest/path traversal rejection, tampered signature rejection, idempotent signing, forbidden names), `archive_test.go` (`TestBuiltMacOSArchive`).

### D-21-04 — Install must reject wrong architecture and incompatible OBS bundles before writing

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 21
- Date: 2027-01-01
- Evidence: `InstallSettings` gains `arch` with default `std::env::consts::ARCH`; `validate_platform` rejects non-macOS with `install is only supported on macOS` and rejects non-arm64 with `install is only supported on arm64 macOS (detected architecture: <arch>)`. Before any config, PKI, or plugin writes, `verify_obs_bundle` checks `Contents/Info.plist` (`CFBundleExecutable=strimserver-output`, `cc.cmposer.strimserver.output`, `BNDL`) and the bundle binary as arm64 `MH_BUNDLE` with an `LC_CODE_SIGNATURE` load command. On macOS `strip_quarantine` runs `/usr/bin/xattr -dr com.apple.quarantine <path>` on installed OBS and Stream Deck bundles; non-macOS host tests cover the argument construction as a no-op path.
- Root cause: The deployment tar is arm64-only and the installer's default source root is the extracted archive directory; accepting a wrong-architecture or incompatible bundle would produce deferred load failures after filesystem changes.
- Fix or disposition: Closed. Accepted trade-off: architecture verification is exposed through `InstallSettings.arch` for host tests while production defaults to the compiled target architecture; quarantine stripping failure is reported as an install error rather than silently ignored.
- Regression test: `tools/strimserver-deploy/tests/install_test.rs` (`install_rejects_incompatible_obs_plugin_before_writing`, `quarantine_command_strips_extended_attributes_recursively`, `install_is_rejected_outside_macos_and_help_is_available`, `install_from_extracted_tar_layout_installs_without_source_root_override`) and existing PKI-less validation tests.

### D-21-05 — Secret content scan false-positived on the Stream Deck source map PEM regex

- Severity: Minor
- Category: Consistency/False-positive
- Phase: 21
- Date: 2027-01-01
- Evidence: The built Stream Deck tar includes `bin/plugin.js.map`, whose bundled redaction regex contains the literal sequence `-----BEGIN [A-Z0-9 ]+-----` followed by an escape sequence, not certificate data. An initial broad `-----BEGIN ` scan rejected the package with `refusing to package secret-like content in .../bin/plugin.js.map`. `containsSecretMarker` now recognizes only concrete PEM headers (uppercase label, closing marker, newline, and base64 body) and still rejects real PEM blocks; secret filename checks remain unchanged.
- Root cause: A text scan for any PEM header prefix is too broad for bundled JavaScript source maps that contain redaction patterns.
- Fix or disposition: Closed. Accepted trade-off: the scanner rejects concrete PEM blocks and secret-like filenames rather than attempting entropy detection; the build gate and archive verifier both run the same check. Regression test: `main_test.go` (`TestBuildArchiveRejectsSecretMarkerContent`, `TestBuildArchiveVerifiesDeterministically`, `TestForbiddenSecretNames`) and `archive_test.go` (`TestBuiltMacOSArchive`).

### D-21-06 — Sandboxed OBS tree artifact contains symlinked input files

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 21
- Date: 2027-01-01
- Evidence: `bazel-out/aarch64-fastbuild/bin/tools/obs-plugin/strimserver-output.plugin/Contents/Info.plist` is materialized as a sandbox symlink to its Bazel input. The packager initially failed with `read OBS bundle: refusing symlink in OBS bundle: Contents/Info.plist`. `addObsBundle` now resolves regular-file symlinks and copies their contents while still rejecting symlinked directories, symlinks escaping to non-regular targets, and unsupported entry types; source file modes are normalized by the archive writer.
- Root cause: Bazel sandboxed tree-artifact inputs expose regular files as symlinks to the sandbox input root, unlike a real extracted bundle on disk.
- Fix or disposition: Closed. The package still contains regular files and has no archive symlinks. Regression test: `TestBuildArchiveVerifiesDeterministically` and the actual Bazel deployment archive build in the Phase 21 verification record.

### D-21-07 — LLVM macOS toolchain injects Foundation into the deploy binary

- Severity: Minor
- Category: Compatibility
- Phase: 21
- Date: 2027-01-01
- Evidence: After Phase 13 moved macOS cross-builds to `@llvm//toolchain:linux_aarch64_to_macos_aarch64`, `bazel build //:strimserver_deployment_tar_macos_arm64` failed in the packager with `strimserver-deploy links unexpected dylib "/System/Library/Frameworks/Foundation.framework/Versions/C/Foundation"`. The LLVM macOS toolchain args append `-Wl,-framework,Foundation` to all link actions, while the deploy binary uses no Foundation symbols.
- Root cause: The registered LLVM macOS toolchain links Foundation by default, unlike the previous Zig toolchain; `strimserver-deploy` must link only `libSystem.B.dylib` per the macOS packaging gate.
- Fix or disposition: Closed. `tools/strimserver-deploy/BUILD.bazel` adds `-Clink-arg=-Wl,-dead_strip_dylibs` for `//tools/bazel:is_macos_target`, so the linker drops the unreferenced Foundation load command without changing the binary's behavior or the LLVM toolchain defaults. Linux deploy builds are unchanged.
- Regression test: `bazel build //:strimserver_deployment_tar_macos_arm64 //:strimserver_deployment_sha256_macos_arm64 --jobs=1 --host_platform=//tools/bazel:linux_arm64_glibc236 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` passed.

### Phase 21 verification record

- `bazel build //:strimserver_deployment_tar_macos_arm64 --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Build completed successfully`.
- `bazel build //:strimserver_deployment_sha256_macos_arm64 --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success; `strimserver-deployment-macos-arm64.tar.gz.sha256` matches `sha256sum` (`bc9ddb58c2f85c0243efb21bdbdcc78282f30aa4dc3969c1438b27a40900e1b7`).
- `bazel test //tools/strimserver-deploy/... --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 6 out of 6 tests: 6 tests pass.` (`pki_cli_test`, `publish_cli_test`, `install_test`, `restart_test`, `packager:packager_test`, `packager:archive_test`).
- `bazel build //tools/strimserver-deploy:strimserver-deploy //tools/strimserver-deploy/packager:packager --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> success; host binary `--help`, `install --help`, and non-macOS `install` rejection (`install is only supported on macOS`, exit 1) verified.
- `bazel-bin/tools/strimserver-deploy/packager/packager_/packager verify bazel-bin/strimserver-deployment-macos-arm64.tar.gz` -> exit 0.
- `tar -tvzf bazel-bin/strimserver-deployment-macos-arm64.tar.gz` -> 37 entries all under `strimserver-deploy-macos-arm64/`; deploy `0755`, OBS binary `0755`, directories `0755`, other files `0644`, owner `0/0`, mtime `2000-01-01`; required `strimserver-deploy`, `strimserver-output.plugin`, and `cc.cmposer.strimserver.sdPlugin` present; no old plugin ID, no `.crt`/`.key`/`.pem`/`streamer.json`/`.env` files.
- `file` on extracted `strimserver-deploy` -> `Mach-O 64-bit arm64 executable`; extracted `strimserver-output.plugin/Contents/MacOS/strimserver-output` -> `Mach-O 64-bit arm64 bundle`; packager archive verifier confirms ad-hoc CodeDirectory hashes and identifiers.
- `git diff --check` -> clean (no output).

## Phase 22 — Legacy cleanup, documentation, and final verification

### D-22-01 — `deploy.sh` no longer reads or prints the SRT passphrase and drops the deleted encoder command

- Severity: Minor
- Category: Behavior/Compatibility
- Phase: 22
- Date: 2027-01-01
- Evidence: `deploy/aws/deploy.sh` previously read `/mnt/nvme/srt-passphrase` into `SRT_READ_PASSPHRASE` and printed `configure-local-encoder.zsh --strimserver-host <host> --passphrase <value>` on stderr; the script deleted in Phase 22 (`tools/local-encoder/configure-local-encoder.zsh`). It now removes the passphrase read and prints only an stderr notice that the OBS plugin fetches SRT credentials over `POST /ingest/credentials` and that the passphrase stays on the host at `/mnt/nvme/srt-passphrase` (`0600`).
- Root cause: `tools/local-encoder` is retired by the OBS plugin flow; keeping the printed command pointed operators at a deleted script, and no client needs the operator to type the passphrase any more.
- Fix or disposition: Closed. The passphrase file generation, `0600`/`root:root` handling, systemd bind mount, and SSM TLS material are unchanged. Deploy stdout, stderr, and the deploy log still never contain the passphrase; `core/security_hygiene_test.go`, `deploy/aws/deploy_helpers_test.go`, and `deploy/aws/deploy_ddns_blocking_test.go` assert the removed references are absent and the passphrase value does not appear in stdout, stderr, or the deploy log.
- Regression test: `//core:security_hygiene_test`, `//deploy/aws:deploy_helpers_test`, `//deploy/aws:deploy_ddns_blocking_test`.

### D-22-02 — Legacy `tools/local-encoder` assets deleted and references updated

- Severity: Minor
- Category: Consistency
- Phase: 22
- Date: 2027-01-01
- Evidence: Deleted `tools/local-encoder/{local-encoder.zsh,local-encoder.env.example,configure-local-encoder.zsh,launch-streamdeck.zsh,obs-client-config.sh,set-srt-passphrase.zsh,com.chroniccmposer.strimserver.streamdeck.plist,README.md}` and removed the `tools/local-encoder/local-encoder.env` `.gitignore` entry. `git ls-files tools/local-encoder` returns no entries and the directory is absent.
- Root cause: The Phase 13–21 OBS plugin and installer replace the ffmpeg/Unix-socket encoder and its env file, wrapper, and LaunchAgent.
- Fix or disposition: Closed. Remaining repository mentions are intentional: legacy retirement/migration code and tests in `tools/strimserver-deploy` (`install.rs`, `cli.rs`, `tests/install_test.rs`), the forbidden-name denylist and its tests in `tools/strimserver-deploy/packager`, the forbidden-string assertions in the deploy/security tests, README/installer descriptions of what `install` retires, and historical notes in `tools/stream-mode` (its `ENCODER_SOCK` preflight check is report-only and now states the socket is absent because the encoder runs in the OBS plugin) plus historical plans/defect logs.
- Regression test: `git ls-files tools/local-encoder` (empty); `git grep -n 'tools/local-encoder' -- ':!docs/defects' ':!plans'` (no live path references).

### D-22-03 — Documentation updated for mTLS, OBS plugin, installer, PKI/SSM, probe port, latency floor, and telemetry

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 22
- Date: 2027-01-01
- Evidence: Root `README.md` now documents HTTPS/WebSocket with mTLS on every route, `POST /ingest/credentials` (schema, 400/403/422, latency formula, `SRT_LATENCY_FLOOR_MS`, `INGEST_CREDENTIAL_CLIENT_CNS`), the UDP echo probe on `9001`, telemetry trace/summary/`clock_anchor` fields and SEI `obs_*` attribution, operator/client PKI paths and commands, SSM SecureString publishing, the macOS deployment tar and `strimserver-deploy install` steps, the OBS plugin configuration defaults, and the current plugin IDs (`cc.cmposer.strimserver.output`, `strimserver_output`, `cc.cmposer.strimserver.sdPlugin`, `cc.cmposer.strimserver.egress`). The old local-encoder section and `http://...:4000` examples are gone.
- Root cause: Earlier phases changed the control transport, client flow, and packaging, but the top-level and component docs still described the pre-mTLS HTTP flow and local encoder.
- Fix or disposition: Closed. `deploy/aws/README.md` replaces the encoder command print with the credential notice, and its verification commands now use HTTPS with the client PKI plus `wss`; `deploy/aws/ddns-setup.md` points at `streamer.json` and `https://` access; `docs/architecture-concept-map.md` shows the mTLS control plane, OBS plugin/deploy tool, macos tar, TLS mount, and UDP probe while preserving the diagram widths; `tools/obs-plugin/README.md` describes the implemented plugin instead of the Phase 13 skeleton; `tools/strimserver-deploy/README.md` is added with CLI, PKI/SSM, install, build/test, and manual smoke-test checklist; `tools/stream-mode` docs/comments mark the local-encoder ffmpeg and socket as legacy.
- Regression test: `git grep -n 'http://' README.md deploy/aws/README.md deploy/aws/ddns-setup.md docs/architecture-concept-map.md tools/*/README.md` (no plaintext controller endpoints outside the explicit rejection note); `git diff --check`.

### D-22-04 — Manual macOS smoke test cannot run on the Linux build host

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 22
- Date: 2027-01-01
- Evidence: This host is Linux aarch64 with no macOS, no OBS, no Stream Deck app, and no `codesign`. The automated suite covers Linux server, deploy scripts, CLI, OpenCode, Stream Deck, OBS pure components, and macOS cross-build/signature/package checks, but not a live OBS-to-SRT-to-Twitch run or an installed Stream Deck restart.
- Root cause: The remaining Phase 13–22 flow is exercised only on the operator Mac.
- Fix or disposition: Open as the remaining verification item. The checklist is recorded in `tools/strimserver-deploy/README.md` (install from tar, OBS loads `strimserver-output.plugin` and starts `strimserver_output`, credential fetch over mTLS, SRT publish, Stream Deck restart with old processes killed and profile migrated, egress start/stop, telemetry fields and clock anchors). No automated or Linux result is claimed for that checklist.
- Regression test: Not run on this host; see the manual checklist above.

### D-22-05 — External `stackctl+` Zig musl static link hits the host fd limit during `//deploy/...` tests

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 22
- Date: 2027-01-01
- Evidence: `bazel test //core:all //deploy/... --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --keep_going` reports the `@@stackctl+//core/cli/dispatch:stackctl` CppLink failing with `ProcessFdQuotaExceeded`; this host has a hard `ulimit -n` of 1024 (D-18-02). All 15 Go tests still execute and pass.
- Root cause: Pre-existing Zig static-link fd quota on this host in the external `stackctl+` module; not changed in Phase 22.
- Fix or disposition: Accepted environmental limitation, unchanged from Phase 18. The affected external binary is not modified; deploy shell behavior is verified by the passing Go tests.
- Regression test: `//core:all` and `//deploy/...` tests (15 of 15 pass).

### D-22-06 — macOS deployment tar is built but not part of the release/publish target lists

- Severity: Minor
- Category: Consistency
- Phase: 22
- Date: 2027-01-01
- Evidence: `deploy/aws/.env.example` `RELEASE_TARGETS` and `scripts/release.sh`/`publish_all.sh` inputs cover the four server/CLI tars and Stream Deck plugin bundles; `//:strimserver_deployment_tar_macos_arm64` (+ sha256 target) is built separately and documented in `README.md` (*Packaging and publishing*, *macOS deployment tar and install*).
- Root cause: Phase 20–21 added the macOS deployment tar without expanding the release target list; Phase 22 is cleanup only and does not change release workflow behavior.
- Fix or disposition: Accepted as out of scope for Phase 22. The documented build command produces the tar and checksum locally; wiring it into `RELEASE_TARGETS` or the publish scripts remains a follow-up decision.
- Regression test: `//:strimserver_deployment_tar_macos_arm64` and `//:strimserver_deployment_sha256_macos_arm64` build and verify (Phase 22 verification record).

### D-22-07 — 13 `core/v2` test targets cannot relink locally: linker cannot find `-lstdc++`

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 22
- Date: 2027-01-01
- Evidence: `bazel test //core/v2:all --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --keep_going` executes 18 of 31 tests (all pass) and leaves 13 failed to build: `audio_flush_test`, `av_shim_test`, `filter_colorspace_test`, `flv_codecpar_test`, `nvenc_options_test`, `patpmt_test`, `wait_bounds_test`, `rtmp_chunk_test`, `srt_drain_test`, `srt_ingest_test`, `srt_lifecycle_test`, `v2_lib_test`, `strimserver_main_test` (plus the `//core/v2:strimserver` binary). Each failure is the same link step: `external/llvm++llvm_toolchain_minimal+llvm-toolchain-minimal-linux-arm64/bin/clang++` fails with `ld.lld: error: unable to find library -lstdc++`. The default invocation (NativeLink enabled) fails earlier with `No space left on device (os error 28)`, and the default local platform fails with `process_wrapper` needing `GLIBC_2.39` (D-13-04); `--config=arm64` (`linux_arm64_musl`) fails with `ProcessFdQuotaExceeded` because this shell's hard fd limit is 1024 (D-18-02).
- Root cause: The 13 targets need a fresh link because `--nocache_test_results` forces test rebuilding and the hermetic glibc236 minimal LLVM toolchain on this host has no `libstdc++` link input; targets whose test binaries were already cached still run and pass. Phase 22 changed no Rust or C/C++ sources, Bazel files, or toolchains.
- Fix or disposition: Accepted environmental limitation, not fixed in Phase 22. The 18 passing `core/v2` tests cover config, probe echo, HTTP, redaction, preflight, shutdown, termination, timer, startup, ffi ABI, gpu timing, protocol/consts/ABI probes, discontinuity, and dynamic-linkage checks. Server Rust behavior is unchanged from Phases 1–21; prior-phase verification records and the passing `//tools/obs-plugin:obs_components_test` (56 tests) cover the remaining components.
- Regression test: `//core/v2:config_test`, `//core/v2:probe_echo_test`, `//core/v2:http_test`, `//core/v2:redaction_test`, `//core/v2:preflight_test`, `//core/v2:shutdown_test`, `//core/v2:termination_test`, `//core/v2:timer_test`, `//core/v2:startup_test`, `//core/v2:ffi_abi_test`, `//core/v2:gpu_timing_test`, `//core/v2:discontinuity_test`, `//core/v2:abi_probe_test`, `//core/v2:consts_probe_test`, `//core/v2:protocol_probe_test`, `//core/v2:dynamic_linkage_amd64_test`, `//core/v2:dynamic_linkage_arm64_test`, `//core/v2:dynamic_linkage_negative_test`.

### D-22-08 — PR #67 review: README kept committed production controller URL and host defaults

- Severity: Minor
- Category: Risk/Privacy/Security
- Phase: 22
- Date: 2027-01-02
- Evidence: PR #67 review comment on `README.md:1376`: do not commit the production identifier/default. `README.md` documented the shared controller URL as `https://strim.cmposer.cc:4000` with a production default, and the OBS plugin defaults table listed `strim.cmposer.cc` as the default `server.host`, after Phases 17-19 removed the committed defaults from the Stream Deck plugin, CLI, and OpenCode plugin.
- Root cause: The Phase 22 documentation was written before the Phase 17-19 Option 1 fixes removed the committed controller host/URL defaults, so the shared paragraph and OBS table still repeated pre-fix defaults.
- Fix or disposition: Closed. The shared client paragraph now states the controller URL is `https://<server.host>:<controller_port>`, `server.host` is required in `streamer.json` with no default, the CLI requires `strimserverBaseUrl`, the OpenCode plugin requires `controllerUrl`, and there is no default controller URL. The OBS plugin defaults table lists `server.host` as required (no default). The Stream Deck paragraph and CLI section already use the required wording merged from Phases 17-18, and `tools/opencode-plugin/README.md` merged from Phase 19 carries the required `controllerUrl` wording with no default.
- Regression test: `git grep -n 'strim.cmposer.cc' README.md tools/opencode-plugin/README.md` -> only operator `pki init --hostname strim.cmposer.cc` examples and the operator PKI hostname default text remain; no controller URL or host default; `git diff --check` clean.

### D-22-09 — Phase 22 install docs did not describe the required installer `--host HOST` option

- Severity: Minor
- Category: Consistency
- Phase: 22
- Date: 2027-01-02
- Evidence: After the PR #59 and PR #65 review fixes made `server.host` required in OBS config and in the installer, the Phase 22 install examples still ran `strimserver-deploy install --pki-dir ./client-pki` without a host source, the deploy command list omitted `--host HOST`, and the installer bullet only described legacy `STRIMSERVER_HOST` migration. This complements D-22-08 and D-20-07.
- Root cause: The Phase 22 docs were written before the explicit-host installer change merged from PR #65, so fresh-install examples would fail with `server.host is required`.
- Fix or disposition: Closed. `README.md` and `tools/strimserver-deploy/README.md` now document `install [--pki-dir DIR] [--host HOST]`, show `--host controller.example.test` in fresh-install examples, and explain that an existing non-empty `server.host` is preserved, otherwise `--host HOST` or first-install legacy `STRIMSERVER_HOST` supplies it, and install fails before writing when none is available. The manual smoke-test command includes `--host <controller-host>`.
- Regression test: `git grep -n 'strimserver-deploy install\|install \[' README.md tools/strimserver-deploy/README.md` shows the `--host HOST` command and examples; `git diff --check` clean. Installer code verification is the Phase 21/20 `bazel test //tools/strimserver-deploy/...` run with `Executed 6 out of 6 tests: 6 tests pass.`

### Phase 22 verification record

- `bazel test //core:all //deploy/... --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors --keep_going` -> `Executed 15 out of 15 tests: 15 tests pass.` The only build error is `@@stackctl+//core/cli/dispatch:stackctl` CppLink `ProcessFdQuotaExceeded` (D-22-05).
- `bazel test //core/v2:all --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --keep_going` -> `Executed 18 out of 31 tests: 18 tests pass and 13 fail to build` (`unable to find library -lstdc++`, D-22-07).
- `bazel test //core/cli:cli_test //core/cli:config_test //core/cli:curl_test //core/cli:pki_test //core/cli:strimserver_test //core/cli:tools_registry_test //core/cli:tools_strimserver_test //core/cli:session_integration_test //core/cli:theme_test //core/cli:render_test //core/cli:signal_test //core/cli:build_info_test //core/cli:llm_request_test //core/cli:llm_stream_test //core/cli:llm_preflight_test //core/cli:stats_test --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 16 out of 16 tests: 16 tests pass.`
- `bazel test //tools/strimserver-deploy/... //tools/obs-plugin:obs_components_test //tools/streamdeck-plugin:all //tools/check-deps:all --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true --nocache_test_results --test_output=errors` -> `Executed 14 out of 14 tests: 14 tests pass.` (deploy, OBS pure components, Stream Deck, check-deps).
- `cd tools/opencode-plugin && /bin/bun test test/*.test.ts` -> `157 pass, 0 fail, Ran 157 tests across 4 files.`
- `bazel build //:strimserver_deployment_tar_macos_arm64 //:strimserver_deployment_sha256_macos_arm64 --host_platform=//tools/bazel:linux_arm64_glibc236 --jobs=1 --remote_executor= --remote_cache= --workspace_status_command=/bin/true` -> `Build completed successfully`.
- `bazel-bin/tools/strimserver-deploy/packager/packager_/packager verify bazel-bin/strimserver-deployment-macos-arm64.tar.gz` -> exit 0. `sha256sum` of the tar matches `strimserver-deployment-macos-arm64.tar.gz.sha256` (`bc9ddb58c2f85c0243efb21bdbdcc78282f30aa4dc3969c1438b27a40900e1b7`).
- `tar -tvzf bazel-bin/strimserver-deployment-macos-arm64.tar.gz` -> 37 entries under `strimserver-deploy-macos-arm64/`; `strimserver-deploy` and the OBS binary are `0755`, directories `0755`, other files `0644`, owner `0/0`, mtime `2000-01-01`; `cc.cmposer.strimserver.sdPlugin`, `strimserver-output.plugin`, and `strimserver-deploy` are beside each other; no `.crt`/`.key`/`.pem`/`streamer.json`/`.env` files.
- Extracted `file` check: `strimserver-deploy` is `Mach-O 64-bit arm64 executable`; `strimserver-output.plugin/Contents/MacOS/strimserver-output` is `Mach-O 64-bit arm64 bundle`. The host cannot execute Mach-O binaries (`Exec format error`), so `--help` was not run on the extracted deploy binary.
- `git ls-files tools/local-encoder` -> empty; `test ! -e tools/local-encoder` -> absent; `git grep -n 'local-encoder\|chroniccmposer.strimserver' -- ':!docs/defects' ':!plans'` -> only intentional legacy retirement/migration/denylist/assertions and historical `stream-mode` notes remain.
- `git diff --check` -> clean (no output).
- Manual macOS smoke test: not run on this Linux host; recorded as D-22-04 with the checklist in `tools/strimserver-deploy/README.md`.
