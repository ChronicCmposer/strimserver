# Defect Log — Hermetic deploy shell tests and Rust GPU acceptance migration

Format: `D-<phase>-NN` entries with severity (Critical/Major/Minor/Nitpick), category, phase, date, file/line evidence, root cause, fix or disposition, and regression test reference. Critical and Major defects must be closed before the next phase begins.

The implementing phase owns implementation verification, review, defect classification, and defect logging for its own scope. Update this file and `docs/defects/2026-12-27-hermetic-deploy-tests.md` together.

Categories: **Factual**, **Missing/Underspecified**, **Failure-mode/Edge**, **Risk/Privacy/Security**, **Process/Usability**, **Consistency**.

## Phase 1 — Pinned test-only static userland bundle

### D-01-01 — BusyBox static applets do not cover all GNU option forms used by current shell code

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 1
- Date: 2026-12-27
- Evidence: `third_party/shell-userland/README.md:93-110`; probe runs against the staged Bundle 1.38.0 BusyBox rejected `tee --output-error=warn`, `sha256sum --check`, `env --default-signal=HUP`, and `realpath -m`/`-e`; `date +%N` emitted literal `%N`; `xz` is decompress-only and `tar -cJf` failed during smoke-test development. System/fake-layer commands such as `setpriv`, `swapon`, `lsblk`, `flock`, `pgrep`, `fuser`, `cpio`, and `curl` are intentionally not bundled.
- Root cause: The minimal Debian static BusyBox build has limited applet options and omits system-boundary commands; the current deploy scripts and legacy shell test harness use GNU/Long-option forms and fake binaries for those commands.
- Fix or disposition: Accepted and documented as deliberate gaps for later phases; the smoke test uses supported operations and a pinned prebuilt `.xz` fixture. Phases 2+ must refactor the shell call sites or route the command through `//tools/deploytest` Go fake commands without changing deployed behavior.
- Regression test: `bazel test //third_party/shell-userland:shell_userland_smoke_test` passes and asserts the supported base set and host-PATH exclusion.

### D-01-02 — `check-deps` vendored-pin inventory/fixtures do not list the new pin

- Severity: Minor
- Category: Consistency
- Phase: 1
- Date: 2026-12-27
- Evidence: `third_party/shell-userland/pin.json:1` adds a new `third_party/<dep>/pin.json`; `tools/check-deps/BUILD.bazel:138-154` `vendored_pins` data and `tools/check-deps/extractorimpl/vendored_test.go:254-...` `want` map omit `shell-userland`; `deps-ignore.json` has no `tool-binary/shell-userland` entry or resolver.
- Root cause: The new pin is outside the phase's edit allowlist (`tools/check-deps` and `deps-ignore.json` were not changed). The Bazel `extractorimpl_test` passes because its runfiles data list does not carry the new pin, but a full workspace `check-deps` scan will discover the extra vendored pin and need a resolver/ignore or fixture update.
- Fix or disposition: Deferred to the dependency-check refresh outside Phase 1; no production/release dependency is introduced and no Phase 1 gate is affected.
- Regression test: `bazel test //tools/check-deps:extractorimpl_test //tools/check-deps:expected_pins_values_test //tools/deps-pins:all --strategy=TestRunner=local --test_env=BUILD_WORKSPACE_DIRECTORY=$PWD --test_output=errors` — 3 tests pass.

### D-01-03 — README initially overstated the `sha256sum` limitation

- Severity: Nitpick
- Category: Factual
- Phase: 1
- Date: 2026-12-27
- Evidence: `third_party/shell-userland/README.md:98-99` now says the bundled `sha256sum` verifies checksum files via `-c`/`-s`, not GNU `--check`; initial wording said it had no checksum-file verification capability.
- Root cause: The gap wording was written before probing BusyBox short-option support; the probe showed `-c`/`-s` are present in the applet help.
- Fix or disposition: Fixed in README during review.
- Regression test: Documentation-only; no code change.

## Phase 2 — `//tools/deploytest` foundation and hermeticity guard (2026-12-27)

