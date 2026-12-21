"""Downloads and extracts a pinned tarball, then strips symlink loops.

The libwebsockets v5.1.0 (v5.1-stable branch) upstream archive ships 12
self-referential `libwebsockets` symlinks under minimal-examples/embedded/
that point back to the repo root. Any whole-tree traversal (Bazel glob, cmake
configure, tar recursion) hangs on them, and Bazel's `patches` mechanism
cannot delete a symlink, so this repo rule extracts the archive and deletes
the looping links at fetch time.

The optional `version` attribute records the semantic version of a commit- or
branch-pinned archive. A commit strip_prefix/url carries no x.y.z, so the pin
extractor (tools/check-deps) reads this attribute first; it is bookkeeping and
does not affect extraction.

The external repo's BUILD file comes from exactly one of `build_file` (a label
to a committed file next to its consumers) or `build_file_content` (an inline
string). Passing both or neither fails at analysis time rather than writing an
ambiguous or empty BUILD file.
"""

_LIBWEBSOCKETS_LINK_LOOPS = [
    "minimal-examples/embedded/esp32/esp-c3dev/libwebsockets",
    "minimal-examples/embedded/esp32/esp-heltec-wb32/libwebsockets",
    "minimal-examples/embedded/esp32/esp-wrover-kit/libwebsockets",
    "minimal-examples/embedded/lhp/esp32-heltec-128-64/libwebsockets",
    "minimal-examples/embedded/lhp/esp32-waveshare-104-212/libwebsockets",
    "minimal-examples/embedded/lhp/esp32-waveshare-122-250-bw/libwebsockets",
    "minimal-examples/embedded/lhp/esp32-waveshare-400-300-4gray/libwebsockets",
    "minimal-examples/embedded/lhp/esp32-waveshare-600-448-7col/libwebsockets",
    "minimal-examples/embedded/lhp/esp32-wrover-kit-320-200/libwebsockets",
    "minimal-examples/embedded/lhp/esp32s2-kaluga-320-200/libwebsockets",
    "minimal-examples/embedded/pico/pico-sspc-binance/libwebsockets",
    "minimal-examples/embedded/rt595/hello_world/libwebsockets",
]

def _tarball_strip_symlinks_impl(ctx):
    if ctx.attr.build_file and ctx.attr.build_file_content:
        fail(
            "{name}: set exactly one of build_file / build_file_content, not both".format(
                name = ctx.name,
            ),
        )
    if not ctx.attr.build_file and not ctx.attr.build_file_content:
        fail(
            "{name}: set exactly one of build_file / build_file_content, neither was set".format(
                name = ctx.name,
            ),
        )
    ctx.download_and_extract(
        url = ctx.attr.url,
        sha256 = ctx.attr.sha256,
        stripPrefix = ctx.attr.strip_prefix,
    )
    for path in _LIBWEBSOCKETS_LINK_LOOPS:
        ctx.delete(path)
    if ctx.attr.build_file:
        ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))
    else:
        ctx.file("BUILD.bazel", ctx.attr.build_file_content)

tarball_strip_symlinks = repository_rule(
    implementation = _tarball_strip_symlinks_impl,
    attrs = {
        "url": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "strip_prefix": attr.string(default = ""),
        "version": attr.string(default = ""),
        "build_file": attr.label(),
        "build_file_content": attr.string(),
    },
    doc = "Downloads a tarball, strips `libwebsockets` symlink loops, and " +
          "writes a BUILD file over the extracted tree.",
)
