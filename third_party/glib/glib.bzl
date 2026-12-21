_PIN = Label("//third_party/glib:pin.json")
_ARCH = "arm64"
_HEX_DIGITS = "0123456789abcdef"

_REQUIRED_PACKAGES = [
    "libgio-2.0-dev",
    "libpcre2-dev",
    "libsysprof-capture-4-dev",
]

_REQUIRED_PATHS = [
    "include/glib.h",
    "include/glib/gversionmacros.h",
    "glibconfig/glibconfig.h",
    "lib/libglib-2.0.a",
    "pcre2/include/pcre2.h",
    "lib/libpcre2-8.a",
    "sysprof/include/sysprof-capture.h",
    "lib/libsysprof-capture-4.a",
    "licenses/libgio-2.0-dev/copyright",
    "licenses/libpcre2-dev/copyright",
    "licenses/libsysprof-capture-4-dev/copyright",
]

_KEEP_LIBS = [
    "libglib-2.0.a",
    "libpcre2-8.a",
    "libsysprof-capture-4.a",
]

_ROOT_BUILD = """load("@rules_cc//cc:defs.bzl", "cc_library")

package(default_visibility = ["//visibility:public"])

filegroup(
    name = "licenses",
    srcs = glob(["licenses/**"]),
)

filegroup(
    name = "static_archives",
    srcs = [
        "lib/libglib-2.0.a",
        "lib/libpcre2-8.a",
        "lib/libsysprof-capture-4.a",
    ],
)

cc_library(
    name = "glib_headers",
    hdrs = glob(["include/**"]) + ["glibconfig/glibconfig.h"],
    includes = [
        "include",
        "glibconfig",
    ],
    defines = ["GLIB_STATIC_COMPILATION"],
    target_compatible_with = [
        "@platforms//cpu:aarch64",
        "@platforms//os:linux",
    ],
)

cc_library(
    name = "pcre2_8",
    srcs = ["lib/libpcre2-8.a"],
    hdrs = glob(["pcre2/include/**"]),
    includes = ["pcre2/include"],
    target_compatible_with = [
        "@platforms//cpu:aarch64",
        "@platforms//os:linux",
    ],
)

cc_library(
    name = "sysprof_capture_4",
    srcs = ["lib/libsysprof-capture-4.a"],
    hdrs = glob(["sysprof/include/**"]),
    includes = ["sysprof/include"],
    target_compatible_with = [
        "@platforms//cpu:aarch64",
        "@platforms//os:linux",
    ],
)

cc_library(
    name = "glib",
    srcs = ["lib/libglib-2.0.a"],
    linkopts = [
        "-latomic",
        "-lm",
        "-pthread",
    ],
    target_compatible_with = [
        "@platforms//cpu:aarch64",
        "@platforms//os:linux",
    ],
    deps = [
        ":glib_headers",
        ":pcre2_8",
        ":sysprof_capture_4",
    ],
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
    where = "third_party/glib/pin.json"
    name = _require_string(pin, "name", where)
    if name != "glib":
        fail("{}: name {!r} must be 'glib'".format(where, name))
    version = _require_string(pin, "version", where)
    snapshot = _require_string(pin, "snapshot", where)
    upstream = _require_string(pin, "upstream", where)
    expected_upstream = "https://snapshot.debian.org/archive/debian/" + snapshot
    if upstream != expected_upstream:
        fail("{}: upstream {!r} must be {!r}".format(where, upstream, expected_upstream))
    arch = _require_string(pin, "arch", where)
    if arch != _ARCH:
        fail("{}: arch {!r} must be {!r}".format(where, arch, _ARCH))
    packages = pin.get("packages")
    if type(packages) != "dict" or len(packages) == 0:
        fail("{}: packages must be a non-empty object".format(where))
    return version, snapshot, packages

def _validate_package(name, entry, snapshot):
    where = "third_party/glib/pin.json:{}".format(name)
    version = _require_string(entry, "version", where)
    url = _require_string(entry, "url", where)
    prefix = "https://snapshot.debian.org/archive/debian/{}/".format(snapshot)
    if not url.startswith(prefix):
        fail("{}: url {!r} is not under snapshot {}".format(where, url, snapshot))
    expected_base = "{}_{}_{}.deb".format(name, version, _ARCH)
    if url.split("/")[-1] != expected_base:
        fail("{}: url basename must be {!r}".format(where, expected_base))
    sha256 = _require_string(entry, "sha256", where)
    if not _is_lower_hex(sha256, 64):
        fail("{}: sha256 {!r} is not 64 lowercase hex digits".format(where, sha256))

def _extract_data_member(ctx, pkg, spec):
    deb = pkg + ".deb"
    parts = pkg + ".parts"
    ctx.download(
        url = spec["url"],
        output = deb,
        sha256 = spec["sha256"],
    )
    ctx.extract(deb, output = parts)
    data_member = None
    for child in ctx.path(parts).readdir():
        if child.basename.startswith("data.tar"):
            data_member = str(child)
            break
    if data_member == None:
        fail("@{}: no data.tar member for {}".format(ctx.name, pkg))
    return data_member, [deb, parts]

def _verify_layout(ctx):
    for required in _REQUIRED_PATHS:
        if not ctx.path(required).exists:
            fail(
                "@{}: GLib package layout is missing {}".format(
                    ctx.name,
                    required,
                ),
            )

def _glib_impl(ctx):
    version, snapshot, packages = _parse_pin(ctx)
    for pkg in packages:
        if pkg not in _REQUIRED_PACKAGES:
            fail("third_party/glib/pin.json: unexpected package {!r}".format(pkg))
        _validate_package(pkg, packages[pkg], snapshot)
    for pkg in _REQUIRED_PACKAGES:
        if pkg not in packages:
            fail("third_party/glib/pin.json: missing required package {!r}".format(pkg))
    if packages["libgio-2.0-dev"]["version"] != version:
        fail(
            "third_party/glib/pin.json: libgio-2.0-dev version {!r} must equal glib version {!r}".format(
                packages["libgio-2.0-dev"]["version"],
                version,
            ),
        )

    members = {}
    cleanup = []
    for pkg in _REQUIRED_PACKAGES:
        data_member, paths = _extract_data_member(ctx, pkg, packages[pkg])
        members[pkg] = data_member
        cleanup.extend(paths)

    glib_dev = members["libgio-2.0-dev"]
    pcre2_dev = members["libpcre2-dev"]
    sysprof_dev = members["libsysprof-capture-4-dev"]

    ctx.extract(glib_dev, output = "include", stripPrefix = "usr/include/glib-2.0")
    ctx.extract(glib_dev, output = "glibconfig", stripPrefix = "usr/lib/aarch64-linux-gnu/glib-2.0/include")
    ctx.extract(glib_dev, output = "lib", stripPrefix = "usr/lib/aarch64-linux-gnu")
    ctx.extract(glib_dev, output = "licenses/libgio-2.0-dev", stripPrefix = "usr/share/doc/libgio-2.0-dev")

    ctx.extract(pcre2_dev, output = "pcre2/include", stripPrefix = "usr/include")
    ctx.extract(pcre2_dev, output = "lib", stripPrefix = "usr/lib/aarch64-linux-gnu")
    ctx.extract(pcre2_dev, output = "licenses/libpcre2-dev", stripPrefix = "usr/share/doc/libpcre2-dev")

    ctx.extract(sysprof_dev, output = "sysprof/include", stripPrefix = "usr/include/sysprof-6")
    ctx.extract(sysprof_dev, output = "lib", stripPrefix = "usr/lib/aarch64-linux-gnu")
    ctx.extract(sysprof_dev, output = "licenses/libsysprof-capture-4-dev", stripPrefix = "usr/share/doc/libsysprof-capture-4-dev")

    for entry in ctx.path("lib").readdir():
        if entry.basename not in _KEEP_LIBS:
            ctx.delete(str(entry))
    for path in cleanup:
        ctx.delete(path)

    _verify_layout(ctx)

    ctx.file("BUILD.bazel", _ROOT_BUILD)
    ctx.file("REPO.bazel", "")
    return ctx.repo_metadata(reproducible = True)

glib = repository_rule(
    implementation = _glib_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
    },
)