### D-02-01 — Static audit scanner produced false host-tool findings on valid shell constructs

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 2
- Date: 2026-12-27
- Evidence: Initial audit run over the deploy scripts reported redirection targets (`>&2`, `2>/dev/null`), arithmetic operands/loop counters (`(( ... ))`, `for (( ... ))`), line-continuation fragments, and multiline single-quoted awk programs as host-tool assumptions; fixes are in `tools/deploytest/audit.go:411` (`scanLineCommands` redirection/arithmetic handling), `tools/deploytest/audit.go:562` (`scanInput` continuation and stateful quoting), and `tools/deploytest/audit.go:133-152` (stateful quoted-region blanking).
- Root cause: The first scanner treated shell operators and quoted multiline text without tracking redirections, arithmetic commands, continuations, or quote state across lines; `audit_test.go` and `deploy_audit_test.go` now cover these cases.
- Fix or disposition: Fixed before completion; audit now reports only the 15 allowlisted legacy violations across the 9 audited scripts and flags stale allowlist entries.
- Regression test: `bazel test //tools/deploytest:deploytest_test //tools/deploytest:deploy_audit_test --test_output=errors` passes.

### D-02-02 — `Session.Run` reported a missing script before rejecting reserved environment keys

- Severity: Minor
- Category: Consistency
- Phase: 2
- Date: 2026-12-27
- Evidence: `TestNewSessionRejectsReservedEnvironment` called `Run` with `Env["HOME"]` and a missing script; it received `stat script ... no such file or directory` instead of the reserved-key error. `tools/deploytest/runner.go:80` now validates `options.Env` before script path resolution/stat.
- Root cause: Input validation order put filesystem checks ahead of environment validation, making the rejection reason depend on the script path.
- Fix or disposition: Fixed; `Run` validates environment first, then resolves/stats the script and run directory. `TestNewSessionRejectsReservedEnvironment` passes.
- Regression test: `bazel test //tools/deploytest:deploytest_test --test_output=errors` passes.

### D-02-03 — Fake binary runfile lookup missed Bazel's package/target output layout

- Severity: Minor
- Category: Factual
- Phase: 2
- Date: 2026-12-27
- Evidence: Rules_go/Bazel stages the target as `tools/deploytest/fakecmd/fakecmd_/fakecmd` (observed in the test runfiles manifest), while the initial `fakeBinaryRunfile` path expected `tools/deploytest/fakecmd/fakecmd`. `tools/deploytest/runfiles.go:12` now searches both layouts and `DiscoverLayout` validates the selected file through `Layout.Validate`.
- Root cause: The hardcoded runfile path ignored Bazel's `_` output subdirectory when target name equals package directory name.
- Fix or disposition: Fixed; `TestNewSessionLayoutAndEnvironment` and all session/fake tests pass with the staged binary. The candidate list keeps direct layout compatibility.
- Regression test: `bazel test //tools/deploytest:deploytest_test --test_output=errors` passes.

### D-02-04 — Temporary registry pruning turned future fake commands into audit findings

- Severity: Nitpick
- Category: Maintainability
- Phase: 2
- Date: 2026-12-27
- Evidence: During review, pruning `fakeCommandSet` to only Phase 3 commands made the static audit report `aws`, `curl`, `rpm`, `nvidia-smi`, `openssl`, etc. across deploy scripts as host-tool assumptions; `tools/deploytest/audit.go:81` builds allowed words from `FakeCommandNames()`. Restoring the deploy command surface (`tools/deploytest/fakecmd.go:16`) kept the allowlist limited to the 15 legacy absolute-path/host-tool entries in `tools/deploytest/deploy_audit_test.go:21`.
- Root cause: The audit's notion of reviewed fake commands depends on the shared registry; removing names that current scripts legitimately route through the fake layer created false legacy allowlist churn.
- Fix or disposition: Fixed by keeping the registry aligned with the fake-command surface the deploy scripts use; later phases extend handlers/state rather than re-adding redundant names.
- Regression test: `bazel test //tools/deploytest:deploy_audit_test --test_output=errors` passes with no unallowlisted findings.

## Phase 3 — Helper-level tests (2026-12-27)

