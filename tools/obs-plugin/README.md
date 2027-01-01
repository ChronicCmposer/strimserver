# OBS plugin skeleton

Phase 13 foundation for the macOS arm64 OBS output plugin. The package builds a
header-only plugin skeleton with `obs_module_load`, `obs_module_unload`, and
registration of the `strimserver_output` output whose display name is
`Strimserver Output`. It loads no media path yet.

Build and test from Linux:

```bash
bazel build --config=macos_arm64 //tools/obs-plugin:strimserver_output_plugin --jobs=1
bazel test //tools/obs-plugin:all --jobs=1
```

The bundle output is `bazel-bin/tools/obs-plugin/strimserver-output.plugin/`
with `Contents/Info.plist` and `Contents/MacOS/strimserver-output` (ad-hoc
signed arm64 Mach-O bundle). libobs symbols stay unresolved at link time and
are supplied by OBS when the plugin loads; no FFmpeg or libav library is linked.
