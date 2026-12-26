"""Fetch the pinned esbuild npm packages from third_party/esbuild/pin.json.

pin.json is the single source of truth for the JavaScript package and the
optional @esbuild/linux-{arm64,x64} native binary packages. Npm tarballs all
extract under package/, so strip_prefix is package.

MODULE.bazel declares the repositories by name only:

    esbuild = use_extension("//third_party/esbuild:esbuild.bzl", "esbuild")
    esbuild.package(name = "esbuild")
    esbuild.binary(name = "esbuild_linux_arm64", platform = "linux-arm64")
    esbuild.binary(name = "esbuild_linux_x64", platform = "linux-x64")
    use_repo(esbuild, "esbuild", "esbuild_linux_arm64", "esbuild_linux_x64")

The repository rule validates every URL, version, and sha256 before
downloading and extracts with Bazel-native download_and_extract (no host npm
or tar).
"""

_PIN = Label("//third_party/esbuild:pin.json")
_HEX_DIGITS = "0123456789abcdef"
_PLATFORMS = ["linux-arm64", "linux-x64"]
_REGISTRY_PREFIX = "https://registry.npmjs.org/"


def _require_string(pin, field, label):
    value = pin.get(field)
    if value == None or type(value) != "string" or value == "":
        fail("%s: missing or non-string field %r" % (label, field))
    return value


def _is_lower_hex(value, length):
    if len(value) != length:
        return False
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True


def _require_registry_url(value, label, field):
    if not value.startswith(_REGISTRY_PREFIX):
        fail("%s: %s %r must be an npm registry archive URL" % (label, field, value))


def _parse_pin(ctx):
    label = str(ctx.attr.pin)
    pin = json.decode(ctx.read(ctx.attr.pin))
    name = _require_string(pin, "name", label)
    if name != "esbuild":
        fail("%s: name %r must be 'esbuild'" % (label, name))
    _require_string(pin, "version", label)
    upstream = _require_string(pin, "upstream", label)
    _require_registry_url(upstream, label, "upstream")
    sha256 = _require_string(pin, "sha256", label)
    if not _is_lower_hex(sha256, 64):
        fail("%s: sha256 %r is not 64 lowercase hex digits" % (label, sha256))
    strip_prefix = pin.get("strip_prefix", "")
    if strip_prefix != "package":
        fail("%s: strip_prefix %r must be 'package'" % (label, strip_prefix))
    return pin


def _binary_artifact(pin, platform, label):
    binaries = pin.get("binaries")
    if binaries == None or type(binaries) != "dict":
        fail("%s: pin.json is missing the binaries map" % label)
    artifact = binaries.get(platform)
    if artifact == None or type(artifact) != "dict":
        fail("%s: pin.json has no binary artifact for %r" % (label, platform))
    package = _require_string(artifact, "package", label)
    if package != "@esbuild/" + platform:
        fail("%s: binary %r package %r does not match @esbuild/%s" % (label, platform, package, platform))
    version = _require_string(artifact, "version", label)
    if version != pin["version"]:
        fail("%s: binary %r version %r does not match package version %r" % (label, platform, version, pin["version"]))
    upstream = _require_string(artifact, "upstream", label)
    _require_registry_url(upstream, label, "binary %r upstream" % platform)
    sha256 = _require_string(artifact, "sha256", label)
    if not _is_lower_hex(sha256, 64):
        fail("%s: binary %r sha256 %r is not 64 lowercase hex digits" % (label, platform, sha256))
    return artifact


def _esbuild_archive_impl(ctx):
    pin = _parse_pin(ctx)
    platform = ctx.attr.platform
    if platform == "":
        url = pin["upstream"]
        sha256 = pin["sha256"]
    else:
        if platform not in _PLATFORMS:
            fail("%s: unsupported esbuild platform %r" % (ctx.name, platform))
        artifact = _binary_artifact(pin, platform, str(ctx.attr.pin))
        url = artifact["upstream"]
        sha256 = artifact["sha256"]
    ctx.download_and_extract(
        url = url,
        sha256 = sha256,
        stripPrefix = pin["strip_prefix"],
    )
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))
    return ctx.repo_metadata(reproducible = True)


_esbuild_archive = repository_rule(
    implementation = _esbuild_archive_impl,
    attrs = {
        "pin": attr.label(default = _PIN, allow_single_file = True),
        "platform": attr.string(),
        "build_file": attr.label(mandatory = True, allow_single_file = True),
    },
    doc = "Fetches one pinned esbuild npm archive described by pin.json.",
)


def _esbuild_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.package:
            _esbuild_archive(
                name = tag.name,
                build_file = Label("//third_party/esbuild:BUILD.esbuild"),
            )
        for tag in mod.tags.binary:
            _esbuild_archive(
                name = tag.name,
                platform = tag.platform,
                build_file = Label("//third_party/esbuild:BUILD.esbuild_binary"),
            )


esbuild = module_extension(
    implementation = _esbuild_impl,
    tag_classes = {
        "package": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
            },
        ),
        "binary": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "platform": attr.string(mandatory = True),
            },
        ),
    },
)