### D-03-01 — Pinned BusyBox `realpath` rejects the GNU options used by `deploy_prepare_logs_directory`

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 3
- Date: 2026-12-27
- Evidence: `deploy/aws/lib/deploy.sh:216,220` calls `realpath -m --`; the staged `third_party/shell-userland/bin/realpath` (BusyBox 1.38.0 applet) failed with `realpath: -m: No such file or directory` / `realpath: --: No such file or directory`, breaking `TestDeployPrepareLogsDirectoryCreatesPrivateLogs`, `TestDeployPrepareLogsDirectoryNormalizesLateLogAndPreservesContent`, `TestDeployPrepareLogsDirectoryExcludesDeployArtifacts`, and `TestDeployPrepareLogsDirectoryModes`.
- Root cause: Reaffirms `D-01-01`: the bundled BusyBox `realpath` only supports `realpath FILE...`, while the deploy helper uses GNU `-m` and `--` spelling. The script could not be run hermetically without a GNU-compatible `realpath`.
- Fix or disposition: Added a GNU-compatible `realpath` handler to the shared fake binary (`tools/deploytest/fakecmd.go:53,154,732-835`, supports `-m`, `-e`, `-q`, `--`, symlink resolution, and missing path components) with unit coverage in `tools/deploytest/fakecmd_test.go:216`; production shell remains unchanged.
- Regression test: `bazel test //tools/deploytest:all //deploy/aws:deploy_helpers_test //core:security_hygiene_test --test_output=errors` passes (4 tests).

## Phase 4 — Blocked deploy budget test (2026-12-27)

### D-04-01 — Sysroot remapping initially rewrote session-root paths under `/var`

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 4
- Date: 2026-12-27
- Evidence: `TestFakeSudoStripsInstallOwnershipAndChownIsNoop` failed after enabling sysroot remapping: its destination under the Bazel temporary root (`/var/lib/nativelink/.../tmp/...`) was rewritten to `<sysroot>/var/lib/...`, so the pinned `install` could not find the source/destination parent. `tools/deploytest/fakecmd.go` `remapRuntimeHostPath` now leaves paths already inside the session root untouched.
- Root cause: Prefix-based remapping treated every absolute path under a host prefix (`/var`, `/etc`, etc.) as a host system path, including test temp paths that happen to live under those prefixes.
- Fix or disposition: Fixed; session-root paths are excluded before prefix remapping, while host deployment paths still map into `Scenario.Sysroot`.
- Regression test: `bazel test //tools/deploytest:deploytest_test //deploy/aws:deploy_budget_test --test_output=errors` passes.

### D-04-02 — Sudo sysroot remapping missed paths embedded in `--flag=/abs` arguments

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 4
- Date: 2026-12-27
- Evidence: Deploy calls such as `nvidia-ctk ... --output=/var/run/cdi/nvidia.json` carry an absolute path embedded after `=`, not as a standalone argv element. The first remap passed the flag through unchanged.
- Root cause: `remapHostPaths` only remapped whole arguments with `filepath.IsAbs`; embedded path values were left to per-handler special cases.
- Fix or disposition: Fixed in `tools/deploytest/fakecmd.go` `remapHostArg` (remaps `--flag=/abs` values through the same sysroot logic) and covered by `TestFakeSudoRemapsHostPathsIntoScenarioSysroot` and the budget test's CDI copy path.
- Regression test: `bazel test //tools/deploytest:deploytest_test //deploy/aws:deploy_budget_test --test_output=errors` passes.

### D-04-03 — Old shell parallel-import case did not actually start two imports

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 4
- Date: 2026-12-27
- Evidence: `deploy/aws/deploy_budget_test.sh` set `FAKE_CTR_DELAY=0.5` but left `ENABLE_DDNS=false`, so the import loop launched only `strimserver`, recorded one timestamp, computed `spread`, and only asserted the known single line count; it could not detect a foreground/sequential regression.
- Root cause: The case never enabled the DDNS image needed to exercise two background import jobs and had no barrier or ordering assertion.
- Fix or disposition: Fixed in the Go budget test `TestDeployBudgetImportsRunInBackgroundAndJoinAtBarrier`, which enables DDNS, configures `Ctr.ImportBarrier=2`, and asserts both `ctr ... i import` calls complete before the service unit install while recording both started imports in fake state.
- Regression test: `bazel test //deploy/aws:deploy_budget_test --nocache_test_results --test_output=all --test_arg=-test.v` passes.
## Phase 5 — Blocked floor check test (2026-12-27)

### D-05-01 — Below-floor assertion expected wording absent from deploy.sh remediation output

