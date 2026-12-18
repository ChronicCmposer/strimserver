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
