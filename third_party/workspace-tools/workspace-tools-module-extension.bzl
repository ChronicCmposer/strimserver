"""Fetch pinned precompiled workspace-tools archives.

Each pin JSON is the single source of truth for the generated repository name,
architecture, version, archive URL, sha256, and optional strip prefix. The
archives are flat (binaries at the archive root) and ship no BUILD.bazel, so
this extension renders an overlay BUILD exporting the root binaries as public
file targets (a filegroup named after its source file would self-cycle).
"""

_HEX_DIGITS = "0123456789abcdef"
_ARCHES = ["amd64", "arm64"]

_OVERLAY_BUILD = """package(default_visibility = ["//visibility:public"])
exports_files(["workspace_status", "publish", "bump_version"])
"""


def _require_string(pin, field):
    value = pin.get(field)
    if value == None or value == "":
        fail("third_party/workspace-tools pin %r: missing required field %r" % (pin.get("name", "<unknown>"), field))
    if type(value) != "string":
        fail("third_party/workspace-tools pin %r: field %r must be a string" % (pin.get("name", "<unknown>"), field))
    return value


def _optional_string(pin, field):
    value = pin.get(field, "")
    if value == None:
        return ""
    if type(value) != "string":
        fail("third_party/workspace-tools pin %r: field %r must be a string" % (pin.get("name", "<unknown>"), field))
    return value


def _is_lower_hex(value):
    if value == "":
        return False
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True


def _parse_pin(ctx, tag_name):
    pin = json.decode(ctx.read(ctx.attr.pin))
    name = _require_string(pin, "name")
    logical_tag_name = tag_name.split("+")[-1]
    if name != logical_tag_name:
        fail("third_party/workspace-tools pin %r: name %r does not match tag name %r" % (ctx.attr.pin, name, logical_tag_name))

    arch = _require_string(pin, "arch")
    if arch not in _ARCHES:
        fail("third_party/workspace-tools pin %r: unsupported arch %r" % (name, arch))
    expected_name = "workspace-tools-%s" % arch
    if name != expected_name:
        fail("third_party/workspace-tools pin %r: name %r must be %r" % (name, name, expected_name))

    version = _require_string(pin, "version")
    url = _require_string(pin, "url")
    if not (url.startswith("https://") or url.startswith("file:///")):
        fail("third_party/workspace-tools pin %r: url %r must be https:// or file:///" % (name, url))

    expected_asset = "workspace-tools-linux-%s-%s.tar.gz" % (arch, version)
    if url.split("?")[0].split("/")[-1] != expected_asset:
        fail("third_party/workspace-tools pin %r: url basename must be %r" % (name, expected_asset))

    sha256 = _require_string(pin, "sha256")
    if len(sha256) != 64:
        fail("third_party/workspace-tools pin %r: sha256 %r is not 64 hex digits" % (name, sha256))
    if not _is_lower_hex(sha256):
        fail("third_party/workspace-tools pin %r: sha256 %r is not lowercase hex" % (name, sha256))

    strip_prefix = _optional_string(pin, "strip_prefix")
    if strip_prefix != "":
        fail("third_party/workspace-tools pin %r: strip_prefix %r must be empty or omitted for flat archives" % (name, strip_prefix))

    return pin


def _workspace_tools_archive_impl(ctx):
    pin = _parse_pin(ctx, ctx.attr.name)
    ctx.download_and_extract(
        url = pin["url"],
        sha256 = pin["sha256"],
    )
    ctx.file("BUILD.bazel", _OVERLAY_BUILD)
    return ctx.repo_metadata(reproducible = True)


_workspace_tools_archive = repository_rule(
    implementation = _workspace_tools_archive_impl,
    attrs = {
        "pin": attr.label(mandatory = True, allow_single_file = True),
    },
    doc = "Fetches one flat pinned workspace-tools archive and renders an overlay BUILD.",
)


def _workspace_tools_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _workspace_tools_archive(name = tag.name, pin = tag.pin)


workspace_tools = module_extension(
    implementation = _workspace_tools_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(mandatory = True, allow_single_file = True),
            },
        ),
    },
)
