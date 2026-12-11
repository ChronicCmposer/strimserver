/*
 * C shim for the libav fields Rust must not mirror.  Compiled against the real
 * pinned headers; see av_shim.h for ownership rules.
 */
#include "av_shim.h"

#include <errno.h>
#include <string.h>

#include <libavfilter/buffersink.h>
#include <libavfilter/buffersrc.h>
#include <libavformat/avformat.h>
#include <libavformat/avio_internal.h>
#include <libavformat/url.h>
#include <libavutil/channel_layout.h>
#include <libavutil/hwcontext.h>
#include <libavutil/opt.h>

#if defined(__linux__)
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

/*
 * Replace a buffer reference field with a new reference to ref.  The old
 * reference is released only after the new one has been acquired, so a failed
 * av_buffer_ref() leaves the field unchanged.
 */
static int replace_buffer_ref(AVBufferRef **field, AVBufferRef *ref)
{
    AVBufferRef *new_ref = NULL;

    if (ref) {
        new_ref = av_buffer_ref(ref);
        if (!new_ref)
            return AVERROR(ENOMEM);
    }

    av_buffer_unref(field);
    *field = new_ref;
    return 0;
}

int strim_avctx_set_hw_frames_ctx(AVCodecContext *ctx, AVBufferRef *ref)
{
    if (!ctx)
        return AVERROR(EINVAL);
    return replace_buffer_ref(&ctx->hw_frames_ctx, ref);
}

AVBufferRef *strim_avctx_get_hw_frames_ctx(AVCodecContext *ctx)
{
    return ctx ? ctx->hw_frames_ctx : NULL;
}

int strim_avctx_set_hw_device_ctx(AVCodecContext *ctx, AVBufferRef *ref)
{
    if (!ctx)
        return AVERROR(EINVAL);
    return replace_buffer_ref(&ctx->hw_device_ctx, ref);
}

/*
 * Allocate an AVHWFramesContext from the bound device and attach it to the
 * codec context.  NVENC requires a populated hw_frames_ctx when the input
 * pixel format is AV_PIX_FMT_CUDA; a bare hw_device_ctx is not enough.
 */
int strim_avctx_attach_hw_frames(AVCodecContext *ctx, AVBufferRef *device_ref,
                                 int format, int sw_format, int width, int height)
{
    AVBufferRef *frames_ref;
    AVHWFramesContext *frames;
    int ret;

    if (!ctx || !device_ref || width <= 0 || height <= 0)
        return AVERROR(EINVAL);

    frames_ref = av_hwframe_ctx_alloc(device_ref);
    if (!frames_ref)
        return AVERROR(ENOMEM);

    frames = (AVHWFramesContext *)frames_ref->data;
    frames->format = (enum AVPixelFormat)format;
    frames->sw_format = (enum AVPixelFormat)sw_format;
    frames->width = width;
    frames->height = height;

    ret = av_hwframe_ctx_init(frames_ref);
    if (ret < 0) {
        av_buffer_unref(&frames_ref);
        return ret;
    }

    ret = replace_buffer_ref(&ctx->hw_frames_ctx, frames_ref);
    av_buffer_unref(&frames_ref);
    return ret;
}

/*
 * Create a standalone AVHWFramesContext from a device.  The caller owns the
 * returned reference and can attach it to an encoder or a buffer source.
 */
int strim_hwframes_ctx_create(AVBufferRef *device_ref, int format,
                              int sw_format, int width, int height,
                              AVBufferRef **out)
{
    AVBufferRef *frames_ref;
    AVHWFramesContext *frames;
    int ret;

    if (!device_ref || !out || width <= 0 || height <= 0)
        return AVERROR(EINVAL);

    frames_ref = av_hwframe_ctx_alloc(device_ref);
    if (!frames_ref)
        return AVERROR(ENOMEM);

    frames = (AVHWFramesContext *)frames_ref->data;
    frames->format = (enum AVPixelFormat)format;
    frames->sw_format = (enum AVPixelFormat)sw_format;
    frames->width = width;
    frames->height = height;

    ret = av_hwframe_ctx_init(frames_ref);
    if (ret < 0) {
        av_buffer_unref(&frames_ref);
        return ret;
    }
    *out = frames_ref;
    return 0;
}

