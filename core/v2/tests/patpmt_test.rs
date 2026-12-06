//! PAT/PMT pre-parse coverage for CONTRACT §5.2–§5.3.
//!
//! These tests build real MPEG-TS packet streams (PAT, PMT, CRC-32/MPEG-2
//! trailers) and drive the real [`parse_pat_pmt`] / [`TeeBuffer`] code.  They
//! cover the accept path, every fail-closed probe error the ingest gate maps to
//! `reason="probe"`, PSI reassembly across TS packets, CRC rejection, sync
//! recovery, and the bounded replay prefix libavformat later consumes.

use strimserver_v2::media::patpmt::{
    crc32_mpeg, parse_pat_pmt, AudioStream, ProbeError, ProgramInfo, TeeBuffer,
    PMT_TABLE_ID, PAT_TABLE_ID, STREAM_TYPE_HEVC, TS_PACKET_SIZE, TS_SYNC_BYTE,
};

const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
const AUDIO_PID: u16 = 0x0101;
const AUDIO_STREAM_TYPE: u8 = 0x0f;

fn finish_section(table_id: u8, body: &[u8]) -> Vec<u8> {
    let section_length = body.len() + 4;
    assert!(section_length <= 0x0fff, "section too large for 12-bit length");

    let mut section = Vec::with_capacity(3 + body.len() + 4);
    section.push(table_id);
    section.push(0xb0 | ((section_length >> 8) as u8 & 0x0f));
    section.push(section_length as u8);
    section.extend_from_slice(body);

    // Appending the CRC register over header+body makes the whole section
    // evaluate to zero, which is exactly what the parser checks.
    let crc = crc32_mpeg(&section);
    section.extend_from_slice(&crc.to_be_bytes());
    section
}

fn pat_section(pmt_pid: u16) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u16.to_be_bytes()); // transport_stream_id
    body.push(0xc1); // version 0, current_next_indicator = 1
    body.push(0); // section_number
    body.push(0); // last_section_number
    body.extend_from_slice(&1u16.to_be_bytes()); // program_number
    body.extend_from_slice(&(0xe000 | pmt_pid).to_be_bytes()); // PMT PID
    finish_section(PAT_TABLE_ID, &body)
}

fn pmt_section(program_number: u16, streams: &[(u8, u16)]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&program_number.to_be_bytes());
    body.push(0xc1); // version 0, current_next_indicator = 1
    body.push(0); // section_number
    body.push(0); // last_section_number
    body.extend_from_slice(&(0xe000 | VIDEO_PID).to_be_bytes()); // PCR_PID
    body.extend_from_slice(&0xf000u16.to_be_bytes()); // program_info_length = 0

    for (stream_type, pid) in streams {
        body.push(*stream_type);
        body.extend_from_slice(&(0xe000 | pid).to_be_bytes());
        body.extend_from_slice(&0xf000u16.to_be_bytes()); // ES_info_length = 0
    }

    finish_section(PMT_TABLE_ID, &body)
}

fn ts_packets(pid: u16, section: &[u8]) -> Vec<[u8; TS_PACKET_SIZE]> {
    let mut packets = Vec::new();
    let mut offset = 0;
    let mut first = true;
    let mut continuity = 0u8;

    while offset < section.len() {
        let mut packet = [0xffu8; TS_PACKET_SIZE];
        packet[0] = TS_SYNC_BYTE;
        packet[1] = ((pid >> 8) as u8 & 0x1f) | if first { 0x40 } else { 0x00 };
        packet[2] = pid as u8;
        packet[3] = 0x10 | (continuity & 0x0f); // payload only
        continuity = continuity.wrapping_add(1) & 0x0f;

        let payload_start = if first {
            packet[4] = 0; // pointer_field
            5
        } else {
            4
        };
        let take = (TS_PACKET_SIZE - payload_start).min(section.len() - offset);
        packet[payload_start..payload_start + take]
            .copy_from_slice(&section[offset..offset + take]);
        offset += take;
        first = false;
        packets.push(packet);
    }

    packets
}

