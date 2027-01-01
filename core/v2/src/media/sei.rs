pub const OBS_SEI_PAYLOAD_LEN: usize = 50;
pub const OBS_SEI_PAYLOAD_TYPE: u8 = 5;
pub const OBS_SEI_VERSION: u8 = 1;
pub const OBS_SEI_UUID_LEN: usize = 16;
pub const DEFAULT_OBS_SEI_UUID: [u8; 16] = [
    0x73, 0x74, 0x72, 0x69, 0x6d, 0x73, 0x65, 0x72, 0x76, 0x65, 0x72, 0x00, 0x00, 0x00, 0x00,
    0x01,
];
pub const DEFAULT_OBS_SEI_UUID_STRING: &str = "73747269-6d73-6572-7665-720000000001";

const HEVC_NAL_TYPE_PREFIX_SEI: u8 = 39;
const HEVC_NAL_TYPE_SUFFIX_SEI: u8 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObsSei {
    pub session_id: u64,
    pub frame_id: u64,
    pub timeline_ns: u64,
    pub unix_ns: u64,
}

pub fn parse_uuid(text: &str) -> Option<[u8; 16]> {
    let mut bytes = [0u8; OBS_SEI_UUID_LEN];
    let mut index = 0usize;
    let mut high: Option<u8> = None;
    for ch in text.trim().chars() {
        if ch == '-' {
            continue;
        }
        let digit = ch.to_digit(16)? as u8;
        if let Some(high_nibble) = high.take() {
            if index >= OBS_SEI_UUID_LEN {
                return None;
            }
            bytes[index] = (high_nibble << 4) | digit;
            index += 1;
        } else {
            high = Some(digit);
        }
    }
    if high.is_some() || index != OBS_SEI_UUID_LEN {
        return None;
    }
    Some(bytes)
}

pub fn parse_obs_sei(payload: &[u8], expected_uuid: &[u8; 16]) -> Option<ObsSei> {
    if payload.len() != OBS_SEI_PAYLOAD_LEN {
        return None;
    }
    if payload[..OBS_SEI_UUID_LEN] != expected_uuid[..] {
        return None;
    }
    if payload[OBS_SEI_UUID_LEN] != OBS_SEI_VERSION {
        return None;
    }
    Some(ObsSei {
        session_id: read_le_u64(&payload[18..26])?,
        frame_id: read_le_u64(&payload[26..34])?,
        timeline_ns: read_le_u64(&payload[34..42])?,
        unix_ns: read_le_u64(&payload[42..50])?,
    })
}

pub fn parse_obs_sei_from_hevc_payload(
    payload: &[u8],
    expected_uuid: &[u8; 16],
) -> Option<ObsSei> {
    let mut position = 0usize;
    let mut nal_start: Option<usize> = None;
    while position + 2 < payload.len() {
        if payload[position] == 0 && payload[position + 1] == 0 && payload[position + 2] == 1 {
            let separator = if position > 0 && payload[position - 1] == 0 {
                position - 1
            } else {
                position
            };
            if let Some(start) = nal_start {
                if let Some(obs) = parse_nal(&payload[start..separator], expected_uuid) {
                    return Some(obs);
                }
            }
            nal_start = Some(position + 3);
            position += 3;
        } else {
            position += 1;
        }
    }
    if let Some(start) = nal_start {
        if let Some(obs) = parse_nal(&payload[start..], expected_uuid) {
            return Some(obs);
        }
    }
    None
}

fn parse_nal(nal: &[u8], expected_uuid: &[u8; 16]) -> Option<ObsSei> {
    if nal.len() < 2 {
        return None;
    }
    let nal_type = (nal[0] >> 1) & 0x3f;
    if nal_type != HEVC_NAL_TYPE_PREFIX_SEI && nal_type != HEVC_NAL_TYPE_SUFFIX_SEI {
        return None;
    }
    let rbsp = unescape_rbsp(&nal[2..]);
    parse_sei_messages(&rbsp, expected_uuid)
}

fn unescape_rbsp(bytes: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if index + 2 < bytes.len()
            && bytes[index] == 0
            && bytes[index + 1] == 0
            && bytes[index + 2] == 3
        {
            rbsp.extend_from_slice(&bytes[index..index + 2]);
            index += 3;
        } else {
            rbsp.push(bytes[index]);
            index += 1;
        }
    }
    rbsp
}

fn parse_sei_messages(mut body: &[u8], expected_uuid: &[u8; 16]) -> Option<ObsSei> {
    loop {
        if body.is_empty() || body[0] == 0x80 {
            return None;
        }
        let (payload_type, rest) = read_sei_field(body)?;
        let (payload_size, rest) = read_sei_field(rest)?;
        if payload_size > rest.len() {
            return None;
        }
        let (message, rest) = rest.split_at(payload_size);
        body = rest;
        if payload_type == usize::from(OBS_SEI_PAYLOAD_TYPE) {
            if let Some(obs) = parse_obs_sei(message, expected_uuid) {
                return Some(obs);
            }
        }
    }
}

fn read_sei_field(data: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0usize;
    let mut index = 0usize;
    loop {
        let byte = *data.get(index)?;
        index += 1;
        value = value.saturating_add(usize::from(byte));
        if byte != 0xff {
            return Some((value, &data[index..]));
        }
    }
}

fn read_le_u64(bytes: &[u8]) -> Option<u64> {
    let array: [u8; 8] = bytes.try_into().ok()?;
    Some(u64::from_le_bytes(array))
}

#[cfg(test)]
#[path = "sei_test.rs"]
mod tests;