- Severity: Minor
- Category: Factual
- Phase: 5
- Date: 2026-12-27
- Evidence: First run of `//deploy/aws:deploy_floor_check_test` failed at `deploy/aws/deploy_floor_check_test.go:249` on `below-floor output missing "on-disk nvidia-uvm=610.0.0"`. Deploy output prints `loaded=610.0.0 on-disk nvidia=610.0.0 nvidia-uvm=610.0.0 ...`, while the refusal capture line prints `on-disk-nvidia-uvm=610.0.0`.
- Root cause: The test asserted a hyphenation/label spelling that the remediation line does not use.
- Fix or disposition: Fixed to assert `nvidia-uvm=` plus the existing loaded/on-disk nvidia fields; reran the target successfully.
- Regression test: `bazel test //deploy/aws:deploy_floor_check_test --nocache_test_results --test_output=all --test_arg=-test.v` passes (4 tests).

### D-05-02 — Below-floor CDI-absence assertion matched the host-tool preflight probe

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 5
- Date: 2026-12-27
- Evidence: After fixing D-05-01, the below-floor test failed asserting `below-floor deploy generated CDI` on `sudo -n sh -c command -v "$1" _ nvidia-ctk` (`deploy/aws/deploy_floor_check_test.go:260` had matched sudo args ending in `nvidia-ctk`).
- Root cause: The negative check treated the preflight tool lookup as an nvidia-ctk invocation instead of checking actual fake-command records.
- Fix or disposition: Fixed to fail only on recorded `nvidia-ctk` command invocations, while retaining the absent `/var/run/cdi/nvidia.json` assertion; reran the target successfully.
- Regression test: `bazel test //deploy/aws:deploy_floor_check_test --nocache_test_results --test_output=all --test_arg=-test.v` passes (4 tests).

### D-05-03 — BUILD comment still described migrated Go targets as using testutil_fake_gpu.sh

- Severity: Nitpick
- Category: Consistency
- Phase: 5
- Date: 2026-12-27
- Evidence: `deploy/aws/BUILD.bazel:147-158` described `deploy_floor_check_test` and `deploy_budget_test` as running against `testutil_fake_gpu.sh`'s deploy sandbox after both migrated to `//tools/deploytest`, and floor coverage mentioned only amd64.
- Root cause: The target comment was not updated when Phases 4-5 moved the targets to the Go hermetic harness.
- Fix or disposition: Updated the comment to distinguish the Go `//tools/deploytest` targets from the remaining shell DDNS target and to mention arm64/drop-in coverage.
- Regression test: Documentation-only; target wiring validated by the passing test commands above.

## Phase 6 — Blocked DDNS blocking test (2026-12-27)

### D-06-01 — Encoder passphrase regex required a multiline anchor

- Severity: Minor
- Category: Factual
- Phase: 6
- Date: 2026-12-27
- Evidence: First `//deploy/aws:deploy_ddns_blocking_test` run failed at `deploy_ddns_blocking_test.go:393` and `:769` with `stderr missing DDNS encoder command`; stderr visibly contained the encoder line followed by a blank line. The regex used `^...$` without `(?m)`, so the trailing newline prevented a match.
- Root cause: Go's default `$` matches end of text, not the end of each line; the test printed the encoder line with a trailing blank line.
- Fix or disposition: Fixed `encoderPattern` and `encoderIPPattern` to use the `(?m)` multiline flag; reran the target successfully.
- Regression test: `bazel test //deploy/aws:deploy_ddns_blocking_test --nocache_test_results --test_output=all --test_arg=-test.v` passes (24 tests).

### D-06-02 — Happy-path journal-follower assertion raced the success cleanup

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 6
- Date: 2026-12-27
- Evidence: After the encoder fix, `TestDDNSBlockingEnabledHappyPath` failed at `deploy_ddns_blocking_test.go:546` (`follower calls = 0, want 1`). The deploy launches `timeout ... sudo journalctl --after-cursor ... -f -u strim-ddns-verify.service &`, then kills the follower immediately after the fast fake verify start succeeds; on the hermetic fast path the background follower had not recorded its call before the kill.
- Root cause: Asserting a background process's call record on the uninstrumented happy path depended on scheduler timing once fake systemctl stopped sleeping.
- Fix or disposition: Moved the follower call assertion into deterministic `TestDDNSJournalFollowerIsCursorScoped`, which blocks the verify unit start, waits for the follower call record, then releases the block; removed the raced assertion from the happy path while keeping the cursor-capture assertion there.
- Regression test: `bazel test //deploy/aws:deploy_ddns_blocking_test --nocache_test_results --test_output=errors` passes, including `TestDDNSJournalFollowerIsCursorScoped`.

