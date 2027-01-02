pub const OBS_SEI_PAYLOAD_LEN: usize = 50;
pub const OBS_SEI_UUID_LEN: usize = 16;
pub const OBS_SEI_VERSION: u8 = 1;
pub const DEFAULT_OBS_SEI_UUID: [u8; 16] = [
    0x73, 0x74, 0x72, 0x69, 0x6d, 0x73, 0x65, 0x72, 0x76, 0x65, 0x72, 0x00, 0x00, 0x00, 0x00,
    0x01,
];
pub const DEFAULT_OBS_SEI_UUID_STRING: &str = "73747269-6d73-6572-7665-720000000001";
pub const HEVC_NAL_TYPE_PREFIX_SEI: u8 = 39;
pub const HEVC_NAL_TYPE_SUFFIX_SEI: u8 = 40;
pub const HEVC_SEI_PAYLOAD_TYPE_USER_DATA_UNREGISTERED: u8 = 5;
pub const HEVC_ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObsSei {
    pub session_id: u64,
    pub frame_id: u64,
    pub timeline_ns: u64,
    pub unix_ns: u64,
}

pub fn parse_uuid(text: &str) -> Option<[u8; OBS_SEI_UUID_LEN]> {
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

pub fn encode_obs_sei_payload(sei: &ObsSei, uuid: &[u8; OBS_SEI_UUID_LEN], flags: u8) -> [u8; OBS_SEI_PAYLOAD_LEN] {
    let mut payload = [0u8; OBS_SEI_PAYLOAD_LEN];
    payload[..OBS_SEI_UUID_LEN].copy_from_slice(uuid);
    payload[16] = OBS_SEI_VERSION;
    payload[17] = flags;
    payload[18..26].copy_from_slice(&sei.session_id.to_le_bytes());
    payload[26..34].copy_from_slice(&sei.frame_id.to_le_bytes());
    payload[34..42].copy_from_slice(&sei.timeline_ns.to_le_bytes());
    payload[42..50].copy_from_slice(&sei.unix_ns.to_le_bytes());
    payload
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HevcSeiWriter {
    uuid: [u8; OBS_SEI_UUID_LEN],
    flags: u8,
}

impl HevcSeiWriter {
    pub fn new(uuid: [u8; OBS_SEI_UUID_LEN], flags: u8) -> Self {
        Self { uuid, flags }
    }

    pub fn payload(&self, sei: &ObsSei) -> [u8; OBS_SEI_PAYLOAD_LEN] {
        encode_obs_sei_payload(sei, &self.uuid, self.flags)
    }

    pub fn encode_sei_message(&self, sei: &ObsSei) -> Vec<u8> {
        let payload = self.payload(sei);
        let mut message = Vec::with_capacity(OBS_SEI_PAYLOAD_LEN + 3);
        message.push(HEVC_SEI_PAYLOAD_TYPE_USER_DATA_UNREGISTERED);
        message.push(OBS_SEI_PAYLOAD_LEN as u8);
        message.extend_from_slice(&payload);
        message.push(0x80);
        message
    }

    pub fn encode_nal(&self, sei: &ObsSei, nal_type: u8) -> Vec<u8> {
        let message = self.encode_sei_message(sei);
        let escaped = escape_rbsp(&message);
        let mut nal = Vec::with_capacity(2 + escaped.len());
        nal.push((nal_type & 0x3f) << 1);
        nal.push(1);
        nal.extend_from_slice(&escaped);
        nal
    }

    pub fn encode_prefix_sei_annex_b(&self, sei: &ObsSei) -> Vec<u8> {
        let nal = self.encode_nal(sei, HEVC_NAL_TYPE_PREFIX_SEI);
        let mut unit = Vec::with_capacity(HEVC_ANNEX_B_START_CODE.len() + nal.len());
        unit.extend_from_slice(&HEVC_ANNEX_B_START_CODE);
        unit.extend_from_slice(&nal);
        unit
    }
}

pub fn escape_rbsp(rbsp: &[u8]) -> Vec<u8> {
    let mut escaped = Vec::with_capacity(rbsp.len());
    let mut zero_count = 0u8;
    for &byte in rbsp {
        if zero_count >= 2 && byte <= 0x03 {
            escaped.push(0x03);
            zero_count = 0;
        }
        escaped.push(byte);
        if byte == 0x00 {
            zero_count = zero_count.saturating_add(1);
        } else {
            zero_count = 0;
        }
    }
    escaped
}
