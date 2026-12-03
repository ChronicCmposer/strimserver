"""Repo rule for the vendored Rust crates described by third_party/rust/pins.json.

The manifest is the single source of truth for every Rust crate's name, version,
download URL, sha256, strip_prefix, build overlay, patches, and generated
overlays. MODULE.bazel only names the repositories:

    rust_crate = use_repo_rule("//third_party/rust:rust_crate.bzl", "rust_crate")
    rust_crate(name = "bitflags")

This rule looks the name up in the manifest, fails loudly when the entry is
missing or malformed, downloads and extracts the pinned archive, applies any
patches, writes any generated overlays, and installs the per-crate BUILD file
with its single {{version}} placeholder replaced by the manifest version.
No Rust source is ever committed to this repository.
"""

_HEX = "0123456789abcdef"
_VERSION_TOKEN = "{{version}}"
_VERSION_PATCH_TOKEN = "{{version_patch}}"
_TOKEN_OPEN = "{{"
_TOKEN_CLOSE = "}}"

def _require(entry, field):
    value = entry.get(field)
    if value == None or value == "":
        fail("third_party/rust/pins.json: crate %r is missing required field %r" % (
            entry.get("name", "<unknown>"),
            field,
        ))
    return value

def _validate(entry):
    name = _require(entry, "name")
    if entry.get("crate") == None or entry.get("crate") == "":
        fail("third_party/rust/pins.json: crate %r is missing required field %r" % (
            name,
            "crate",
        ))
    _require(entry, "version")
    url = _require(entry, "url")
    if not url.startswith("https://"):
        fail("third_party/rust/pins.json: crate %r url %r is not https" % (name, url))
    sha256 = _require(entry, "sha256")
    if len(sha256) != 64:
        fail("third_party/rust/pins.json: crate %r sha256 %r is not 64 hex digits" % (
            name,
            sha256,
        ))
    for ch in sha256.elems():
        if ch not in _HEX:
            fail("third_party/rust/pins.json: crate %r sha256 %r is not lowercase hex" % (
                name,
                sha256,
            ))
    _require(entry, "strip_prefix")
    if entry.get("build_file") == None and entry.get("build_content") == None:
        fail("third_party/rust/pins.json: crate %r has neither build_file nor build_content" % (
            name,
        ))

def _lookup(manifest, name):
    matches = [entry for entry in manifest.get("crates", []) if entry.get("name") == name]
    if len(matches) != 1:
        fail("third_party/rust/pins.json: expected exactly one entry named %r, found %d" % (
            name,
            len(matches),
        ))
    return matches[0]

def _logical_name(name):
    # use_repo_rule repositories get a canonical prefix such as
    # "+rust_crate+bitflags"; the manifest is keyed by the bare logical name.
    return name.split("+")[-1]

def _version_patch(version, name):
    # Build scripts read CARGO_PKG_VERSION_PATCH; reproduce the numeric third
    # dotted component (e.g. 229 for 1.0.229). Tokens with a pre-release/build
    # suffix use the numeric patch that precedes it.
    parts = version.split(".")
    if len(parts) < 3:
        fail("third_party/rust/pins.json: crate %r version %r has no numeric patch component" % (
            name,
            version,
        ))
    patch = parts[2]
    for sep in ["-", "+"]:
        if sep in patch:
            patch = patch.split(sep)[0]
    if not patch.isdigit():
        fail("third_party/rust/pins.json: crate %r version %r has a non-numeric patch component %r" % (
            name,
            version,
            patch,
        ))
    return patch

def _unresolved_token(content):
    start = content.find(_TOKEN_OPEN)
    if start < 0:
        return ""
    end = content.find(_TOKEN_CLOSE, start + len(_TOKEN_OPEN))
    if end < 0:
        return content[start:]
    return content[start:end + len(_TOKEN_CLOSE)]

def _check_tokens_resolved(content, name, label):
    leftover = _unresolved_token(content)
    if leftover:
        fail("third_party/rust/pins.json: crate %r %s has unresolved token %s" % (
            name,
            label,
            leftover,
        ))
    return content

def _inject_version(content, version, name):
    # The committed BUILD overlay/build_content carries a single {{version}}
    # placeholder; the manifest is the only place the literal version lives.
    # Fail loudly on a missing or duplicated placeholder so a stale guard cannot
    # silently ship a build file with the wrong CARGO_PKG_VERSION.
    count = content.count(_VERSION_TOKEN)
    if count != 1:
        fail("third_party/rust/pins.json: crate %r build metadata must contain exactly one %s token, found %d" % (
            name,
            _VERSION_TOKEN,
            count,
        ))
    rendered = content.replace(_VERSION_TOKEN, version)
    return _check_tokens_resolved(rendered, name, "build metadata")

def _render_overlay(content, version, name):
    # Overlays may use the optional {{version_patch}} token (build.rs templates
    # name __private<patch>). Substitute when present, then fail loudly if any
    # {{...}} token remains so a renamed token cannot silently survive. An
    # overlay that names __private but dropped the token is also an error: the
    # module would silently lose its version-derived suffix.
    has_patch_token = _VERSION_PATCH_TOKEN in content
    if has_patch_token:
        content = content.replace(_VERSION_PATCH_TOKEN, _version_patch(version, name))
    if "__private" in content and not has_patch_token:
        fail("third_party/rust/pins.json: crate %r overlay names __private without the %s token" % (
            name,
            _VERSION_PATCH_TOKEN,
        ))
    return _check_tokens_resolved(content, name, "overlay")

def _rust_crate_impl(ctx):
    manifest = json.decode(ctx.read(ctx.attr.manifest))
    entry = _lookup(manifest, _logical_name(ctx.attr.name))
    _validate(entry)
    version = entry["version"]

    ctx.download_and_extract(
        url = entry["url"],
        sha256 = entry["sha256"],
        stripPrefix = entry["strip_prefix"],
        type = "tar.gz",
    )

    for patch in entry.get("patches", []):
        ctx.patch(Label(patch), strip = entry.get("patch_strip", 1))

    for dest, source in entry.get("overlays", {}).items():
        ctx.file(dest, _render_overlay(ctx.read(Label(source)), version, entry["name"]))

    if entry.get("build_file") != None:
        build_file = ctx.read(Label(entry["build_file"]))
    else:
        build_file = entry["build_content"]
    ctx.file("BUILD.bazel", _inject_version(build_file, version, entry["name"]))

rust_crate = repository_rule(
    implementation = _rust_crate_impl,
    attrs = {
        "manifest": attr.label(
            default = Label("//third_party/rust:pins.json"),
            allow_single_file = True,
        ),
    },
    doc = "Fetches one Rust crate pinned in third_party/rust/pins.json and " +
          "installs its committed BUILD overlay. The manifest, not MODULE.bazel, " +
          "owns every version, URL, and sha256.",
)
