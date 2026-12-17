"""Build provenance rule: renders version and commit from Bazel's stable-status file.

Provenance is read only from `ctx.info_file` (the stable-status file). The rule
never reads action environment variables, so callers must wire `STABLE_GIT_TAG`
and `STABLE_GIT_COMMIT` through Bazel's workspace status command rather than
`--action_env`.
"""

def _build_info_impl(ctx):
    mode = ctx.attr.mode
    template = ctx.file.template

    if mode == "streamdeck-manifest":
        if template == None:
            fail("build_info: mode 'streamdeck-manifest' requires a template")
    elif template != None:
        fail("build_info: template is only valid for mode 'streamdeck-manifest'")

    out = ctx.actions.declare_file(ctx.attr.out)
    args = ctx.actions.args()
    args.add(ctx.info_file.path)
    args.add(mode)
    args.add(out.path)

    inputs = [ctx.info_file]
    if template != None:
        args.add(template.path)
        inputs.append(template)

    ctx.actions.run(
        executable = ctx.executable._writer,
        arguments = [args],
        inputs = inputs,
        outputs = [out],
        mnemonic = "BuildInfo",
        progress_message = "Generating build info %{output}",
    )

    return [DefaultInfo(files = depset([out]))]

build_info = rule(
    implementation = _build_info_impl,
    doc = "Generates a build provenance source file from Bazel's stable-status file.",
    attrs = {
        "out": attr.string(
            mandatory = True,
            doc = "Output file name, relative to the package directory.",
        ),
        "mode": attr.string(
            mandatory = True,
            values = [
                "go",
                "c",
                "rust",
                "streamdeck-ts",
                "streamdeck-manifest",
            ],
            doc = "Generator output format.",
        ),
        "template": attr.label(
            allow_single_file = True,
            doc = "Template file, required only for mode 'streamdeck-manifest'.",
        ),
        "_writer": attr.label(
            default = Label("//tools/build_info:build_info_writer"),
            executable = True,
            cfg = "exec",
        ),
    },
)
