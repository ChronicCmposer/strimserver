use core::ffi::c_int;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use crate::ffi::av::AVRational;
use crate::ffi::srt::SrtRecvTiming;
use crate::media::av::Packet;
use crate::media::demux::{
    DemuxError, DemuxedPacket, PacketKind, PacketTiming, StreamDescriptor,
};
use crate::media::source::deadline::Deadline;
use crate::media::source::stream::{select_streams, StreamSelection};
use crate::media::source::PacketSource;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawRead {
    Eof,
    Packet { stream_index: c_int },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawTiming {
    pub srt_enter_ns: u64,
    pub srt_exit_ns: u64,
    pub srt_wait_ns: u64,
    pub srt_bytes: u64,
    pub srt_recv: SrtRecvTiming,
    pub read_enter_ns: u64,
    pub read_exit_ns: u64,
}

impl From<RawTiming> for PacketTiming {
    fn from(raw: RawTiming) -> Self {
        Self {
            srt_enter_ns: raw.srt_enter_ns,
            srt_exit_ns: raw.srt_exit_ns,
            srt_wait_ns: raw.srt_wait_ns,
            srt_bytes: raw.srt_bytes,
            srt_recv: raw.srt_recv,
            read_enter_ns: raw.read_enter_ns,
            read_exit_ns: raw.read_exit_ns,
        }
    }
}

pub trait RawPacketReader {
    fn read_packet(&mut self, packet: &mut Packet) -> Result<RawRead, DemuxError>;

    fn last_read_timing(&self) -> RawTiming;

    fn timeout(&self) -> Duration;

    fn stream_time_base(&self, _stream_index: c_int) -> Option<AVRational> {
        None
    }

    fn set_cancel_flag(&mut self, _cancelled: Arc<AtomicBool>) {}

    fn clear_sticky_error(&mut self) {}
}

impl<T: RawPacketReader + ?Sized> RawPacketReader for &mut T {
    fn read_packet(&mut self, packet: &mut Packet) -> Result<RawRead, DemuxError> {
        (**self).read_packet(packet)
    }

    fn last_read_timing(&self) -> RawTiming {
        (**self).last_read_timing()
    }

    fn timeout(&self) -> Duration {
        (**self).timeout()
    }

    fn stream_time_base(&self, stream_index: c_int) -> Option<AVRational> {
        (**self).stream_time_base(stream_index)
    }

    fn set_cancel_flag(&mut self, cancelled: Arc<AtomicBool>) {
        (**self).set_cancel_flag(cancelled)
    }

    fn clear_sticky_error(&mut self) {
        (**self).clear_sticky_error()
    }
}

pub struct TaggedDemuxer<R: RawPacketReader> {
    demux: R,
    selection: StreamSelection,
    deadline: Arc<Deadline>,
}

impl<R: RawPacketReader> TaggedDemuxer<R> {
    pub fn new(demux: R, selection: StreamSelection) -> Self {
        Self {
            demux,
            selection,
            deadline: Arc::new(Deadline::new()),
        }
    }

    pub fn with_deadline(
        demux: R,
        selection: StreamSelection,
        deadline: Arc<Deadline>,
    ) -> Self {
        Self {
            demux,
            selection,
            deadline,
        }
    }

    pub fn selection(&self) -> StreamSelection {
        self.selection
    }

    pub fn deadline(&self) -> Arc<Deadline> {
        self.deadline.clone()
    }

    pub fn demux(&self) -> &R {
        &self.demux
    }

    pub fn demux_mut(&mut self) -> &mut R {
        &mut self.demux
    }

    pub fn set_cancel(&mut self, cancelled: Arc<AtomicBool>) {
        self.deadline.set_cancel(cancelled.clone());
        self.demux.set_cancel_flag(cancelled);
        self.demux.clear_sticky_error();
    }
}

impl<R: RawPacketReader + Send> PacketSource for TaggedDemuxer<R> {
    fn next_packet(&mut self) -> Result<Option<DemuxedPacket>, DemuxError> {
        let mut packet = Packet::new().map_err(|error| DemuxError::ReadFailed {
            code: error.code,
        })?;

        self.deadline.arm(self.demux.timeout());
        let read = self.demux.read_packet(&mut packet);
        self.deadline.disarm();
        let read = read?;

        match read {
            RawRead::Eof => Ok(None),
            RawRead::Packet { stream_index } => {
                let kind = if stream_index == self.selection.video {
                    PacketKind::Video
                } else if stream_index == self.selection.audio {
                    PacketKind::Audio
                } else {
                    PacketKind::Other
                };
                if kind != PacketKind::Other {
                    if let Some(time_base) = self.demux.stream_time_base(stream_index) {
                        packet.set_time_base(time_base);
                    }
                }
                let timing = self.demux.last_read_timing().into();
                Ok(Some(DemuxedPacket::with_timing(kind, packet, timing)))
            }
        }
    }
}

pub fn strict_selection(streams: &[StreamDescriptor]) -> Result<StreamSelection, DemuxError> {
    select_streams(streams)
}

#[cfg(test)]
#[path = "demux_source_test.rs"]
mod tests;