### D-06-03 — BUILD comment still described the DDNS target as shell/testutil_fake_gpu.sh

- Severity: Nitpick
- Category: Consistency
- Phase: 6
- Date: 2026-12-27
- Evidence: `deploy/aws/BUILD.bazel:147-158` still said `the DDNS target still uses testutil_fake_gpu.sh's deploy sandbox` after the target migrated to `//tools/deploytest` in this phase.
- Root cause: The shared fast-path target comment was not updated when the DDNS target changed harness.
- Fix or disposition: Updated the comment to say all three fast-path targets execute through `//tools/deploytest`; no behavior change.
- Regression test: Documentation-only; target wiring validated by the passing test commands in the plan completion record.

## Phase 7 — Blocked NVIDIA driver setup test (2026-12-27)

### D-07-01 — Persistenced active/start-failure scenario knobs were not mapped into default unit state

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 7
- Date: 2026-12-27
- Evidence: The setup-driver fixture created `nvidia-persistenced.service` as active by default, but `PersistencedActive=false` and `PersistencedStartExitCode` from `DriverScenario` were not copied onto the unit. The inactive-persistenced and start-failure subtests would have exercised the default active/healthy unit instead of the requested states.
- Root cause: The scenario-to-systemctl mapping only handled creation/removal of the unit and skipped field propagation to the existing default unit.
- Fix or disposition: Propagated both fields into the persistenced `SystemctlUnit` (and applied them in the existing-unit branch); added/kept deterministic subtests.
- Regression test: `bazel test //deploy/aws:setup_driver_test --test_output=errors` passes, including `TestDriverPersistencedStartRestoration` active/inactive/failure subtests.

### D-07-02 — Fake dnf omitted captured stderr on download-only failure

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 7
- Date: 2026-12-27
- Evidence: `handleDNF` returned `DNFDownloadOnlyExitCode` before printing `DNFStageStderr`, so the lock-metadata scenario produced no captured `failed to synchronize cache` diagnostic for the deploy script or test to assert.
- Root cause: The fake emitted `DNFStageStderr` only on the successful staging path.
- Fix or disposition: Emit `DNFStageStderr` before returning the nonzero download-only exit code; kept existing success-path emission.
- Regression test: `bazel test //deploy/aws:setup_driver_test --test_output=errors` passes, including `TestDriverDNFLockMetadataDiagnostic`.

### D-07-03 — SELinux policy spoof validator fixture omitted the noarch header override

- Severity: Minor
- Category: Factual
- Phase: 7
- Date: 2026-12-27
- Evidence: First `TestDriverStagedRPMQueryShapeAndStrictness/selinux_only_name_spoof_accepted_only_for_policy_payload` run failed because the fake policy RPM had an x86_64 filename and no arch override; the validator correctly rejected it as exempt-by-name but not noarch. The legacy fixture supplied a noarch header with that filename.
- Root cause: The new Go header override only set name/version and omitted arch.
- Fix or disposition: Added the `Arch: noarch` override to both policy-spoof subtests; reran successfully.
- Regression test: `bazel test //deploy/aws:setup_driver_test --test_output=errors` passes, including both SELinux query-shape subtests.

### D-07-04 — Stale references to the deleted setup-driver shell test remained

- Severity: Nitpick
- Category: Consistency
- Phase: 7
- Date: 2026-12-27
- Evidence: After deleting `deploy/aws/setup_driver_test.sh`, the `deploy/aws/lib/nvidia.sh` header comment and `deploy/aws/BUILD.bazel` driver-floor comment still pointed at the shell test, and `third_party/shell-userland/README.md` documented `setpriv` usage in that deleted test.
- Root cause: Deleting the shell test did not update adjacent comments/documentation.
- Fix or disposition: Pointed the nvidia header at `deploy/aws/setup_driver_test.go`, updated the BUILD comment to distinguish the Go setup-driver test from the remaining shell NVIDIA tests, and removed the stale `setpriv` usage bullet.
- Regression test: Documentation/comment-only; target wiring and suites validated by the passing verification commands in the completion record.

