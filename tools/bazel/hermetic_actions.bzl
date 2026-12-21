def _copy_file_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = ["copy", ctx.file.src.path, out.path],
        inputs = [ctx.file.src] + ctx.files.deps,
        outputs = [out],
        mnemonic = "CopyFile",
    )
    return [DefaultInfo(files = depset([out]))]

copy_file = rule(
    implementation = _copy_file_impl,
    attrs = {
        "src": attr.label(allow_single_file = True, mandatory = True),
        "deps": attr.label_list(allow_files = True),
        "out": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _sha256_file_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = ["sha256", ctx.file.src.path, ctx.attr.display_name, out.path],
        inputs = [ctx.file.src],
        outputs = [out],
        mnemonic = "Sha256File",
    )
    return [DefaultInfo(files = depset([out]))]

sha256_file = rule(
    implementation = _sha256_file_impl,
    attrs = {
        "src": attr.label(allow_single_file = True, mandatory = True),
        "display_name": attr.string(mandatory = True),
        "out": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _check_env_file_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = ["check-env", ctx.file.src.path, out.path],
        inputs = [ctx.file.src],
        outputs = [out],
        mnemonic = "CheckEnvFile",
    )
    return [DefaultInfo(files = depset([out]))]

check_env_file = rule(
    implementation = _check_env_file_impl,
    attrs = {
        "src": attr.label(allow_single_file = True, mandatory = True),
        "out": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _write_file_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.write(
        output = out,
        content = ctx.attr.content,
        is_executable = ctx.attr.is_executable,
    )
    return [DefaultInfo(files = depset([out]))]

write_file = rule(
    implementation = _write_file_impl,
    attrs = {
        "content": attr.string(mandatory = True),
        "out": attr.string(mandatory = True),
        "is_executable": attr.bool(default = False),
    },
)

def _strip_binary_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.file._strip,
        arguments = ["--strip-all", "-o", out.path, ctx.file.src.path],
        inputs = [ctx.file.src],
        tools = [ctx.file._strip],
        outputs = [out],
        mnemonic = "StripBinary",
    )
    return [DefaultInfo(files = depset([out]))]

strip_binary = rule(
    implementation = _strip_binary_impl,
    attrs = {
        "src": attr.label(allow_single_file = True, mandatory = True),
        "out": attr.string(mandatory = True),
        "_strip": attr.label(
            default = Label("@llvm//tools:llvm-strip"),
            allow_single_file = True,
            cfg = "exec",
        ),
    },
)

def _apk_layer_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = ["apk-layer", ctx.file.src.path, out.path],
        inputs = [ctx.file.src],
        outputs = [out],
        mnemonic = "ApkLayer",
    )
    return [DefaultInfo(files = depset([out]))]

apk_layer = rule(
    implementation = _apk_layer_impl,
    attrs = {
        "src": attr.label(allow_single_file = True, mandatory = True),
        "out": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _parent_dir(path):
    slash = path.rfind("/")
    return path[:slash] if slash >= 0 else "."

def _protoc_cpp_gen_impl(ctx):
    out_cpp = ctx.actions.declare_file(ctx.attr.out_cpp)
    out_h = ctx.actions.declare_file(ctx.attr.out_h)
    src_root = _parent_dir(_parent_dir(ctx.file.proto.path))
    inc_root = _parent_dir(_parent_dir(_parent_dir(ctx.file.descriptor.path)))
    ruledir = _parent_dir(_parent_dir(out_cpp.path))
    ctx.actions.run(
        executable = ctx.file.protoc,
        arguments = [
            "-I",
            src_root,
            "-I",
            inc_root,
            "--cpp_out=" + ruledir,
            ctx.file.proto.path,
        ],
        inputs = [ctx.file.proto, ctx.file.descriptor],
        tools = [ctx.file.protoc],
        outputs = [out_cpp, out_h],
        mnemonic = "ProtocCppGen",
    )
    return [DefaultInfo(files = depset([out_cpp, out_h]))]

protoc_cpp_gen = rule(
    implementation = _protoc_cpp_gen_impl,
    attrs = {
        "proto": attr.label(allow_single_file = True, mandatory = True),
        "descriptor": attr.label(allow_single_file = True, mandatory = True),
        "protoc": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "out_cpp": attr.string(mandatory = True),
        "out_h": attr.string(mandatory = True),
    },
)

def _protoc_c_gen_impl(ctx):
    out_files = [ctx.actions.declare_file(name) for name in ctx.attr.outs]
    api_root = _parent_dir(_parent_dir(_parent_dir(_parent_dir(ctx.file.api_marker.path))))
    inc_root = _parent_dir(_parent_dir(_parent_dir(ctx.file.protoc_descriptor.path)))
    out_dir = _parent_dir(_parent_dir(_parent_dir(out_files[0].path)))
    args = [
        "-I",
        inc_root,
        "-I",
        api_root,
        "--plugin=protoc-gen-c=" + ctx.file.plugin.path,
        "--c_out=" + out_dir,
    ] + ctx.attr.proto_names
    inputs = ctx.files.protos + [ctx.file.api_marker, ctx.file.protoc_descriptor]
    ctx.actions.run(
        executable = ctx.file.protoc,
        arguments = args,
        inputs = inputs,
        tools = [ctx.file.protoc, ctx.file.plugin],
        outputs = out_files,
        mnemonic = "ProtocCGen",
    )
    return [DefaultInfo(files = depset(out_files))]

protoc_c_gen = rule(
    implementation = _protoc_c_gen_impl,
    attrs = {
        "protos": attr.label_list(allow_files = True, mandatory = True),
        "api_marker": attr.label(allow_single_file = True, mandatory = True),
        "protoc_descriptor": attr.label(allow_single_file = True, mandatory = True),
        "protoc": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "plugin": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "proto_names": attr.string_list(mandatory = True),
        "outs": attr.string_list(mandatory = True),
    },
)

def _capture_output_impl(ctx):
    out = ctx.actions.declare_file(ctx.attr.out)
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = ["capture", out.path, ctx.executable.tool.path] + ctx.attr.args,
        inputs = [ctx.executable.tool],
        outputs = [out],
        mnemonic = "CaptureOutput",
    )
    return [DefaultInfo(files = depset([out]))]

capture_output = rule(
    implementation = _capture_output_impl,
    attrs = {
        "tool": attr.label(executable = True, cfg = "exec", mandatory = True),
        "args": attr.string_list(),
        "out": attr.string(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)

def _nanopb_codegen_impl(ctx):
    out_files = [
        ctx.actions.declare_file(ctx.attr.out_dir + "/" + rel)
        for rel in ctx.attr.outs
    ]
    out_dir = _parent_dir(_parent_dir(_parent_dir(out_files[0].path)))
    proto_root = _parent_dir(_parent_dir(_parent_dir(_parent_dir(ctx.file.proto_marker.path))))
    wkt_root = _parent_dir(_parent_dir(_parent_dir(_parent_dir(ctx.file.wkt_marker.path))))
    args = [
        "nanopb-codegen",
        ctx.file.mode.basename,
        out_dir,
        proto_root,
        wkt_root,
        ctx.file.options.path,
        ctx.file.protoc.path,
        ctx.file.plugin.path,
        ctx.file.qemu.path,
        ctx.file.ld_linux.path,
        ctx.file.libc.path,
        ctx.file.libdl.path,
        ctx.file.libpthread.path,
        ctx.file.libm.path,
        ctx.file.libz.path,
        "--",
    ] + ctx.attr.proto_names
    inputs = ctx.files.protos + ctx.files.generator_files + [ctx.file.options]
    tools = [
        ctx.file.protoc,
        ctx.file.plugin,
        ctx.file.qemu,
        ctx.file.ld_linux,
        ctx.file.libc,
        ctx.file.libdl,
        ctx.file.libpthread,
        ctx.file.libm,
        ctx.file.libz,
    ]
    ctx.actions.run(
        executable = ctx.executable._tool,
        arguments = args,
        inputs = inputs,
        tools = tools,
        outputs = out_files,
        mnemonic = "NanopbCodegen",
    )
    return [DefaultInfo(files = depset(out_files))]

nanopb_codegen = rule(
    implementation = _nanopb_codegen_impl,
    attrs = {
        "protos": attr.label_list(allow_files = True, mandatory = True),
        "generator_files": attr.label_list(allow_files = True, mandatory = True),
        "proto_marker": attr.label(allow_single_file = True, mandatory = True),
        "wkt_marker": attr.label(allow_single_file = True, mandatory = True),
        "options": attr.label(allow_single_file = True, mandatory = True),
        "protoc": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "plugin": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "qemu": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "ld_linux": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "libc": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "libdl": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "libpthread": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "libm": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "libz": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "mode": attr.label(allow_single_file = True, cfg = "exec", mandatory = True),
        "proto_names": attr.string_list(mandatory = True),
        "out_dir": attr.string(mandatory = True),
        "outs": attr.string_list(mandatory = True),
        "_tool": attr.label(
            default = Label("//tools/build_tool:build_tool"),
            executable = True,
            cfg = "exec",
        ),
    },
)
