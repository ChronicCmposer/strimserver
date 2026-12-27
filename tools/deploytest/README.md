# tools/deploytest

Shared Go test support for hermetic deploy shell tests. Production deploy scripts stay shell and must not import this package.

## API

- `NewSession(SessionOptions{BaseDir, Scenario, Env})` creates a temporary root with `HomeDir`, `TempDir`, `StateDir`, `FakeBinDir`, and `WorkDir`, writes `scenario.json`, links every fake command to the single fake binary, and validates the runfiles layout and PATH.
- `(*Session).Run(RunOptions{Script, Args, Dir, Env, Stdin})` runs a script with the pinned Bash. The child environment is sanitized: only the session's fake bin plus the pinned userland bin are on `PATH`; `HOME`, `TMPDIR`, and `DEPLOYTEST_STATE_DIR` point into the session root. Extra `Env` keys are allowed unless reserved.
- `(*Session).Start(RunOptions)` starts the same command and returns a `*Process` with `Pid()`, `Signal(os.Signal)`, `Kill()`, and `Wait() (RunResult, error)` for signal and interrupt tests.
- `(*Session).ReleaseBlock(scope, key)` creates the release file consumed by a fake command blocked through `systemctl.block_starts` (`scope` `systemctl`) or `ctr.block_imports` (`scope` `ctr`). Blocked commands record a `systemctl_blocked` or `ctr_import_blocked` state event before waiting, with a bounded 5-second timeout.
- `(*Session).Calls()` returns JSONL call records ordered by sequence. `(*Session).State()` and `(*Session).StateEvents()` read fake-host state and its JSONL change log. `(*Session).Close()` removes the session root.
- `DiscoverLayout()` locates the Bazel runfiles workspace, the staged userland bin directory, and the fake binary in runfiles.
- `ValidateExecutable(path, roots...)` and `(*Session).Validate()` reject executables outside allowed runfiles or temporary roots and reject host PATH lookups.
- Scenario JSON (`ScenarioVersion` 1) is typed with `responses` (command name -> response), ordered `response_rules` (`command` + `args_prefix` -> response), optional `systemctl` initial unit state plus blocking starts (`units`, `block_starts`), optional `sysroot` (defaulted to the session sysroot), optional `ctr` controls (`fail_import_images`, `import_barrier`, `block_imports`), optional `nvidia` controls (`driver_version`, `compute_cap`, `cdi_output`), optional `uname` values (`machine`, `release`), and optional `imds` responses (`token`, `public_ip`, `instance_type`). `ResponseRules` are checked before `Responses`.

## Fake command binary

`//tools/deploytest/fakecmd:fakecmd` is one Go binary invoked through symlinks named after each command in `FakeCommandNames()`. It dispatches on `argv[0]`, records every call to `calls.jsonl`, and shares state in `DEPLOYTEST_STATE_DIR`. Built-in behavior covers `sudo` pass-through with absolute host paths remapped into the scenario sysroot, `systemctl` state changes with blocking starts, `chown` as a no-op, `ctr` import/tag/list state with failure, barrier, and block controls, `curl` IMDS responses, `hostnamectl` hostname state, `tee`, `uname` machine/release, `modinfo` module versions, `lsmod`, `nvidia-smi` driver/compute queries, `nvidia-ctk` CDI output generation, `sleep` success, and small defaults for `flock`, `pgrep`, `mountpoint`, and `journalctl`; all other registered names return success unless a scenario response matches. The registry covers the commands invoked by the current deploy scripts; extend the handlers here instead of bundling host tools.

## Static deploy-script audit

`AuditScript` and `AuditScripts` scan deploy shell scripts for absolute host executable paths and commands that are neither shell builtins, pinned userland applets, nor registered fake commands. `//tools/deploytest:deploy_audit_test` runs this over the deploy scripts. The test is strict: every unallowlisted finding fails, and any allowlist entry that no longer matches a finding also fails.

`deployAuditAllowlist` lists the only intentional production-script exceptions, each keyed by exact path, rule, and detail:

- `deploy/aws/deploy.sh` probes the standard host tool directories (`/usr/sbin`, `/sbin`, `/usr/bin`, `/bin`, `/usr/local/sbin`, `/usr/local/bin`) when resolving required tools and invokes host `shred` to scrub secret transfer files.
- `deploy/aws/fish-deploy.sh` installs fish into `/usr/local/bin` (`fish`, `fish_indent`, `fish_key_reader`) and runs the host `fish` shell.
- `deploy/aws/lib/nvidia.sh` uses host `namei` for its stage-path diagnostics.
- `deploy/aws/stackctl-setup.sh` uses host `mount`.

## Tests

Run `bazel test //tools/deploytest:all`. The suite covers scenario round-trip/validation, call and state logging, fake dispatch, sudo pass-through, systemctl state, sanitized environments, guard failures, host-tool lookup rejection, and the static deploy audit.
