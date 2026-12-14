pub mod deadline;
pub mod demux_source;
pub mod open;
pub mod pacer;
pub mod stream;

pub use deadline::Deadline;
pub use demux_source::{RawPacketReader, RawRead, RawTiming, TaggedDemuxer};
pub use open::{open_live_demux, open_offline_demux};
pub use pacer::{IdentityPacer, Pacer, RealTimePacer};
pub use stream::{
    audio_source_args, channel_layout, select_streams, seek_to_start, video_source_args,
    video_source_params, StreamInfo, StreamSelection, DEFAULT_DEMUX_TIMEOUT, LIVE_FFLAGS,
};

use std::sync::atomic::AtomicBool;

use crate::ffi::av::AVERROR_EINVAL;
use crate::media::av::{InputDemuxer, SourceId};
use crate::media::demux::{DemuxError, DemuxedPacket, PacketKind};
use crate::media::session_source::{
    HandoffGuard, LiveReadEnd, LiveSession, LiveSessionGuard, SessionSource,
};

pub trait PacketSource: Send {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError>;
}

pub struct OfflineSource<'r> {
    demux: TaggedDemuxer<&'r mut InputDemuxer>,
    pacer: Box<dyn Pacer>,
}

impl<'r> OfflineSource<'r> {
    pub(crate) fn new(
        demux: &'r mut InputDemuxer,
        pacer: Box<dyn Pacer>,
    ) -> Result<Self, DemuxError> {
        let selection = select_streams(&demux.stream_descriptors())?;
        let deadline = demux.deadline();
        Ok(Self {
            demux: TaggedDemuxer::with_deadline(demux, selection, deadline),
            pacer,
        })
    }

    pub fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        self.demux.next_packet()
    }

    pub fn demux_mut(&mut self) -> &mut InputDemuxer {
        &mut **self.demux.demux_mut()
    }

    pub fn demux(&self) -> &InputDemuxer {
        self.demux.demux()
    }

    pub fn pacer(&mut self) -> &mut dyn Pacer {
        self.pacer.as_mut()
    }
}

pub struct LiveSource<'r> {
    guard: LiveSessionGuard<'r, TaggedDemuxer<InputDemuxer>>,
    pacer: Box<dyn Pacer>,
}

impl<'r> LiveSource<'r> {
    pub(crate) fn new(
        guard: LiveSessionGuard<'r, TaggedDemuxer<InputDemuxer>>,
        pacer: Box<dyn Pacer>,
    ) -> Self {
        Self { guard, pacer }
    }

    pub fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        let Some(session) = self.guard.session_mut() else {
            return Ok(None);
        };
        PacketSource::next_packet(&mut **session)
    }

    pub fn end_read_on_error(&mut self, cancelled: &AtomicBool) -> LiveReadEnd {
        self.guard.end_read_on_error(cancelled)
    }

    pub fn publisher_ended(&mut self) {
        self.guard.publisher_ended();
    }

    pub fn return_to_drain(&mut self) {
        self.guard.return_to_drain();
    }

    pub fn is_live(&self) -> bool {
        self.guard.is_live()
    }

    pub fn guard_mut(&mut self) -> &mut LiveSessionGuard<'r, TaggedDemuxer<InputDemuxer>> {
        &mut self.guard
    }

    pub fn session_mut(
        &mut self,
    ) -> Option<&mut LiveSession<TaggedDemuxer<InputDemuxer>>> {
        self.guard.session_mut()
    }

    pub fn pacer(&mut self) -> &mut dyn Pacer {
        self.pacer.as_mut()
    }
}

pub trait SourceFactory: Send + Sync {
    fn open_offline<'r>(
        &self,
        slot: &'r mut Option<InputDemuxer>,
    ) -> Result<OfflineSource<'r>, DemuxError>;

    fn adopt_live<'r>(
        &self,
        sessions: &'r SessionSource<TaggedDemuxer<InputDemuxer>>,
        handoff: HandoffGuard<'r, TaggedDemuxer<InputDemuxer>>,
    ) -> Result<LiveSource<'r>, DemuxError>;
}

#[derive(Default)]
pub struct ProductionSourceFactory;

impl ProductionSourceFactory {
    pub fn new() -> Self {
        Self
    }
}

impl SourceFactory for ProductionSourceFactory {
    fn open_offline<'r>(
        &self,
        slot: &'r mut Option<InputDemuxer>,
    ) -> Result<OfflineSource<'r>, DemuxError> {
        let demux = slot
            .as_mut()
            .ok_or(DemuxError::ReadFailed { code: AVERROR_EINVAL })?;
        OfflineSource::new(demux, Box::new(RealTimePacer::production()))
    }

    fn adopt_live<'r>(
        &self,
        sessions: &'r SessionSource<TaggedDemuxer<InputDemuxer>>,
        handoff: HandoffGuard<'r, TaggedDemuxer<InputDemuxer>>,
    ) -> Result<LiveSource<'r>, DemuxError> {
        select_streams(&handoff.source().demux().stream_descriptors())?;
        let mut live = LiveSource::new(
            LiveSessionGuard::new(sessions),
            Box::new(IdentityPacer),
        );
        handoff.install_into(live.guard_mut());
        Ok(live)
    }
}

