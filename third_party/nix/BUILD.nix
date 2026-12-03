# Build overlay for the nix crate archive fetched from crates.io. Only
# the features the v2 tree needs are enabled: `fs` (umask via sys::stat) and
# `resource`. `socket`/`aio` (memoffset/pin-utils) are deliberately off.
#
# nix's build.rs is a cfg_aliases expansion; rust_library does not run build
# scripts, so the resulting cfg aliases are passed explicitly. Only the Linux
# aliases are true on our targets; the rest are declared expected so the
# crate-level `deny(unexpected_cfgs)` stays quiet.
load("@rules_rs//rs:rust_library.bzl", "rust_library")

package(default_visibility = ["//visibility:public"])

# nix has `#![deny(unexpected_cfgs)]`; rustc only learns the feature names from
# Cargo, so declare the crate's full feature set as expected values. Only fs and
# resource are actually enabled below.
_FEATURE_CHECK_CFG = (
    "--check-cfg=cfg(feature,values(" +
    "\"acct\",\"aio\",\"dir\",\"env\",\"event\",\"fanotify\",\"feature\",\"fs\"," +
    "\"hostname\",\"inotify\",\"ioctl\",\"kmod\",\"mman\",\"mount\",\"mqueue\"," +
    "\"net\",\"personality\",\"poll\",\"process\",\"pthread\",\"ptrace\",\"quota\"," +
    "\"reboot\",\"resource\",\"sched\",\"signal\",\"socket\",\"syslog\",\"term\"," +
    "\"time\",\"ucontext\",\"uio\",\"user\",\"zerocopy\"" +
    "))"
)

_COMMON_CHECK_CFG = [
    "--check-cfg=cfg(acct)", "--check-cfg=cfg(aio)", "--check-cfg=cfg(android)",
    "--check-cfg=cfg(apple_targets)", "--check-cfg=cfg(bsd)",
    "--check-cfg=cfg(bsd_without_apple)", "--check-cfg=cfg(dir)",
    "--check-cfg=cfg(docsrs)", "--check-cfg=cfg(dragonfly)", "--check-cfg=cfg(env)",
    "--check-cfg=cfg(event)", "--check-cfg=cfg(fanotify)", "--check-cfg=cfg(fbsd14)",
    "--check-cfg=cfg(freebsd)", "--check-cfg=cfg(freebsdlike)",
    "--check-cfg=cfg(fs)", "--check-cfg=cfg(hostname)", "--check-cfg=cfg(illumos)",
    "--check-cfg=cfg(inotify)", "--check-cfg=cfg(ioctl)", "--check-cfg=cfg(ios)",
    "--check-cfg=cfg(kmod)", "--check-cfg=cfg(linux)", "--check-cfg=cfg(linux_android)",
    "--check-cfg=cfg(macos)", "--check-cfg=cfg(mman)", "--check-cfg=cfg(mount)",
    "--check-cfg=cfg(mqueue)", "--check-cfg=cfg(net)", "--check-cfg=cfg(netbsd)",
    "--check-cfg=cfg(netbsdlike)", "--check-cfg=cfg(openbsd)", "--check-cfg=cfg(personality)",
    "--check-cfg=cfg(poll)", "--check-cfg=cfg(process)", "--check-cfg=cfg(pthread)",
    "--check-cfg=cfg(ptrace)", "--check-cfg=cfg(qemu)", "--check-cfg=cfg(quota)",
    "--check-cfg=cfg(reboot)", "--check-cfg=cfg(resource)", "--check-cfg=cfg(sched)",
    "--check-cfg=cfg(signal)", "--check-cfg=cfg(socket)", "--check-cfg=cfg(solaris)",
    "--check-cfg=cfg(solarish)", "--check-cfg=cfg(syslog)", "--check-cfg=cfg(term)",
    "--check-cfg=cfg(time)", "--check-cfg=cfg(tvos)", "--check-cfg=cfg(ucontext)",
    "--check-cfg=cfg(uio)", "--check-cfg=cfg(user)", "--check-cfg=cfg(visionos)",
    "--check-cfg=cfg(watchos)", "--check-cfg=cfg(zerocopy)",
]

rust_library(
    name = "nix",
    srcs = glob(["src/**/*.rs"]),
    crate_features = ["fs", "resource"],
    crate_name = "nix",
    edition = "2021",
    rustc_flags = ["--cfg=linux", "--cfg=linux_android", _FEATURE_CHECK_CFG] + _COMMON_CHECK_CFG,
    version = "{{version}}",
    deps = [
        "@bitflags//:bitflags",
        "@cfg_if//:cfg_if",
        "@libc//:libc",
    ],
)
