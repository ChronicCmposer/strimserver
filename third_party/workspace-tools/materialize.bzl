"""Materialize a pinned workspace-tools executable at a stable bazel-bin path."""


def _materialize_executable_impl(ctx):
    src = ctx.file.src
    out = ctx.outputs.executable
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = ["copy", src.path, out.path],
        inputs = [src],
        outputs = [out],
        mnemonic = "MaterializeWorkspaceTool",
    )
    return [DefaultInfo(files = depset([out]), executable = out)]


materialize_executable = rule(
    implementation = _materialize_executable_impl,
    executable = True,
    attrs = {
        "src": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
    doc = "Copies one pinned executable to the target's fixed bazel-bin output path.",
)


def _unsupported_platform_impl(ctx):
    fail("third_party/workspace-tools: no pinned workspace-tools archive matches this platform; add a pin for the requested architecture.")


unsupported_platform = rule(
    implementation = _unsupported_platform_impl,
    doc = "Fails at analysis time when no pinned workspace-tools archive matches the configuration architecture.",
)
