def _node_runtime_impl(ctx):
    out = ctx.actions.declare_directory(ctx.attr.out)
    args = ctx.actions.args()
    args.add(out.path)
    args.add(ctx.file.node.path)
    args.add(ctx.file.loader.path)
    args.add_all(ctx.files.libs)

    inputs = depset(
        [ctx.file.node, ctx.file.loader],
        transitive = [depset(ctx.files.libs)],
    )
    ctx.actions.run(
        executable = ctx.executable._runtime_tree,
        inputs = inputs,
        outputs = [out],
        arguments = [args],
        mnemonic = "StreamdeckNodeRuntime",
    )
    return [DefaultInfo(
        files = depset([out]),
        runfiles = ctx.runfiles(files = [out]),
    )]

node_runtime = rule(
    implementation = _node_runtime_impl,
    attrs = {
        "node": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "loader": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "libs": attr.label_list(
            allow_files = True,
            mandatory = True,
        ),
        "out": attr.string(mandatory = True),
        "_runtime_tree": attr.label(
            default = Label("//tools/streamdeck-node:runtime_tree"),
            executable = True,
            cfg = "exec",
        ),
    },
)
