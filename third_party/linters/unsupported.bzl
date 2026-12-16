def _unsupported_platform_impl(ctx):
    fail("third_party/linters: no pinned linter archive matches this platform; add a pin for the requested architecture.")

unsupported_platform = rule(
    implementation = _unsupported_platform_impl,
    doc = "Fails at analysis time when no pinned linter archive matches the configuration architecture.",
)
