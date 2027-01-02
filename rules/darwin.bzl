load("@rules_cc//cc/common:cc_info.bzl", "CcInfo")

DarwinSdkInfo = provider(fields = ["root"])

def _darwin_sdk_impl(ctx):
    image = ctx.file.image
    root_marker = ctx.file.root_marker
    pd_root = root_marker.dirname
    out = ctx.actions.declare_directory(ctx.label.name)
    args = ctx.actions.args()
    args.add("sdk")
    args.add("--image", image.path)
    args.add("--pd-root", pd_root)
    args.add("--out", out.path)
    inputs = depset([image, root_marker] + ctx.files.repo_files)
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = [args],
        inputs = inputs,
        outputs = [out],
        mnemonic = "DarwinSdk",
        progress_message = "Assembling Darwin SDK %s" % ctx.label.name,
    )
    return [
        DefaultInfo(files = depset([out])),
        DarwinSdkInfo(root = out),
    ]

darwin_sdk = rule(
    implementation = _darwin_sdk_impl,
    attrs = {
        "image": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "repo_files": attr.label(
            allow_files = True,
            mandatory = True,
        ),
        "root_marker": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "_tool": attr.label(
            default = Label("//tools/darwin_sdk:darwin_sdk"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _macos_arm64_transition_impl(settings, attr):
    return {"//command_line_option:platforms": "//tools/bazel:macos_arm64"}

_macos_arm64_transition = transition(
    implementation = _macos_arm64_transition_impl,
    inputs = [],
    outputs = ["//command_line_option:platforms"],
)

def _single_file(files, predicate, description):
    matches = []
    for file in files:
        if predicate(file.basename):
            matches.append(file)
    if len(matches) != 1:
        fail("expected exactly one %s, found %d" % (description, len(matches)))
    return matches[0]

def _darwin_bundle_impl(ctx):
    sdk_root = ctx.attr.sdk[DarwinSdkInfo].root.path
    sdk_files = ctx.attr.sdk[DefaultInfo].files.to_list()
    rust_lld = _single_file(ctx.files._rust_lld, lambda name: name == "rust-lld", "rust-lld")
    force_loads = []
    archives = []
    link_inputs = []
    for dep in ctx.attr.deps:
        cc = dep[CcInfo]
        for linker_input in cc.linking_context.linker_inputs.to_list():
            link_inputs.extend(linker_input.additional_inputs)
            for library in linker_input.libraries:
                if library.dynamic_library != None:
                    fail("darwin_bundle only links static libraries: %s" % library.dynamic_library.path)
                static_library = library.pic_static_library or library.static_library
                if static_library != None:
                    if library.alwayslink:
                        force_loads.append(static_library)
                    else:
                        archives.append(static_library)
    link_out = ctx.actions.declare_file(ctx.label.name + "/strimserver-output")
    args = ctx.actions.args()
    args.add("-flavor", "darwin")
    args.add("-arch", "arm64")
    args.add_all(["-platform_version", "macos", "14.0", "14.0"])
    args.add("-bundle")
    args.add("-undefined", "dynamic_lookup")
    args.add("-syslibroot", sdk_root)
    args.add("-lSystem")
    args.add("-adhoc_codesign")
    args.add("-S")
    args.add("-o", link_out.path)
    for archive in force_loads:
        args.add("-force_load", archive.path)
    for archive in archives:
        args.add(archive.path)
    inputs = depset(
        [rust_lld] + ctx.files._rust_lld + ctx.files._rust_lib_files + sdk_files + force_loads + archives + link_inputs,
    )
    ctx.actions.run(
        executable = rust_lld,
        arguments = [args],
        inputs = inputs,
        outputs = [link_out],
        mnemonic = "DarwinLink",
        progress_message = "Linking %s" % link_out.short_path,
    )
    bundle_dir = ctx.actions.declare_directory(ctx.attr.bundle_name)
    bundle_args = ctx.actions.args()
    bundle_args.add(bundle_dir.path)
    bundle_args.add(link_out.path)
    bundle_args.add(ctx.file.info_plist.path)
    ctx.actions.run(
        executable = ctx.executable._bundle_tool,
        arguments = [bundle_args],
        inputs = [link_out, ctx.file.info_plist],
        outputs = [bundle_dir],
        mnemonic = "DarwinBundle",
        progress_message = "Assembling %s" % bundle_dir.short_path,
    )
    return [DefaultInfo(files = depset([bundle_dir]))]

darwin_bundle = rule(
    implementation = _darwin_bundle_impl,
    attrs = {
        "bundle_name": attr.string(mandatory = True),
        "deps": attr.label_list(
            cfg = _macos_arm64_transition,
            mandatory = True,
            providers = [CcInfo],
        ),
        "info_plist": attr.label(
            allow_single_file = True,
            mandatory = True,
        ),
        "sdk": attr.label(
            providers = [DarwinSdkInfo],
            mandatory = True,
        ),
        "_bundle_tool": attr.label(
            default = Label("//tools/obs-plugin/bundle_tree:bundle_tree"),
            executable = True,
            cfg = "exec",
        ),
        "_rust_lld": attr.label(
            default = Label("//third_party:rust_lld"),
            allow_files = True,
            cfg = "exec",
        ),
        "_rust_lib_files": attr.label(
            default = Label("//third_party:rust_lld_libs"),
            allow_files = True,
            cfg = "exec",
        ),
        "_allowlist_function_transition": attr.label(
            default = "@bazel_tools//tools/allowlists/function_transition_allowlist",
        ),
    },
)