## Phase 8 — Blocked Rust v2 fake-host test (2026-12-27)

### D-08-01 — Single-image assertions needed total-import and ctr-namespace tightening

- Severity: Minor
- Category: Missing/Underspecified
- Phase: 8
- Date: 2026-12-27
- Evidence: The first Go replacement counted only `ctr ... i import strimserver-container.tar` and checked a narrow legacy substring set; it would not have failed if deploy started importing an additional controller/ffmpeg/mediamtx archive. Its short-tag matcher also accepted any `ctr ... images tag` namespace. Current assertions at `deploy/aws/lib/deploy_rust_fake_host_test.go:214` require `-n strimserver` for tag calls, and `:269-278` count all `ctr ... i import` calls, require exactly the single `strimserver-container.tar` import, and reject legacy image-variant arguments.
- Root cause: The first pass translated the old shell checks individually instead of asserting the single-image contract over the complete call set.
- Fix or disposition: Fixed before completion; the replacement now rejects any extra image import, any legacy variant argument, and any non-`strimserver` namespace tag.
- Regression test: `bazel test //deploy/aws/lib:deploy_rust_fake_host_test --nocache_test_results --test_output=errors` passes.

### D-08-02 — Arm64 CDI assertion records sudo-remapped output path while copy records host paths

- Severity: Nitpick
- Category: Consistency
- Phase: 8
- Date: 2026-12-27
- Evidence: The old shell test matched `nvidia-ctk cdi generate --format=json --output=/var/run/cdi/nvidia.json` in its call log. In the Go harness, fake `sudo` remaps embedded `--flag=/abs` values into the scenario sysroot (D-04-02), so the `nvidia-ctk` call record has `--output=<sysroot>/var/run/cdi/nvidia.json` while the recorded `sudo cp` call keeps host `/var/run/cdi/nvidia.json` and `/etc/cdi/nvidia.json` arguments. `deploy/aws/lib/deploy_rust_fake_host_test.go:340-360` asserts those boundary records and verifies both files exist under the sysroot.
- Root cause: The fake sudo remapping boundary changes where absolute paths appear in call records for executing commands; the production script is unchanged.
- Fix or disposition: Accepted as the correct hermetic boundary assertion and documented here; no production or fake behavior change.
- Regression test: `bazel test //deploy/aws/lib:deploy_rust_fake_host_test --test_filter=TestV2DeployArm64GeneratesAndInstallsCDI --test_output=errors` passes.


## Phase 9 — Remaining NVIDIA/GPU tests (2026-12-27)

### D-09-01 — Arm64 runtime check used an unauditable absolute host path

- Severity: Minor
- Category: Hermeticity/Testability
- Phase: 9
- Date: 2026-12-27
- Evidence: `deploy/aws/setup-gpu.sh` checked `-x /usr/bin/nvidia-container-runtime`, so the replacement arm64 test could not exercise either the present or missing runtime branch under hermetic execution; the path also required a `RuleAbsoluteHostExecutable` audit allowlist entry in `tools/deploytest/deploy_audit_test.go`.
- Root cause: The check had no override, unlike the existing driver path roots, and tested a host absolute path directly.
- Fix or disposition: Added a default-preserving `NVIDIA_CONTAINER_RUNTIME` hook (`deploy/aws/setup-gpu.sh:90`, used at lines 198-199) and removed the setup-gpu audit allowlist entry; deployed behavior is unchanged when the override is unset. `TestSetupGPUArm64RuntimeRequirement` now covers both the missing-runtime refusal and the present-runtime JSON CDI path.
- Regression test: `bazel test //deploy/aws:setup_gpu_test //tools/deploytest:deploy_audit_test --nocache_test_results --test_output=errors` passes.

### D-09-02 — Legacy arm64 shell expectation contradicted the current CDI contract

- Severity: Minor
- Category: Factual
- Phase: 9
- Date: 2026-12-27
- Evidence: The deleted `setup_gpu_test.sh` arm64 case asserted "no CDI spec generated" when the runtime was present, but the current `setup-gpu.sh` generates the same JSON CDI spec on amd64 and arm64 and requires it for the v2 unit's `ctr run --device nvidia.com/gpu=0`.
- Root cause: The shell test was written for the earlier arm64 Option C-only wiring and was never updated when v2 CDI generation became common to both architectures.
- Fix or disposition: Replaced the stale assertion with the current contract: arm64 refuses before CDI when the runtime is absent, and generates/installs the JSON spec when it is present; amd64 and arm64 both reject YAML CDI artifacts.
- Regression test: `bazel test //deploy/aws:setup_gpu_test --nocache_test_results --test_output=errors` passes, including `TestSetupGPUArm64RuntimeRequirement`.