/* Set template fields on an (uninitialised) frames context, for contract tests. */
int strim_hwframes_ctx_set_params(AVBufferRef *frames_ref, int format,
                                  int sw_format, int width, int height)
{
    AVHWFramesContext *frames;
    if (!frames_ref || !frames_ref->data)
        return AVERROR(EINVAL);
    frames = (AVHWFramesContext *)frames_ref->data;
    frames->format = (enum AVPixelFormat)format;
    frames->sw_format = (enum AVPixelFormat)sw_format;
    frames->width = width;
    frames->height = height;
    return 0;
}

/*
 * Create a buffersrc with full parameters (including hw_frames_ctx) before
 * avfilter_init_dict runs.  init_video rejects a HW pix_fmt with NULL
 * hw_frames_ctx, so the frames context must be present at creation (D73).
 */
int strim_buffersrc_create_with_params(AVFilterGraph *graph, const char *name,
                                       int format, AVRational time_base,
                                       int width, int height,
                                       int color_space, int color_range,
                                       AVBufferRef *frames_ref,
                                       AVFilterContext **out)
{
    const AVFilter *filter;
    AVBufferSrcParameters *params;
    int ret;

    if (!graph || !name || !out)
        return AVERROR(EINVAL);
    filter = avfilter_get_by_name("buffer");
    if (!filter)
        return AVERROR(EINVAL);

    *out = avfilter_graph_alloc_filter(graph, filter, name);
    if (!*out)
        return AVERROR(ENOMEM);

    params = av_buffersrc_parameters_alloc();
    if (!params) {
        avfilter_free(*out);
        *out = NULL;
        return AVERROR(ENOMEM);
    }
    params->format = format;
    params->time_base = time_base;
    params->width = width;
    params->height = height;
    params->color_space = color_space;
    params->color_range = color_range;
    if (frames_ref) {
        params->hw_frames_ctx = av_buffer_ref(frames_ref);
        if (!params->hw_frames_ctx) {
            av_free(params);
            avfilter_free(*out);
            *out = NULL;
            return AVERROR(ENOMEM);
        }
    }

    ret = av_buffersrc_parameters_set(*out, params);
    if (ret >= 0)
        ret = avfilter_init_dict(*out, NULL);

    av_buffer_unref(&params->hw_frames_ctx);
    av_free(params);
    if (ret < 0) {
        avfilter_free(*out);
        *out = NULL;
    }
    return ret;
}

/*
 * Attach a frames context to a buffersrc before avfilter_graph_config.  A HW
 * pix_fmt without hw_frames_ctx is rejected by buffersrc init_video (D73).
 */
int strim_buffersrc_set_hw_frames(AVFilterContext *source, AVBufferRef *frames_ref)
{
    AVBufferSrcParameters *params;
    int ret;

    if (!source || !frames_ref)
        return AVERROR(EINVAL);

    params = av_buffersrc_parameters_alloc();
    if (!params)
        return AVERROR(ENOMEM);

    params->hw_frames_ctx = av_buffer_ref(frames_ref);
    if (!params->hw_frames_ctx) {
        av_free(params);
        return AVERROR(ENOMEM);
    }
    ret = av_buffersrc_parameters_set(source, params);
    av_buffer_unref(&params->hw_frames_ctx);
    av_free(params);
    return ret;
}

int strim_avctx_set_global_header(AVCodecContext *ctx)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    return 0;
}

int strim_avctx_get_flags(AVCodecContext *ctx)
{
    return ctx ? ctx->flags : 0;
}

int strim_avctx_has_b_frames(AVCodecContext *ctx)
{
    return ctx ? ctx->has_b_frames : 0;
}

