use strimserver_obs::config::{MuxConfig, VideoCodec};
use strimserver_obs::muxer::*;

fn muxer(video_codec: VideoCodec) -> TsMuxer {
    TsMuxer::new(TsMuxerConfig::from_config(&MuxConfig::default(), video_codec))
}

fn packets(bytes: &[u8]) -> Vec<&[u8]> {
    assert_eq!(bytes.len() % TS_PACKET_SIZE, 0, "whole TS packets");
    let mut result = Vec::new();
    for packet in bytes.chunks_exact(TS_PACKET_SIZE) {
        assert_eq!(packet[0], TS_SYNC_BYTE);
        result.push(packet);
    }
    result
}

fn pid(packet: &[u8]) -> u16 {
    (u16::from(packet[1] & 0x1f) << 8) | u16::from(packet[2])
}

fn pusi(packet: &[u8]) -> bool {
    packet[1] & 0x40 != 0
}

fn cc(packet: &[u8]) -> u8 {
    packet[3] & 0x0f
}

fn afc(packet: &[u8]) -> u8 {
    (packet[3] >> 4) & 0x03
}

fn payload(packet: &[u8]) -> &[u8] {
    match afc(packet) {
        1 => &packet[4..],
        3 => {
            let length = usize::from(packet[4]);
            &packet[5 + length..]
        }
        other => panic!("unexpected afc {other}"),
    }
}