pub enum ActiveRead {
    Packet(DemuxedPacket),
    OfflineEof,
    LiveStopped,
}

pub struct ActiveSource<'r> {
    offline: OfflineSource<'r>,
    live: Option<LiveSource<'r>>,
    await_live_keyframe: bool,
    dropped_audio_before_keyframe: u64,
}

impl<'r> ActiveSource<'r> {
    pub fn new(offline: OfflineSource<'r>) -> Self {
        Self {
            offline,
            live: None,
            await_live_keyframe: false,
            dropped_audio_before_keyframe: 0,
        }
    }

    pub fn next_packet(&mut self, cancelled: &AtomicBool) -> Result<ActiveRead, DemuxError> {
        loop {
            if let Some(live) = self.live.as_mut() {
                match live.next_packet() {
                    Ok(Some(packet)) => {
                        if drops_before_live_keyframe(&packet, &mut self.await_live_keyframe) {
                            if packet.kind == PacketKind::Audio {
                                self.dropped_audio_before_keyframe =
                                    self.dropped_audio_before_keyframe.saturating_add(1);
                            }
                            continue;
                        }
                        return Ok(ActiveRead::Packet(packet.with_source(SourceId::Live)));
                    }
                    Ok(None) => {
                        log::info!(target: "srt", "live publisher ended the stream");
                        self.live
                            .as_mut()
                            .expect("live checked present")
                            .publisher_ended();
                        self.clear_live();
                        continue;
                    }
                    Err(error) => match self
                        .live
                        .as_mut()
                        .expect("live checked present")
                        .end_read_on_error(cancelled)
                    {
                        LiveReadEnd::GracefulStop => {
                            log::info!(
                                target: "srt",
                                "live read interrupted by graceful stop: {error}; retaining publisher"
                            );
                            return Ok(ActiveRead::LiveStopped);
                        }
                        LiveReadEnd::PublisherLost => {
                            log::warn!(target: "srt", "live read failed: {error}");
                            self.clear_live();
                            continue;
                        }
                    },
                }
            }

            return match self.offline.next_packet()? {
                Some(packet) => Ok(ActiveRead::Packet(packet.with_source(SourceId::Offline))),
                None => Ok(ActiveRead::OfflineEof),
            };
        }
    }

    pub fn pacer(&mut self) -> &mut dyn Pacer {
        if let Some(live) = self.live.as_mut() {
            live.pacer()
        } else {
            self.offline.pacer()
        }
    }

    pub fn install_live(&mut self, live: LiveSource<'r>) {
        self.await_live_keyframe = true;
        if let Some(mut old) = self.live.replace(live) {
            old.publisher_ended();
        }
    }

    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    pub fn take_dropped_audio_before_keyframe(&mut self) -> u64 {
        std::mem::take(&mut self.dropped_audio_before_keyframe)
    }

    pub fn publisher_ended(&mut self) {
        if let Some(mut live) = self.live.take() {
            live.publisher_ended();
        }
        self.leave_live();
    }

    pub fn return_to_drain(&mut self) {
        if let Some(mut live) = self.live.take() {
            live.return_to_drain();
        }
        self.leave_live();
    }

    pub fn offline(&mut self) -> &mut OfflineSource<'r> {
        &mut self.offline
    }

    pub fn live(&mut self) -> Option<&mut LiveSource<'r>> {
        self.live.as_mut()
    }

    fn clear_live(&mut self) {
        self.live = None;
        self.leave_live();
    }

    fn leave_live(&mut self) {
        self.await_live_keyframe = false;
        self.offline.pacer().request_reanchor();
    }
}

fn drops_before_live_keyframe(packet: &DemuxedPacket, await_keyframe: &mut bool) -> bool {
    if !*await_keyframe {
        return false;
    }
    if packet.kind == PacketKind::Video && packet.packet.is_key() {
        *await_keyframe = false;
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::av::Packet;
    use crate::media::demux::PacketKind;

    fn packet(kind: PacketKind) -> DemuxedPacket {
        packet_with_key(kind, false)
    }

    fn packet_with_key(kind: PacketKind, key: bool) -> DemuxedPacket {
        DemuxedPacket::new(
            kind,
            Packet::new_with_payload(1, 0, 0, key).expect("packet"),
        )
    }

    #[test]
    fn live_epoch_waits_for_the_first_video_keyframe() {
        let mut await_keyframe = true;
        assert!(drops_before_live_keyframe(
            &packet(PacketKind::Audio),
            &mut await_keyframe
        ));
        assert!(await_keyframe);
        assert!(drops_before_live_keyframe(
            &packet(PacketKind::Video),
            &mut await_keyframe
        ));
        assert!(await_keyframe, "a non-key video packet is still dropped");

        let keyframe = packet_with_key(PacketKind::Video, true);
        assert!(!drops_before_live_keyframe(&keyframe, &mut await_keyframe));
        assert!(!await_keyframe, "the keyframe ends the gate");
        assert!(!drops_before_live_keyframe(
            &packet(PacketKind::Audio),
            &mut await_keyframe
        ));
    }

    #[test]
    fn with_source_stamps_provenance() {
        let tagged = packet(PacketKind::Video).with_source(SourceId::Live);
        assert_eq!(tagged.source(), Some(SourceId::Live));
    }
}