fn concat_packets(packets: &[[u8; TS_PACKET_SIZE]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(packets.len() * TS_PACKET_SIZE);
    for packet in packets {
        out.extend_from_slice(packet);
    }
    out
}

fn hevc_program() -> ProgramInfo {
    ProgramInfo {
        program_number: 1,
        pmt_pid: PMT_PID,
        pcr_pid: VIDEO_PID,
        video_pid: VIDEO_PID,
        video_stream_type: STREAM_TYPE_HEVC,
        audio: Some(AudioStream {
            pid: AUDIO_PID,
            stream_type: AUDIO_STREAM_TYPE,
        }),
    }
}

fn stream_with(pat_pid: u16, pmt: &[u8]) -> Vec<u8> {
    let mut packets = ts_packets(pat_pid, &pat_section(PMT_PID));
    packets.extend(ts_packets(PMT_PID, pmt));
    concat_packets(&packets)
}

#[test]
fn parses_hevc_pat_pmt_with_audio() {
    let pmt = pmt_section(1, &[(STREAM_TYPE_HEVC, VIDEO_PID), (AUDIO_STREAM_TYPE, AUDIO_PID)]);
    let ts = stream_with(0, &pmt);

    let program = parse_pat_pmt(&ts).expect("HEVC program must parse");
    assert_eq!(program, hevc_program());
    assert!(program.video_is_hevc());
    assert_eq!(program.audio.unwrap().pid, AUDIO_PID);
}

#[test]
fn accepts_a_program_without_audio() {
    let pmt = pmt_section(1, &[(STREAM_TYPE_HEVC, VIDEO_PID)]);
    let ts = stream_with(0, &pmt);

    let program = parse_pat_pmt(&ts).expect("missing audio is allowed");
    assert_eq!(program.audio, None);
    assert_eq!(program.video_pid, VIDEO_PID);
}

#[test]
fn reassembles_a_pmt_that_spans_two_transport_packets() {
    // 40 elementary streams push the PMT past one 188-byte packet.
    let mut streams = vec![(STREAM_TYPE_HEVC, VIDEO_PID)];
    streams.extend((0..40).map(|i| (AUDIO_STREAM_TYPE, 0x0200 + i)));
    let pmt = pmt_section(1, &streams);
    assert!(pmt.len() > 183, "test PMT must span packets");

    let packets = ts_packets(PMT_PID, &pmt);
    assert!(packets.len() >= 2);

    let mut ts = concat_packets(&ts_packets(0, &pat_section(PMT_PID)));
    ts.extend(concat_packets(&packets));

    let program = parse_pat_pmt(&ts).expect("split PMT must reassemble");
    assert_eq!(program.video_pid, VIDEO_PID);
    assert_eq!(program.audio.unwrap().pid, 0x0200);
}

#[test]
fn rejects_non_hevc_video() {
    let pmt = pmt_section(1, &[(0x1b, VIDEO_PID)]); // H.264
    let ts = stream_with(0, &pmt);

    assert_eq!(
        parse_pat_pmt(&ts),
        Err(ProbeError::UnsupportedVideoCodec { stream_type: 0x1b })
    );
}

#[test]
fn rejects_a_pmt_without_video() {
    let pmt = pmt_section(1, &[(AUDIO_STREAM_TYPE, AUDIO_PID)]);
    let ts = stream_with(0, &pmt);

    assert_eq!(parse_pat_pmt(&ts), Err(ProbeError::NoVideoStream));
}

#[test]
fn reports_no_pmt_after_a_valid_pat() {
    let ts = concat_packets(&ts_packets(0, &pat_section(PMT_PID)));
    assert_eq!(parse_pat_pmt(&ts), Err(ProbeError::NoPmt));
}

#[test]
fn reports_no_sync_when_no_aligned_packet_exists() {
    assert_eq!(parse_pat_pmt(&[0u8; 400]), Err(ProbeError::NoSync));
    assert_eq!(parse_pat_pmt(&[]), Err(ProbeError::NoSync));
}

#[test]
fn a_corrupt_pat_is_skipped_and_reported_as_no_pat() {
    let mut section = pat_section(PMT_PID);
    // Flip a payload byte so the CRC no longer validates.
    section[9] ^= 0xff;

    let ts = concat_packets(&ts_packets(0, &section));
    assert_eq!(parse_pat_pmt(&ts), Err(ProbeError::NoPat));
}

#[test]
fn resynchronizes_after_leading_garbage() {
    let pmt = pmt_section(1, &[(STREAM_TYPE_HEVC, VIDEO_PID)]);
    let mut ts = vec![0u8; 37];
    ts.extend(stream_with(0, &pmt));

    assert_eq!(parse_pat_pmt(&ts).unwrap().video_pid, VIDEO_PID);
}

#[test]
fn tee_buffer_is_bounded_and_replays_the_retained_prefix_once() {
    let mut tee = TeeBuffer::new(8);
    tee.record(&[1, 2, 3]);
    tee.record(&[4, 5, 6, 7, 8, 9]);

    assert_eq!(tee.prefix(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert!(tee.is_truncated());
    assert_eq!(tee.cap(), 8);
    assert_eq!(tee.replay_remaining(), 8);

    let mut first = [0u8; 5];
    assert_eq!(tee.replay_into(&mut first), 5);
    assert_eq!(first, [1, 2, 3, 4, 5]);

    let mut rest = [0u8; 16];
    assert_eq!(tee.replay_into(&mut rest), 3);
    assert_eq!(&rest[..3], &[6, 7, 8]);
    assert_eq!(tee.replay_into(&mut rest), 0);
    assert_eq!(tee.replay_remaining(), 0);

    tee.reset_replay();
    assert_eq!(tee.replay_remaining(), 8);
}

#[test]
fn tee_probe_reports_until_the_retained_prefix_is_exhausted() {
    let pmt = pmt_section(1, &[(STREAM_TYPE_HEVC, VIDEO_PID)]);
    let ts = stream_with(0, &pmt);

    let mut tee = TeeBuffer::with_probe_cap();
    assert_eq!(tee.probe(), Err(ProbeError::NoSync));
    assert!(!tee.probe_exhausted());

    tee.record(&ts);
    assert_eq!(tee.probe().unwrap().video_pid, VIDEO_PID);
    assert!(!tee.probe_exhausted());

    let mut small = TeeBuffer::new(4);
    small.record(&[0, 1, 2, 3, 4]);
    assert!(small.probe_exhausted());
    assert!(small.is_truncated());
}

#[test]
fn probe_error_labels_are_the_ingest_metric_reasons() {
    assert_eq!(ProbeError::NoPat.metric_reason(), "probe");
    assert_eq!(ProbeError::NoPmt.metric_reason(), "probe");
    assert_eq!(
        ProbeError::UnsupportedVideoCodec { stream_type: 0x1b }.metric_reason(),
        "probe"
    );
    assert!(ProbeError::UnsupportedVideoCodec { stream_type: 0x1b }
        .message()
        .contains("0x1b"));
}

#[test]
fn aac_adts_and_raw_audio_are_accepted() {
    for stream_type in [0x0f_u8, 0x1c] {
        let pmt = pmt_section(
            1,
            &[(STREAM_TYPE_HEVC, VIDEO_PID), (stream_type, AUDIO_PID)],
        );
        let ts = stream_with(0, &pmt);
        let program = parse_pat_pmt(&ts).expect("AAC audio is accepted");
        assert_eq!(program.audio.unwrap().stream_type, stream_type);
    }
}

#[test]
fn non_aac_audio_is_rejected_with_reason_codec() {
    for stream_type in [0x11_u8, 0x81, 0x87, 0x03, 0x04] {
        let pmt = pmt_section(
            1,
            &[(STREAM_TYPE_HEVC, VIDEO_PID), (stream_type, AUDIO_PID)],
        );
        let ts = stream_with(0, &pmt);
        assert_eq!(
            parse_pat_pmt(&ts),
            Err(ProbeError::UnsupportedAudioCodec { stream_type })
        );
        assert_eq!(
            ProbeError::UnsupportedAudioCodec { stream_type }.metric_reason(),
            "codec"
        );
    }
}
