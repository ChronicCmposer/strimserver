_PIN = Label("//third_party/debian:pin.json")
_ARCHES = ["amd64", "arm64"]
_HEX_DIGITS = "0123456789abcdef"

_ROOT_BUILD = """package(default_visibility = ["//visibility:public"])

config_setting(
    name = "linux_amd64",
    constraint_values = [
        "@platforms//os:linux",
        "@platforms//cpu:x86_64",
    ],
)

config_setting(
    name = "linux_arm64",
    constraint_values = [
        "@platforms//os:linux",
        "@platforms//cpu:aarch64",
    ],
)
"""

_ARCH_BUILD = """package(default_visibility = ["//visibility:public"])

filegroup(
    name = "data",
    srcs = glob(["**"], exclude = ["BUILD.bazel"]),
)
"""

def _package_build(name):
    return """package(default_visibility = ["//visibility:public"])

alias(
    name = "data",
    actual = select({
        "//:linux_amd64": "//%s/amd64:data",
        "//:linux_arm64": "//%s/arm64:data",
    }),
)
""" % (name, name)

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
    where = "third_party/debian/pin.json"
    name = _require_string(pin, "name", where)
    if name != "debian-donors":
        fail("{}: name {!r} must be 'debian-donors'".format(where, name))
    snapshot = _require_string(pin, "snapshot", where)
    version = _require_string(pin, "version", where)
    if version != snapshot:
        fail("{}: version {!r} must equal snapshot {!r}".format(where, version, snapshot))
    upstream = _require_string(pin, "upstream", where)
    expected_upstream = "https://snapshot.debian.org/archive/debian/" + snapshot
    if upstream != expected_upstream:
        fail("{}: upstream {!r} must be {!r}".format(where, upstream, expected_upstream))
    packages = pin.get("packages")
    if type(packages) != "dict" or len(packages) == 0:
        fail("{}: packages must be a non-empty object".format(where))
    return snapshot, packages

def _validate_package(name, entry, snapshot):
    where = "third_party/debian/pin.json:{}".format(name)
    version = _require_string(entry, "version", where)
    for arch in _ARCHES:
        spec = entry.get(arch)
        if type(spec) != "dict":
            fail("{}: missing arch {!r}".format(where, arch))
        url = _require_string(spec, "url", where + ":" + arch)
        prefix = "https://snapshot.debian.org/archive/debian/{}/".format(snapshot)
        if not url.startswith(prefix):
            fail("{}: url {!r} is not under snapshot {}".format(where, url, snapshot))
        expected_base = "{}_{}_{}.deb".format(name, version, arch)
        if url.split("/")[-1] != expected_base:
            fail("{}: url basename must be {!r}".format(where, expected_base))
        sha256 = _require_string(spec, "sha256", where + ":" + arch)
        if not _is_lower_hex(sha256, 64):
            fail("{}: sha256 {!r} is not 64 lowercase hex digits".format(where, sha256))

def _debian_donors_impl(ctx):
    snapshot, packages = _parse_pin(ctx)
    for pkg in packages:
        _validate_package(pkg, packages[pkg], snapshot)
    for pkg in packages:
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
            ctx.extract(data_member, output = "{}/{}".format(pkg, arch))
            ctx.delete(deb)
            ctx.delete(parts)
        ctx.file("{}/BUILD.bazel".format(pkg), _package_build(pkg))
        for arch in _ARCHES:
            ctx.file("{}/{}/BUILD.bazel".format(pkg, arch), _ARCH_BUILD)
    ctx.file("BUILD.bazel", _ROOT_BUILD)
    return ctx.repo_metadata(reproducible = True)

debian_donors = repository_rule(
    implementation = _debian_donors_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
    },
)
