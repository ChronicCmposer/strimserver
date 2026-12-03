//! D112: the FLV muxer must emit a well-formed RTMP chunk stream.
//!
//! The production `RtmpMuxer` is opened against a tiny in-process RTMP server
//! stub (handshake + `_result`/`onStatus`), write_header and a few seconds of
//! synthetic H.264/AAC packets are written, and the raw client-to-server bytes
//! are decoded with a faithful port of the RTMP chunk reader used to diagnose
//! canary 11 (`rtmp_decode.py`).
//!
//! The regression this pins: with direct AVIO the FLV muxer cannot rewrite the
//! onMetaData tag size after the bytes left the buffer, so the data message
//! header length is 0 while its body follows and every later chunk boundary is
//! misaligned.  The test asserts the metadata message has a positive length and
//! that the whole stream decodes to the end with only known message types.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use strimserver_v2::ffi::av::{AV_PIX_FMT_YUV420P, AVRational};
use strimserver_v2::media::av::{EncodedPacket, Encoder, Packet, RtmpMuxer, StreamKind};
use strimserver_v2::media::mux_rtmp::{FlvOptions, WriteDeadline};

const HANDSHAKE_CLIENT_BYTES: usize = 1 + 1536 + 1536;
const DEFAULT_CHUNK_SIZE: usize = 128;

/// Client-to-server bytes captured by the stub, including the handshake.
type Capture = Arc<Mutex<Vec<u8>>>;

struct CaptureReader {
    stream: TcpStream,
    capture: Capture,
}

impl Read for CaptureReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let read = self.stream.read(out)?;
        self.capture
            .lock()
            .expect("capture lock")
            .extend_from_slice(&out[..read]);
        Ok(read)
    }
}

/// One decoded RTMP message from the captured client stream.
#[derive(Debug)]
struct Message {
    offset: usize,
    csid: usize,
    type_id: u8,
    length: usize,
    body: Vec<u8>,
}

#[derive(Clone, Copy, Default)]
struct ChannelState {
    timestamp: u32,
    delta: u32,
    length: usize,
    type_id: u8,
    stream_id: u32,
    extended: bool,
}

struct ChunkDecoder {
    chunk_size: usize,
    states: std::collections::HashMap<usize, ChannelState>,
    partial: std::collections::HashMap<usize, Vec<u8>>,
}

