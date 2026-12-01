"""Bzlmod module extension for the vendored NVIDIA CUDA redistributables.

The CUDA redistrib manifest (third_party/cuda/manifest.json) is the single
source of truth: it records each component archive's relative path, sha256, and
version. Member modules declare the components and architectures they want via
`cuda_redist.archives(...)`; this extension instantiates one repository per
(component, architecture) pair, deriving the URL and strip_prefix from the
manifest instead of duplicating them in MODULE.bazel.

The manifest's release_label (13.5.0) is the bundle version, while every
component archive carries its own version (13.5.37); only the archive entry is
consumed here.
"""

_URL_PREFIX = "https://developer.download.nvidia.com/compute/cuda/redist/"

_ARCHIVE_SUFFIX = ".tar.xz"

def _strip_archive_suffix(path):
    """Returns an archive basename without its trailing .tar.xz suffix."""
    if path.endswith(_ARCHIVE_SUFFIX):
        return path[:-len(_ARCHIVE_SUFFIX)]
    return path

def _cuda_redist_repository_impl(ctx):
    manifest = json.decode(ctx.read(ctx.attr.manifest))

    component_entry = manifest.get(ctx.attr.component)
    if not component_entry:
        fail(
            "@{}: CUDA manifest has no component {!r}".format(ctx.name, ctx.attr.component),
        )
    arch_entry = component_entry.get(ctx.attr.arch)
    if not arch_entry:
        fail(
            "@{}: CUDA manifest component {!r} has no arch {!r}".format(
                ctx.name,
                ctx.attr.component,
                ctx.attr.arch,
            ),
        )

    relative_path = arch_entry.get("relative_path")
    if not relative_path:
        fail(
            "@{}: CUDA manifest {}/{} is missing relative_path".format(
                ctx.name,
                ctx.attr.component,
                ctx.attr.arch,
            ),
        )
    sha256 = arch_entry.get("sha256")
    if not sha256:
        fail(
            "@{}: CUDA manifest {}/{} is missing sha256".format(
                ctx.name,
                ctx.attr.component,
                ctx.attr.arch,
            ),
        )

    url = _URL_PREFIX + relative_path
    strip_prefix = _strip_archive_suffix(relative_path.rsplit("/", 1)[-1])

    ctx.download_and_extract(
        url = url,
        sha256 = sha256,
        stripPrefix = strip_prefix,
    )
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))

_cuda_redist_repository = repository_rule(
    implementation = _cuda_redist_repository_impl,
    attrs = {
        "component": attr.string(mandatory = True),
        "arch": attr.string(mandatory = True),
        # The manifest key (e.g. "linux-x86_64"), not the Bazel repo suffix.
        "build_file": attr.label(mandatory = True),
        "manifest": attr.label(default = Label("//third_party/cuda:manifest.json")),
    },
    doc = "Fetches one CUDA redistributable archive described by manifest.json.",
)

def _cuda_redist_impl(module_ctx):
    for mod in module_ctx.modules:
        for tag in mod.tags.archives:
            for component in tag.components:
                for arch in tag.arches:
                    name = component + "_" + arch.replace("-", "_")
                    _cuda_redist_repository(
                        name = name,
                        component = component,
                        arch = arch,
                        build_file = Label("//third_party/cuda:BUILD." + component),
                    )

cuda_redist = module_extension(
    implementation = _cuda_redist_impl,
    tag_classes = {
        "archives": tag_class(
            attrs = {
                "components": attr.string_list(),
                "arches": attr.string_list(),
            },
        ),
    },
)
