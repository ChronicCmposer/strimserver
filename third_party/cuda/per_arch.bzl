"""Per-architecture select helper for the CUDA third_party package.

BUILD files cannot define functions, so the shared select lives here. It keys
on the TARGET arch config_settings: amd64 targets get `amd`, everything else
(including the default linux-sbsa host) gets `arm`.
"""

def per_arch(amd, arm):
    """Returns a select() that chooses `amd` on amd64 and `arm` otherwise."""
    return select({
        "//tools/bazel:is_amd64_target": amd,
        "//tools/bazel:is_arm64_target": arm,
        "//conditions:default": arm,
    })
