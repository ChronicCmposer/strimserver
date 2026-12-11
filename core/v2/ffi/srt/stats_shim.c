#include "stats_shim.h"

#include <string.h>

int strim_srt_stats(SRTSOCKET socket, struct strim_srt_stats *out)
{
    SRT_TRACEBSTATS perf;
    if (!out)
        return -1;
    memset(&perf, 0, sizeof(perf));
    /* Prefer an instantaneous snapshot (bistats); fall back to the cumulative
     * trace counters for older libsrt builds. */
    if (srt_bistats(socket, &perf, 0, 1) < 0) {
        memset(&perf, 0, sizeof(perf));
        if (srt_bstats(socket, &perf, 0) < 0)
            return -1;
    }
    out->ms_rtt = perf.msRTT;
    out->mbps_bandwidth = perf.mbpsBandwidth;
    out->mbps_recv_rate = perf.mbpsRecvRate;
    out->pkt_flight_size = perf.pktFlightSize;
    out->byte_avail_rcv_buf = perf.byteAvailRcvBuf;
    out->byte_rcv_buf = perf.byteRcvBuf;
    out->ms_rcv_buf = perf.msRcvBuf;
    out->ms_rcv_tsbpd_delay = perf.msRcvTsbPdDelay;
    out->pkt_recv_total = perf.pktRecvTotal;
    out->pkt_rcv_loss_total = perf.pktRcvLossTotal;
    out->pkt_retrans_total = perf.pktRetransTotal;
    out->byte_recv_total = perf.byteRecvTotal;
    out->byte_rcv_loss_total = perf.byteRcvLossTotal;
    return 0;
}
