use std::collections::HashMap;
use std::fmt;

use crate::config::{MuxConfig, VideoCodec};

pub const TS_PACKET_SIZE: usize = 188;
pub const TS_SYNC_BYTE: u8 = 0x47;
pub const PAT_PID: u16 = 0x0000;
pub const NULL_PID: u16 = 0x1fff;
pub const STREAM_TYPE_H264: u8 = 0x1b;
pub const STREAM_TYPE_HEVC: u8 = 0x24;
pub const STREAM_TYPE_AAC_ADTS: u8 = 0x0f;

const PES_STREAM_ID_VIDEO: u8 = 0xe0;
const PES_STREAM_ID_AUDIO: u8 = 0xc0;
const ADAPTATION_FLAG_PCR: u8 = 0x10;
const ADAPTATION_FLAG_RANDOM_ACCESS: u8 = 0x40;
const TABLE_VERSION: u8 = 0;
const TS_PAYLOAD_CAPACITY: usize = 184;
const TS_PAYLOAD_CAPACITY_WITH_PCR: usize = 176;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxError {
    AudioPesTooLarge,
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AudioPesTooLarge => f.write_str("audio PES payload exceeds 65535 bytes"),
        }
    }
}

impl std::error::Error for MuxError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TsMuxerConfig {
    pub program_number: u16,
    pub transport_stream_id: u16,
    pub pmt_pid: u16,
    pub video_pid: u16,
    pub audio_pid: u16,
    pub video_codec: VideoCodec,
}

impl TsMuxerConfig {
    pub fn from_config(mux: &MuxConfig, video_codec: VideoCodec) -> Self {
        Self {
            program_number: mux.program_number,
            transport_stream_id: mux.transport_stream_id,
            pmt_pid: mux.pmt_pid,
            video_pid: mux.video_pid,
            audio_pid: mux.audio_pid,
            video_codec,
        }
    }
}

pub struct TsMuxer {
    config: TsMuxerConfig,
    continuity: HashMap<u16, u8>,
}

impl TsMuxer {
    pub fn new(config: TsMuxerConfig) -> Self {
        Self {
            config,
            continuity: HashMap::new(),
        }
    }

    pub fn config(&self) -> TsMuxerConfig {
        self.config
    }

    pub fn write_tables(&mut self, out: &mut Vec<u8>) {
        self.write_pat(out);
        self.write_pmt(out);
    }

    pub fn write_pat(&mut self, out: &mut Vec<u8>) {
        let section = self.pat_section();
        let mut payload = vec![0u8];
        payload.extend_from_slice(&section);
        payload.resize(TS_PAYLOAD_CAPACITY, 0xff);
        self.write_payload(out, PAT_PID, true, &payload, None, false);
    }

    pub fn write_pmt(&mut self, out: &mut Vec<u8>) {
        let section = self.pmt_section();
        let mut payload = vec![0u8];
        payload.extend_from_slice(&section);
        payload.resize(TS_PAYLOAD_CAPACITY, 0xff);
        self.write_payload(out, self.config.pmt_pid, true, &payload, None, false);
    }

    pub fn write_video(
        &mut self,
        out: &mut Vec<u8>,
        pts_90k: u64,
        dts_90k: u64,
        keyframe: bool,
        payload: &[u8],
    ) {
        let pes = video_pes(pts_90k, dts_90k, payload);
        self.write_payload(out, self.config.video_pid, true, &pes, Some(dts_90k), keyframe);
    }

    pub fn write_audio(
        &mut self,
        out: &mut Vec<u8>,
        pts_90k: u64,
        payload: &[u8],
    ) -> Result<(), MuxError> {
        let pes = audio_pes(pts_90k, payload)?;
        self.write_payload(out, self.config.audio_pid, true, &pes, None, false);
        Ok(())
    }

    fn write_payload(
        &mut self,
        out: &mut Vec<u8>,
        pid: u16,
        pusi: bool,
        payload: &[u8],
        pcr_base: Option<u64>,
        random_access: bool,
    ) {
        let mut offset = 0usize;
        while offset < payload.len() || (payload.is_empty() && offset == 0) {
            let first = offset == 0;
            let use_pcr = first && pcr_base.is_some();
            let use_random_access = first && random_access;
            let capacity = if use_pcr || use_random_access {
                TS_PAYLOAD_CAPACITY_WITH_PCR
            } else {
                TS_PAYLOAD_CAPACITY
            };
            let remaining = payload.len() - offset;
            let chunk_len = remaining.min(capacity);
            let chunk = &payload[offset..offset + chunk_len];
            let packet_pcr = if use_pcr { pcr_base } else { None };
            let packet_random_access = use_random_access;
            self.write_packet(
                out,
                pid,
                first && pusi,
                chunk,
                packet_pcr,
                packet_random_access,
            );
            offset += chunk_len;
            if payload.is_empty() {
                break;
            }
        }
    }

    fn write_packet(
        &mut self,
        out: &mut Vec<u8>,
        pid: u16,
        pusi: bool,
        payload: &[u8],
        pcr_base: Option<u64>,
        random_access: bool,
    ) {
        let needs_adaptation = pcr_base.is_some() || random_access || payload.len() < TS_PAYLOAD_CAPACITY;
        let adaptation_length = if needs_adaptation {
            TS_PAYLOAD_CAPACITY - 1 - payload.len()
        } else {
            0
        };
        let adaptation_field_control = if needs_adaptation { 0x03 } else { 0x01 };
        let continuity = self.next_continuity(pid);

        out.push(TS_SYNC_BYTE);
        out.push(((pusi as u8) << 6) | (((pid >> 8) as u8) & 0x1f));
        out.push(pid as u8);
        out.push((adaptation_field_control << 4) | continuity);

        if needs_adaptation {
            out.push(adaptation_length as u8);
            if adaptation_length >= 1 {
                let mut flags = 0u8;
                if pcr_base.is_some() {
                    flags |= ADAPTATION_FLAG_PCR;
                }
                if random_access {
                    flags |= ADAPTATION_FLAG_RANDOM_ACCESS;
                }
                out.push(flags);
                let mut consumed = 1usize;
                if let Some(base) = pcr_base {
                    out.extend_from_slice(&encode_pcr(base, 0));
                    consumed += 6;
                }
                for _ in consumed..adaptation_length {
                    out.push(0xff);
                }
            }
        }
        out.extend_from_slice(payload);
    }

