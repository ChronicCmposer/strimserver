use std::collections::HashMap;
use std::fmt;

pub const TS_PACKET_SIZE: usize = 188;
pub const TS_PROBE_MAX_BYTES: usize = 32 * 1024;
pub const TS_SYNC_BYTE: u8 = 0x47;
pub const PAT_PID: u16 = 0x0000;
pub const NULL_PID: u16 = 0x1fff;
pub const PMT_TABLE_ID: u8 = 0x02;
pub const PAT_TABLE_ID: u8 = 0x00;
pub const STREAM_TYPE_HEVC: u8 = 0x24;

const MAX_SECTION_LENGTH: usize = 1021;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioStream {
    pub pid: u16,
    pub stream_type: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramInfo {
    pub program_number: u16,
    pub pmt_pid: u16,
    pub pcr_pid: u16,
    pub video_pid: u16,
    pub video_stream_type: u8,
    pub audio: Option<AudioStream>,
}

impl ProgramInfo {
    pub fn video_is_hevc(&self) -> bool {
        self.video_stream_type == STREAM_TYPE_HEVC
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError {
    NoSync,
    NoPat,
    NoPmt,
    NoVideoStream,
    UnsupportedVideoCodec { stream_type: u8 },
    UnsupportedAudioCodec { stream_type: u8 },
    InvalidSection { table_id: u8 },
}

impl ProbeError {
    pub fn metric_reason(&self) -> &'static str {
        match self {
            ProbeError::UnsupportedAudioCodec { .. } => "codec",
            _ => "probe",
        }
    }

    pub fn message(&self) -> String {
        match self {
            ProbeError::NoSync => "no MPEG-TS sync byte in probe prefix".to_string(),
            ProbeError::NoPat => "no PAT within probe cap".to_string(),
            ProbeError::NoPmt => "no PMT within probe cap".to_string(),
            ProbeError::NoVideoStream => "PMT lists no video stream".to_string(),
            ProbeError::UnsupportedVideoCodec { stream_type } => format!(
                "unsupported video codec stream_type 0x{stream_type:02x} (expected HEVC 0x24)"
            ),
            ProbeError::UnsupportedAudioCodec { stream_type } => format!(
                "unsupported audio codec stream_type 0x{stream_type:02x} (AAC 0x0f/0x1c only)"
            ),
            ProbeError::InvalidSection { table_id } => {
                format!("malformed PSI section table_id 0x{table_id:02x}")
            }
        }
    }
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ProbeError {}

#[derive(Clone, Debug)]
pub struct TeeBuffer {
    cap: usize,
    retained: Vec<u8>,
    replay_pos: usize,
    truncated: bool,
}

impl TeeBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            retained: Vec::new(),
            replay_pos: 0,
            truncated: false,
        }
    }

    pub fn with_probe_cap() -> Self {
        Self::new(TS_PROBE_MAX_BYTES)
    }

    pub fn record(&mut self, chunk: &[u8]) {
        let room = self.cap.saturating_sub(self.retained.len());
        if chunk.len() > room {
            self.truncated = true;
        }
        let take = room.min(chunk.len());
        self.retained.extend_from_slice(&chunk[..take]);
    }

    pub fn prefix(&self) -> &[u8] {
        &self.retained
    }

    pub fn replay_remaining(&self) -> usize {
        self.retained.len().saturating_sub(self.replay_pos)
    }

    pub fn replay_into(&mut self, dst: &mut [u8]) -> usize {
        let remaining = self.replay_remaining();
        let n = remaining.min(dst.len());
        if n == 0 {
            return 0;
        }
        dst[..n].copy_from_slice(&self.retained[self.replay_pos..self.replay_pos + n]);
        self.replay_pos += n;
        n
    }

    pub fn reset_replay(&mut self) {
        self.replay_pos = 0;
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    pub fn probe(&self) -> Result<ProgramInfo, ProbeError> {
        parse_pat_pmt(self.prefix())
    }

    pub fn probe_exhausted(&self) -> bool {
        self.retained.len() >= self.cap
    }
}

pub fn parse_pat_pmt(prefix: &[u8]) -> Result<ProgramInfo, ProbeError> {
    let scan_len = prefix.len().min(TS_PROBE_MAX_BYTES);
    let data = &prefix[..scan_len];

    let mut scanner = PsiScanner::new();
    let mut pmt_pid: Option<u16> = None;
    let mut saw_pat = false;
    let mut offset = find_sync(data, 0).ok_or(ProbeError::NoSync)?;

    while offset + TS_PACKET_SIZE <= data.len() {
        let packet = &data[offset..offset + TS_PACKET_SIZE];
        offset += TS_PACKET_SIZE;

        if packet[0] != TS_SYNC_BYTE {
            offset = match find_sync(data, offset) {
                Some(next) => next,
                None => break,
            };
            continue;
        }

        if packet[1] & 0x80 != 0 {
            continue;
        }

        let pusi = packet[1] & 0x40 != 0;
        let pid = (((packet[1] & 0x1f) as u16) << 8) | packet[2] as u16;
        let adaptation_field_control = (packet[3] >> 4) & 0x03;
        if adaptation_field_control == 0 {
            continue;
        }

        let payload_start = if adaptation_field_control & 0x02 != 0 {
            let adaptation_len = packet[4] as usize;
            5 + adaptation_len
        } else {
            4
        };
        if adaptation_field_control == 0x02 || payload_start >= TS_PACKET_SIZE {
            continue;
        }
        let payload = &packet[payload_start..];

        let wanted = pid == PAT_PID || pmt_pid == Some(pid);
        if !wanted {
            continue;
        }

        let mut sections = Vec::new();
        scanner.push(pid, pusi, payload, &mut sections);

        for section in sections {
            if pid == PAT_PID && section[0] == PAT_TABLE_ID {
                if crc32_mpeg(&section) != 0 {
                    continue;
                }
                match parse_pat(&section) {
                    Ok(Some(found)) => {
                        pmt_pid = Some(found);
                        saw_pat = true;
                    }
                    Ok(None) => {}
                    Err(_) => continue,
                }
            } else if Some(pid) == pmt_pid && section[0] == PMT_TABLE_ID {
                if crc32_mpeg(&section) != 0 {
                    continue;
                }
                return parse_pmt(&section, pid);
            }
        }
    }

    if saw_pat {
        Err(ProbeError::NoPmt)
    } else {
        Err(ProbeError::NoPat)
    }
}

fn find_sync(data: &[u8], from: usize) -> Option<usize> {
    let mut index = from;
    while index < data.len() {
        if data[index] == TS_SYNC_BYTE
            && (index + TS_PACKET_SIZE >= data.len()
                || data[index + TS_PACKET_SIZE] == TS_SYNC_BYTE)
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

#[derive(Debug, Default)]
struct PsiScanner {
    partial: HashMap<u16, Vec<u8>>,
}

impl PsiScanner {
    fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, pid: u16, pusi: bool, payload: &[u8], out: &mut Vec<Vec<u8>>) {
        if payload.is_empty() {
            return;
        }

        if pusi {
            let pointer = payload[0] as usize;
            let section_start = 1 + pointer;
            if section_start > payload.len() {
                self.partial.remove(&pid);
                return;
            }

            if let Some(mut previous) = self.partial.remove(&pid) {
                previous.extend_from_slice(&payload[1..section_start]);
                let _ = extract_sections(previous, out);
            }

            let fresh = payload[section_start..].to_vec();
            if let Some(remainder) = extract_sections(fresh, out) {
                self.partial.insert(pid, remainder);
            }
            return;
        }

        if let Some(previous) = self.partial.remove(&pid) {
            if let Some(remainder) = extract_sections_with_prefix(previous, payload, out) {
                self.partial.insert(pid, remainder);
            }
        }
    }
}

fn extract_sections_with_prefix(
    mut buffer: Vec<u8>,
    payload: &[u8],
    out: &mut Vec<Vec<u8>>,
) -> Option<Vec<u8>> {
    buffer.extend_from_slice(payload);
    extract_sections(buffer, out)
}

fn extract_sections(mut buffer: Vec<u8>, out: &mut Vec<Vec<u8>>) -> Option<Vec<u8>> {
    loop {
        if buffer.len() < 3 {
            break;
        }
        let section_length = (((buffer[1] & 0x0f) as usize) << 8) | buffer[2] as usize;
        if section_length > MAX_SECTION_LENGTH {
            return None;
        }
        let total = 3 + section_length;
        if buffer.len() < total {
            break;
        }
        let section: Vec<u8> = buffer.drain(..total).collect();
        out.push(section);
    }

    if buffer.is_empty() {
        None
    } else {
        Some(buffer)
    }
}

fn parse_pat(section: &[u8]) -> Result<Option<u16>, ProbeError> {
    if section.len() < 12 {
        return Err(ProbeError::InvalidSection { table_id: section[0] });
    }
    let body_start = 8;
    let body_end = section.len() - 4;
    if body_end < body_start {
        return Err(ProbeError::InvalidSection { table_id: section[0] });
    }

    let body = &section[body_start..body_end];
    for entry in body.chunks_exact(4) {
        let program_number = u16::from_be_bytes([entry[0], entry[1]]);
        let pid = (((entry[2] & 0x1f) as u16) << 8) | entry[3] as u16;
        if program_number != 0 {
            return Ok(Some(pid));
        }
    }
    Ok(None)
}

fn parse_pmt(section: &[u8], pmt_pid: u16) -> Result<ProgramInfo, ProbeError> {
    if section.len() < 16 {
        return Err(ProbeError::InvalidSection { table_id: section[0] });
    }
    let table_id = section[0];
    if table_id != PMT_TABLE_ID {
        return Err(ProbeError::InvalidSection { table_id });
    }

    let program_number = u16::from_be_bytes([section[3], section[4]]);
    let pcr_pid = (((section[8] & 0x1f) as u16) << 8) | section[9] as u16;
    let program_info_length = (((section[10] & 0x0f) as usize) << 8) | section[11] as usize;

    let mut position = 12 + program_info_length;
    let body_end = section.len() - 4;
    if position > body_end {
        return Err(ProbeError::InvalidSection { table_id });
    }

    let mut video: Option<(u16, u8)> = None;
    let mut audio: Option<AudioStream> = None;
    let mut unsupported_audio: Option<u8> = None;

    while position + 5 <= body_end {
        let stream_type = section[position];
        let elementary_pid =
            (((section[position + 1] & 0x1f) as u16) << 8) | section[position + 2] as u16;
        let es_info_length =
            (((section[position + 3] & 0x0f) as usize) << 8) | section[position + 4] as usize;
        if position + 5 + es_info_length > body_end {
            return Err(ProbeError::InvalidSection { table_id });
        }
        position += 5 + es_info_length;

        if video.is_none() && is_video_stream_type(stream_type) {
            video = Some((elementary_pid, stream_type));
            continue;
        }
        if audio.is_none() && is_audio_stream_type(stream_type) {
            audio = Some(AudioStream {
                pid: elementary_pid,
                stream_type,
            });
        } else if audio.is_none() && is_non_aac_audio_stream_type(stream_type) {
            unsupported_audio.get_or_insert(stream_type);
        }
    }

    let (video_pid, video_stream_type) = video.ok_or(ProbeError::NoVideoStream)?;
    if video_stream_type != STREAM_TYPE_HEVC {
        return Err(ProbeError::UnsupportedVideoCodec { stream_type: video_stream_type });
    }
    if audio.is_none() {
        if let Some(stream_type) = unsupported_audio {
            return Err(ProbeError::UnsupportedAudioCodec { stream_type });
        }
    }

    Ok(ProgramInfo {
        program_number,
        pmt_pid,
        pcr_pid,
        video_pid,
        video_stream_type,
        audio,
    })
}

fn is_video_stream_type(stream_type: u8) -> bool {
    matches!(
        stream_type,
        0x01 |
        0x02 |
        0x10 |
        STREAM_TYPE_HEVC |
        0x1b |
        0x42 |
        0xea
    )
}

fn is_audio_stream_type(stream_type: u8) -> bool {
    matches!(stream_type, 0x0f | 0x1c)
}

fn is_non_aac_audio_stream_type(stream_type: u8) -> bool {
    matches!(
        stream_type,
        0x03 |
        0x04 |
        0x11 |
        0x81 |
        0x87
    )
}

pub fn crc32_mpeg(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in bytes {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}