## Phase 10 — Remaining Fish and stackctl render tests (2026-12-27)

### D-10-01 — Root-only unreadable-env case skipped in the hermetic replacement

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 10
- Date: 2026-12-27
- Evidence: Initial `deploy/aws/stackctl_render_env_test.go` ported the old chmod-000 unreadable-file case; under the hermetic root runner `os.Open` succeeded and the test called `t.Skip`, leaving the `grep` exit >=2 diagnostic branch untested.
- Root cause: The shell test relied on host privilege to make a file unreadable and skipped honestly when running as root; the replacement inherited that environment dependency.
- Fix or disposition: Replaced the skip with a deterministic wrapper `grep` function (`failGrepUnreadable`) that returns 2 for the packaged env, and asserted the `could not read packaged ... grep exit` diagnostic plus the absence of the missing-key-line mislabel and rendered target.
- Regression test: `bazel test //deploy/aws:stackctl_render_env_test --nocache_test_results --test_output=all --test_arg=-test.v` passes with no skips.

### D-10-02 — Structural source-order awk pins replaced by behavioral ordering assertions

- Severity: Nitpick
- Category: Consistency
- Phase: 10
- Date: 2026-12-27
- Evidence: The deleted shell test parsed `deploy/aws/stackctl-setup.sh` with awk to require `mktemp < chmod 600 "$tmp_env" < mv` and `mktemp < chown "$tmp_env" < mv`; asserting source line order is shell implementation mechanics rather than the deploy contract.
- Root cause: The old shell test pinned internal statement positions after earlier defects, which the migration brief says to rewrite around observable deployment behavior.
- Fix or disposition: Replaced the source pins with failure-injection assertions: chmod and chown failures leave no rendered target and no leftover temp, their diagnostics name the staged `.strimserver.env.*` path (catching pre-`mktemp` placement), and success asserts mode `0600` plus chown records for the config dir and staged temp.
- Regression test: `bazel test //deploy/aws:stackctl_render_env_test --nocache_test_results --test_output=errors` passes, including `TestRenderEnvChmodFailureLeavesNoTargetOrTemp` and `TestRenderEnvChownFailureLeavesNoTargetOrTemp`.

### D-10-03 — Ownership assertion adapted to the fake-chown boundary

- Severity: Nitpick
- Category: Consistency
- Phase: 10
- Date: 2026-12-27
- Evidence: The old shell test chowned the rendered file to a different existing account and compared `stat %U`, skipping when it could not. In the hermetic harness running as root, `chown` is a recorded no-op fake command, so host file ownership cannot reflect the requested user.
- Root cause: Hermetic execution replaces privileged ownership changes with fake command records; the production script is unchanged.
- Fix or disposition: The Go test asserts recorded `chown root:root <config-dir>` and `chown root:root <staged-temp>` calls when the service user exists, and asserts no chown calls when `STRIMSERVER_SERVICE_USER` names a missing account. Accepted as the correct hermetic boundary assertion.
- Regression test: `bazel test //deploy/aws:stackctl_render_env_test --nocache_test_results --test_output=all --test_arg=-test.v` passes with no skips.

## Phase 11 — Remove shell deploy test infrastructure and final audit (2026-12-27)

### D-11-01 — Initial doc wording overclaimed all deploy tests use `//tools/deploytest`

- Severity: Nitpick
- Category: Consistency
- Phase: 11
- Date: 2026-12-27
- Evidence: The first `deploy/aws/README.md` "Hermetic deploy tests" paragraph said "All automated deploy tests are Go tests run through `//tools/deploytest`" and the `README.md` paragraph said "Deploy tests are hermetic Go tests"; `//deploy/aws:stackctl_wrapper_test` is a Go test that does not use `//tools/deploytest`, and `//deploy/aws:gpu_acceptance_test` is a manual shell acceptance target pending Phase 12.
- Root cause: The new documentation described the migrated shell deploy suites with broader wording than the target set supports.
- Fix or disposition: Reworded both paragraphs to "shell deploy tests" / "automated shell deploy tests" and kept the manual GPU acceptance caveat explicit.
- Regression test: Documentation-only; `bazel test //tools/deploytest:all //deploy/aws:all //deploy/aws/lib:all //core:security_hygiene_test --nocache_test_results --test_output=errors` passes (14/14).

