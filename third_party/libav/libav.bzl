"""Shared Starlark for the vendored FFmpeg libav* build.

This is loaded by the overlaid BUILD.libav (applied inside the fetched @libav
repository). It provides the common compile/link configuration for the six
static libraries and the custom `scale_cuda_ptx` rule that turns
libavfilter/vf_scale_cuda.cu into the PTX C array the filter links.
"""

load("@rules_cc//cc:defs.bzl", "cc_library")
load("@bazel_skylib//rules:common_settings.bzl", "BuildSettingInfo")

# The only compiler binding the PTX action has is the repository's hermetic zig
# toolchain. nvcc -ptx still requires a host preprocessor, so -ccbin points at
# our own declared launcher (@//third_party/libav:zig_ccbin_tool), which execs
# the declared zig binary (`@zig_sdk//:zig`, resolved to the host zig) as
# `<zig> c++ -target <triple> "$@"` with an action-local cache. The launcher
# picks the preprocessing triple from its own build arch (arm64 -> aarch64 glibc
# 2.41, amd64 -> x86_64 glibc 2.41); this is the preprocessing target only, not
# an exec-arch tool selector.
#
# Both zig lib trees are declared as inputs so an action can run on either an
# amd64 or an arm64 exec host: each host resolves <dir(zig)>/lib inside the one
# tree that matches it. The verbatim canonical labels are stable for the pinned
# hermetic_cc_toolchain; a renamed target fails the build loudly rather than
# falling back to a host cc.
_ZIG_CCBIN = "@//third_party/libav:zig_ccbin_tool"
_ZIG = "@zig_sdk//:zig"
_ZIG_ALL_FILES_AMD64 = "@@hermetic_cc_toolchain++toolchains+zig_config//:x86_64-linux-gnu.2.41_all_files"
_ZIG_ALL_FILES_ARM64 = "@@hermetic_cc_toolchain++toolchains+zig_config//:aarch64-linux-gnu.2.41_all_files"

# Compiler flags shared by every libav* target, mirroring the optimization and
# floating-point flags tools/ffmpeg-dist/build.sh passes via FFmpeg's own
# configure. FFmpeg's -Werror set is intentionally omitted: it is a property of
# the upstream build's strictness, not of the artifact, and would make the
# vendored targets brittle against newer host compilers.
_COMMON_COPTS = [
    "-std=c17",
    "-fomit-frame-pointer",
    "-fPIC",
    "-pthread",
    "-O3",
    "-fno-math-errno",
    "-fno-signed-zeros",
    "-Wno-unused-const-variable",
    "-Wno-bool-operation",
    "-Wno-char-subscripts",
]

# Feature-test macros FFmpeg's sources assume on a POSIX build. These match the
# flags configure puts on its own compile lines (see make -n).
_COMMON_DEFINES = [
    "HAVE_AV_CONFIG_H",
    "_ISOC11_SOURCE",
    "_FILE_OFFSET_BITS=64",
    "_LARGEFILE_SOURCE",
    "_POSIX_C_SOURCE=200112",
    "_XOPEN_SOURCE=600",
    "PIC",
]

# System libraries every static libav* archive expects its consumer to provide.
_COMMON_LINKOPTS = [
    "-pthread",
    "-lm",
    "-ldl",
]

def av_library(name, srcs, hdrs = [], textual_hdrs = [], deps = [], implementation_deps = []):
    """Declares one static libav* cc_library with the shared configuration.

    `name` is both the Bazel target and the BUILDING_<name> translation-unit
    define, so it must match the FFmpeg library name (avutil, avcodec, ...).
    """
    cc_library(
        name = name,
        srcs = srcs,
        hdrs = hdrs,
        textual_hdrs = textual_hdrs,
        includes = ["."],
        copts = _COMMON_COPTS,
        local_defines = _COMMON_DEFINES + ["BUILDING_" + name],
        linkopts = _COMMON_LINKOPTS,
        linkstatic = True,
        features = ["-supports_dynamic_linker"],
        deps = deps,
        implementation_deps = implementation_deps,
    )

def _parent_dir(path):
    """Returns the parent directory of an execroot-relative path."""
    slash = path.rfind("/")
    return path[:slash] if slash >= 0 else "."