    fn next_continuity(&mut self, pid: u16) -> u8 {
        let entry = self.continuity.entry(pid).or_insert(0);
        let current = *entry;
        *entry = (current + 1) & 0x0f;
        current
    }

    fn pat_section(&self) -> Vec<u8> {
        let mut section = vec![0x00, 0x00, 0x00];
        let mut body = Vec::new();
        body.extend_from_slice(&self.config.transport_stream_id.to_be_bytes());
        body.push(0xc0 | ((TABLE_VERSION & 0x1f) << 1) | 0x01);
        body.push(0);
        body.push(0);
        body.extend_from_slice(&self.config.program_number.to_be_bytes());
        body.push(0xe0 | (((self.config.pmt_pid >> 8) as u8) & 0x1f));
        body.push(self.config.pmt_pid as u8);
        let section_length = body.len() + 4;
        section[1] = 0xb0 | (((section_length >> 8) as u8) & 0x0f);
        section[2] = section_length as u8;
        section.extend_from_slice(&body);
        let crc = crc32_mpeg2(&section);
        section.extend_from_slice(&crc.to_be_bytes());
        section
    }

    fn pmt_section(&self) -> Vec<u8> {
        let mut section = vec![0x02, 0x00, 0x00];
        let mut body = Vec::new();
        body.extend_from_slice(&self.config.program_number.to_be_bytes());
        body.push(0xc0 | ((TABLE_VERSION & 0x1f) << 1) | 0x01);
        body.push(0);
        body.push(0);
        body.push(0xe0 | (((self.config.video_pid >> 8) as u8) & 0x1f));
        body.push(self.config.video_pid as u8);
        body.push(0xf0);
        body.push(0x00);
        push_stream(
            &mut body,
            video_stream_type(self.config.video_codec),
            self.config.video_pid,
        );
        push_stream(&mut body, STREAM_TYPE_AAC_ADTS, self.config.audio_pid);
        let section_length = body.len() + 4;
        section[1] = 0xb0 | (((section_length >> 8) as u8) & 0x0f);
        section[2] = section_length as u8;
        section.extend_from_slice(&body);
        let crc = crc32_mpeg2(&section);
        section.extend_from_slice(&crc.to_be_bytes());
        section
    }
}

fn push_stream(body: &mut Vec<u8>, stream_type: u8, pid: u16) {
    body.push(stream_type);
    body.push(0xe0 | (((pid >> 8) as u8) & 0x1f));
    body.push(pid as u8);
    body.push(0xf0);
    body.push(0x00);
}

fn video_stream_type(codec: VideoCodec) -> u8 {
    match codec {
        VideoCodec::Hevc => STREAM_TYPE_HEVC,
        VideoCodec::H264 => STREAM_TYPE_H264,
    }
}

fn video_pes(pts_90k: u64, dts_90k: u64, payload: &[u8]) -> Vec<u8> {
    let mut pes = Vec::with_capacity(19 + payload.len());
    pes.extend_from_slice(&[0x00, 0x00, 0x01, PES_STREAM_ID_VIDEO]);
    pes.extend_from_slice(&0u16.to_be_bytes());
    pes.push(0x80);
    pes.push(0xc0);
    pes.push(10);
    pes.extend_from_slice(&encode_timestamp(0x03, pts_90k));
    pes.extend_from_slice(&encode_timestamp(0x01, dts_90k));
    pes.extend_from_slice(payload);
    pes
}

fn audio_pes(pts_90k: u64, payload: &[u8]) -> Result<Vec<u8>, MuxError> {
    let length = payload
        .len()
        .checked_add(8)
        .and_then(|value| u16::try_from(value).ok())
        .ok_or(MuxError::AudioPesTooLarge)?;
    let mut pes = Vec::with_capacity(14 + payload.len());
    pes.extend_from_slice(&[0x00, 0x00, 0x01, PES_STREAM_ID_AUDIO]);
    pes.extend_from_slice(&length.to_be_bytes());
    pes.push(0x80);
    pes.push(0x80);
    pes.push(5);
    pes.extend_from_slice(&encode_timestamp(0x02, pts_90k));
    pes.extend_from_slice(payload);
    Ok(pes)
}

fn encode_timestamp(prefix: u8, value: u64) -> [u8; 5] {
    let value = value & 0x1_ffff_ffff;
    [
        (prefix << 4) | ((((value >> 30) & 0x07) as u8) << 1) | 1,
        ((value >> 22) & 0xff) as u8,
        ((((value >> 15) & 0x7f) as u8) << 1) | 1,
        ((value >> 7) & 0xff) as u8,
        (((value & 0x7f) as u8) << 1) | 1,
    ]
}

fn encode_pcr(base_90k: u64, extension: u16) -> [u8; 6] {
    let base = base_90k & 0x1_ffff_ffff;
    let extension = extension & 0x1ff;
    [
        (base >> 25) as u8,
        (base >> 17) as u8,
        (base >> 9) as u8,
        (base >> 1) as u8,
        (((base & 1) as u8) << 7) | 0x7e | (((extension >> 8) & 0x01) as u8),
        extension as u8,
    ]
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
