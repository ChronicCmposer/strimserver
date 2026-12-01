/*
 * libav smoke test: link all six vendored static libraries and exercise the
 * version plumbing, the mpegts demuxer registry, the mpegts muxer allocator,
 * a complete AAC ADTS parse, and alloc/free paths in avfilter, swresample and
 * swscale so those archives are link-checked, not merely compiled. Exits
 * non-zero on the first broken invariant.
 */
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavfilter/avfilter.h>
#include <libavformat/avformat.h>
#include <libavutil/avutil.h>
#include <libavutil/channel_layout.h>
#include <libavutil/log.h>
#include <libavutil/pixfmt.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>

/*
 * Two identical complete 24-byte AAC ADTS frames: the 7-byte header advertises
 * a frame length of 24 (so 17 payload bytes follow). Feeding both lets
 * av_parser_parse2 finalize and emit the first frame when it sees the second
 * header; the parser therefore consumes exactly one frame (24 bytes).
 */
static const uint8_t adts_frames[2][24] = {
    {
        0xFF, 0xF1, 0x50, 0x80, 0x03, 0x1F, 0xFC,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    },
    {
        0xFF, 0xF1, 0x50, 0x80, 0x03, 0x1F, 0xFC,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    },
};

static int fail(const char *what)
{
    fprintf(stderr, "libav smoke test FAILED: %s\n", what);
    return 1;
}

static int check_avfilter(void)
{
    if (avfilter_version() == 0)
        return fail("avfilter_version() returned zero");
    /* Force allfilters.o and scale_filters.o into the link so the scale_cuda
     * PTX symbol contract (ff_vf_scale_cuda_ptx_data/_len) is exercised. */
    if (!avfilter_get_by_name("scale_cuda"))
        return fail("scale_cuda filter is not registered");
    if (!avfilter_get_by_name("hwupload_cuda"))
        return fail("hwupload_cuda filter is not registered");
    return 0;
}

static int check_swresample(void)
{
    AVChannelLayout layout = AV_CHANNEL_LAYOUT_STEREO;
    struct SwrContext *swr = NULL;
    int ret;

    if (swresample_version() == 0)
        return fail("swresample_version() returned zero");

    ret = swr_alloc_set_opts2(&swr, &layout, AV_SAMPLE_FMT_S16, 48000,
                              &layout, AV_SAMPLE_FMT_S16, 48000, 0, NULL);
    if (ret < 0 || swr == NULL)
        return fail("swr_alloc_set_opts2() failed");
    swr_free(&swr);
    return 0;
}

static int check_swscale(void)
{
    struct SwsContext *sws;

    if (swscale_version() == 0)
        return fail("swscale_version() returned zero");

    sws = sws_getContext(16, 16, AV_PIX_FMT_YUV420P,
                         16, 16, AV_PIX_FMT_RGB24,
                         SWS_BILINEAR, NULL, NULL, NULL);
    if (!sws)
        return fail("sws_getContext() failed");
    sws_freeContext(sws);
    return 0;
}

int main(void)
{
    const AVCodec *aac_decoder;
    AVCodecContext *aac_ctx = NULL;
    AVCodecParserContext *parser = NULL;
    AVFormatContext *out_ctx = NULL;
    const AVInputFormat *in_fmt;
    const char *version_info;
    uint8_t *parsed = NULL;
    int out_size = 0;
    int consumed;
    unsigned codec_version;

    av_log_set_level(AV_LOG_QUIET);

    version_info = av_version_info();
    if (!version_info || version_info[0] == '\0')
        return fail("av_version_info() returned an empty version");

    codec_version = avcodec_version();
    if (codec_version == 0)
        return fail("avcodec_version() returned zero");

    if (check_avfilter() != 0 || check_swresample() != 0 ||
        check_swscale() != 0)
        return 1;

    in_fmt = av_find_input_format("mpegts");
    if (!in_fmt)
        return fail("mpegts demuxer is not registered");

    if (avformat_alloc_output_context2(&out_ctx, NULL, "mpegts", "smoke.ts") < 0 ||
        out_ctx == NULL)
        return fail("cannot allocate an mpegts output context");
    avformat_free_context(out_ctx);

    aac_decoder = avcodec_find_decoder(AV_CODEC_ID_AAC);
    if (!aac_decoder)
        return fail("AAC decoder is not registered");
    aac_ctx = avcodec_alloc_context3(aac_decoder);
    if (!aac_ctx)
        return fail("cannot allocate an AAC decoder context");

    parser = av_parser_init(AV_CODEC_ID_AAC);
    if (!parser)
        return fail("AAC parser is not registered");

    consumed = av_parser_parse2(parser, aac_ctx, &parsed, &out_size,
                                adts_frames[0], sizeof(adts_frames),
                                AV_NOPTS_VALUE, AV_NOPTS_VALUE, 0);
    av_parser_close(parser);
    avcodec_free_context(&aac_ctx);

    if (consumed < 0)
        return fail("av_parser_parse2() failed on an ADTS frame");
    if (out_size <= 0)
        return fail("AAC parser emitted no frame from a complete ADTS frame");
    if (consumed != (int)sizeof(adts_frames[0]))
        return fail("AAC parser consumed the wrong number of bytes");

    printf("libav smoke ok: version=%s avcodec=%u demuxer=%s\n",
           version_info, codec_version, in_fmt->name);
    return 0;
}
