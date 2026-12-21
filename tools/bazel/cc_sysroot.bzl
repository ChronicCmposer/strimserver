load("@bazel_skylib//rules/directory:providers.bzl", "DirectoryInfo")
load("@rules_cc//cc/common:cc_common.bzl", "cc_common")
load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")

def _cc_sysroot_impl(ctx):
    include_dir = ctx.attr.include_dir[DirectoryInfo]
    lib_dir = ctx.attr.lib_dir[DirectoryInfo]
    gcc_lib_dir = ctx.attr.gcc_lib_dir[DirectoryInfo]
    headers = [f for f in include_dir.transitive_files.to_list() if f.basename != "BUILD.bazel"]
    inputs = depset(transitive = [
        include_dir.transitive_files,
        lib_dir.transitive_files,
        gcc_lib_dir.transitive_files,
    ])
    compilation_context = cc_common.create_compilation_context(
        headers = depset(headers),
        includes = depset([include_dir.path]),
    )
    linker_input = cc_common.create_linker_input(
        owner = ctx.label,
        user_link_flags = [
            "-nostartfiles",
            "-L" + lib_dir.path,
            "-L" + gcc_lib_dir.path,
            lib_dir.path + "/crt1.o",
            lib_dir.path + "/crti.o",
            gcc_lib_dir.path + "/crtbeginT.o",
            gcc_lib_dir.path + "/crtend.o",
            lib_dir.path + "/crtn.o",
        ],
        additional_inputs = inputs,
    )
    return [
        CcInfo(
            compilation_context = compilation_context,
            linking_context = cc_common.create_linking_context(
                linker_inputs = depset([linker_input]),
            ),
        ),
        DefaultInfo(files = inputs),
    ]

cc_sysroot = rule(
    implementation = _cc_sysroot_impl,
    attrs = {
        "include_dir": attr.label(
            mandatory = True,
            providers = [DirectoryInfo],
        ),
        "lib_dir": attr.label(
            mandatory = True,
            providers = [DirectoryInfo],
        ),
        "gcc_lib_dir": attr.label(
            mandatory = True,
            providers = [DirectoryInfo],
        ),
    },
)
