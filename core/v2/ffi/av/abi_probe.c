/*
 * ABI probe for the hand-written Rust mirrors in abi.rs.
 *
 * Prints the sizes and field offsets of the pinned FFmpeg 8.1 public structs
 * that Rust mirrors.  The Rust side has matching const assertions; this probe
 * is the C side of that guardrail.  It also takes the address of every shim
 * function so a missing shim definition fails this test's link.
 */
#include <stddef.h>
#include <stdio.h>

#include <libavcodec/avcodec.h>
#include <libavcodec/codec_par.h>
#include <libavcodec/packet.h>
#include <libavformat/avformat.h>
#include <libavformat/avio.h>
#include <libavutil/frame.h>

#include "../av_shim.h"

#define P(T, f) printf(#T "." #f "=%zu\n", offsetof(T, f))

static int check_shims(void)
{
    int (*set_hw_frames)(AVCodecContext *, AVBufferRef *) =
        strim_avctx_set_hw_frames_ctx;
    AVBufferRef *(*get_hw_frames)(AVCodecContext *) =
        strim_avctx_get_hw_frames_ctx;
    int (*set_hw_device)(AVCodecContext *, AVBufferRef *) =
        strim_avctx_set_hw_device_ctx;
    int (*set_threads)(AVCodecContext *, int) = strim_avctx_set_thread_count;
    int (*get_threads)(AVCodecContext *) = strim_avctx_get_thread_count;
    void *(*priv_data)(AVCodecContext *) = strim_avctx_priv_data;
    int (*set_tb)(AVCodecContext *, AVRational) = strim_avctx_set_time_base;
    int (*set_fr)(AVCodecContext *, AVRational) = strim_avctx_set_framerate;
    int (*set_fmt)(AVCodecContext *, int) = strim_avctx_set_pix_fmt;
    int (*set_graph_dev)(AVFilterGraph *, AVBufferRef *) =
        strim_filtergraph_set_filter_hw_device;
    int (*set_filter_dev)(AVFilterContext *, AVBufferRef *) =
        strim_filter_set_hw_device_ctx;
    AVBufferRef *(*sink_frames)(AVFilterContext *) =
        strim_buffersink_get_hw_frames_ctx;

    return set_hw_frames && get_hw_frames && set_hw_device && set_threads &&
                   get_threads && priv_data && set_tb && set_fr && set_fmt &&
                   set_graph_dev && set_filter_dev && sink_frames
               ? 0
               : 1;
}

