use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct SourceSegmentId(u64);

impl SourceSegmentId {
    pub(super) const FIRST: Self = Self(1);

    #[cfg(test)]
    pub(super) fn new(value: u64) -> Self {
        Self(value)
    }

    pub(super) fn get(self) -> u64 {
        self.0
    }

    pub(super) fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum SourceTransition {
    OfflineEofLoop,
    LivePublisherHandoff,
    LiveSourceFallback,
    LiveSourceEnd,
    AudioStallRecovery,
}

impl SourceTransition {
    pub(super) fn audio_presence(self) -> AudioPresence {
        match self {
            Self::AudioStallRecovery => AudioPresence::Absent,
            Self::OfflineEofLoop
            | Self::LivePublisherHandoff
            | Self::LiveSourceFallback
            | Self::LiveSourceEnd => AudioPresence::Present,
        }
    }
}

pub(super) struct SourceSegment {
    pub(super) id: SourceSegmentId,
    pub(super) timeline: OutputTimeline,
    pub(super) video_sink_tb: AVRational,
    pub(super) force_idr: bool,
    pub(super) audio_packet_clock: AudioPacketClock,
    pub(super) audio_samples: i64,
    pub(super) video_tracker: DecodeErrorTracker,
    pub(super) audio_tracker: DecodeErrorTracker,
    pub(super) audio_liveness: AudioLivenessTracker,
    pub(super) audio_presence: AudioPresence,
    pub(super) audio_stall_recoveries: u32,
    pub(super) last_video_output: i64,
}

impl SourceSegment {
    pub(super) fn new(
        id: SourceSegmentId,
        timeline: OutputTimeline,
        video_sink_tb: AVRational,
    ) -> Self {
        Self {
            id,
            timeline,
            video_sink_tb,
            force_idr: true,
            audio_packet_clock: AudioPacketClock::new(),
            audio_samples: 0,
            video_tracker: DecodeErrorTracker::new(),
            audio_tracker: DecodeErrorTracker::new(),
            audio_liveness: AudioLivenessTracker::new(),
            audio_presence: AudioPresence::Present,
            audio_stall_recoveries: MAX_AUDIO_STALL_RECOVERIES,
            last_video_output: 0,
        }
    }

    pub(super) fn start_source_segment(
        &mut self,
        pipeline: &mut PipelineResources,
        transition: SourceTransition,
    ) -> Result<(), String> {
        pipeline.reset_source_pipeline()?;
        self.begin_source_segment(pipeline, transition);
        Ok(())
    }

    pub(super) fn begin_source_segment(
        &mut self,
        pipeline: &mut PipelineResources,
        transition: SourceTransition,
    ) {
        self.video_sink_tb = pipeline.source.video_filter.sink_time_base();
        self.timeline.reset_for_source_segment();
        pipeline.metrics.inc_pipeline_discontinuities();
        self.audio_samples = 0;
        self.video_tracker.reset();
        self.audio_tracker.reset();
        self.audio_liveness.reset();
        self.audio_presence = transition.audio_presence();
        self.id = self.id.next();
        self.force_idr = true;
    }
}

pub(super) struct DrainTargets<'a, S> {
    pub(super) video_filter: &'a mut FilterGraph,
    pub(super) audio_filter: &'a mut FilterGraph,
    pub(super) video_encoder: &'a mut Encoder,
    pub(super) audio_encoder: &'a mut Encoder,
    pub(super) mux: &'a mut S,
    pub(super) telemetry: &'a strimserver_v2::telemetry::TelemetryHandle,
    pub(super) gpu_timing_queue: Option<&'a mut GpuTimingQueue>,
    pub(super) pending_encode: Option<&'a mut BTreeMap<i64, PendingTrace>>,
    pub(super) pending_audio_encode: Option<&'a mut BTreeMap<i64, FrameTrace>>,
    pub(super) trace_source: u8,
}

pub(super) struct MediaRun<'a, S> {
    pub(super) resources: &'a mut PipelineResources,
    pub(super) mux: &'a mut S,
    pub(super) segment: &'a mut SourceSegment,
    pub(super) pacer: &'a mut dyn Pacer,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) timer: &'a mut MediaTimerRun,
    pub(super) packet_spans: &'a mut Vec<PacketSpan>,
}