impl ChunkDecoder {
    fn new() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            states: std::collections::HashMap::new(),
            partial: std::collections::HashMap::new(),
        }
    }

    /// Decode every message in `bytes`, or return a human-readable desync error.
    fn decode_all(&mut self, bytes: &[u8]) -> Result<Vec<Message>, String> {
        let mut messages = Vec::new();
        let mut pos = 0usize;
        while pos < bytes.len() {
            let message_start = pos;
            let byte0 = bytes[pos];
            pos += 1;
            let format = byte0 >> 6;
            let mut csid = usize::from(byte0 & 0x3F);
            if csid == 0 {
                if pos >= bytes.len() {
                    return Err("truncated 2-byte basic header".to_owned());
                }
                csid = 64 + usize::from(bytes[pos]);
                pos += 1;
            } else if csid == 1 {
                if pos + 2 > bytes.len() {
                    return Err("truncated 3-byte basic header".to_owned());
                }
                csid = 64 + usize::from(bytes[pos]) + 256 * usize::from(bytes[pos + 1]);
                pos += 2;
            }

            let mut state = self.states.get(&csid).copied().unwrap_or_default();
            match format {
                0 => {
                    if pos + 11 > bytes.len() {
                        return Err("truncated fmt0 message header".to_owned());
                    }
                    let timestamp = be24(&bytes[pos..pos + 3]);
                    let length = be24(&bytes[pos + 3..pos + 6]);
                    state.type_id = bytes[pos + 6];
                    state.stream_id = u32::from_le_bytes([
                        bytes[pos + 7],
                        bytes[pos + 8],
                        bytes[pos + 9],
                        bytes[pos + 10],
                    ]);
                    state.delta = 0;
                    state.extended = timestamp == 0xFF_FFFF;
                    state.timestamp = timestamp;
                    state.length = length as usize;
                    pos += 11;
                }
                1 => {
                    if pos + 7 > bytes.len() {
                        return Err("truncated fmt1 message header".to_owned());
                    }
                    let delta = be24(&bytes[pos..pos + 3]);
                    state.length = be24(&bytes[pos + 3..pos + 6]) as usize;
                    state.type_id = bytes[pos + 6];
                    state.delta = delta;
                    state.extended = delta == 0xFF_FFFF;
                    pos += 7;
                }
                2 => {
                    if pos + 3 > bytes.len() {
                        return Err("truncated fmt2 message header".to_owned());
                    }
                    let delta = be24(&bytes[pos..pos + 3]);
                    state.delta = delta;
                    state.extended = delta == 0xFF_FFFF;
                    pos += 3;
                }
                _ => {}
            }

            if state.extended && format <= 2 {
                if pos + 4 > bytes.len() {
                    return Err("truncated extended timestamp".to_owned());
                }
                let extended = u32::from_be_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                ]);
                pos += 4;
                if format == 0 {
                    state.timestamp = extended;
                } else {
                    state.delta = extended;
                }
            } else if state.extended && format == 3 {
                // A continuation of an extended-timestamp message repeats the
                // 4-byte field on the wire.
                if pos + 4 > bytes.len() {
                    return Err("truncated fmt3 extended timestamp".to_owned());
                }
                pos += 4;
            }

            let remaining = match self.partial.get(&csid) {
                Some(partial) => state.length.saturating_sub(partial.len()),
                None => {
                    if format != 0 {
                        state.timestamp = state.timestamp.wrapping_add(state.delta);
                    }
                    state.length
                }
            };
            if remaining == 0 && !self.partial.contains_key(&csid) {
                // RTMP allows an empty message; it has no body chunk.
                self.states.insert(csid, state);
                messages.push(Message {
                    offset: message_start,
                    csid,
                    type_id: state.type_id,
                    length: state.length,
                    body: Vec::new(),
                });
                continue;
            }
            let take = remaining.min(self.chunk_size);
            if pos + take > bytes.len() {
                return Err(format!(
                    "truncated body at {pos}: wanted {take} bytes for csid {csid}"
                ));
            }
            let body = self.partial.entry(csid).or_default();
            body.extend_from_slice(&bytes[pos..pos + take]);
            pos += take;
            self.states.insert(csid, state);

            if body.len() == state.length {
                let complete = self.partial.remove(&csid).expect("entry exists");
                messages.push(Message {
                    offset: message_start,
                    csid,
                    type_id: state.type_id,
                    length: state.length,
                    body: complete,
                });
            } else if body.len() > state.length {
                return Err(format!(
                    "message on csid {csid} overran: {} > {}",
                    body.len(),
                    state.length
                ));
            }
        }
        Ok(messages)
    }
}

fn be24(bytes: &[u8]) -> u32 {
    (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2])
}

// ---------------------------------------------------------------------------
// Stub RTMP server
// ---------------------------------------------------------------------------

struct ServerDecoder {
    chunk_size: usize,
    states: std::collections::HashMap<usize, ChannelState>,
    partial: std::collections::HashMap<usize, Vec<u8>>,
}

impl ServerDecoder {
    fn new() -> Self {
        Self {
            chunk_size: DEFAULT_CHUNK_SIZE,
            states: std::collections::HashMap::new(),
            partial: std::collections::HashMap::new(),
        }
    }

    /// Block until one complete message is read or the peer closes/times out.
    fn read_message<R: Read>(&mut self, reader: &mut R) -> io::Result<Option<Message>> {
        loop {
            let byte0 = match read_byte(reader)? {
                Some(byte) => byte,
                None => return Ok(None),
            };
            let format = byte0 >> 6;
            let mut csid = usize::from(byte0 & 0x3F);
            if csid == 0 {
                csid = 64 + usize::from(read_required(reader)?);
            } else if csid == 1 {
                let low = usize::from(read_required(reader)?);
                let high = usize::from(read_required(reader)?);
                csid = 64 + low + 256 * high;
            }

            let mut state = self.states.get(&csid).copied().unwrap_or_default();
            match format {
                0 => {
                    let header = read_exact_vec(reader, 11)?;
                    let timestamp = be24(&header[0..3]);
                    state.length = be24(&header[3..6]) as usize;
                    state.type_id = header[6];
                    state.stream_id = u32::from_le_bytes([
                        header[7], header[8], header[9], header[10],
                    ]);
                    state.delta = 0;
                    state.extended = timestamp == 0xFF_FFFF;
                    state.timestamp = timestamp;
                }
                1 => {
                    let header = read_exact_vec(reader, 7)?;
                    let delta = be24(&header[0..3]);
                    state.length = be24(&header[3..6]) as usize;
                    state.type_id = header[6];
                    state.delta = delta;
                    state.extended = delta == 0xFF_FFFF;
                }
                2 => {
                    let header = read_exact_vec(reader, 3)?;
                    let delta = be24(&header[0..3]);
                    state.delta = delta;
                    state.extended = delta == 0xFF_FFFF;
                }
                _ => {}
            }

            if state.extended && format <= 2 {
                let extended = read_exact_vec(reader, 4)?;
                let value = u32::from_be_bytes([extended[0], extended[1], extended[2], extended[3]]);
                if format == 0 {
                    state.timestamp = value;
                } else {
                    state.delta = value;
                }
            } else if state.extended && format == 3 {
                read_exact_vec(reader, 4)?;
            }

            let considered = match self.partial.get(&csid) {
                Some(partial) => state.length.saturating_sub(partial.len()),
                None => {
                    if format != 0 {
                        state.timestamp = state.timestamp.wrapping_add(state.delta);
                    }
                    state.length
                }
            };
            if considered == 0 && !self.partial.contains_key(&csid) {
                self.states.insert(csid, state);
                return Ok(Some(Message {
                    offset: 0,
                    csid,
                    type_id: state.type_id,
                    length: state.length,
                    body: Vec::new(),
                }));
            }
            let take = considered.min(self.chunk_size);
            let chunk = read_exact_vec(reader, take)?;
            let body = self.partial.entry(csid).or_default();
            body.extend_from_slice(&chunk);
            self.states.insert(csid, state);
            if body.len() == state.length {
                let complete = self.partial.remove(&csid).expect("entry exists");
                return Ok(Some(Message {
                    offset: 0,
                    csid,
                    type_id: state.type_id,
                    length: state.length,
                    body: complete,
                }));
            }
        }
    }
}

