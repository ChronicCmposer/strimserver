"""Module extension for the pinned Haivision SRT source archive.

third_party/libsrt/pin.json is the single source of truth for the archive
name, version, upstream URL, SHA-256, and strip prefix. The fetched repository
needs two generated files:

- version.h: SRT normally generates it at configure time from the upstream
  srtcore/version.h.in, but the pinned source archive ships only the .in
  template. The extension renders it at the repository root using the
  major.minor.patch components parsed from pin.json, because srtcore/srt.h
  includes it as "version.h".
- BUILD.bazel: the committed BUILD.srt overlay.

Consumers wire this into MODULE.bazel:

    libsrt = use_extension(
        "//third_party/libsrt:libsrt-module-extension.bzl",
        "libsrt",
    )
    libsrt.archive(name = "libsrt", pin = "//third_party/libsrt:pin.json")
    use_repo(libsrt, "libsrt")
"""

_PIN = Label("//third_party/libsrt:pin.json")
_BUILD_FILE = Label("//third_party/libsrt:BUILD.srt")
_HEX_DIGITS = "0123456789abcdef"
_DIGITS = "0123456789"

def _require_string(pin, field):
    value = pin.get(field)
    if value == None or value == "" or type(value) != "string":
        fail("third_party/libsrt/pin.json: missing or non-string field %r" % field)
    return value

def _is_lower_hex(value):
    if value == "":
        return False
    for ch in value.elems():
        if ch not in _HEX_DIGITS:
            return False
    return True

def _validate_relative_path(kind, value):
    if value.startswith("/") or "\\" in value:
        fail("third_party/libsrt/pin.json: %s %r must be a relative POSIX path" % (kind, value))
    for part in value.split("/"):
        if part == "" or part == "." or part == "..":
            fail("third_party/libsrt/pin.json: %s %r has an invalid path component" % (kind, value))

def _parse_version(version):
    parts = version.split(".")
    if len(parts) != 3:
        fail("third_party/libsrt/pin.json: version %r must be major.minor.patch" % version)
    for part in parts:
        if part == "":
            fail("third_party/libsrt/pin.json: version %r has an empty component" % version)
        for ch in part.elems():
            if ch not in _DIGITS:
                fail("third_party/libsrt/pin.json: version %r has a non-numeric component %r" % (version, part))
    return parts[0], parts[1], parts[2]

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))

    for field in ["name", "version", "upstream", "sha256", "strip_prefix"]:
        _require_string(pin, field)
    if pin["name"] != "srt":
        fail("third_party/libsrt/pin.json: name %r must be 'srt'" % pin["name"])

    upstream = pin["upstream"]
    if not (upstream.startswith("https://") or upstream.startswith("file:///")):
        fail("third_party/libsrt/pin.json: upstream %r must be https:// or a local file:/// artifact pin" % upstream)
    if upstream.startswith("file:///") and pin.get("temporary_local_pin") != True:
        fail("third_party/libsrt/pin.json: file:// URLs are allowed only for a marked temporary local pin")

    sha256 = pin["sha256"]
    if len(sha256) != 64 or not _is_lower_hex(sha256):
        fail("third_party/libsrt/pin.json: sha256 %r is not 64 lowercase hex digits" % sha256)

    _validate_relative_path("strip_prefix", pin["strip_prefix"])

    owner_repo = pin.get("owner_repo")
    if owner_repo != None and type(owner_repo) != "string":
        fail("third_party/libsrt/pin.json: owner_repo must be a string")

    major, minor, patch = _parse_version(pin["version"])
    return pin, major, minor, patch

def _render_version_h(template, version, major, minor, patch):
    for token in [
        "@SRT_VERSION_MAJOR@",
        "@SRT_VERSION_MINOR@",
        "@SRT_VERSION_PATCH@",
        "@SRT_VERSION@",
    ]:
        count = template.count(token)
        if count != 1:
            fail("third_party/libsrt: upstream srtcore/version.h.in must contain %s exactly once, found %d" % (token, count))

    cmake_line = "#cmakedefine SRT_VERSION_BUILD @CI_BUILD_NUMBER_STRING@"
    if template.count(cmake_line) != 1:
        fail("third_party/libsrt: upstream srtcore/version.h.in must contain the SRT_VERSION_BUILD #cmakedefine exactly once")
    content = template.replace(cmake_line, "/* #undef SRT_VERSION_BUILD */")

    version_string_line = "#define SRT_VERSION_STRING \"@SRT_VERSION@\""
    if content.count(version_string_line) != 1:
        fail("third_party/libsrt: upstream srtcore/version.h.in must contain the SRT_VERSION_STRING define exactly once")
    content = content.replace(
        version_string_line,
        version_string_line + "\n#define SRT_VERSION SRT_VERSION_STRING",
    )

    content = content.replace("@SRT_VERSION_MAJOR@", major)
    content = content.replace("@SRT_VERSION_MINOR@", minor)
    content = content.replace("@SRT_VERSION_PATCH@", patch)
    content = content.replace("@SRT_VERSION@", version)

    if "#cmakedefine" in content:
        fail("third_party/libsrt: rendered version.h still contains #cmakedefine")
    for leftover in ["@SRT_VERSION", "@CI_BUILD_NUMBER_STRING@"]:
        if leftover in content:
            fail("third_party/libsrt: rendered version.h has unresolved token %s" % leftover)
    return content

def _libsrt_archive_impl(ctx):
    pin, major, minor, patch = _parse_pin(ctx)

    ctx.download_and_extract(
        url = pin["upstream"],
        sha256 = pin["sha256"],
        stripPrefix = pin["strip_prefix"],
    )

    template_path = "srtcore/version.h.in"
    if not ctx.path(template_path).exists:
        fail("third_party/libsrt: extracted archive is missing %s" % template_path)
    version_h = _render_version_h(
        ctx.read(template_path),
        pin["version"],
        major,
        minor,
        patch,
    )
    ctx.file("version.h", version_h)
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))
    return ctx.repo_metadata(reproducible = True)

_libsrt_archive = repository_rule(
    implementation = _libsrt_archive_impl,
    attrs = {
        "pin": attr.label(default = _PIN, allow_single_file = True),
        "build_file": attr.label(default = _BUILD_FILE, allow_single_file = True),
    },
)

def _libsrt_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _libsrt_archive(name = tag.name, pin = tag.pin)

libsrt = module_extension(
    implementation = _libsrt_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(default = _PIN, allow_single_file = True),
            },
        ),
    },
)
