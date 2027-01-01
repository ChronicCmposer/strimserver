# puredarwin

This package pins the PureDarwin arm64 x13s disk image and the PureDarwin
repository files needed to compile Objective-C for Darwin. The image filename,
URL, commit, file list, and checksums are recorded in `pin.json`.

The image supplies Darwin system headers (`/usr/include`), the Foundation
headers, the CoreFoundation and CoreGraphics headers, and `libSystem.tbd`. The
pinned repository files provide the EventKit header and its x86_64 export list,
the Foundation/CoreFoundation/ObjectiveC/dispatch module maps, `os/lock.h`,
`os/os_sync_wait_on_address.h`, and the Foundation/CoreFoundation/CoreGraphics/
EventKit/libobjc export lists.

`//third_party/puredarwin:sdk` runs `//tools/darwin_sdk` as a Bazel action to
assemble the reduced Darwin SDK tree from the image and pinned files. It emits
arm64-macos `.tbd` stubs from the pinned x86_64 export lists and copies the
module maps without the Swift resource directory or header propertization.

Linking uses `@rules_rs`'s `rust-lld` as `ld64.lld`; no extra Rust pin is added
here.

## Updating the pin

Update the image URL, SHA-256, filename, and asset in `pin.json`, and update the
commit, repository base URL, file paths, and SHA-256 values from the new
PureDarwin commit. Update `NOTICE` to match.
