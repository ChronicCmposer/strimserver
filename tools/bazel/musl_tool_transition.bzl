"""Rebuilds an external tool target under a hermetic zig-musl platform.

stackctl's own MODULE.bazel registers @zig_sdk's musl C toolchains, but bzlmod
only honors `register_toolchains` in the ROOT module. Built as a dependency of
this repo, @stackctl would therefore fall back to the host C++ toolchain
(e.g. /usr/bin/gcc). This transition forces the dependency's binary onto
//tools/bazel:linux_<arch>_musl, which selects the same
@zig_sdk//libc_aware/toolchain:linux_<arch>_musl that upstream registers, so
the tool is compiled hermetically instead of with the host compiler.

The underlying target's runfiles are forwarded unchanged so a transitioned
binary (whose own `data` runfiles, e.g. VERSION, it still needs at runtime)
can be dropped straight into another rule's `data`.
"""

def _musl_tool_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": "//tools/bazel:linux_%s_musl" % attr.to_arch,
    }

_musl_tool_transition = transition(
    implementation = _musl_tool_transition_impl,
    inputs = [],
    outputs = ["//command_line_option:platforms"],
)

def _musl_tool_transition_rule_impl(ctx):
    target = ctx.attr.target[0]
    out = ctx.actions.declare_file(ctx.attr.out)
    # The target is a binary; mark the exposed symlink executable so `bazel run`
    # accepts this target as runnable.
    ctx.actions.symlink(
        output = out,
        target_file = target[DefaultInfo].files.to_list()[0],
        is_executable = True,
    )
    return [
        DefaultInfo(
            files = depset([out]),
            executable = out,
            runfiles = target[DefaultInfo].default_runfiles,
        ),
    ]

musl_tool_transition = rule(
    implementation = _musl_tool_transition_rule_impl,
    executable = True,
    attrs = {
        "target": attr.label(
            cfg = _musl_tool_transition,
            mandatory = True,
            doc = "The binary target to rebuild under the zig musl platform.",
        ),
        "to_arch": attr.string(
            mandatory = True,
            values = ["amd64", "arm64"],
            doc = "The linux target architecture to build under.",
        ),
        "out": attr.string(
            mandatory = True,
            doc = "The symlink basename exposed as this rule's default output.",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    doc = "Rebuild `target` under //tools/bazel:linux_<to_arch>_musl.",
)
