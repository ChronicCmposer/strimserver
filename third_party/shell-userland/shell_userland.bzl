_PIN = Label("//third_party/shell-userland:pin.json")
_ARCHES = ["amd64", "arm64"]
_PACKAGES = ["bash-static", "busybox-static"]
_BINARIES = {
    "bash-static": "usr/bin/bash-static",
    "busybox-static": "usr/bin/busybox",
}
_HEX_DIGITS = "0123456789abcdef"

_ROOT_BUILD = """package(default_visibility = ["//visibility:public"])
"""

_ARCH_BUILD = """package(default_visibility = ["//visibility:public"])

filegroup(
    name = "bin",
    srcs = ["{binary}"],
)
"""

def _require_string(obj, field, where):
    value = obj.get(field)
    if type(value) != "string" or value == "":
        fail("{}: missing required string field {!r}".format(where, field))
    return value

def _is_lower_hex(value, length):
    if len(value) != length:
        return False
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))
    where = "third_party/shell-userland/pin.json"
    name = _require_string(pin, "name", where)
    if name != "shell-userland":
        fail("{}: name {!r} must be 'shell-userland'".format(where, name))
    version = _require_string(pin, "version", where)
    snapshot = _require_string(pin, "snapshot", where)
    if version != snapshot:
        fail("{}: version {!r} must equal snapshot {!r}".format(where, version, snapshot))
    upstream = _require_string(pin, "upstream", where)
    expected_upstream = "https://snapshot.debian.org/archive/debian/" + snapshot
    if upstream != expected_upstream:
        fail("{}: upstream {!r} must be {!r}".format(where, upstream, expected_upstream))
    if pin.get("test_only") != True:
        fail("{}: test_only must be true".format(where))
    packages = pin.get("packages")
    if type(packages) != "dict" or len(packages) != len(_PACKAGES):
        fail("{}: packages must contain exactly {}".format(where, _PACKAGES))
    for pkg in _PACKAGES:
        if pkg not in packages:
            fail("{}: missing package {!r}".format(where, pkg))
    return snapshot, packages

def _validate_package(name, entry, snapshot):
    where = "third_party/shell-userland/pin.json:{}".format(name)
    _require_string(entry, "version", where)
    binary = _require_string(entry, "binary", where)
    if binary != _BINARIES[name]:
        fail("{}: binary {!r} must be {!r}".format(where, binary, _BINARIES[name]))
    for arch in _ARCHES:
        spec = entry.get(arch)
        if type(spec) != "dict":
            fail("{}: missing arch {!r}".format(where, arch))
        url = _require_string(spec, "url", where + ":" + arch)
        prefix = "https://snapshot.debian.org/archive/debian/{}/".format(snapshot)
        if not url.startswith(prefix):
            fail("{}: url {!r} is not under snapshot {}".format(where, url, snapshot))
        expected_base = "{}_{}_{}.deb".format(name, entry["version"], arch)
        if url.split("/")[-1] != expected_base:
            fail("{}: url basename must be {!r}".format(where, expected_base))
        sha256 = _require_string(spec, "sha256", where + ":" + arch)
        if not _is_lower_hex(sha256, 64):
            fail("{}: sha256 {!r} is not 64 lowercase hex digits".format(where, sha256))

def _shell_userland_repo_impl(ctx):
    snapshot, packages = _parse_pin(ctx)
    for pkg in _PACKAGES:
        _validate_package(pkg, packages[pkg], snapshot)
    for pkg in _PACKAGES:
        entry = packages[pkg]
        for arch in _ARCHES:
            spec = entry[arch]
            deb = "debs/{}_{}.deb".format(pkg, arch)
            ctx.download(
                url = spec["url"],
                output = deb,
                sha256 = spec["sha256"],
            )
            parts = "parts/{}_{}".format(pkg, arch)
            ctx.extract(deb, output = parts)
            data_member = None
            for child in ctx.path(parts).readdir():
                if child.basename.startswith("data.tar"):
                    data_member = str(child)
                    break
            if data_member == None:
                fail("@{}: no data.tar member in {}".format(ctx.name, spec["url"]))
            out = "{}/{}".format(pkg, arch)
            ctx.extract(data_member, output = out)
            expected = "{}/{}/{}".format(pkg, arch, entry["binary"])
            if not ctx.path(expected).exists:
                fail("@{}: extracted {} is missing {}".format(ctx.name, spec["url"], expected))
            ctx.delete(deb)
            ctx.delete(parts)
            ctx.file(out + "/BUILD.bazel", _ARCH_BUILD.format(binary = entry["binary"]))
    ctx.file("BUILD.bazel", _ROOT_BUILD)
    return ctx.repo_metadata(reproducible = True)

_shell_userland_repo = repository_rule(
    implementation = _shell_userland_repo_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
    },
)

def _shell_userland_extension_impl(module_ctx):
    _shell_userland_repo(
        name = "shell_userland",
        pin = _PIN,
    )

shell_userland = module_extension(
    implementation = _shell_userland_extension_impl,
)

def _shell_userland_bin_impl(ctx):
    seen = {"bash": True, "busybox": True}
    for alias in ctx.attr.bash_aliases:
        if alias == "" or "/" in alias or seen.get(alias, False):
            fail("invalid or duplicate bash alias {!r}".format(alias))
        seen[alias] = True
    for applet in ctx.attr.applets:
        if applet == "" or "/" in applet or seen.get(applet, False):
            fail("invalid or duplicate applet {!r}".format(applet))
        seen[applet] = True
    bash = ctx.actions.declare_file("bin/bash")
    ctx.actions.symlink(output = bash, target_file = ctx.file.bash, is_executable = True)
    busybox = ctx.actions.declare_file("bin/busybox")
    ctx.actions.symlink(output = busybox, target_file = ctx.file.busybox, is_executable = True)
    files = [bash, busybox]
    for alias in ctx.attr.bash_aliases:
        out = ctx.actions.declare_symlink("bin/" + alias)
        ctx.actions.symlink(output = out, target_path = "bash")
        files.append(out)
    for applet in ctx.attr.applets:
        out = ctx.actions.declare_symlink("bin/" + applet)
        ctx.actions.symlink(output = out, target_path = "busybox")
        files.append(out)
    return [DefaultInfo(files = depset(files), runfiles = ctx.runfiles(files = files))]

shell_userland_bin = rule(
    implementation = _shell_userland_bin_impl,
    attrs = {
        "bash": attr.label(allow_single_file = True, mandatory = True),
        "busybox": attr.label(allow_single_file = True, mandatory = True),
        "bash_aliases": attr.string_list(default = ["sh"]),
        "applets": attr.string_list(default = []),
    },
)

def _unsupported_platform_impl(ctx):
    fail("third_party/shell-userland: no pinned static shell userland for this target platform")

unsupported_platform = rule(
    implementation = _unsupported_platform_impl,
)
