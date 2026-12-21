_LINKER_SCRIPTS = [
    "sysroot/lib/libc.so",
    "sysroot/lib/libm.so",
    "sysroot/lib/libm.a",
    "sysroot/lib/gcc/aarch64-linux-gnu/14/libgcc_s.so",
]

_LINKER_PREFIXES = [
    "/usr/aarch64-linux-gnu/lib64/",
    "/usr/aarch64-linux-gnu/lib/",
    "/usr/lib/",
    "/lib/",
]

_ROOT_BUILD = """\
load("@bazel_skylib//rules/directory:directory.bzl", "directory")
load("@bazel_skylib//rules/directory:subdirectory.bzl", "subdirectory")

package(default_visibility = ["//visibility:public"])

filegroup(
    name = "sysroot",
    srcs = glob(["sysroot/**"]),
)

directory(
    name = "sysroot_tree",
    srcs = glob(["sysroot/**"]),
)

subdirectory(
    name = "include_dir",
    path = "sysroot/include",
    parent = ":sysroot_tree",
)

subdirectory(
    name = "lib_dir",
    path = "sysroot/lib",
    parent = ":sysroot_tree",
)

subdirectory(
    name = "gcc_lib_dir",
    path = "sysroot/lib/gcc/aarch64-linux-gnu/14",
    parent = ":sysroot_tree",
)
"""

def _extract_deb(ctx, deb_name, url, sha256, extracts):
    ctx.download(
        url = url,
        output = deb_name,
        sha256 = sha256,
    )
    deb_dir = deb_name + ".parts"
    ctx.extract(deb_name, output = deb_dir)
    data_member = None
    for child in ctx.path(deb_dir).readdir():
        if child.basename.startswith("data.tar"):
            data_member = str(child)
            break
    if data_member == None:
        fail("{name}: no data.tar member in {url}".format(name = ctx.name, url = url))
    for (output, strip_prefix) in extracts:
        ctx.extract(
            data_member,
            output = output,
            stripPrefix = strip_prefix,
        )
    ctx.delete(deb_name)
    ctx.delete(deb_dir)

def _rewrite_linker_scripts(ctx):
    for path in _LINKER_SCRIPTS:
        if not ctx.path(path).exists:
            continue
        content = ctx.read(path)
        if "\000" in content:
            continue
        for prefix in _LINKER_PREFIXES:
            content = content.replace(prefix, "")
        ctx.file(path, content)

def _verify_sysroot(ctx):
    for required in [
        "sysroot/lib/crt1.o",
        "sysroot/lib/libc.a",
        "sysroot/lib/libm.a",
        "sysroot/lib/gcc/aarch64-linux-gnu/14/libgcc.a",
    ]:
        if not ctx.path(required).exists:
            fail(
                "{name}: merged sysroot is missing {missing}".format(
                    name = ctx.name,
                    missing = required,
                ),
            )

def _arm64_sysroot_impl(ctx):
    _extract_deb(
        ctx,
        "libc6.deb",
        ctx.attr.libc6_url,
        ctx.attr.libc6_sha256,
        [
            ("sysroot/include", "usr/aarch64-linux-gnu/include"),
            ("sysroot/lib", "usr/aarch64-linux-gnu/lib"),
        ],
    )
    _extract_deb(
        ctx,
        "linux_libc.deb",
        ctx.attr.linux_libc_url,
        ctx.attr.linux_libc_sha256,
        [
            ("sysroot/include", "usr/aarch64-linux-gnu/include"),
        ],
    )
    _extract_deb(
        ctx,
        "libgcc.deb",
        ctx.attr.libgcc_url,
        ctx.attr.libgcc_sha256,
        [
            ("sysroot/lib/gcc", "usr/lib/gcc-cross"),
        ],
    )

    _rewrite_linker_scripts(ctx)
    _verify_sysroot(ctx)

    ctx.file("BUILD.bazel", _ROOT_BUILD)
    ctx.file("REPO.bazel", "")
    return ctx.repo_metadata(reproducible = True)

arm64_sysroot = repository_rule(
    implementation = _arm64_sysroot_impl,
    attrs = {
        "libc6_url": attr.string(mandatory = True),
        "libc6_sha256": attr.string(mandatory = True),
        "linux_libc_url": attr.string(mandatory = True),
        "linux_libc_sha256": attr.string(mandatory = True),
        "libgcc_url": attr.string(mandatory = True),
        "libgcc_sha256": attr.string(mandatory = True),
    },
)
