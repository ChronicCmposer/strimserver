"""Downloads a .deb from snapshot.debian.org and extracts it for Bazel.

The repo's pinned Debian donor repository (@debian_donors) delivers the
*runtime* donor debs for the FROM-scratch images, but it exposes each package
as a whole data filegroup; it cannot surface individual header files as
cc_library inputs. The dev debs here (libprotobuf-dev, libprotoc-dev,
protobuf-compiler) are *build-time* tooling for the protoc-gen-c plugin, so
they are fetched and extracted by this repo rule instead.

The .deb is a plain ar archive holding control.tar.xz + data.tar.xz; Bazel's
native repository extraction unpacks both layers without host tools.
"""

def _deb_extract_impl(ctx):
    ctx.download(
        url = ctx.attr.url,
        output = "package.deb",
        sha256 = ctx.attr.sha256,
    )
    ctx.extract("package.deb", output = "_deb")
    data_member = None
    for child in ctx.path("_deb").readdir():
        if child.basename.startswith("data.tar"):
            data_member = str(child)
            break
    if data_member == None:
        fail("{name}: no data.tar member in {url}".format(name = ctx.name, url = ctx.attr.url))
    ctx.extract(data_member)
    ctx.delete("_deb")
    ctx.delete("package.deb")
    ctx.file("BUILD.bazel", ctx.attr.build_file_content)

deb_extract = repository_rule(
    implementation = _deb_extract_impl,
    attrs = {
        "url": attr.string(
            mandatory = True,
            doc = "snapshot.debian.org .deb URL (or any ar-archive .deb URL).",
        ),
        "sha256": attr.string(
            mandatory = True,
            doc = "sha256 of the .deb file.",
        ),
        "build_file_content": attr.string(
            mandatory = True,
            doc = "BUILD.bazel content for the extracted tree.",
        ),
    },
    doc = "Downloads a .deb and extracts it with Bazel's native archive extractor.",
)
