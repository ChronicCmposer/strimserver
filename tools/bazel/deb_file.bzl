"""Extracts a single file, preserving its mode, from a extracted Debian donor
package data filegroup (see @debian_donors). Used to hand-pick exactly the
files the FROM-scratch rules_oci images need out of the pinned third_party
Debian snapshot (MODULE.bazel), without pulling in a package's full (sometimes
surprisingly large, and not necessarily relevant -- see nice's actual ldd
vs coreutils' apt Depends:) transitive closure for a single binary or .so.
"""

def _deb_file_impl(ctx):
    member = ctx.attr.path
    matches = [
        f
        for f in ctx.files.data
        if f.path == member or f.path.endswith("/" + member)
    ]
    if len(matches) != 1:
        fail(
            "{}: expected exactly one file ending with {!r} in {}, found {}".format(
                ctx.label,
                member,
                ctx.attr.data,
                [f.path for f in matches],
            ),
        )
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.executable._tool,
        inputs = matches,
        outputs = [out],
        arguments = [matches[0].path, out.path],
        mnemonic = "DebFile",
    )
    return [DefaultInfo(files = depset([out]))]

_deb_file = rule(
    implementation = _deb_file_impl,
    attrs = {
        "data": attr.label(
            allow_files = True,
            mandatory = True,
        ),
        "path": attr.string(mandatory = True),
        "out": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/deb_file:deb_file"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def deb_file(name, data, path, path_arm64 = None, out = None):
    """
    Args:
        name: target name.
        data: label of an extracted package data filegroup. May be the
            arch-selecting alias @debian_donors//<pkg>:data (resolves to
            //<pkg>/amd64:data or //<pkg>/arm64:data via the target platform)
            when both architectures are needed.
        path: path of the file inside that package, e.g. "usr/bin/nice".
        path_arm64: optional arm64 variant of `path`, e.g.
            "usr/lib/aarch64-linux-gnu/libc.so.6". When set, the rule selects
            between the amd64 and arm64 member paths, so one target serves
            both target architectures. `out` defaults to `path`'s basename
            (the amd64 name), keeping the amd64 output byte-identical.
        out: output filename; defaults to path's basename.
    """
    out = out or path.split("/")[-1]
    member = path
    if path_arm64:
        member = select({
            "//tools/bazel:is_amd64_target": path,
            "//tools/bazel:is_arm64_target": path_arm64,
        })
    _deb_file(
        name = name,
        data = data,
        path = member,
        out = out,
    )
