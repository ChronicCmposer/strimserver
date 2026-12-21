"""Rebuilds a target under the hermetic LLVM aarch64 platform.

The pinned `@qemu` binary targets `@llvm//constraints/libc:gnu.2.41` and uses
the hermetic LLVM toolchain plus the arm64 sysroot. Genrule tools are evaluated
under the exec platform, whose default host platform does not carry that
constraint, so consumers wrap the target in this transition to force the
`//tools/bazel:linux_arm64_hermetic_llvm` platform and expose an executable
symlink.
"""

_HERMETIC_LLVM_PLATFORM = "//tools/bazel:linux_arm64_hermetic_llvm"

def _hermetic_llvm_tool_transition_impl(settings, attr):
    return {
        "//command_line_option:platforms": _HERMETIC_LLVM_PLATFORM,
        "//command_line_option:compilation_mode": "fastbuild",
    }

_hermetic_llvm_tool_transition = transition(
    implementation = _hermetic_llvm_tool_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
    ],
)

def _hermetic_llvm_tool_transition_rule_impl(ctx):
    target = ctx.attr.target[0]
    out = ctx.actions.declare_file(ctx.attr.out)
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

hermetic_llvm_tool_transition = rule(
    implementation = _hermetic_llvm_tool_transition_rule_impl,
    executable = True,
    attrs = {
        "target": attr.label(
            cfg = _hermetic_llvm_tool_transition,
            mandatory = True,
            doc = "The binary target to rebuild under the hermetic LLVM platform.",
        ),
        "out": attr.string(
            mandatory = True,
            doc = "The symlink basename exposed as this rule's default output.",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
    doc = "Rebuild `target` under //tools/bazel:linux_arm64_hermetic_llvm.",
)
