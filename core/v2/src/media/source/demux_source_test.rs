    use super::*;
    use crate::media::demux::DemuxError;
    use std::collections::VecDeque;

    struct FakeReader {
        reads: VecDeque<Result<RawRead, DemuxError>>,
        timing: RawTiming,
    }

    impl FakeReader {
        fn new(reads: Vec<Result<RawRead, DemuxError>>) -> Self {
            Self {
                reads: reads.into(),
                timing: RawTiming::default(),
            }
        }
    }

    impl RawPacketReader for FakeReader {
        fn read_packet(&mut self, _packet: &mut Packet) -> Result<RawRead, DemuxError> {
            self.reads.pop_front().unwrap_or(Ok(RawRead::Eof))
        }

        fn last_read_timing(&self) -> RawTiming {
            self.timing
        }

        fn timeout(&self) -> Duration {
            Duration::from_millis(50)
        }
    }

    fn selection() -> StreamSelection {
        StreamSelection { video: 3, audio: 7 }
    }

    #[test]
    fn classifies_selected_and_other_streams() {
        let reader = FakeReader::new(vec![
            Ok(RawRead::Packet { stream_index: 3 }),
            Ok(RawRead::Packet { stream_index: 7 }),
            Ok(RawRead::Packet { stream_index: 9 }),
            Ok(RawRead::Eof),
        ]);
        let mut demux = TaggedDemuxer::new(reader, selection());
        assert_eq!(demux.next_packet().unwrap().unwrap().kind, PacketKind::Video);
        assert_eq!(demux.next_packet().unwrap().unwrap().kind, PacketKind::Audio);
        assert_eq!(demux.next_packet().unwrap().unwrap().kind, PacketKind::Other);
        assert!(demux.next_packet().unwrap().is_none(), "Eof ends the stream");
    }

    #[test]
    fn maps_raw_timing_onto_the_packet() {
        let mut reader = FakeReader::new(vec![Ok(RawRead::Packet { stream_index: 3 })]);
        reader.timing = RawTiming {
            srt_enter_ns: 1,
            srt_exit_ns: 2,
            srt_wait_ns: 3,
            srt_bytes: 4,
            srt_recv: RawTiming::default().srt_recv,
            read_enter_ns: 5,
            read_exit_ns: 6,
        };
        let mut demux = TaggedDemuxer::new(reader, selection());
        let packet = demux.next_packet().unwrap().unwrap();
        assert_eq!(packet.timing, reader_timing());
        assert_eq!(packet.source(), None, "the tagger never stamps provenance");
    }

    fn reader_timing() -> PacketTiming {
        RawTiming {
            srt_enter_ns: 1,
            srt_exit_ns: 2,
            srt_wait_ns: 3,
            srt_bytes: 4,
            srt_recv: RawTiming::default().srt_recv,
            read_enter_ns: 5,
            read_exit_ns: 6,
        }
        .into()
    }

    #[test]
    fn read_errors_propagate() {
        let reader = FakeReader::new(vec![Err(DemuxError::ReadFailed { code: -5 })]);
        let mut demux = TaggedDemuxer::new(reader, selection());
        match demux.next_packet() {
            Err(error) => assert_eq!(error, DemuxError::ReadFailed { code: -5 }),
            Ok(_) => panic!("a reader error must propagate"),
        }
    }

    #[test]
    fn strict_selection_enforces_the_invariant() {
        use crate::ffi::av::{AV_CODEC_ID_HEVC, AVMEDIA_TYPE_VIDEO};
        let only_video = StreamDescriptor {
            index: 0,
            pid: None,
            codec_type: AVMEDIA_TYPE_VIDEO,
            codec_id: AV_CODEC_ID_HEVC,
        };
        assert_eq!(
            strict_selection(&[only_video]),
            Err(DemuxError::NoAudioStream)
        );
    }
