"""Module extension for the pinned libaws source archive.

pin.json is the single source of truth for the archive's name, version, URL,
sha256 and strip behavior. Consumers pin GitHub's auto-generated source archive
for a specific libaws commit; the archive has a top-level `libaws-<commit>/`
directory, so strip_prefix must name that directory.

The generated external repository renders its own root BUILD.bazel from code:
it preserves libaws's source filegroups and include library, exports the
public build metadata, and instantiates libaws_cc_library with the consumer's
@curl and @yyjson targets. There is no overlay and no second copy of sources.

Consumers wire this into MODULE.bazel:

    libaws = use_extension(
        "//third_party/libaws:libaws-module-extension.bzl",
        "libaws",
    )
    libaws.archive(name = "libaws")
    use_repo(libaws, "libaws")

Consumers then depend on //third_party/libaws:libaws (the C library) or
//third_party/libaws:libaws_rs (the std-only Rust wrapper over it).
"""

_PIN = Label("//third_party/libaws:pin.json")
_HEX_DIGITS = "0123456789abcdef"

def _require_string(pin, field):
    value = pin.get(field)
    if value == None or type(value) != "string":
        fail("third_party/libaws/pin.json: missing or non-string field %r" % field)
    return value

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))

    for field in ["name", "version", "upstream", "sha256", "strip_prefix"]:
        _require_string(pin, field)
    if pin["name"] != "libaws":
        fail("third_party/libaws/pin.json: name %r must be 'libaws'" % pin["name"])
    if pin["version"] not in ["0.1.0", "0.1.1", "0.1.2", "0.1.3"]:
        fail("third_party/libaws/pin.json: unsupported libaws version %r" % pin["version"])

    upstream = pin["upstream"]
    if not (upstream.startswith("https://") or upstream.startswith("file:///")):
        fail("third_party/libaws/pin.json: upstream %r must be https:// or a local file:/// artifact pin" % upstream)
    if upstream.startswith("file:///") and pin.get("temporary_local_pin") != True:
        fail("third_party/libaws/pin.json: file:// URLs are allowed only for a marked temporary local pin")

    sha256 = pin["sha256"]
    if len(sha256) != 64:
        fail("third_party/libaws/pin.json: sha256 %r is not 64 hex digits" % sha256)
    for ch in sha256.elems():
        if ch not in _HEX_DIGITS:
            fail("third_party/libaws/pin.json: sha256 %r is not lowercase hex" % sha256)

    strip_prefix = pin["strip_prefix"]
    if strip_prefix != "":
        if strip_prefix.startswith("/") or "\\" in strip_prefix:
            fail("third_party/libaws/pin.json: strip_prefix %r must be empty or a relative POSIX path" % strip_prefix)
        for part in strip_prefix.split("/"):
            if part == "..":
                fail("third_party/libaws/pin.json: strip_prefix %r must not contain '..'" % strip_prefix)
    return pin

def _render_build_file():
    return """load("@rules_cc//cc:defs.bzl", "cc_library")
load("//:libaws.bzl", "libaws_cc_library")

package(default_visibility = ["//visibility:public"])

filegroup(
    name = "c_srcs",
    srcs = glob(["core/c/src/**/*.c"]),
)

filegroup(
    name = "rust_srcs",
    srcs = glob(["core/rust/src/**/*.rs"]),
)

cc_library(
    name = "c_includes",
    hdrs = glob(["core/c/include/libaws/**/*.h"]),
    includes = ["core/c/include"],
)

exports_files([
    "COMPATIBILITY.md",
    "compat.bzl",
    "libaws.bzl",
    "VERSION",
])

libaws_cc_library(
    name = "libaws_c",
    curl = "@curl//:curl",
    yyjson = "@yyjson//:yyjson",
)
"""

def _libaws_archive_impl(ctx):
    pin = _parse_pin(ctx)

    ctx.download_and_extract(
        url = pin["upstream"],
        sha256 = pin["sha256"],
        stripPrefix = pin["strip_prefix"],
    )
    ctx.file("BUILD.bazel", _render_build_file())
    return ctx.repo_metadata(reproducible = True)

_libaws_archive = repository_rule(
    implementation = _libaws_archive_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
    },
    doc = "Fetches the pinned libaws archive and renders its root BUILD.bazel.",
)

def _libaws_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _libaws_archive(
                name = tag.name,
                pin = tag.pin,
            )

libaws = module_extension(
    implementation = _libaws_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(default = _PIN, allow_single_file = True),
            },
        ),
    },
)
