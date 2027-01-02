_PIN = Label("//third_party/puredarwin:pin.json")
_HEX_DIGITS = "0123456789abcdef"

def _require_string(pin, field):
    value = pin.get(field)
    if value == None or value == "":
        fail("third_party/puredarwin/pin.json: missing required field %r" % field)
    if type(value) != "string":
        fail("third_party/puredarwin/pin.json: field %r must be a string" % field)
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
        fail("third_party/puredarwin/pin.json: %s %r must be a relative POSIX path" % (kind, value))
    for part in value.split("/"):
        if part == "" or part == "." or part == "..":
            fail("third_party/puredarwin/pin.json: %s %r has an invalid path component" % (kind, value))

def _parse_pin(ctx):
    pin = json.decode(ctx.read(ctx.attr.pin))
    for field in ["name", "version", "upstream", "sha256", "owner_repo", "asset", "image", "commit", "repository"]:
        _require_string(pin, field)
    if not pin["upstream"].startswith("https://"):
        fail("third_party/puredarwin/pin.json: upstream %r is not https" % pin["upstream"])
    if not pin["repository"].startswith("https://"):
        fail("third_party/puredarwin/pin.json: repository %r is not https" % pin["repository"])
    digest = pin["sha256"]
    if len(digest) != 64 or not _is_lower_hex(digest):
        fail("third_party/puredarwin/pin.json: sha256 %r is not 64 lowercase hex digits" % digest)
    basename = pin["upstream"].split("#")[0].split("?")[0].split("/")[-1]
    if pin["asset"] != basename:
        fail("third_party/puredarwin/pin.json: asset %r does not match upstream basename %r" % (pin["asset"], basename))
    _validate_relative_path("image", pin["image"])
    if len(pin["commit"]) != 40 or not _is_lower_hex(pin["commit"]):
        fail("third_party/puredarwin/pin.json: commit %r is not 40 lowercase hex digits" % pin["commit"])
    files = pin.get("files")
    if files == None or type(files) != "dict" or len(files) == 0:
        fail("third_party/puredarwin/pin.json: files must be a non-empty object")
    for path in files:
        _validate_relative_path("files entry", path)
        value = files[path]
        if type(value) != "string" or len(value) != 64 or not _is_lower_hex(value):
            fail("third_party/puredarwin/pin.json: files[%r] is not a sha256" % path)
    return pin

def _render_build(image, files):
    quoted_files = "\n".join(['        "%s",' % path for path in files])
    return """package(default_visibility = ["//visibility:public"])

exports_files([
    "PUREDARWIN_ROOT",
    "%s",
])

filegroup(
    name = "image",
    srcs = ["%s"],
)

filegroup(
    name = "repo_files",
    srcs = [
%s
    ],
)

filegroup(
    name = "root_marker",
    srcs = ["PUREDARWIN_ROOT"],
)
""" % (image, image, quoted_files)

def _archive_impl(ctx):
    pin = _parse_pin(ctx)
    ctx.download_and_extract(
        url = pin["upstream"],
        sha256 = pin["sha256"],
        type = "zst",
    )
    if not ctx.path(pin["image"]).exists:
        fail("third_party/puredarwin: expected image %r after extraction" % pin["image"])
    files = sorted(pin["files"].keys())
    for path in files:
        ctx.download(
            url = pin["repository"] + path,
            sha256 = pin["files"][path],
            output = path,
        )
    ctx.file("PUREDARWIN_ROOT", "puredarwin root\n")
    ctx.file("BUILD.bazel", _render_build(pin["image"], files))

_puredarwin_archive = repository_rule(
    implementation = _archive_impl,
    attrs = {
        "pin": attr.label(
            default = _PIN,
            allow_single_file = True,
        ),
    },
)

def _puredarwin_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archive:
            _puredarwin_archive(
                name = tag.name,
                pin = tag.pin,
            )
    return module_ctx.extension_metadata(reproducible = True)

puredarwin = module_extension(
    implementation = _puredarwin_impl,
    tag_classes = {
        "archive": tag_class(
            attrs = {
                "name": attr.string(mandatory = True),
                "pin": attr.label(default = _PIN, allow_single_file = True),
            },
        ),
    },
)