fn read_byte<R: Read>(reader: &mut R) -> io::Result<Option<u8>> {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(error)
                if error.kind() == io::ErrorKind::Interrupted
                    || error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                return Ok(None)
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_required<R: Read>(reader: &mut R) -> io::Result<u8> {
    read_byte(reader)?.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
}

fn read_exact_vec<R: Read>(reader: &mut R, len: usize) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; len];
    reader.read_exact(&mut buffer)?;
    Ok(buffer)
}

fn write_message(
    stream: &mut TcpStream,
    chunk_size: usize,
    csid: u8,
    type_id: u8,
    stream_id: u32,
    body: &[u8],
) -> io::Result<()> {
    // Full fmt0 header; timestamps are zero for every stub response.
    let mut header = Vec::with_capacity(12);
    header.push(csid);
    header.extend_from_slice(&[0, 0, 0]);
    header.extend_from_slice(&((body.len() as u32) & 0xFF_FFFF).to_be_bytes()[1..]);
    header.push(type_id);
    header.extend_from_slice(&stream_id.to_le_bytes());
    stream.write_all(&header)?;
    let mut written = 0usize;
    while written < body.len() {
        let take = (body.len() - written).min(chunk_size);
        stream.write_all(&body[written..written + take])?;
        written += take;
        if written < body.len() {
            // Continuation chunk: fmt3, same csid, no message header.
            stream.write_all(&[0xC0 | csid])?;
        }
    }
    if body.is_empty() {
        // An empty message still needs its single header chunk above.
    }
    Ok(())
}

