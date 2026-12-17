"""Starlark rule that runs the Go converter to emit the CA certificate bundle."""

def _certificate_bundle_impl(ctx):
    out = ctx.actions.declare_file(ctx.label.name)
    ctx.actions.run(
        executable = ctx.executable.tool,
        arguments = [ctx.file.src.path, out.path],
        inputs = [ctx.file.src],
        outputs = [out],
        tools = [ctx.attr.tool[DefaultInfo].files_to_run],
        mnemonic = "CertBundle",
    )
    return [DefaultInfo(files = depset([out]))]

certificate_bundle = rule(
    implementation = _certificate_bundle_impl,
    attrs = {
        "src": attr.label(allow_single_file = True, mandatory = True),
        "tool": attr.label(executable = True, cfg = "exec", mandatory = True),
    },
    doc = "Converts a pinned certdata.txt into a trust-filtered PEM bundle.",
)
