"""Fetch pinned precompiled linter archives.

Each pin JSON is the single source of truth for the generated repository name,
language, architecture, version, archive URL, sha256, and strip prefix. The
archive already ships its own BUILD.bazel, rules/, and bin/, so this extension
never renders an overlay BUILD file.
"""

_HEX_DIGITS = "0123456789abcdef"
_LANGUAGES = ["c", "rust", "starlark"]
_ARCHES = ["x86_64", "aarch64"]


def _require_string(pin, field):
    value = pin.get(field)
    if value == None or value == "":
        fail("third_party/linters pin %r: missing required field %r" % (pin.get("name", "<unknown>"), field))
    if type(value) != "string":
        fail("third_party/linters pin %r: field %r must be a string" % (pin.get("name", "<unknown>"), field))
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
        fail("third_party/linters pin %r: name %r does not match tag name %r" % (ctx.attr.pin, name, logical_tag_name))

    language = _require_string(pin, "language")
    if language not in _LANGUAGES:
        fail("third_party/linters pin %r: unsupported language %r" % (name, language))

    arch = _require_string(pin, "arch")
    if arch not in _ARCHES:
        fail("third_party/linters pin %r: unsupported arch %r" % (name, arch))

    version = _require_string(pin, "version")
    url = _require_string(pin, "url")
    if not (url.startswith("https://") or url.startswith("file:///")):
        fail("third_party/linters pin %r: url %r must be https:// or file:///" % (name, url))

    expected_asset = "linters-%s-linux-%s-v%s.tar.gz" % (language, arch, version)
    if url.split("?")[0].split("/")[-1] != expected_asset:
        fail("third_party/linters pin %r: url basename must be %r" % (name, expected_asset))

    sha256 = _require_string(pin, "sha256")
    if len(sha256) != 64:
        fail("third_party/linters pin %r: sha256 %r is not 64 hex digits" % (name, sha256))
    if not _is_lower_hex(sha256):
        fail("third_party/linters pin %r: sha256 %r is not lowercase hex" % (name, sha256))

    strip_prefix = _require_string(pin, "strip_prefix")
    expected_prefix = "linters-%s-linux-%s" % (language, arch)
    if strip_prefix != expected_prefix:
        fail("third_party/linters pin %r: strip_prefix %r must be %r" % (name, strip_prefix, expected_prefix))

    return pin


def _linters_archive_impl(ctx):
    pin = _parse_pin(ctx, ctx.attr.name)
    ctx.download_and_extract(
        url = pin["url"],
        sha256 = pin["sha256"],
        stripPrefix = pin["strip_prefix"],
    )
    return ctx.repo_metadata(reproducible = True)


_linters_archive = repository_rule(
    implementation = _linters_archive_impl,
    attrs = {
        "pin": attr.label(mandatory = True, allow_single_file = True),
    },
    doc = "Fetches one pinned linters archive and extracts it without an overlay BUILD.",
)


def _linters_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _linters_archive(name = tag.name, pin = tag.pin)


linters = module_extension(
    implementation = _linters_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(mandatory = True, allow_single_file = True),
            },
        ),
    },
)