def _scale_cuda_ptx_impl(ctx):
    output = ctx.actions.declare_file("gen_ptx/" + ctx.attr.out_name)

    # A marker file's path yields its include root without assuming how the
    # external repo lays out its tree.
    cudart_include = _parent_dir(ctx.file.cudart_marker.path)
    crt_include = _parent_dir(_parent_dir(ctx.file.crt_marker.path))
    ffnvcodec_include = _parent_dir(_parent_dir(ctx.file.ffnvcodec_marker.path))

    args = ctx.actions.args()
    args.add("--nvcc")
    args.add(ctx.file.nvcc)
    args.add("--bin2c")
    args.add(ctx.file.bin2c)
    args.add("--cicc")
    args.add(ctx.file.cicc)
    args.add("--libdevice")
    args.add(ctx.file.libdevice)
    args.add("--zig")
    args.add(ctx.file._zig)
    args.add("--zig-ccbin")
    args.add(ctx.executable._zig_ccbin)
    args.add("-nvcc-define")
    args.add("-D_NV_GLIBC_VERSION_GE_2_42=1")
    args.add("-gencode")
    args.add(ctx.attr._gencode[BuildSettingInfo].value)
    args.add("--cudart-include")
    args.add(cudart_include)
    args.add("--crt-include")
    args.add(crt_include)
    args.add("--ffnvcodec-include")
    args.add(ffnvcodec_include)
    args.add("--source")
    args.add(ctx.file.src)
    args.add("--output")
    args.add(output)

    inputs = [
        ctx.file.src,
        ctx.file.nvcc,
        ctx.file.bin2c,
        ctx.file.cicc,
        ctx.file.libdevice,
        ctx.file._zig,
        ctx.executable._zig_ccbin,
        ctx.file.cudart_marker,
        ctx.file.crt_marker,
        ctx.file.ffnvcodec_marker,
    ]
    inputs += ctx.files.src_hdrs
    inputs += ctx.files.cudart_files
    inputs += ctx.files.crt_files
    inputs += ctx.files.ffnvcodec_files
    inputs += ctx.files.nvcc_files
    inputs += ctx.files.nvvm_tools
    inputs += ctx.files._zig_all_files_amd64
    inputs += ctx.files._zig_all_files_arm64

    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = inputs,
        outputs = [output],
        mnemonic = "ScaleCudaPtx",
        progress_message = "Generating libavfilter CUDA PTX",
    )
    return [DefaultInfo(files = depset([output]))]

scale_cuda_ptx = rule(
    implementation = _scale_cuda_ptx_impl,
    attrs = {
        "out_name": attr.string(default = "vf_scale_cuda.ptx.c"),
        "src": attr.label(allow_single_file = [".cu"]),
        "src_hdrs": attr.label_list(allow_files = True),
        "cudart_marker": attr.label(allow_single_file = True, cfg = "exec"),
        "crt_marker": attr.label(allow_single_file = True, cfg = "exec"),
        "ffnvcodec_marker": attr.label(allow_single_file = True, cfg = "exec"),
        "cudart_files": attr.label(allow_files = True, cfg = "exec"),
        "crt_files": attr.label(allow_files = True, cfg = "exec"),
        "ffnvcodec_files": attr.label(allow_files = True, cfg = "exec"),
        "nvcc": attr.label(allow_single_file = True, cfg = "exec"),
        "bin2c": attr.label(allow_single_file = True, cfg = "exec"),
        "cicc": attr.label(allow_single_file = True, cfg = "exec"),
        "libdevice": attr.label(allow_single_file = True, cfg = "exec"),
        "nvcc_files": attr.label(allow_files = True, cfg = "exec"),
        "nvvm_tools": attr.label(allow_files = True, cfg = "exec"),
        "_gencode": attr.label(
            default = "@//third_party/libav:gencode",
            providers = [BuildSettingInfo],
        ),
        "_zig": attr.label(
            default = _ZIG,
            allow_single_file = True,
            cfg = "exec",
        ),
        "_zig_all_files_amd64": attr.label(
            default = _ZIG_ALL_FILES_AMD64,
            allow_files = True,
            cfg = "exec",
        ),
        "_zig_all_files_arm64": attr.label(
            default = _ZIG_ALL_FILES_ARM64,
            allow_files = True,
            cfg = "exec",
        ),
        "_zig_ccbin": attr.label(
            default = _ZIG_CCBIN,
            executable = True,
            cfg = "exec",
        ),
        "_tool": attr.label(
            default = "@//third_party/libav:scale_cuda_ptx_tool",
            executable = True,
            cfg = "exec",
        ),
    },
)
