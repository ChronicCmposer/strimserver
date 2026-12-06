//! MPEG-TS PAT/PMT pre-parse and the AVIO replay tee (§5.2–§5.3).
//!
//! libav is fed a raw MPEG-TS byte stream over a custom AVIO callback. Before
//! `avformat_find_stream_info` runs, the session must know the PMT PID, the
//! elementary PIDs, and whether the video stream is HEVC. Parsing that here,
//! from a copy of the same bytes libavformat will later see, keeps the custom
//! demuxer from being probed as some other container and lets the codec gate
//! fail closed before any decode context is created.
//!
//! [`TeeBuffer`] retains at most [`TS_PROBE_MAX_BYTES`] of the prefix returned
//! by the SRT read callback. The parser reads only that retained copy; when
//! libavformat starts, the read callback replays the retained prefix through
//! [`TeeBuffer::replay_into`] and then resumes live reads. Bytes beyond the cap
//! are never retained: if PAT/PMT is not found within the cap the session must
//! fail closed rather than replay an incomplete prefix.
//!
//! Everything in this module is pure safe Rust. It never holds a libav handle
//! and never performs I/O; the SRT/AVIO owner passes it byte slices.

use std::collections::HashMap;
use std::fmt;

/// One MPEG-TS transport packet.
pub const TS_PACKET_SIZE: usize = 188;
/// Maximum prefix retained for the PAT/PMT probe (`TS_PROBE_MAX_BYTES`).
pub const TS_PROBE_MAX_BYTES: usize = 32 * 1024;
/// MPEG-TS sync byte.
pub const TS_SYNC_BYTE: u8 = 0x47;
/// PID carrying the Program Association Table.
pub const PAT_PID: u16 = 0x0000;
/// PID reserved for null packets.
pub const NULL_PID: u16 = 0x1fff;
/// PMT `table_id`.
pub const PMT_TABLE_ID: u8 = 0x02;
/// PAT `table_id`.
pub const PAT_TABLE_ID: u8 = 0x00;
/// HEVC / H.265 `stream_type` in a PMT.
pub const STREAM_TYPE_HEVC: u8 = 0x24;

/// Largest legal PSI `section_length` (12 bits, minus the 3-byte prefix).
const MAX_SECTION_LENGTH: usize = 1021;

/// One audio elementary stream advertised by a PMT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioStream {
    /// Elementary PID.
    pub pid: u16,
    /// PMT `stream_type` byte.
    pub stream_type: u8,
}

/// The program information the ingest gate needs before libavformat starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramInfo {
    pub program_number: u16,
    pub pmt_pid: u16,
    pub pcr_pid: u16,
    pub video_pid: u16,
    pub video_stream_type: u8,
    /// First audio stream, if the program has one. A missing audio track is
    /// allowed; silence is synthesized downstream (§5.8).
    pub audio: Option<AudioStream>,
}

impl ProgramInfo {
    /// True when the PMT advertised an HEVC video stream.
    pub fn video_is_hevc(&self) -> bool {
        self.video_stream_type == STREAM_TYPE_HEVC
    }
}

/// Why the PAT/PMT probe could not produce a usable [`ProgramInfo`].
///
/// Every variant maps to the `reason="probe"` rejection counter at the ingest
/// boundary (§5.3); the demux-level codec gate uses the separate
/// `reason="codec"` path after `avformat_find_stream_info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeError {
    /// No aligned TS sync byte was found in the retained prefix.
    NoSync,
    /// A PAT was not found before the probe cap.
    NoPat,
    /// A PAT was found but no matching PMT followed.
    NoPmt,
    /// The PMT listed no video elementary stream.
    NoVideoStream,
    /// The PMT's first video stream is not HEVC.
    UnsupportedVideoCodec { stream_type: u8 },
    /// The PMT's only audio stream is not AAC (`reason=codec`).
    UnsupportedAudioCodec { stream_type: u8 },
    /// A PSI section was malformed (bad length or CRC).
    InvalidSection { table_id: u8 },
}

