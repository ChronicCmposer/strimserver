_PIN = Label("//third_party/libobs:pin.json")
_BUILD_FILE = Label("//third_party/libobs:BUILD.libobs")
_PATCH = Label("//third_party/libobs:patches/obsconfig.patch")
_HEX_DIGITS = "0123456789abcdef"

def _require_string(pin, field):
    value = pin.get(field)
    if value == None or value == "" or type(value) != "string":
        fail("third_party/libobs/pin.json: missing or non-string field %r" % field)
    return value

def _is_lower_hex(value):
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True

def _validate_archive(label, entry, expected_name = None):
    for field in ["name", "version", "upstream", "sha256", "strip_prefix"]:
        _require_string(entry, field)
    if expected_name != None and entry["name"] != expected_name:
        fail("third_party/libobs/pin.json: %s name %r must be %r" % (label, entry["name"], expected_name))
    if not entry["upstream"].startswith("https://"):
        fail("third_party/libobs/pin.json: %s upstream %r must be https://" % (label, entry["upstream"]))
    sha256 = entry["sha256"]
    if len(sha256) != 64 or not _is_lower_hex(sha256):
        fail("third_party/libobs/pin.json: %s sha256 %r is not 64 lowercase hex digits" % (label, sha256))
    strip_prefix = entry["strip_prefix"]
    if strip_prefix.startswith("/") or "\\" in strip_prefix:
        fail("third_party/libobs/pin.json: %s strip_prefix %r must be a relative POSIX path" % (label, strip_prefix))
    for part in strip_prefix.split("/"):
        if part == "" or part == "." or part == "..":
            fail("third_party/libobs/pin.json: %s strip_prefix %r has an invalid path component" % (label, strip_prefix))

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))
    _validate_archive("archive", pin, "libobs")
    simde = pin.get("simde")
    if simde == None or type(simde) != "dict":
        fail("third_party/libobs/pin.json: missing simde archive pin")
    _validate_archive("simde", simde, "simde")
    return pin

def _libobs_archive_impl(ctx):
    pin = _parse_pin(ctx)
    ctx.download_and_extract(
        url = pin["upstream"],
        sha256 = pin["sha256"],
        stripPrefix = pin["strip_prefix"],
    )
    simde = pin["simde"]
    ctx.download_and_extract(
        url = simde["upstream"],
        sha256 = simde["sha256"],
        stripPrefix = simde["strip_prefix"],
        output = "_simde",
    )
    ctx.patch(ctx.attr.patch, strip = 1)
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))
    return ctx.repo_metadata(reproducible = True)

_libobs_archive = repository_rule(
    implementation = _libobs_archive_impl,
    attrs = {
        "pin": attr.label(default = _PIN, allow_single_file = True),
        "build_file": attr.label(default = _BUILD_FILE, allow_single_file = True),
        "patch": attr.label(default = _PATCH, allow_single_file = True),
    },
)

def _libobs_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _libobs_archive(name = tag.name, pin = tag.pin)
    return module_ctx.extension_metadata(reproducible = True)

libobs = module_extension(
    implementation = _libobs_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(default = _PIN, allow_single_file = True),
            },
        ),
    },
)
