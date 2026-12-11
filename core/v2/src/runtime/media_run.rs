//! Run-scoped state and the per-packet dispatch seam.
//!
//! [`MediaRun`] groups the state a single media run threads through its
//! stages so the dispatch seam has one owner instead of a dozen `&mut`
//! parameters. It borrows the runtime's owned resources; it never owns libav
//! state itself.

use super::*;

/// Mutable run-scoped state shared by the epoch/drain helpers.
pub(super) struct EpochState<'a> {
    pub(super) rebaser: &'a mut OutputRebaser,
    pub(super) audio_packet_clock: &'a mut AudioPacketClock,
    pub(super) audio_samples: &'a mut i64,
    pub(super) video_sink_tb: &'a mut AVRational,
    pub(super) force_idr: &'a mut bool,
    pub(super) video_tracker: &'a mut DecodeErrorTracker,
    pub(super) audio_tracker: &'a mut DecodeErrorTracker,
    pub(super) generation: &'a mut u64,
}

/// The owned pipeline resources a drain needs to flush.
pub(super) struct DrainTargets<'a, S> {
    pub(super) video_filter: &'a mut FilterGraph,
    pub(super) audio_filter: Option<&'a mut FilterGraph>,
    pub(super) video_encoder: &'a mut Encoder,
    pub(super) audio_encoder: &'a mut Encoder,
    pub(super) mux: &'a mut S,
    pub(super) telemetry: &'a strimserver_v2::telemetry::TelemetryHandle,
    pub(super) pending_encode: Option<&'a mut BTreeMap<i64, FrameTrace>>,
    pub(super) pending_audio_encode: Option<&'a mut BTreeMap<i64, FrameTrace>>,
    pub(super) trace_source: u8,
}

/// A borrowed view of one media run's state, used to keep the per-packet
/// seam narrow instead of threading a dozen `&mut` arguments.
pub(super) struct MediaRun<'a, S, C, P>
where
    C: MonotonicClock,
    P: PacerSleeper,
{
    pub(super) resources: &'a mut StartupResources,
    pub(super) mux: &'a mut S,
    pub(super) video_tracker: &'a mut DecodeErrorTracker,
    pub(super) audio_tracker: &'a mut DecodeErrorTracker,
    pub(super) generation: u64,
    pub(super) rebaser: &'a mut OutputRebaser,
    pub(super) video_sink_tb: AVRational,
    pub(super) force_idr: &'a mut bool,
    pub(super) audio_packet_clock: &'a mut AudioPacketClock,
    pub(super) audio_samples: &'a mut i64,
    pub(super) last_video_output: &'a mut i64,
    pub(super) silence: &'a mut SilenceGenerator,
    pub(super) pacing: &'a mut PacingController<C, P>,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) timer: &'a mut MediaTimerRun,
    /// Reused packet-span buffer; cleared by each drain.
    pub(super) packet_spans: Vec<PacketSpan>,
}


    
impl<S: RtmpSession, C: MonotonicClock, P: PacerSleeper> MediaRun<'_, S, C, P> {
        /// Route one demultiplexed packet to the video or audio stage.
        pub(super) fn process_item(
            &mut self,
            item: &DemuxedPacket,
            item_from_live: bool,
        ) -> Result<(), TaskError> {
            // The pacer is consulted only for offline-sourced video.  Live SRT
            // frames carry the publisher's own real-time pacing.
            let video_source = if item_from_live {
                VideoSource::Live
            } else {
                VideoSource::Offline
            };
            match item.kind {
                PacketKind::Video => {
                    process_video(
                        self.resources,
                        &item.packet,
                        item.timing,
                        self.mux,
                        self.video_tracker,
                        self.generation,
                        self.rebaser,
                        self.video_sink_tb,
                        self.force_idr,
                        video_source,
                        self.last_video_output,
                        self.pacing,
                        self.cancelled,
                        self.timer,
                        &mut self.packet_spans,
                    )?;
                    if self.resources.source.audio_decoder.is_none() {
                        emit_silence_until(
                            self.resources,
                            self.mux,
                            self.rebaser,
                            self.audio_packet_clock,
                            self.audio_samples,
                            self.silence,
                            *self.last_video_output,
                            trace_source(video_source),
                            self.generation,
                            &mut self.packet_spans,
                        )?;
                    }
                    Ok(())
                }
                PacketKind::Audio => process_audio(
                    self.resources,
                    &item.packet,
                    item.timing,
                    if item_from_live { SOURCE_LIVE } else { SOURCE_OFFLINE },
                    self.generation,
                    self.mux,
                    self.rebaser,
                    self.audio_packet_clock,
                    self.audio_samples,
                    self.audio_tracker,
                    self.timer.tail_cut_pts(),
                    self.timer.offset,
                    &mut self.packet_spans,
                ),
                PacketKind::Other => Ok(()),
            }
        }
    }

    