impl ProbeError {
    /// Metric label for the SRT rejection counter (`strimserver_srt_rejected_total`).
    pub fn metric_reason(&self) -> &'static str {
        match self {
            ProbeError::UnsupportedAudioCodec { .. } => "codec",
            _ => "probe",
        }
    }

    /// Short human-readable `not-ready` reason for logs and `/status`.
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

/// A bounded copy of the AVIO read prefix that can be replayed to libavformat.
///
/// The SRT read callback calls [`record`](Self::record) with every chunk it
/// returns to libavformat. The probe reads [`prefix`](Self::prefix). Once the
/// probe succeeds, [`replay_into`](Self::replay_into) drains the retained copy
/// so `avformat_open_input`/`find_stream_info` see the same bytes from offset
/// zero; subsequent callback invocations then read the live socket.
#[derive(Clone, Debug)]
pub struct TeeBuffer {
    cap: usize,
    retained: Vec<u8>,
    replay_pos: usize,
    truncated: bool,
}

impl TeeBuffer {
    /// Create a tee retaining at most `cap` bytes (normally
    /// [`TS_PROBE_MAX_BYTES`]).
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            retained: Vec::new(),
            replay_pos: 0,
            truncated: false,
        }
    }

    /// Create the standard 32 KiB probe tee.
    pub fn with_probe_cap() -> Self {
        Self::new(TS_PROBE_MAX_BYTES)
    }

    /// Retain the leading bytes of `chunk`, up to the cap.
    ///
    /// Once the cap is reached every further byte is dropped and
    /// [`is_truncated`](Self::is_truncated) becomes true. A truncated tee must
    /// not be replayed past the retained prefix.
    pub fn record(&mut self, chunk: &[u8]) {
        let room = self.cap.saturating_sub(self.retained.len());
        if chunk.len() > room {
            self.truncated = true;
        }
        let take = room.min(chunk.len());
        self.retained.extend_from_slice(&chunk[..take]);
    }

    /// The retained prefix the parser inspects.
    pub fn prefix(&self) -> &[u8] {
        &self.retained
    }

    /// Number of retained bytes not yet replayed to libavformat.
    pub fn replay_remaining(&self) -> usize {
        self.retained.len().saturating_sub(self.replay_pos)
    }

    /// Copy the next slice of the retained prefix into `dst`.
    ///
    /// Returns the number of bytes copied. A return of `0` means the prefix is
    /// exhausted and the caller must read the live socket.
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

    /// Rewind the replay cursor to the start of the retained prefix.
    pub fn reset_replay(&mut self) {
        self.replay_pos = 0;
    }

    /// True when more input was seen than the tee retained.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Configured retention cap.
    pub fn cap(&self) -> usize {
        self.cap
    }

    /// Parse the retained prefix as PAT/PMT.
    ///
    /// The caller should retry as more bytes arrive and only treat a failure as
    /// definitive once [`prefix`](Self::prefix) has reached the cap (or the
    /// tee is truncated); see [`probe_exhausted`](Self::probe_exhausted).
    pub fn probe(&self) -> Result<ProgramInfo, ProbeError> {
        parse_pat_pmt(self.prefix())
    }

    /// True once the probe can no longer make progress: the retained prefix is
    /// at the cap, so a missing PAT/PMT is now a definitive failure.
    pub fn probe_exhausted(&self) -> bool {
        self.retained.len() >= self.cap
    }
}