int strim_avctx_codec_caps(AVCodecContext *ctx)
{
    return ctx && ctx->codec ? ctx->codec->capabilities : 0;
}

int strim_avctx_codec_reorder_capable(AVCodecContext *ctx)
{
    const AVCodecDescriptor *descriptor;

    if (!ctx)
        return 0;
    descriptor = avcodec_descriptor_get(ctx->codec_id);
    return descriptor && (descriptor->props & AV_CODEC_PROP_REORDER);
}

int strim_avcodec_opt_get_int(AVCodecContext *ctx, const char *name, int64_t *out)
{
    if (!ctx || !ctx->priv_data || !name || !out)
        return AVERROR(EINVAL);
    return av_opt_get_int(ctx->priv_data, name, 0, out);
}

int strim_avformat_get_avio_flags(AVFormatContext *ctx)
{
    return ctx ? ctx->avio_flags : 0;
}

int strim_avformat_get_flush_packets(AVFormatContext *ctx)
{
    return ctx ? ctx->flush_packets : 0;
}

int strim_avformat_get_flags(AVFormatContext *ctx)
{
    return ctx ? ctx->flags : 0;
}

int strim_avformat_get_pb_direct(AVFormatContext *ctx)
{
    return ctx && ctx->pb ? ctx->pb->direct : -1;
}

int strim_avformat_get_flv_flags(AVFormatContext *ctx)
{
    int64_t flags = 0;
    if (!ctx || !ctx->priv_data)
        return AVERROR(EINVAL);
    if (av_opt_get_int(ctx->priv_data, "flvflags", 0, &flags) < 0)
        return AVERROR(EINVAL);
    return (int)flags;
}


int strim_avctx_set_thread_count(AVCodecContext *ctx, int n)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->thread_count = n;
    return 0;
}

int strim_avctx_get_thread_count(AVCodecContext *ctx)
{
    return ctx ? ctx->thread_count : 0;
}

void *strim_avctx_priv_data(AVCodecContext *ctx)
{
    return ctx ? ctx->priv_data : NULL;
}

int strim_avctx_set_time_base(AVCodecContext *ctx, AVRational tb)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->time_base = tb;
    return 0;
}

int strim_avctx_set_pkt_timebase(AVCodecContext *ctx, AVRational tb)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->pkt_timebase = tb;
    return 0;
}

int strim_avctx_set_framerate(AVCodecContext *ctx, AVRational fr)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->framerate = fr;
    return 0;
}

int strim_avctx_set_pix_fmt(AVCodecContext *ctx, int fmt)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->pix_fmt = (enum AVPixelFormat)fmt;
    return 0;
}

int strim_avctx_set_width(AVCodecContext *ctx, int width)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->width = width;
    return 0;
}

int strim_avctx_set_height(AVCodecContext *ctx, int height)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->height = height;
    return 0;
}

int strim_avctx_set_bit_rate(AVCodecContext *ctx, int64_t bit_rate)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->bit_rate = bit_rate;
    return 0;
}

int strim_avctx_set_rc_max_rate(AVCodecContext *ctx, int64_t rate)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->rc_max_rate = rate;
    return 0;
}

int strim_avctx_set_rc_min_rate(AVCodecContext *ctx, int64_t rate)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->rc_min_rate = rate;
    return 0;
}

int strim_avctx_set_rc_buffer_size(AVCodecContext *ctx, int size)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->rc_buffer_size = size;
    return 0;
}

int strim_avctx_set_gop_size(AVCodecContext *ctx, int gop)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->gop_size = gop;
    return 0;
}

int strim_avctx_set_max_b_frames(AVCodecContext *ctx, int frames)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->max_b_frames = frames;
    return 0;
}

int strim_avctx_set_profile(AVCodecContext *ctx, int profile)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->profile = profile;
    return 0;
}

int strim_avctx_set_flags(AVCodecContext *ctx, int flags)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->flags = flags;
    return 0;
}

