# strimserver-deploy

Operator tool for strimserver PKI, SSM publishing, and the macOS client
install. It is a single arm64/amd64 binary; `install` is macOS arm64 only.

## Commands

```bash
strimserver-deploy pki init [--pki-dir PATH] [--hostname HOST] \
  [--ca-validity-days DAYS] [--server-validity-days DAYS]
strimserver-deploy pki issue-client NAME --out DIR [--pki-dir PATH]
strimserver-deploy pki publish-server [--pki-dir PATH] [--profile NAME] \
  [--region REGION] [--overwrite]
strimserver-deploy install [--pki-dir DIR] [--host HOST]
```

The operator PKI directory defaults to
`$XDG_CONFIG_HOME/strimserver/operator-pki`, falling back to
`~/.config/strimserver/operator-pki`. `--pki-dir` overrides it.

## PKI and SSM

- `pki init` creates `ca.crt`/`ca.key` and `server.crt`/`server.key`.
  Defaults: hostname `strim.cmposer.cc`, CA validity 3650 days, server
  validity 825 days. An existing CA is never overwritten.
- `pki issue-client NAME --out DIR` writes `client.crt`, `client.key`, and
  `ca.crt` into `DIR` with CN `NAME`. The server only accepts CNs listed in
  `INGEST_CREDENTIAL_CLIENT_CNS` (default `streamer-mac`).
- `pki publish-server` writes `/strimserver/tls/server-cert`,
  `/strimserver/tls/server-key`, and `/strimserver/tls/ca-cert` as SSM
  `SecureString` parameters (profile default `strimserver`, region from
  `--region`, `AWS_REGION`, or `AWS_DEFAULT_REGION`, credentials file from
  `AWS_SHARED_CREDENTIALS_FILE` or `~/.aws/credentials`). Existing
  parameters require `--overwrite`.

PKI directories are `0700`; certificate and key files are `0600`.

## macOS install

`install` expects the deploy binary beside `strimserver-output.plugin` and
`cc.cmposer.strimserver.sdPlugin` (the layout of the macOS deployment tar):

```bash
bazel build //:strimserver_deployment_tar_macos_arm64 --jobs=1
tar -xzf bazel-bin/strimserver-deployment-macos-arm64.tar.gz
./strimserver-deploy-macos-arm64/strimserver-deploy install --pki-dir ./client-pki --host controller.example.test
```

`server.host` is required in `streamer.json` with no default. `install`
preserves an existing non-empty host; otherwise `--host HOST` supplies it, or
on a first install a valid legacy `STRIMSERVER_HOST` becomes `server.host`. If
none is available, `install` fails before writing any files. `--host` must be
a bare hostname.

It verifies the OBS bundle architecture and ad-hoc signature, validates and
installs client PKI, creates or updates `streamer.json`, installs both plugin
bundles under `~/Library/Application Support/`, removes the old
`com.chroniccmposer.strimserver.sdPlugin` bundle, migrates Stream Deck
profile references with per-file backups, retires the legacy local-encoder
LaunchAgent/wrapper/env files, strips quarantine attributes, and offers to
restart OBS and Stream Deck. OBS profile and scene files are never edited.

## Build and test

```bash
bazel build //tools/strimserver-deploy:strimserver-deploy --jobs=1
bazel test //tools/strimserver-deploy:all --jobs=1
```

## Manual macOS smoke test

Run on the operator Mac after installing from the deployment tar:

1. Extract `strimserver-deployment-macos-arm64.tar.gz` and run
   `strimserver-deploy install --pki-dir <issued-client-pki> --host <controller-host>`;
   confirm stdout lists the installed OBS and Stream Deck bundles, the created
   `streamer.json`, and the removed legacy artifacts.
2. Start OBS and check `~/Library/Application Support/obs-studio/plugins/`
   contains `strimserver-output.plugin` and that the OBS log shows the
   `strimserver_output` output starting, the UDP probe completing, and
   `POST /ingest/credentials` succeeding over mTLS before SRT publishing
   begins.
3. Confirm the server receives SRT on UDP `9000` (`sudo journalctl -u
   strimserver`) and that `GET /telemetry` (client certificate) shows traces
   with `obs_session_id`, `obs_frame_id`, `obs_timeline_ns`, `obs_unix_ns`,
   `obs_clock_offset_ns`, `residence_ns`, `encode_latency_ns`, and periodic
   `clock_anchor` records plus summary `window_start_unix_ns`.
4. Confirm Stream Deck restarted with any old plugin processes killed and the
   profile action migrated to `cc.cmposer.strimserver.egress`; Toggle Egress
   starts and stops egress, and timer/idle states render.
5. Confirm no certificate or key content appears in logs, and that
   `~/.config/strimserver/pki` files are `0600` inside a `0700` directory.
