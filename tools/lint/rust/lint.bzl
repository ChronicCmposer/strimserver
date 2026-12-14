"""Collector aspect and single gate rule for the Rust no-comments lint.

The aspect reads each Rust target's ``srcs`` and returns the ``.rs`` files it
finds. The gate unions those depsets (deduplicating shared sources), declares
one cached Phase 2 tool action per unique file, and hands a manifest of
``(verdict, log)`` pairs to the Go ``gate_runner`` via ``RunEnvironmentInfo``.

Configuration split (DR-022): ``_tool`` runs inside the build action, so it is
``cfg = "exec"``. ``_runner`` is the test executable; it stays in the target
configuration because ``.bazelrc``'s amd64/arm64 configs run tests on the target
platform (``--use_target_platform_for_tests``).
"""

_SrcsInfo = provider(fields = ["files"])


def _srcs_aspect_impl(target, ctx):
    files = []
    for s in getattr(ctx.rule.attr, "srcs", []):
        for f in s.files.to_list():
            if f.basename.endswith(".rs"):
                files.append(f)
    return [_SrcsInfo(files = depset(files))]


srcs_aspect = aspect(implementation = _srcs_aspect_impl)


def _output_stem(short_path):
    # Injective escape: "_" -> "__" first, then "/" -> "_s". A naive "/" -> "__"
    # mapping would collide (a/b__c.rs vs a__b/c.rs).
    return short_path.replace("_", "__").replace("/", "_s")


def _gate_impl(ctx):
    files = depset(
        transitive = [t[_SrcsInfo].files for t in ctx.attr.targets],
    ).to_list()
    files = sorted(files, key = lambda f: f.short_path)

    verdicts = []
    logs = []
    manifest_lines = []
    for f in files:
        stem = _output_stem(f.short_path)
        verdict = ctx.actions.declare_file("_verdicts/" + stem + ".verdict")
        log = ctx.actions.declare_file("_verdicts/" + stem + ".log")
        args = ctx.actions.args()
        args.add("--log", log)
        args.add("--exit-code", verdict)
        args.add("--name", f.short_path)
        args.add(f)
        ctx.actions.run(
            executable = ctx.executable._tool,
            arguments = [args],
            inputs = [f],
            outputs = [verdict, log],
            mnemonic = "NoComments",
            progress_message = "No-comments lint %s" % f.short_path,
        )
        verdicts.append(verdict)
        logs.append(log)
        manifest_lines.append("%s\t%s" % (verdict.short_path, log.short_path))

    manifest = ctx.actions.declare_file(ctx.label.name + ".manifest")
    ctx.actions.write(manifest, "\n".join(manifest_lines) + "\n")

    # A custom test rule must supply a test executable it created itself. Symlink
    # the target-config runner; the symlink is an alias, not a separate binary.
    runner = ctx.actions.declare_file(ctx.label.name)
    ctx.actions.symlink(
        output = runner,
        target_file = ctx.executable._runner,
        is_executable = True,
    )

    runfiles = ctx.runfiles(files = [runner, manifest] + verdicts + logs)
    runfiles = runfiles.merge(ctx.attr._runner[DefaultInfo].default_runfiles)

    return [
        DefaultInfo(
            files = depset([runner]),
            executable = runner,
            runfiles = runfiles,
        ),
        RunEnvironmentInfo(
            environment = {
                "NO_COMMENTS_MANIFEST": manifest.short_path,
            },
        ),
    ]


no_comments_test = rule(
    implementation = _gate_impl,
    test = True,
    attrs = {
        "targets": attr.label_list(aspects = [srcs_aspect]),
        "_tool": attr.label(
            executable = True,
            cfg = "exec",
            default = Label("//tools/lint/rust:no_comments_tool"),
        ),
        "_runner": attr.label(
            executable = True,
            cfg = "target",
            default = Label("//tools/lint/rust:gate_runner"),
        ),
    },
)