int strim_avctx_set_flags2(AVCodecContext *ctx, int flags)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->flags2 = flags;
    return 0;
}

int strim_avctx_set_err_recognition(AVCodecContext *ctx, int flags)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->err_recognition = flags;
    return 0;
}

int strim_avctx_get_flags2(AVCodecContext *ctx)
{
    return ctx ? ctx->flags2 : 0;
}

int strim_avctx_get_err_recognition(AVCodecContext *ctx)
{
    return ctx ? ctx->err_recognition : 0;
}

int strim_avctx_set_sample_rate(AVCodecContext *ctx, int rate)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->sample_rate = rate;
    return 0;
}

int strim_avctx_set_sample_fmt(AVCodecContext *ctx, int fmt)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->sample_fmt = (enum AVSampleFormat)fmt;
    return 0;
}

int strim_avctx_set_frame_size(AVCodecContext *ctx, int size)
{
    if (!ctx)
        return AVERROR(EINVAL);
    ctx->frame_size = size;
    return 0;
}

int strim_avctx_set_channel_layout(AVCodecContext *ctx, uint64_t mask,
                                   int nb_channels)
{
    if (!ctx)
        return AVERROR(EINVAL);
    av_channel_layout_uninit(&ctx->ch_layout);
    if (nb_channels > 0) {
        av_channel_layout_default(&ctx->ch_layout, nb_channels);
    } else {
        ctx->ch_layout.order = AV_CHANNEL_ORDER_UNSPEC;
        ctx->ch_layout.nb_channels = 0;
        ctx->ch_layout.u.mask = 0;
    }
    (void)mask;
    return 0;
}

int strim_filtergraph_set_filter_hw_device(AVFilterGraph *graph, AVBufferRef *ref)
{
    unsigned i;

    if (!graph)
        return AVERROR(EINVAL);

    for (i = 0; i < graph->nb_filters; i++) {
        AVFilterContext *filter = graph->filters[i];
        int ret;

        if (!filter || !filter->filter ||
            !(filter->filter->flags & AVFILTER_FLAG_HWDEVICE))
            continue;

        ret = strim_filter_set_hw_device_ctx(filter, ref);
        if (ret < 0)
            return ret;
    }
    return 0;
}

int strim_filter_set_hw_device_ctx(AVFilterContext *filter, AVBufferRef *ref)
{
    if (!filter)
        return AVERROR(EINVAL);
    return replace_buffer_ref(&filter->hw_device_ctx, ref);
}

AVBufferRef *strim_buffersink_get_hw_frames_ctx(AVFilterContext *sink)
{
    return sink ? av_buffersink_get_hw_frames_ctx(sink) : NULL;
}

int strim_buffersink_get_w(AVFilterContext *sink)
{
    return sink ? av_buffersink_get_w(sink) : 0;
}

int strim_buffersink_get_h(AVFilterContext *sink)
{
    return sink ? av_buffersink_get_h(sink) : 0;
}

int strim_channel_layout_describe(const AVChannelLayout *layout,
                                  char *buf, size_t bufsize)
{
    if (!layout || !buf)
        return AVERROR(EINVAL);
    return av_channel_layout_describe(layout, buf, bufsize);
}

AVFilterContext *strim_filterinout_filter(AVFilterInOut *io)
{
    return io ? io->filter_ctx : NULL;
}

int strim_filterinout_pad_idx(AVFilterInOut *io)
{
    return io ? io->pad_idx : -1;
}

AVFilterInOut *strim_filterinout_next(AVFilterInOut *io)
{
    return io ? io->next : NULL;
}