### D-11-02 — Audit allowlist rationale misstated how `deploy.sh` uses standard tool directories

- Severity: Nitpick
- Category: Factual
- Phase: 11
- Date: 2026-12-27
- Evidence: `tools/deploytest/README.md` initially said `deploy/aws/deploy.sh` "sets an explicit root `PATH`", but `deploy/aws/deploy.sh:124` probes the fixed directory list `/usr/sbin /sbin /usr/bin /bin /usr/local/sbin /usr/local/bin` for required tools when sudo's `command -v` probe fails; it does not assign a PATH. The allowlist entries correspond to that probe list.
- Root cause: The rationale was summarized from the audit detail strings (`/usr/bin`, `/bin`, etc.) instead of the script's behavior.
- Fix or disposition: Updated the rationale to "probes the standard host tool directories (`/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`, `/usr/local/sbin`, `/usr/local/bin`) when resolving required tools" and clarified the fish-deploy entry as installing fish into `/usr/local/bin` and running the host `fish` shell.
- Regression test: Documentation-only; `bazel test //tools/deploytest:deploy_audit_test --nocache_test_results --test_output=errors` passes with the unchanged 15-entry allowlist.


## Phase 12 — Rust standard-library GPU acceptance tool (2026-12-27)

### D-12-01 — Loaded/proc driver agreement compared raw version strings

- Severity: Minor
- Category: Failure-mode/Edge
- Phase: 12
- Date: 2026-12-27
- Evidence: The initial agreement check in `deploy/aws/gpu_acceptance_test.rs` used `smi == proc_`, so a host where `/proc` and `nvidia-smi` report the same numeric version with different trailing-zero spelling (for example `620.70.6` vs `620.70.06`) would fail acceptance.
- Root cause: Agreement was implemented as string equality instead of numeric component equality, while the floor comparisons already parse numeric components.
- Fix or disposition: Added `versions_equal` comparing parsed numeric components with missing components treated as zero, used it for the `/proc` vs `nvidia-smi` check, and added `versions_equal_ignores_trailing_zero_spelling`.
- Regression test: `bazel test //deploy/aws:gpu_acceptance_unit_test --nocache_test_results --test_output=all` passes 21/21 tests including the new numeric equality test and `proc_driver_disagreement_fails`.

### D-12-02 — Standard-library Rust binary embeds remote worker path at link

- Severity: Minor
- Category: Process/Usability
- Phase: 12
- Date: 2026-12-27
- Evidence: First `bazel build //deploy/aws:gpu_acceptance_test` failed in rules_rs process_wrapper with `compiled Rust output ... embeds the absolute working directory ...`, although the source uses only `std` and no `env!`/`OUT_DIR`; the static link output retained a worker working-directory path.
- Root cause: The toolchain link output embeds the action working directory in symbol/debug metadata, triggering the hermetic working-directory scan.
- Fix or disposition: Set `rustc_flags = ["-Cstrip=symbols"]` on the manual `rust_binary` target. Accepted trade-off: the operator acceptance binary ships no debug symbols, and the hermetic path guard stays enabled.
- Regression test: `bazel build //deploy/aws:gpu_acceptance_test` completes successfully; `bazel build //:package_all` still succeeds.

### D-12-03 — Unit test misstated numeric component ordering

- Severity: Nitpick
- Category: Factual
- Phase: 12
- Date: 2026-12-27
- Evidence: The initial `version_at_least_compares_numeric_components` test asserted `620.8.0 >= 620.70.06`; numeric component comparison correctly treats `8 < 70` and returns false.
- Root cause: Test expectation treated the middle components lexically/incorrectly rather than comparing each numeric component.
- Fix or disposition: Corrected the assertion to `!version_at_least("620.8.0", "620.70.06")` and added positive checks for `620.70.07` and `621.0.0`.
- Regression test: `bazel test //deploy/aws:gpu_acceptance_unit_test --nocache_test_results --test_output=all` passes 21/21 tests.

