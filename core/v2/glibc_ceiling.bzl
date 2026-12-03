"""The glibc version the v2 scratch image bakes.

The `@trixie` apt snapshot pinned in MODULE.bazel installs libc6 2.41-11 (see
the `libc6_url` pin), and the v2 image copies that package's loader and runtime
closure verbatim. The packaged entrypoint therefore must not require a GLIBC
symbol version newer than this ceiling; D58's guard reads this constant instead
of duplicating the number inside the shell script.
"""

GLIBC_VERSION_CEILING = "2.41"
