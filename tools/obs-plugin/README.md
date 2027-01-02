# obs-plugin (strimserver-output)

macOS arm64 OBS output plugin that replaces the legacy local encoder. The
bundle is `strimserver-output.plugin` (bundle ID
`cc.cmposer.strimserver.output`, executable `Contents/MacOS/strimserver-output`).
It registers the output `strimserver_output` with display name
`Strimserver Output`, creates it after load, and starts it.

## Behavior

- Captures OBS video/audio (`P010`/`NV12` input, float audio) and encodes
  HEVC Main10 with VideoToolbox and AAC-LC with AudioToolbox.
- Injects one 50-byte HEVC SEI `user_data_unregistered` payload per frame
  carrying the session ID, frame ID, OBS timeline, and Unix time that the
  server records as the telemetry `obs_*` fields.
- Muxes MPEG-TS in-process and publishes with libsrt to
  `publish:ingress0` on the server ingest port.
- Sends UDP latency probes to `probe.port` (default `9001`), posts the RTT
  summary to `POST /ingest/credentials` over mTLS, and uses the returned
  SRT latency, passphrase, and publisher parameters. The passphrase is held
  in memory only.
- Binds sockets to `egress_interface` (`auto` prefers wired Ethernet over
  Wi-Fi) and rebinds when its address changes. Probe, credential, and SRT
  failures retry with backoff and reconnect forces an IDR keyframe.

## Configuration and PKI

Non-secret settings live in `$XDG_CONFIG_HOME/strimserver/streamer.json`
(fallback `~/.config/strimserver/streamer.json`). Client credentials are
`client.crt`, `client.key`, and `ca.crt` in the sibling `pki/` directory, or
in `STRIMSERVER_PKI_DIR` when set. Defaults and validation rules are in
`src/config.rs` and summarized in the repository `README.md` (*OBS plugin*).

## Build and test from Linux

```bash
bazel build --config=macos_arm64 //tools/obs-plugin:strimserver_output_plugin --jobs=1
bazel test //tools/obs-plugin:all --jobs=1
```

The bundle output is `bazel-bin/tools/obs-plugin/strimserver-output.plugin/`
with `Contents/Info.plist` and `Contents/MacOS/strimserver-output` (ad-hoc
signed arm64 Mach-O bundle). OBS supplies libobs symbols at load time.

## Layout

- `strimserver_output.c` — OBS output module glue (`obs_module_load`,
  `obs_module_post_load`, `obs_module_unload`).
- `src/` — configuration, mTLS client, UDP probe, SEI, encoder/muxer, SRT
  runtime, reconnect, and credential logic.
- `tests/` — unit tests for each `src/` module.
- `macho_test.go`, `reproducibility_test.go` — bundle and reproducibility
  checks.