/// Parse PAT and PMT from up to [`TS_PROBE_MAX_BYTES`] of an MPEG-TS prefix.
///
/// Returns the first complete program whose PMT advertises an HEVC video
/// stream. Packet corruption is tolerated (bad-CRC sections are skipped); a
/// missing PAT/PMT or a non-HEVC video stream is an error.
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
            // Lost alignment: resynchronize on the next aligned sync byte.
            offset = match find_sync(data, offset) {
                Some(next) => next,
                None => break,
            };
            continue;
        }

        if packet[1] & 0x80 != 0 {
            // transport_error_indicator: drop the packet (§5.2 tolerates
            // individual corrupt packets).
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
            // Adaptation field only, no payload, or a malformed length.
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

/// Find the next TS sync byte at or after `from` that is aligned to a 188-byte
/// packet boundary against the following byte.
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

/// Incremental PSI section assembler keyed by PID.
#[derive(Debug, Default)]
struct PsiScanner {
    partial: HashMap<u16, Vec<u8>>,
}

impl PsiScanner {
    fn new() -> Self {
        Self::default()
    }

    /// Feed one packet payload. Complete sections are appended to `out`.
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

            // The pointer bytes finish any previous section. Any remainder
            // past that boundary is stale; a new section starts at
            // `section_start`, so it is dropped with the old buffer.
            if let Some(mut previous) = self.partial.remove(&pid) {
                previous.extend_from_slice(&payload[1..section_start]);
                let _ = extract_sections(previous, out);
            }

            let fresh = payload[section_start..].to_vec();
            if let Some(remainder) = extract_sections(fresh, out) {
                // Keep a partial section; it may continue in the next packet.
                self.partial.insert(pid, remainder);
            }
            return;
        }

        if let Some(previous) = self.partial.remove(&pid) {
            if let Some(remainder) = extract_sections_with_prefix(previous, payload, out) {
                self.partial.insert(pid, remainder);
            }
        }
        // A continuation without a remembered section start is ignored.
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

/// Drain every complete section from `buffer`; return the incomplete tail.
fn extract_sections(mut buffer: Vec<u8>, out: &mut Vec<Vec<u8>>) -> Option<Vec<u8>> {
    loop {
        if buffer.len() < 3 {
            break;
        }
        let section_length = (((buffer[1] & 0x0f) as usize) << 8) | buffer[2] as usize;
        if section_length > MAX_SECTION_LENGTH {
            // Malformed length: drop everything buffered for this PID.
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

/// Parse a complete PAT section and return the first program's PMT PID.
fn parse_pat(section: &[u8]) -> Result<Option<u16>, ProbeError> {
    if section.len() < 12 {
        return Err(ProbeError::InvalidSection { table_id: section[0] });
    }
    // table_id + section_length + transport_stream_id + version/current +
    // section_number + last_section_number = 8 bytes, then 4-byte entries.
    let body_start = 8;
    let body_end = section.len() - 4; // strip CRC
    if body_end < body_start {
        return Err(ProbeError::InvalidSection { table_id: section[0] });
    }

    let body = &section[body_start..body_end];
    for entry in body.chunks_exact(4) {
        let program_number = u16::from_be_bytes([entry[0], entry[1]]);
        let pid = (((entry[2] & 0x1f) as u16) << 8) | entry[3] as u16;
        if program_number != 0 {
            // Nonzero program number: `pid` is the PMT PID.
            return Ok(Some(pid));
        }
    }
    Ok(None)
}

/// Parse a complete PMT section into [`ProgramInfo`].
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
    let body_end = section.len() - 4; // strip CRC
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

/// `stream_type` values that denote a video elementary stream in a PMT.
fn is_video_stream_type(stream_type: u8) -> bool {
    matches!(
        stream_type,
        0x01 | // MPEG-1 video
        0x02 | // MPEG-2 video
        0x10 | // MPEG-4 Part 2
        STREAM_TYPE_HEVC | // HEVC (0x24)
        0x1b | // H.264
        0x42 | // AVS
        0xea // VC-1
    )
}

/// `stream_type` values that denote the only audio codec this build decodes
/// (`Decoder::new("aac")`): ADTS AAC and raw AAC (MAJ-08).
fn is_audio_stream_type(stream_type: u8) -> bool {
    matches!(stream_type, 0x0f | 0x1c)
}

/// Audio stream types this build deliberately rejects with `reason=codec`
/// instead of silently selecting a stream the AAC decoder cannot handle.
fn is_non_aac_audio_stream_type(stream_type: u8) -> bool {
    matches!(
        stream_type,
        0x03 | // MPEG-1 audio
        0x04 | // MPEG-2 audio
        0x11 | // LATM AAC
        0x81 | // AC-3 (ATSC)
        0x87  // E-AC-3 (ATSC)
    )
}

/// MPEG-2 CRC-32 (polynomial 0x04C11DB7, no reflection). A valid section,
/// CRC included, evaluates to zero.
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
