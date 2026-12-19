def _rust_musl_transition_impl(settings, attr):
    if attr.to_arch not in ("amd64", "arm64"):
        fail("to_arch must be 'amd64' or 'arm64', got %r" % attr.to_arch)
    return {
        "//command_line_option:platforms": "//tools/bazel:linux_%s_musl" % attr.to_arch,
        "//command_line_option:compilation_mode": "opt",
        "//command_line_option:copt": [
            "-fno-sanitize=undefined",
            "-Os",
            "-ffunction-sections",
            "-fdata-sections",
        ],
        "//command_line_option:linkopt": [
            "-fno-sanitize=undefined",
            "-Wl,--gc-sections",
            "-Wl,-s",
            "-Wl,--build-id=none",
        ],
    }

_rust_musl_transition = transition(
    implementation = _rust_musl_transition_impl,
    inputs = [],
    outputs = [
        "//command_line_option:platforms",
        "//command_line_option:compilation_mode",
        "//command_line_option:copt",
        "//command_line_option:linkopt",
    ],
)

def _rust_musl_transition_rule_impl(ctx):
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

rust_musl_transition = rule(
    implementation = _rust_musl_transition_rule_impl,
    executable = True,
    attrs = {
        "target": attr.label(cfg = _rust_musl_transition, mandatory = True),
        "to_arch": attr.string(mandatory = True, values = ["amd64", "arm64"]),
        "out": attr.string(mandatory = True),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
