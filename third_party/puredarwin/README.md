# puredarwin

This package pins the PureDarwin arm64 x13s disk image and the PureDarwin
repository files needed to compile Objective-C for Darwin, all at commit
`98171a8289b8ded2a52f7ffebe0f8f68ce372f11` (recorded in `pin.json`).

Pinned inputs:

- `puredarwin-arm64-x13s-2026.12.1.20261218.1115.111aea1-arm64.img.zst`
  (extracted by Bazel to the raw x13s image); the image supplies Darwin system
  headers (`/usr/include`), the Foundation headers, the CoreFoundation and
  CoreGraphics headers, and `libSystem.tbd`.
- PureDarwin repository files: `EventKit.h`, its x86_64 export list, the
  Foundation/CoreFoundation/ObjectiveC/dispatch module maps, `os/lock.h`,
  `os/os_sync_wait_on_address.h`, and the Foundation/CoreFoundation/
  CoreGraphics/EventKit/libobjc export lists.

`//third_party/puredarwin:sdk` runs `//tools/darwin_sdk` as a Bazel action to
assemble the reduced Darwin SDK tree from the image and pinned files. It emits
arm64-macos `.tbd` stubs from the pinned x86_64 export lists and copies the
module maps without the Swift resource directory or header propertization.

Linking uses `@rules_rs`'s Rust 1.92.0 `rust-lld` as `ld64.lld`; no extra Rust
pin is added here.

Image: https://github.com/PureDarwin/PureDarwin/releases/download/v2026.12.1/puredarwin-arm64-x13s-2026.12.1.20261218.1115.111aea1-arm64.img.zst

SHA-256: `636609b13e47163986e9f0e21297aa0772e689e21e2e5ac4b03c7931f748770a`

## Updating the pin

Update the image URL, sha256, filename, and asset in `pin.json`, and update the
commit, repository base URL, file paths, and sha256 values from the new
PureDarwin commit. Update `NOTICE` to match.
