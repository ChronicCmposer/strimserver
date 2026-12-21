"""Hermetic amd64 glibc static sysroot built from Debian trixie cross debs.

This sysroot is retained for the out-of-band amd64 clang/differential
tooling. It assembles the `--sysroot` tree from three `Architecture: all`
Debian cross dev packages fetched from
snapshot.debian.org (the same 20261104T000000Z pin as the third_party/debian
donor pin and the deb_extract dev debs above):

  * libc6-dev-amd64-cross        -- crt1.o/crti.o/crtn.o, libc.a, libm.a,
                                    libpthread.a, libdl.a, the glibc headers;
  * linux-libc-dev-amd64-cross   -- the Linux UAPI headers;
  * libgcc-14-dev-amd64-cross    -- libgcc.a, libgcc_eh.a, crtbegin*/crtend*.

Each .deb is a plain ar archive holding control.tar.xz + data.tar.xz, and
Bazel's native repository extraction unpacks both layers without host tools.
The three trees merge into one `sysroot/` tree in the layout the toolchain
expects:

  sysroot/include/               -- all headers, glibc + kernel UAPI together
  sysroot/lib/                   -- crt*.o and the static archives (the glibc
                                    multiarch prefix /usr/x86_64-linux-gnu/lib/
                                    is dropped)
  sysroot/lib/gcc/               -- the gcc-14 support libs, keeping their
                                    natural x86_64-linux-gnu/14/ subpath

The libc6-dev package ships GNU ld *linker scripts* (libc.so, libm.so,
libm.a) whose GROUP (...) members are absolute host paths like
/usr/x86_64-linux-gnu/lib/libm-2.41.a; lld rejects absolute members that do
not exist on the host. This rule rewrites those members to bare relative
names so lld resolves them from the script's own directory (or -L) -- the
same trick OpenWrt applies to its cross sysroots.
"""

_LINKER_SCRIPTS = [
    "sysroot/lib/libc.so",
    "sysroot/lib/libm.so",
    "sysroot/lib/libm.a",
    "sysroot/lib/gcc/x86_64-linux-gnu/14/libgcc_s.so",
]

_LINKER_PREFIXES = [
    "/usr/x86_64-linux-gnu/lib64/",
    "/usr/x86_64-linux-gnu/lib/",
    "/usr/lib/",
    "/lib/",
]

def _extract_deb(ctx, deb_name, url, sha256, extracts):
    ctx.download(
        url = url,
        output = deb_name,
        sha256 = sha256,
    )
    deb_dir = deb_name + ".parts"
    ctx.extract(deb_name, output = deb_dir)
    data_member = None
    for child in ctx.path(deb_dir).readdir():
        if child.basename.startswith("data.tar"):
            data_member = str(child)
            break
    if data_member == None:
        fail("{name}: no data.tar member in {url}".format(name = ctx.name, url = url))
    for (output, strip_prefix) in extracts:
        ctx.extract(
            data_member,
            output = output,
            stripPrefix = strip_prefix,
        )
    ctx.delete(deb_name)
    ctx.delete(deb_dir)

def _rewrite_linker_scripts(ctx):
    for path in _LINKER_SCRIPTS:
        if not ctx.path(path).exists:
            continue
        content = ctx.read(path)
        if "\000" in content:
            continue
        for prefix in _LINKER_PREFIXES:
            content = content.replace(prefix, "")
        ctx.file(path, content)

def _verify_sysroot(ctx):
    for required in [
        "sysroot/lib/crt1.o",
        "sysroot/lib/libc.a",
        "sysroot/lib/libm.a",
        "sysroot/lib/gcc/x86_64-linux-gnu/14/libgcc.a",
    ]:
        if not ctx.path(required).exists:
            fail(
                "{name}: merged sysroot is missing {missing}; the pinned Debian " +
                "packages no longer have the expected layout -- re-verify the " +
                "versions at the snapshot timestamp".format(
                    name = ctx.name,
                    missing = required,
                ),
            )

def _amd64_sysroot_impl(ctx):
    _extract_deb(
        ctx,
        "libc6.deb",
        ctx.attr.libc6_url,
        ctx.attr.libc6_sha256,
        [
            ("sysroot/include", "usr/x86_64-linux-gnu/include"),
            ("sysroot/lib", "usr/x86_64-linux-gnu/lib"),
        ],
    )
    _extract_deb(
        ctx,
        "linux_libc.deb",
        ctx.attr.linux_libc_url,
        ctx.attr.linux_libc_sha256,
        [
            ("sysroot/include", "usr/x86_64-linux-gnu/include"),
        ],
    )
    _extract_deb(
        ctx,
        "libgcc.deb",
        ctx.attr.libgcc_url,
        ctx.attr.libgcc_sha256,
        [
            ("sysroot/lib/gcc", "usr/lib/gcc-cross"),
        ],
    )

    _rewrite_linker_scripts(ctx)
    _verify_sysroot(ctx)

    ctx.file(
        "BUILD.bazel",
        'filegroup(name = "sysroot", srcs = glob(["sysroot/**"]), visibility = ["//visibility:public"])\n',
    )

amd64_sysroot = repository_rule(
    implementation = _amd64_sysroot_impl,
    attrs = {
        "libc6_url": attr.string(
            mandatory = True,
            doc = "snapshot.debian.org URL of libc6-dev-amd64-cross_*.deb.",
        ),
        "libc6_sha256": attr.string(
            mandatory = True,
            doc = "sha256 of the libc6-dev-amd64-cross .deb.",
        ),
        "linux_libc_url": attr.string(
            mandatory = True,
            doc = "snapshot.debian.org URL of linux-libc-dev-amd64-cross_*.deb.",
        ),
        "linux_libc_sha256": attr.string(
            mandatory = True,
            doc = "sha256 of the linux-libc-dev-amd64-cross .deb.",
        ),
        "libgcc_url": attr.string(
            mandatory = True,
            doc = "snapshot.debian.org URL of libgcc-*-dev-amd64-cross_*.deb.",
        ),
        "libgcc_sha256": attr.string(
            mandatory = True,
            doc = "sha256 of the libgcc-*-dev-amd64-cross .deb.",
        ),
    },
    doc = "Downloads the three amd64-cross dev debs and merges them into a static sysroot/ tree.",
)
