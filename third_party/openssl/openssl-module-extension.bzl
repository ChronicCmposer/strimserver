_PIN = Label("//third_party/openssl:pin.json")
_BUILD_FILE = Label("//third_party/openssl:BUILD.openssl")
_PATCH = Label("//third_party/openssl:patches/openssl_generated_config.patch")
_PATCH_STRIP = 1
_HEX_DIGITS = "0123456789abcdef"

def _require_string(pin, field):
    value = pin.get(field)
    if value == None or value == "" or type(value) != "string":
        fail("third_party/openssl/pin.json: missing or non-string field %r" % field)
    return value

def _is_lower_hex(value):
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))

    for field in ["name", "version", "upstream", "sha256", "strip_prefix"]:
        _require_string(pin, field)
    if pin["name"] != "openssl":
        fail("third_party/openssl/pin.json: name %r must be 'openssl'" % pin["name"])

    upstream = pin["upstream"]
    if not (upstream.startswith("https://") or upstream.startswith("file:///")):
        fail("third_party/openssl/pin.json: upstream %r must be https:// or a local file:/// artifact pin" % upstream)
    if upstream.startswith("file:///") and pin.get("temporary_local_pin") != True:
        fail("third_party/openssl/pin.json: file:// URLs are allowed only for a marked temporary local pin")

    sha256 = pin["sha256"]
    if len(sha256) != 64 or not _is_lower_hex(sha256):
        fail("third_party/openssl/pin.json: sha256 %r is not 64 lowercase hex digits" % sha256)

    strip_prefix = pin["strip_prefix"]
    if strip_prefix.startswith("/") or "\\" in strip_prefix:
        fail("third_party/openssl/pin.json: strip_prefix %r must be a relative POSIX path" % strip_prefix)
    for part in strip_prefix.split("/"):
        if part == "..":
            fail("third_party/openssl/pin.json: strip_prefix %r must not contain '..'" % strip_prefix)

    owner_repo = pin.get("owner_repo")
    if owner_repo != None and type(owner_repo) != "string":
        fail("third_party/openssl/pin.json: owner_repo must be a string")
    return pin

def _openssl_archive_impl(ctx):
    pin = _parse_pin(ctx)

    ctx.download_and_extract(
        url = pin["upstream"],
        sha256 = pin["sha256"],
        stripPrefix = pin["strip_prefix"],
    )
    ctx.patch(ctx.attr.patch, strip = _PATCH_STRIP)
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))
    return ctx.repo_metadata(reproducible = True)

_openssl_archive = repository_rule(
    implementation = _openssl_archive_impl,
    attrs = {
        "pin": attr.label(default = _PIN, allow_single_file = True),
        "build_file": attr.label(default = _BUILD_FILE, allow_single_file = True),
        "patch": attr.label(default = _PATCH, allow_single_file = True),
    },
)

def _openssl_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _openssl_archive(name = tag.name, pin = tag.pin)

openssl = module_extension(
    implementation = _openssl_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(default = _PIN, allow_single_file = True),
            },
        ),
    },
)
