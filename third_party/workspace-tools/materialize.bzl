"""Materialize a pinned workspace-tools executable at a stable bazel-bin path."""


def _materialize_executable_impl(ctx):
    src = ctx.file.src
    out = ctx.outputs.executable
    ctx.actions.run_shell(
        inputs = [src],
        outputs = [out],
        command = 'cp -f "$1" "$2" && chmod 0755 "$2"',
        arguments = [src.path, out.path],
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
    },
    doc = "Copies one pinned executable to the target's fixed bazel-bin output path.",
)


def _unsupported_platform_impl(ctx):
    fail("third_party/workspace-tools: no pinned workspace-tools archive matches this platform; add a pin for the requested architecture.")


unsupported_platform = rule(
    implementation = _unsupported_platform_impl,
    doc = "Fails at analysis time when no pinned workspace-tools archive matches the configuration architecture.",
)
