/*
 * Hand-written shim over libav's public-but-layout-sensitive context fields.
 *
 * Rust never mirrors AVCodecContext, AVFilterContext, or AVFilterGraph.  It
 * calls these functions instead; the C compiler validates every field access
 * against the real pinned libav headers.
 *
 * Setters that take an AVBufferRef* take a *borrowed* reference: they add
 * their own reference before assigning, and the caller keeps ownership of the
 * pointer it passed.  Passing NULL clears the field.
 */
#ifndef STRIM_AV_SHIM_H
#define STRIM_AV_SHIM_H

#include <stdint.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavfilter/avfilter.h>
#include <libavutil/buffer.h>
#include <libavutil/rational.h>

#ifdef __cplusplus
extern "C" {
#endif

/* AVCodecContext field access (refs + assigns for buffer references). */
int strim_avctx_set_hw_frames_ctx(AVCodecContext *ctx, AVBufferRef *ref);
AVBufferRef *strim_avctx_get_hw_frames_ctx(AVCodecContext *ctx);
int strim_avctx_set_hw_device_ctx(AVCodecContext *ctx, AVBufferRef *ref);
int strim_avctx_attach_hw_frames(AVCodecContext *ctx, AVBufferRef *device_ref,
                                 int format, int sw_format, int width, int height);
int strim_hwframes_ctx_create(AVBufferRef *device_ref, int format,
                              int sw_format, int width, int height,
                              AVBufferRef **out);
int strim_hwframes_ctx_set_params(AVBufferRef *frames_ref, int format,
                                  int sw_format, int width, int height);
int strim_buffersrc_create_with_params(AVFilterGraph *graph, const char *name,
                                       int format, AVRational time_base,
                                       int width, int height,
                                       int color_space, int color_range,
                                       AVBufferRef *frames_ref,
                                       AVFilterContext **out);
int strim_buffersrc_set_hw_frames(AVFilterContext *source, AVBufferRef *frames_ref);
int strim_avctx_set_global_header(AVCodecContext *ctx);
int strim_avctx_get_flags(AVCodecContext *ctx);
int strim_avctx_has_b_frames(AVCodecContext *ctx);
int strim_avctx_codec_reorder_capable(AVCodecContext *ctx);
int strim_avctx_codec_caps(AVCodecContext *ctx);
int strim_avcodec_opt_get_int(AVCodecContext *ctx, const char *name, int64_t *out);
int strim_avformat_get_avio_flags(AVFormatContext *ctx);
int strim_avformat_get_flush_packets(AVFormatContext *ctx);
int strim_avformat_get_flags(AVFormatContext *ctx);
int strim_avformat_get_pb_direct(AVFormatContext *ctx);
int strim_avformat_get_flv_flags(AVFormatContext *ctx);
int strim_avctx_set_thread_count(AVCodecContext *ctx, int n);
int strim_avctx_get_thread_count(AVCodecContext *ctx);
void *strim_avctx_priv_data(AVCodecContext *ctx);
int strim_avctx_set_time_base(AVCodecContext *ctx, AVRational tb);
int strim_avctx_set_pkt_timebase(AVCodecContext *ctx, AVRational tb);
int strim_avctx_set_framerate(AVCodecContext *ctx, AVRational fr);
int strim_avctx_set_pix_fmt(AVCodecContext *ctx, int fmt);

/* Encoder fields whose AVOption name is not stable or does not exist. */
int strim_avctx_set_width(AVCodecContext *ctx, int width);
int strim_avctx_set_height(AVCodecContext *ctx, int height);
int strim_avctx_set_bit_rate(AVCodecContext *ctx, int64_t bit_rate);
int strim_avctx_set_rc_max_rate(AVCodecContext *ctx, int64_t rate);
int strim_avctx_set_rc_min_rate(AVCodecContext *ctx, int64_t rate);
int strim_avctx_set_rc_buffer_size(AVCodecContext *ctx, int size);
int strim_avctx_set_gop_size(AVCodecContext *ctx, int gop);
int strim_avctx_set_max_b_frames(AVCodecContext *ctx, int frames);
int strim_avctx_set_profile(AVCodecContext *ctx, int profile);
int strim_avctx_set_flags(AVCodecContext *ctx, int flags);
int strim_avctx_set_flags2(AVCodecContext *ctx, int flags);
int strim_avctx_set_err_recognition(AVCodecContext *ctx, int flags);
int strim_avctx_set_sample_rate(AVCodecContext *ctx, int rate);
int strim_avctx_set_sample_fmt(AVCodecContext *ctx, int fmt);
int strim_avctx_set_frame_size(AVCodecContext *ctx, int size);
int strim_avctx_set_channel_layout(AVCodecContext *ctx, uint64_t mask,
                                   int nb_channels);

/*
 * Bind a device to the filters of a graph that are flagged
 * AVFILTER_FLAG_HWDEVICE.  libav has no graph-level device field in the
 * pinned release, so this is the graph-wide equivalent of the ffmpeg CLI's
 * "-filter_hw_device": it walks the filters that exist when called.  Call it
 * after avfilter_graph_parse2() (or use strim_filter_set_hw_device_ctx on a
 * single filter).  NULL clears the binding.
 */
int strim_filtergraph_set_filter_hw_device(AVFilterGraph *graph, AVBufferRef *ref);

/* Per-filter alternative.  NULL clears the binding. */
int strim_filter_set_hw_device_ctx(AVFilterContext *filter, AVBufferRef *ref);

/* Fallback for builds where av_buffersink_get_hw_frames_ctx is unavailable. */
AVBufferRef *strim_buffersink_get_hw_frames_ctx(AVFilterContext *sink);

/* Negotiated sink video dimensions after avfilter_graph_config. */
int strim_buffersink_get_w(AVFilterContext *sink);
int strim_buffersink_get_h(AVFilterContext *sink);

/* Describe a channel layout (e.g. "stereo") for the abuffer source args. */
int strim_channel_layout_describe(const AVChannelLayout *layout,
                                  char *buf, size_t bufsize);

/*
 * AVFilterInOut accessors for linking a parsed chain to a buffersrc/buffersink.
 * Rust never mirrors AVFilterInOut; these keep the list layout in C.
 */
AVFilterContext *strim_filterinout_filter(AVFilterInOut *io);
int strim_filterinout_pad_idx(AVFilterInOut *io);
AVFilterInOut *strim_filterinout_next(AVFilterInOut *io);

/*
 * Compact Linux TCP_INFO snapshot over the AVIO's underlying socket.
 * `valid` is 1 when getsockopt(TCP_INFO) succeeded.  All values are bytes,
 * packets, or microseconds as named.
 */
struct strim_tcp_info {
    uint64_t rtt_us;
    uint64_t rttvar_us;
    uint64_t min_rtt_us;
    uint64_t snd_cwnd;
    uint64_t snd_ssthresh;
    uint64_t unacked;
    uint64_t retransmits;
    uint64_t total_retrans;
    uint64_t sndbuf;
    uint64_t notsent_bytes;
    uint64_t rcv_space;
    uint64_t segs_out;
    uint64_t bytes_acked;
    uint64_t delivery_rate;
    int32_t valid;
};

int strim_avformat_get_tcp_info(AVFormatContext *ctx, struct strim_tcp_info *out);

#ifdef __cplusplus
}
#endif

#endif /* STRIM_AV_SHIM_H */