fn amf_string(out: &mut Vec<u8>, value: &str) {
    out.push(0x02);
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn amf_number(out: &mut Vec<u8>, value: f64) {
    out.push(0x00);
    out.extend_from_slice(&value.to_bits().to_be_bytes());
}

fn amf_null(out: &mut Vec<u8>) {
    out.push(0x05);
}

fn amf_object_start(out: &mut Vec<u8>) {
    out.push(0x03);
}

fn amf_object_end(out: &mut Vec<u8>) {
    // AMF0 object end is a zero-length field name followed by the end marker.
    out.extend_from_slice(&[0x00, 0x00, 0x09]);
}

fn amf_field_name(out: &mut Vec<u8>, key: &str) {
    out.extend_from_slice(&(key.len() as u16).to_be_bytes());
    out.extend_from_slice(key.as_bytes());
}

fn amf_property(out: &mut Vec<u8>, key: &str, value: &str) {
    amf_field_name(out, key);
    amf_string(out, value);
}

fn read_amf_string(body: &[u8]) -> Option<(String, usize)> {
    if body.len() < 3 || body[0] != 0x02 {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([body[1], body[2]]));
    let end = 3 + len;
    if body.len() < end {
        return None;
    }
    Some((String::from_utf8_lossy(&body[3..end]).into_owned(), end))
}

fn read_amf_number(body: &[u8]) -> Option<(f64, usize)> {
    if body.len() < 9 || body[0] != 0x00 {
        return None;
    }
    let mut bits = [0u8; 8];
    bits.copy_from_slice(&body[1..9]);
    Some((f64::from_bits(u64::from_be_bytes(bits)), 9))
}

fn command_and_transaction(body: &[u8]) -> Option<(String, f64)> {
    let (command, used) = read_amf_string(body)?;
    let (transaction, _) = read_amf_number(&body[used..])?;
    Some((command, transaction))
}

fn send_result(
    stream: &mut TcpStream,
    chunk_size: usize,
    transaction: f64,
    payload: &[u8],
) -> io::Result<()> {
    let mut body = Vec::new();
    amf_string(&mut body, "_result");
    amf_number(&mut body, transaction);
    amf_null(&mut body);
    body.extend_from_slice(payload);
    write_message(stream, chunk_size, 3, 20, 0, &body)
}

fn send_publish_start(stream: &mut TcpStream, chunk_size: usize) -> io::Result<()> {
    let mut object = Vec::new();
    amf_object_start(&mut object);
    amf_property(&mut object, "level", "status");
    amf_property(&mut object, "code", "NetStream.Publish.Start");
    amf_property(&mut object, "description", "stream is now published");
    amf_object_end(&mut object);

    let mut body = Vec::new();
    amf_string(&mut body, "onStatus");
    amf_number(&mut body, 0.0);
    amf_null(&mut body);
    body.extend_from_slice(&object);
    write_message(stream, chunk_size, 5, 20, 1, &body)
}

fn serve_rtmp(stream: TcpStream, capture: Capture) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    let mut reader = CaptureReader { stream, capture };

    // C0 + C1.  In output/publish mode libav does not validate the server
    // digest, so S0/S1/S2 can be a fixed handshake.
    let mut c0c1 = [0u8; 1537];
    reader.read_exact(&mut c0c1)?;
    let mut server = vec![0u8; 1 + 1536 + 1536];
    server[0] = 3;
    for (index, byte) in server[1..1537].iter_mut().enumerate() {
        *byte = (index % 251) as u8;
    }
    server[1537..].copy_from_slice(&c0c1[1..1537]);
    reader
        .stream
        .write_all(&server)
        .map_err(|error| io::Error::new(error.kind(), format!("S0/S1/S2: {error}")))?;

    // C2 (client echo).
    let mut c2 = [0u8; 1536];
    reader.read_exact(&mut c2)?;

    let mut decoder = ServerDecoder::new();
    while let Some(message) = decoder.read_message(&mut reader)? {
        if message.type_id == 1 && message.body.len() >= 4 {
            decoder.chunk_size = (u32::from_be_bytes([
                message.body[0],
                message.body[1],
                message.body[2],
                message.body[3],
            ]) & 0x7FFF_FFFF) as usize;
            continue;
        }
        if message.type_id != 20 {
            continue;
        }
        let Some((command, transaction)) = command_and_transaction(&message.body) else {
            continue;
        };
        match command.as_str() {
            "connect" => {
                // Empty command-object result is enough; libav only checks the
                // tracked method name and then moves on to createStream.
                let mut object = Vec::new();
                amf_object_start(&mut object);
                amf_object_end(&mut object);
                send_result(&mut reader.stream, decoder.chunk_size, transaction, &object)?;
            }
            "createStream" => {
                let mut number = Vec::new();
                amf_number(&mut number, 1.0);
                send_result(&mut reader.stream, decoder.chunk_size, transaction, &number)?;
            }
            "publish" => {
                send_publish_start(&mut reader.stream, decoder.chunk_size)?;
            }
            _ => {}
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

#[test]
fn d112_rtmp_chunk_stream_keeps_metadata_length_and_stays_in_sync() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind RTMP stub");
    listener
        .set_nonblocking(false)
        .expect("listener stays blocking");
    let port = listener.local_addr().expect("local addr").port();
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let server_capture = Arc::clone(&capture);
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept RTMP client");
        serve_rtmp(stream, server_capture)
    });

    // Synthetic H.264 stream: an unopened NVENC context still exposes the
    // H.264 codec parameters the FLV muxer needs; the packet payloads only
    // have to exercise FLV/RTMP framing.
    let mut video = Encoder::new("h264_nvenc").expect("h264_nvenc is linked");
    video
        .set_dimensions(640, 360)
        .expect("video dimensions");
    video
        .set_pixel_format(AV_PIX_FMT_YUV420P)
        .expect("video pixel format");
    video
        .set_time_base(AVRational { num: 1, den: 60 })
        .expect("video time base");
    video
        .set_frame_rate(AVRational { num: 60, den: 1 })
        .expect("video frame rate");

    let mut audio = Encoder::new("libfdk_aac").expect("libfdk_aac is linked");
    audio
        .set_audio_format(48_000, strimserver_v2::ffi::av::AV_SAMPLE_FMT_S16, 1024, 2, 0)
        .expect("audio format");
    audio
        .set_time_base(AVRational { num: 1, den: 48_000 })
        .expect("audio time base");
    audio
        .set_bit_rate(160_000, None, None, None)
        .expect("audio bit rate");
    audio.open().expect("libfdk_aac opens");

    let url = format!("rtmp://127.0.0.1:{port}/app/d112key");
    let mut muxer = RtmpMuxer::open_with_flv(
        &url,
        Arc::new(WriteDeadline::new()),
        FlvOptions::default(),
    )
    .expect("RTMP output opens against the stub");
    muxer.add_video_stream(&video).expect("video stream");
    muxer.disable_auto_bitstream_filters_for_test();
    muxer.add_audio_stream(&audio).expect("audio stream");
    muxer.write_header().expect("FLV/RTMP header writes");

    // Two seconds at 60 fps with a keyframe every 60 frames, plus 1024-sample
    // AAC packets across the same interval.
    for index in 0..120i64 {
        let key = index % 60 == 0;
        let video_packet = Packet::new_with_payload(48, index, index, key).expect("video packet");
        let mut video_packet =
            EncodedPacket::new(video_packet, StreamKind::Video, index, index, 1);
        muxer
            .write_packet(&mut video_packet)
            .expect("video packet writes");

        let sample = index * 1024;
        let audio_packet =
            Packet::new_with_payload(32, sample, sample, true).expect("audio packet");
        let mut audio_packet =
            EncodedPacket::new(audio_packet, StreamKind::Audio, sample, sample, 1024);
        muxer
            .write_packet(&mut audio_packet)
            .expect("audio packet writes");
    }
    muxer.write_trailer().expect("trailer writes");
    drop(muxer);
    server.join().expect("stub server exits").expect("stub server ok");

    let bytes = capture.lock().expect("capture lock").clone();
    assert!(
        bytes.len() > HANDSHAKE_CLIENT_BYTES,
        "captured {} client bytes, only the handshake arrived",
        bytes.len()
    );

    let mut decoder = ChunkDecoder::new();
    let messages = decoder
        .decode_all(&bytes[HANDSHAKE_CLIENT_BYTES..])
        .unwrap_or_else(|error| panic!("RTMP chunk stream desynchronised: {error}"));

    const KNOWN_TYPES: [u8; 10] = [1, 2, 3, 4, 5, 6, 8, 9, 18, 20];
    for message in &messages {
        assert!(
            KNOWN_TYPES.contains(&message.type_id),
            "unknown RTMP message type {} at offset {} (csid {}, length {})",
            message.type_id,
            message.offset,
            message.csid,
            message.length
        );
    }

    let metadata = messages
        .iter()
        .find(|message| message.type_id == 18)
        .expect("the client must send an AMF0 data (@setDataFrame) message");
    assert!(
        metadata.length > 0,
        "D112: @setDataFrame/onMetaData message header length must be > 0, got {}",
        metadata.length
    );
    let (first, used) = read_amf_string(&metadata.body)
        .expect("metadata body must begin with an AMF0 string");
    assert_eq!(first, "@setDataFrame", "metadata wrapper");
    let (second, _) = read_amf_string(&metadata.body[used..])
        .expect("metadata body must continue with onMetaData");
    assert_eq!(second, "onMetaData", "metadata command");

    let video_messages: Vec<&Message> = messages
        .iter()
        .filter(|message| message.type_id == 9)
        .collect();
    assert!(!video_messages.is_empty(), "at least one video message");
    let first_video = video_messages[0];
    assert!(
        first_video.body.len() >= 5,
        "video tag payload is too short: {}",
        first_video.body.len()
    );
    assert_eq!(
        first_video.body[0] & 0x0F,
        7,
        "FLV video tag codec id must be AVC (7), got {:#x}",
        first_video.body[0]
    );
    assert_eq!(
        first_video.body[1], 0,
        "the first video tag must be the AVC sequence header before any NALU"
    );
    assert!(
        video_messages.iter().any(|message| message.body.len() > 1 && message.body[1] == 1),
        "at least one AVC NALU packet must follow the sequence header"
    );

    let audio_messages: Vec<&Message> = messages
        .iter()
        .filter(|message| message.type_id == 8)
        .collect();
    assert!(!audio_messages.is_empty(), "at least one audio message");
    for message in &audio_messages {
        assert!(!message.body.is_empty(), "audio tag payload is empty");
        assert_eq!(
            message.body[0], 0xAF,
            "FLV AAC 44.1/48 kHz stereo tag flags must be 0xAF, got {:#x}",
            message.body[0]
        );
    }
}