fn crc32_mpeg2(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04c1_1db7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn section(packet: &[u8]) -> &[u8] {
    let payload = payload(packet);
    let pointer = usize::from(payload[0]);
    &payload[1 + pointer..]
}

fn assert_section_crc(section_with_crc: &[u8]) {
    let split = section_with_crc.len() - 4;
    let expected = u32::from_be_bytes(section_with_crc[split..].try_into().unwrap());
    assert_eq!(crc32_mpeg2(&section_with_crc[..split]), expected);
}

#[test]
fn pat_and_pmt_match_configured_program_and_streams() {
    let mut muxer = muxer(VideoCodec::Hevc);
    let mut out = Vec::new();
    muxer.write_tables(&mut out);
    let packets = packets(&out);
    assert_eq!(packets.len(), 2);
    assert_eq!(pid(packets[0]), PAT_PID);
    assert!(pusi(packets[0]));
    assert_eq!(afc(packets[0]), 1);
    let pat = section(packets[0]);
    assert_eq!(pat[0], 0x00);
    assert_eq!(pat[1] & 0xf0, 0xb0);
    let pat_length = ((usize::from(pat[1] & 0x0f)) << 8) | usize::from(pat[2]);
    assert_eq!(pat_length, 13);
    assert_section_crc(&pat[..3 + pat_length]);
    assert_eq!(&pat[3..5], &1u16.to_be_bytes());
    assert_eq!(&pat[8..10], &1u16.to_be_bytes());
    assert_eq!(u16::from(pat[10] & 0x1f) << 8 | u16::from(pat[11]), 0x1000);

    assert_eq!(pid(packets[1]), 0x1000);
    let pmt = section(packets[1]);
    assert_eq!(pmt[0], 0x02);
    let pmt_length = ((usize::from(pmt[1] & 0x0f)) << 8) | usize::from(pmt[2]);
    assert_eq!(pmt_length, 23);
    assert_section_crc(&pmt[..3 + pmt_length]);
    assert_eq!(&pmt[3..5], &1u16.to_be_bytes());
    assert_eq!(u16::from(pmt[8] & 0x1f) << 8 | u16::from(pmt[9]), 0x0100);
    assert_eq!(pmt[10] & 0xf0, 0xf0);
    assert_eq!(pmt[12], STREAM_TYPE_HEVC);
    assert_eq!(u16::from(pmt[13] & 0x1f) << 8 | u16::from(pmt[14]), 0x0100);
    assert_eq!(pmt[17], STREAM_TYPE_AAC_ADTS);
    assert_eq!(u16::from(pmt[18] & 0x1f) << 8 | u16::from(pmt[19]), 0x0101);
}

#[test]
fn pmt_stream_type_follows_video_codec_and_override_mux_config() {
    let config = MuxConfig {
        program_number: 9,
        transport_stream_id: 77,
        pmt_pid: 0x0400,
        video_pid: 0x0200,
        audio_pid: 0x0201,
    };
    let mut muxer = TsMuxer::new(TsMuxerConfig::from_config(&config, VideoCodec::H264));
    assert_eq!(muxer.config().video_codec, VideoCodec::H264);
    let mut out = Vec::new();
    muxer.write_tables(&mut out);
    let packets = packets(&out);
    assert_eq!(pid(packets[1]), 0x0400);
    let pmt = section(packets[1]);
    assert_eq!(&pmt[3..5], &9u16.to_be_bytes());
    assert_eq!(pmt[12], STREAM_TYPE_H264);
    assert_eq!(u16::from(pmt[13] & 0x1f) << 8 | u16::from(pmt[14]), 0x0200);
    assert_eq!(pmt[17], STREAM_TYPE_AAC_ADTS);
    assert_eq!(u16::from(pmt[18] & 0x1f) << 8 | u16::from(pmt[19]), 0x0201);
    let pat = section(packets[0]);
    assert_eq!(&pat[3..5], &77u16.to_be_bytes());
}

#[test]
fn video_keyframe_writes_pcr_random_access_and_pes_timestamps() {
    let mut muxer = muxer(VideoCodec::Hevc);
    let mut out = Vec::new();
    let payload_data: Vec<u8> = (0..300u16).map(|i| (i % 251) as u8).collect();
    muxer.write_video(&mut out, 900_000, 899_000, true, &payload_data);
    let packets = packets(&out);
    assert_eq!(packets.len(), 2);
    assert_eq!(pid(packets[0]), 0x0100);
    assert!(pusi(packets[0]));
    assert_eq!(afc(packets[0]), 3);
    assert_eq!(packets[0][4], 183 - 176);
    assert_eq!(packets[0][5] & 0x10, 0x10);
    assert_eq!(packets[0][5] & 0x40, 0x40);
    let pcr = &packets[0][6..12];
    let base = (u64::from(pcr[0]) << 25)
        | (u64::from(pcr[1]) << 17)
        | (u64::from(pcr[2]) << 9)
        | (u64::from(pcr[3]) << 1)
        | u64::from(pcr[4] >> 7);
    assert_eq!(base, 899_000);
    assert_eq!(pcr[5], 0);
    let pes = payload(packets[0]);
    assert_eq!(&pes[..4], &[0x00, 0x00, 0x01, 0xe0]);
    assert_eq!(pes[5], 0);
    assert_eq!(pes[6], 0x80);
    assert_eq!(pes[7], 0xc0);
    assert_eq!(pes[8], 10);
    assert_eq!(pes[9] >> 4, 0x03);
    assert_eq!(pes[9] & 0x01, 1);
    assert_eq!(pes[14] >> 4, 0x01);
    assert_eq!(pes[14] & 0x01, 1);
    assert_eq!(&pes[19..], &payload_data[..157]);
    assert_eq!(pid(packets[1]), 0x0100);
    assert!(!pusi(packets[1]));
    assert_eq!(afc(packets[1]), 3);
    assert_eq!(payload(packets[1]), &payload_data[157..]);
    assert_eq!(cc(packets[0]), 0);
    assert_eq!(cc(packets[1]), 1);
}

#[test]
fn video_non_keyframe_and_audio_have_expected_headers_and_continuity() {
    let mut muxer = muxer(VideoCodec::Hevc);
    let mut out = Vec::new();
    muxer.write_video(&mut out, 90_000, 90_000, false, &[0xaa; 10]);
    let video = packets(&out);
    assert_eq!(video.len(), 1);
    assert_eq!(afc(video[0]), 3);
    assert_eq!(video[0][5] & 0x10, 0x10);
    assert_eq!(video[0][5] & 0x40, 0);
    let pes = payload(video[0]);
    assert_eq!(pes[9] >> 4, 0x03);

    let mut audio_out = Vec::new();
    muxer
        .write_audio(&mut audio_out, 48_000, &[0x11; 20])
        .expect("audio");
    let audio = packets(&audio_out);
    assert_eq!(audio.len(), 1);
    assert_eq!(pid(audio[0]), 0x0101);
    assert_eq!(cc(audio[0]), 0);
    assert_eq!(afc(audio[0]), 3);
    assert_eq!(audio[0][5] & 0x10, 0);
    let pes = payload(audio[0]);
    assert_eq!(&pes[..4], &[0x00, 0x00, 0x01, 0xc0]);
    assert_eq!(u16::from_be_bytes([pes[4], pes[5]]) as usize, 20 + 8);
    assert_eq!(pes[6], 0x80);
    assert_eq!(pes[7], 0x80);
    assert_eq!(pes[8], 5);
    assert_eq!(pes[9] >> 4, 0x02);
    assert_eq!(&pes[14..], &[0x11; 20][..]);

    let mut repeated = Vec::new();
    muxer.write_audio(&mut repeated, 50_000, &[]).expect("audio");
    assert_eq!(cc(packets(&repeated)[0]), 1);
}

#[test]
fn oversized_audio_pes_is_rejected() {
    let mut muxer = muxer(VideoCodec::Hevc);
    let mut out = Vec::new();
    assert_eq!(
        muxer.write_audio(&mut out, 0, &vec![0u8; 65_528]),
        Err(MuxError::AudioPesTooLarge)
    );
    assert!(out.is_empty());
}

#[test]
fn multiple_frames_keep_packet_size_and_per_pid_continuity() {
    let mut muxer = muxer(VideoCodec::Hevc);
    let mut out = Vec::new();
    muxer.write_tables(&mut out);
    for index in 0..10u64 {
        muxer.write_video(&mut out, index * 3000, index * 3000, index % 5 == 0, &[index as u8; 200]);
        muxer.write_audio(&mut out, index * 1920, &[index as u8; 30]).unwrap();
    }
    let mut video_cc = Vec::new();
    let mut audio_cc = Vec::new();
    for packet in packets(&out) {
        match pid(packet) {
            0x0100 => video_cc.push(cc(packet)),
            0x0101 => audio_cc.push(cc(packet)),
            0x0000 | 0x1000 => {}
            other => panic!("unexpected pid {other:#x}"),
        }
    }
    assert_eq!(video_cc.len(), 20);
    assert_eq!(audio_cc.len(), 10);
    for (index, value) in video_cc.iter().enumerate() {
        assert_eq!(*value, (index % 16) as u8);
    }
    for (index, value) in audio_cc.iter().enumerate() {
        assert_eq!(*value, (index % 16) as u8);
    }
    assert_eq!(out.len() % TS_PACKET_SIZE, 0);
}
