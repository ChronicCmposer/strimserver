"""Module extension for the pinned Mozilla certdata.txt raw file.

pin.json is the single source of truth for the file's name, version (the frozen
gecko-dev commit), URL, sha256, and asset. The extension downloads the raw
Mozilla NSS certdata.txt at exactly that commit and generates the external
repo's BUILD.bazel from code. The generated BUILD exposes the downloaded file as
@ca_certificates//:certdata.txt; the in-repo Go converter builds the PEM bundle
from that label as //third_party/ca-certificates:ca-certificates.crt.

Consumers wire this into MODULE.bazel:

       ca_certificates = use_extension(
           "//third_party/ca-certificates:ca-certificates-module-extension.bzl",
           "ca_certificates",
       )
       ca_certificates.certdata(name = "ca_certificates")
       use_repo(ca_certificates, "ca_certificates")

Consumers then depend on @ca_certificates//:certdata.txt.
"""

_PIN = Label("//third_party/ca-certificates:pin.json")
_HEX_DIGITS = "0123456789abcdef"

def _require(pin, field):
    value = pin.get(field)
    if value == None or value == "":
        fail("third_party/ca-certificates/pin.json: missing required field %r" % field)
    if type(value) != "string":
        fail("third_party/ca-certificates/pin.json: field %r must be a string" % field)
    return value

def _is_lower_hex(value):
    if value == "":
        return False
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))

    for field in ["name", "version", "upstream", "sha256", "owner_repo", "asset", "binary_sha256"]:
        _require(pin, field)

    if pin["name"] != "ca-certificates":
        fail("third_party/ca-certificates/pin.json: name %r must be 'ca-certificates'" % pin["name"])

    if not pin["upstream"].startswith("https://"):
        fail("third_party/ca-certificates/pin.json: upstream %r is not https" % pin["upstream"])

    sha256 = pin["sha256"]
    if len(sha256) != 64:
        fail("third_party/ca-certificates/pin.json: sha256 %r is not 64 hex digits" % sha256)
    if not _is_lower_hex(sha256):
        fail("third_party/ca-certificates/pin.json: sha256 %r is not lowercase hex" % sha256)

    binary_sha256 = pin["binary_sha256"]
    if len(binary_sha256) != 64:
        fail("third_party/ca-certificates/pin.json: binary_sha256 %r is not 64 hex digits" % binary_sha256)
    if not _is_lower_hex(binary_sha256):
        fail("third_party/ca-certificates/pin.json: binary_sha256 %r is not lowercase hex" % binary_sha256)
    if binary_sha256 != sha256:
        fail("third_party/ca-certificates/pin.json: binary_sha256 must equal sha256 for a raw-file pin")

    upstream_basename = pin["upstream"].split("#")[0].split("?")[0].split("/")[-1]
    if pin["asset"] != upstream_basename:
        fail("third_party/ca-certificates/pin.json: asset %r does not match upstream basename %r" % (pin["asset"], upstream_basename))

    return pin

def _render_build_file():
    return """package(default_visibility = ["//visibility:public"])

# The raw Mozilla NSS certdata.txt at the frozen gecko-dev commit.
filegroup(
    name = "certdata",
    srcs = ["certdata.txt"],
    visibility = ["//visibility:public"],
)

exports_files(
    ["certdata.txt"],
    visibility = ["//visibility:public"],
)
"""

def _ca_certificates_certdata_impl(ctx):
    pin = _parse_pin(ctx)

    ctx.download(
        url = pin["upstream"],
        output = pin["asset"],
        sha256 = pin["sha256"],
    )
    ctx.file("BUILD.bazel", _render_build_file())
    return ctx.repo_metadata(reproducible = True)

_ca_certificates_certdata = repository_rule(
    implementation = _ca_certificates_certdata_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
    },
    doc = "Fetches the raw certdata.txt pinned in pin.json and generates BUILD.bazel.",
)

def _ca_certificates_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.certdata:
            _ca_certificates_certdata(
                name = tag.name,
                pin = tag.pin,
            )

ca_certificates = module_extension(
    implementation = _ca_certificates_impl,
    tag_classes = {
        "certdata": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(default = _PIN, allow_single_file = True),
            },
        ),
    },
)
