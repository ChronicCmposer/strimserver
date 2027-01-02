def _macos_arm64_transition_impl(settings, attr):
    return {"//command_line_option:platforms": "//tools/bazel:macos_arm64"}

_macos_arm64_transition = transition(
    implementation = _macos_arm64_transition_impl,
    inputs = [],
    outputs = ["//command_line_option:platforms"],
)

def _macos_deployment_package_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    deploy_files = ctx.files.deploy_binary
    obs_files = ctx.files.obs_bundle
    if len(deploy_files) != 1:
        fail("deploy_binary must produce exactly one file")
    if len(obs_files) != 1:
        fail("obs_bundle must produce exactly one tree artifact")
    args = ctx.actions.args()
    args.add("build")
    args.add(out.path)
    args.add(deploy_files[0].path)
    args.add(obs_files[0].path)
    args.add(ctx.file.streamdeck_tar.path)
    ctx.actions.run(
        executable = ctx.executable._packager,
        arguments = [args],
        inputs = deploy_files + obs_files + [ctx.file.streamdeck_tar],
        tools = [ctx.executable._packager],
        outputs = [out],
        mnemonic = "MacOSDeploymentPackage",
        progress_message = "Packaging macOS deployment %s" % out.short_path,
    )
    return [DefaultInfo(files = depset([out]))]

macos_deployment_package = rule(
    implementation = _macos_deployment_package_impl,
    attrs = {
        "deploy_binary": attr.label(
            allow_files = True,
            mandatory = True,
            cfg = _macos_arm64_transition,
        ),
        "obs_bundle": attr.label(
            allow_files = True,
            mandatory = True,
            cfg = _macos_arm64_transition,
        ),
        "streamdeck_tar": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "out": attr.string(mandatory = True),
        "_packager": attr.label(
            default = Label("//tools/strimserver-deploy/packager:packager"),
            executable = True,
            cfg = "exec",
        ),
        "_allowlist_function_transition": attr.label(
            default = Label("@bazel_tools//tools/allowlists/function_transition_allowlist"),
        ),
    },
)
