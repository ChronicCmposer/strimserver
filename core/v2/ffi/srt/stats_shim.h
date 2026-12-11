/*
 * Compact SRT statistics surface.  Rust never mirrors SRT_TRACEBSTATS: this
 * shim reads the pinned header layout and copies the receiver-valid fields
 * (clear=0, instantaneous where available).  `pkt_retrans_total` is included
 * only as the sender-side SRT_TRACEBSTATS counter; libsrt has no
 * receiver-retransmit counter.
 */
#ifndef STRIM_SRT_STATS_SHIM_H
#define STRIM_SRT_STATS_SHIM_H

#include <stdint.h>

#include "srt.h"

#ifdef __cplusplus
extern "C" {
#endif

struct strim_srt_stats {
    double ms_rtt;
    double mbps_bandwidth;
    double mbps_recv_rate;
    int32_t pkt_flight_size;
    int32_t byte_avail_rcv_buf;
    int32_t byte_rcv_buf;
    int32_t ms_rcv_buf;
    int32_t ms_rcv_tsbpd_delay;
    int64_t pkt_recv_total;
    int32_t pkt_rcv_loss_total;
    /* Sender-side retransmission count from SRT_TRACEBSTATS.pktRetransTotal.
     * libsrt has no receiver-side retransmit counter; this is zero on a
     * receiver, so it must not be labeled as a received-retransmit metric. */
    int32_t pkt_retrans_total;
    uint64_t byte_recv_total;
    uint64_t byte_rcv_loss_total;
};

/* 0 on success, -1 when SRT rejects the socket or no stats are available. */
int strim_srt_stats(SRTSOCKET socket, struct strim_srt_stats *out);

#ifdef __cplusplus
}
#endif

#endif /* STRIM_SRT_STATS_SHIM_H */