int strim_avformat_get_tcp_info(AVFormatContext *ctx, struct strim_tcp_info *out)
{
    if (!out)
        return AVERROR(EINVAL);
    memset(out, 0, sizeof(*out));
#if defined(__linux__)
    if (!ctx || !ctx->pb)
        return AVERROR(EINVAL);
    URLContext *url = ffio_geturlcontext(ctx->pb);
    if (!url)
        return AVERROR(EINVAL);
    int fd = ffurl_get_file_handle(url);
    if (fd < 0)
        return AVERROR(EINVAL);

    /* The pinned glibc netinet/tcp.h stops at tcpi_total_retrans, but the
     * kernel writes the full current layout.  Mirror the Linux prefix with a
     * distinct tag so getsockopt fills only the bytes this kernel knows; the
     * zeroed tail keeps newer fields at 0 on older kernels. */
    struct strim_linux_tcp_info {
        uint8_t tcpi_state;
        uint8_t tcpi_ca_state;
        uint8_t tcpi_retransmits;
        uint8_t tcpi_probes;
        uint8_t tcpi_backoff;
        uint8_t tcpi_options;
        uint8_t tcpi_snd_rcv_wscale;
        uint8_t tcpi_delivery_flags;
        uint32_t tcpi_rto;
        uint32_t tcpi_ato;
        uint32_t tcpi_snd_mss;
        uint32_t tcpi_rcv_mss;
        uint32_t tcpi_unacked;
        uint32_t tcpi_sacked;
        uint32_t tcpi_lost;
        uint32_t tcpi_retrans;
        uint32_t tcpi_fackets;
        uint32_t tcpi_last_data_sent;
        uint32_t tcpi_last_ack_sent;
        uint32_t tcpi_last_data_recv;
        uint32_t tcpi_last_ack_recv;
        uint32_t tcpi_pmtu;
        uint32_t tcpi_rcv_ssthresh;
        uint32_t tcpi_rtt;
        uint32_t tcpi_rttvar;
        uint32_t tcpi_snd_ssthresh;
        uint32_t tcpi_snd_cwnd;
        uint32_t tcpi_advmss;
        uint32_t tcpi_reordering;
        uint32_t tcpi_rcv_rtt;
        uint32_t tcpi_rcv_space;
        uint32_t tcpi_total_retrans;
        uint64_t tcpi_pacing_rate;
        uint64_t tcpi_max_pacing_rate;
        uint64_t tcpi_bytes_acked;
        uint64_t tcpi_bytes_received;
        uint32_t tcpi_segs_out;
        uint32_t tcpi_segs_in;
        uint32_t tcpi_notsent_bytes;
        uint32_t tcpi_min_rtt;
        uint32_t tcpi_data_segs_in;
        uint32_t tcpi_data_segs_out;
        uint64_t tcpi_delivery_rate;
    } info;
    socklen_t len = sizeof(info);
    memset(&info, 0, sizeof(info));
    if (getsockopt(fd, IPPROTO_TCP, TCP_INFO, &info, &len) != 0)
        return AVERROR(errno);
    out->rtt_us = info.tcpi_rtt;
    out->rttvar_us = info.tcpi_rttvar;
    out->min_rtt_us = info.tcpi_min_rtt;
    out->snd_cwnd = info.tcpi_snd_cwnd;
    out->snd_ssthresh = info.tcpi_snd_ssthresh;
    out->unacked = info.tcpi_unacked;
    out->retransmits = info.tcpi_retransmits;
    out->total_retrans = info.tcpi_total_retrans;
    {
        int sndbuf = 0;
        socklen_t sndlen = sizeof(sndbuf);
        if (getsockopt(fd, SOL_SOCKET, SO_SNDBUF, &sndbuf, &sndlen) == 0 &&
            sndbuf > 0)
            out->sndbuf = (uint64_t)sndbuf;
    }
    out->rcv_space = info.tcpi_rcv_space;
    out->notsent_bytes = info.tcpi_notsent_bytes;
    out->segs_out = info.tcpi_segs_out;
    out->bytes_acked = info.tcpi_bytes_acked;
    out->delivery_rate = info.tcpi_delivery_rate;
    out->valid = 1;
    return 0;
#else
    (void)ctx;
    return AVERROR(ENOSYS);
#endif
}