int main(void)
{
    if (check_shims() != 0) {
        fprintf(stderr, "av_shim: missing function address\n");
        return 1;
    }

    printf("SZ AVFrame=%zu\n", sizeof(AVFrame));
    P(AVFrame, data);
    P(AVFrame, linesize);
    P(AVFrame, extended_data);
    P(AVFrame, width);
    P(AVFrame, height);
    P(AVFrame, nb_samples);
    P(AVFrame, format);
    P(AVFrame, pict_type);
    P(AVFrame, sample_aspect_ratio);
    P(AVFrame, pts);
    P(AVFrame, pkt_dts);
    P(AVFrame, time_base);
    P(AVFrame, quality);
    P(AVFrame, opaque);
    P(AVFrame, repeat_pict);
    P(AVFrame, sample_rate);
    P(AVFrame, buf);
    P(AVFrame, extended_buf);
    P(AVFrame, nb_extended_buf);
    P(AVFrame, side_data);
    P(AVFrame, nb_side_data);
    P(AVFrame, flags);
    P(AVFrame, best_effort_timestamp);
    P(AVFrame, metadata);
    P(AVFrame, decode_error_flags);
    P(AVFrame, hw_frames_ctx);
    P(AVFrame, ch_layout);
    P(AVFrame, duration);

    printf("SZ AVPacket=%zu\n", sizeof(AVPacket));
    P(AVPacket, buf);
    P(AVPacket, pts);
    P(AVPacket, dts);
    P(AVPacket, data);
    P(AVPacket, size);
    P(AVPacket, stream_index);
    P(AVPacket, flags);
    P(AVPacket, side_data);
    P(AVPacket, side_data_elems);
    P(AVPacket, duration);
    P(AVPacket, pos);
    P(AVPacket, opaque);
    P(AVPacket, opaque_ref);
    P(AVPacket, time_base);

    printf("SZ AVCodecParameters=%zu\n", sizeof(AVCodecParameters));
    P(AVCodecParameters, codec_type);
    P(AVCodecParameters, codec_id);
    P(AVCodecParameters, codec_tag);
    P(AVCodecParameters, extradata);
    P(AVCodecParameters, extradata_size);
    P(AVCodecParameters, coded_side_data);
    P(AVCodecParameters, nb_coded_side_data);
    P(AVCodecParameters, format);
    P(AVCodecParameters, bit_rate);
    P(AVCodecParameters, width);
    P(AVCodecParameters, height);
    P(AVCodecParameters, sample_aspect_ratio);
    P(AVCodecParameters, framerate);
    P(AVCodecParameters, ch_layout);
    P(AVCodecParameters, sample_rate);
    P(AVCodecParameters, frame_size);

    printf("SZ AVStream=%zu\n", sizeof(AVStream));
    P(AVStream, av_class);
    P(AVStream, index);
    P(AVStream, id);
    P(AVStream, codecpar);
    P(AVStream, priv_data);
    P(AVStream, time_base);
    P(AVStream, start_time);
    P(AVStream, duration);
    P(AVStream, nb_frames);
    P(AVStream, disposition);
    P(AVStream, discard);
    P(AVStream, sample_aspect_ratio);
    P(AVStream, metadata);
    P(AVStream, avg_frame_rate);
    P(AVStream, attached_pic);
    P(AVStream, event_flags);
    P(AVStream, r_frame_rate);
    P(AVStream, pts_wrap_bits);

    printf("SZ AVFormatContext=%zu\n", sizeof(AVFormatContext));
    P(AVFormatContext, av_class);
    P(AVFormatContext, iformat);
    P(AVFormatContext, oformat);
    P(AVFormatContext, priv_data);
    P(AVFormatContext, pb);
    P(AVFormatContext, ctx_flags);
    P(AVFormatContext, nb_streams);
    P(AVFormatContext, streams);
    P(AVFormatContext, nb_stream_groups);
    P(AVFormatContext, stream_groups);
    P(AVFormatContext, nb_chapters);
    P(AVFormatContext, chapters);
    P(AVFormatContext, url);
    P(AVFormatContext, start_time);
    P(AVFormatContext, duration);
    P(AVFormatContext, bit_rate);
    P(AVFormatContext, packet_size);
    P(AVFormatContext, max_delay);
    P(AVFormatContext, flags);
    P(AVFormatContext, probesize);
    P(AVFormatContext, max_analyze_duration);
    P(AVFormatContext, key);
    P(AVFormatContext, keylen);
    P(AVFormatContext, nb_programs);
    P(AVFormatContext, programs);
    P(AVFormatContext, video_codec_id);
    P(AVFormatContext, audio_codec_id);
    P(AVFormatContext, subtitle_codec_id);
    P(AVFormatContext, data_codec_id);
    P(AVFormatContext, metadata);
    P(AVFormatContext, start_time_realtime);
    P(AVFormatContext, fps_probe_size);
    P(AVFormatContext, error_recognition);
    P(AVFormatContext, interrupt_callback);

    printf("SZ AVIOContext=%zu\n", sizeof(AVIOContext));
    P(AVIOContext, buffer);
    P(AVIOContext, buffer_size);
    P(AVIOContext, buf_ptr);
    P(AVIOContext, buf_end);
    P(AVIOContext, opaque);
    P(AVIOContext, read_packet);
    P(AVIOContext, write_packet);
    P(AVIOContext, seek);
    P(AVIOContext, pos);

    return 0;
}
