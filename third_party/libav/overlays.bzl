"""Committed FFmpeg configure-generated overlays for the @libav repo.

Each key is the destination path inside the fetched @libav repo and each value
is the in-repo label carrying that per-arch configure result. The libav_archive
repo rule below consumes LIBAV_OVERLAYS, keeping the 22-entry overlay out of
MODULE.bazel and beside the files it names (MODULE.bazel cannot `load` a dict,
so it wires the rule with use_repo_rule instead).
"""

LIBAV_OVERLAYS = {
        "gen/amd64/config.h": "//third_party/libav:gen/amd64/config.h",
        "gen/amd64/config_components.h": "//third_party/libav:gen/amd64/config_components.h",
        "gen/amd64/libavutil/avconfig.h": "//third_party/libav:gen/amd64/libavutil/avconfig.h",
        "gen/amd64/libavutil/ffversion.h": "//third_party/libav:gen/amd64/libavutil/ffversion.h",
        "gen/amd64/libavcodec/codec_list.c": "//third_party/libav:gen/amd64/libavcodec/codec_list.c",
        "gen/amd64/libavcodec/bsf_list.c": "//third_party/libav:gen/amd64/libavcodec/bsf_list.c",
        "gen/amd64/libavcodec/parser_list.c": "//third_party/libav:gen/amd64/libavcodec/parser_list.c",
        "gen/amd64/libavformat/demuxer_list.c": "//third_party/libav:gen/amd64/libavformat/demuxer_list.c",
        "gen/amd64/libavformat/muxer_list.c": "//third_party/libav:gen/amd64/libavformat/muxer_list.c",
        "gen/amd64/libavformat/protocol_list.c": "//third_party/libav:gen/amd64/libavformat/protocol_list.c",
        "gen/amd64/libavfilter/filter_list.c": "//third_party/libav:gen/amd64/libavfilter/filter_list.c",
        "gen/arm64/config.h": "//third_party/libav:gen/arm64/config.h",
        "gen/arm64/config_components.h": "//third_party/libav:gen/arm64/config_components.h",
        "gen/arm64/libavutil/avconfig.h": "//third_party/libav:gen/arm64/libavutil/avconfig.h",
        "gen/arm64/libavutil/ffversion.h": "//third_party/libav:gen/arm64/libavutil/ffversion.h",
        "gen/arm64/libavcodec/codec_list.c": "//third_party/libav:gen/arm64/libavcodec/codec_list.c",
        "gen/arm64/libavcodec/bsf_list.c": "//third_party/libav:gen/arm64/libavcodec/bsf_list.c",
        "gen/arm64/libavcodec/parser_list.c": "//third_party/libav:gen/arm64/libavcodec/parser_list.c",
        "gen/arm64/libavformat/demuxer_list.c": "//third_party/libav:gen/arm64/libavformat/demuxer_list.c",
        "gen/arm64/libavformat/muxer_list.c": "//third_party/libav:gen/arm64/libavformat/muxer_list.c",
        "gen/arm64/libavformat/protocol_list.c": "//third_party/libav:gen/arm64/libavformat/protocol_list.c",
        "gen/arm64/libavfilter/filter_list.c": "//third_party/libav:gen/arm64/libavfilter/filter_list.c",
}

def _libav_archive_impl(ctx):
    ctx.download_and_extract(
        url = ctx.attr.url,
        sha256 = ctx.attr.sha256,
        stripPrefix = ctx.attr.strip_prefix,
    )
    for patch in ctx.attr.patches:
        ctx.patch(patch, strip = ctx.attr.patch_strip)
    for dest, label in LIBAV_OVERLAYS.items():
        ctx.file(dest, ctx.read(Label(label)))
    ctx.file("BUILD.bazel", ctx.read(ctx.attr.build_file))

libav_archive = repository_rule(
    implementation = _libav_archive_impl,
    attrs = {
        "url": attr.string(mandatory = True),
        "sha256": attr.string(mandatory = True),
        "strip_prefix": attr.string(default = ""),
        "build_file": attr.label(mandatory = True),
        "patches": attr.label_list(default = []),
        "patch_strip": attr.int(default = 0),
    },
    doc = "Fetches the pinned FFmpeg source and applies the committed per-arch " +
          "configure overlay from LIBAV_OVERLAYS.",
)
