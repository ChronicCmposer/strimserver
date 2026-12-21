load("//third_party/qemu:overlays.bzl", "QEMU_OVERLAYS")

_PIN = Label("//third_party/qemu:pin.json")
_HEX_DIGITS = "0123456789abcdef"

def _require_string(obj, field, where):
    value = obj.get(field)
    if type(value) != "string" or value == "":
        fail("{}: missing required string field {!r}".format(where, field))
    return value

def _is_lower_hex(value):
    if len(value) != 64:
        return False
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))
    where = "third_party/qemu/pin.json"
    name = _require_string(pin, "name", where)
    if name != "qemu":
        fail("{}: name {!r} must be 'qemu'".format(where, name))
    version = _require_string(pin, "version", where)
    upstream = _require_string(pin, "upstream", where)
    expected_upstream = "https://download.qemu.org/qemu-{}.tar.xz".format(version)
    if upstream != expected_upstream:
        fail("{}: upstream {!r} must be {!r}".format(where, upstream, expected_upstream))
    sha256 = _require_string(pin, "sha256", where)
    if not _is_lower_hex(sha256):
        fail("{}: sha256 {!r} is not 64 lowercase hex digits".format(where, sha256))
    strip_prefix = _require_string(pin, "strip_prefix", where)
    expected_strip = "{}-{}".format(name, version)
    if strip_prefix != expected_strip:
        fail("{}: strip_prefix {!r} must be {!r}".format(where, strip_prefix, expected_strip))
    return upstream, sha256, strip_prefix

def _verify_layout(ctx):
    for required in [
        "BUILD.bazel",
        "sources.bzl",
        "config-host.h",
        "x86_64-linux-user-config-target.h",
        "decode-insns.c.inc",
        "syscall_64_nr.h",
        "vdso.c.inc",
        "gdbstub/gdbstub-xml.c",
        "qapi/qapi-types.h",
        "qapi/qapi-types.c",
        "trace/trace-root.h",
        "trace/trace-root.c",
        "include/qemu/osdep.h",
        "linux-user/syscall.c",
        "linux-user/linuxload.c",
    ]:
        if not ctx.path(required).exists:
            fail("@{}: required file missing: {}".format(ctx.name, required))
    if "prepend_workdir_if_relative" not in ctx.read("linux-user/syscall.c"):
        fail("@{}: linux-user/syscall.c is missing the buildkit-direct-execve patch".format(ctx.name))
    if "load_script" not in ctx.read("linux-user/linuxload.c"):
        fail("@{}: linux-user/linuxload.c is missing the shebang patch".format(ctx.name))

def _qemu_archive_impl(ctx):
    url, sha256, strip_prefix = _parse_pin(ctx)
    ctx.download_and_extract(
        url = url,
        sha256 = sha256,
        stripPrefix = strip_prefix,
    )
    for patch in ctx.attr.patches:
        ctx.patch(patch, strip = ctx.attr.patch_strip)
    for dest, label in QEMU_OVERLAYS.items():
        ctx.file(dest, ctx.read(Label(label)))
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))
    ctx.file("REPO.bazel", "")
    _verify_layout(ctx)
    return ctx.repo_metadata(reproducible = True)

qemu_archive = repository_rule(
    implementation = _qemu_archive_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
        "build_file": attr.label(
            default = Label("//third_party/qemu:BUILD.qemu"),
            allow_single_file = True,
        ),
        "patches": attr.label_list(default = []),
        "patch_strip": attr.int(default = 1),
    },
)
