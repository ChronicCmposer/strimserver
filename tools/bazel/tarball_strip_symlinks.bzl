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
    # Guard: deleting every symlink named `libwebsockets` under the tree is
    # scoped to the embedded-example dirs (other symlinks, e.g. a docs
    # mount-origin link, are legitimate). `find -type l` is POSIX.
    result = ctx.execute(
        ["find", "minimal-examples", "minimal-examples-lowlevel", "-type", "l",
         "-name", "libwebsockets", "-delete"],
        quiet = True,
    )
    if result.return_code != 0:
        fail(
            "{name}: find -delete failed (exit {code}):\n{stderr}".format(
                name = ctx.name,
                code = result.return_code,
                stderr = result.stderr,
            ),
        )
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