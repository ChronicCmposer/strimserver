use strimserver_obs::sei::*;

#[test]
fn default_uuid_parses_and_matches_known_bytes() {
    let parsed = parse_uuid(DEFAULT_OBS_SEI_UUID_STRING).expect("default uuid parses");
    assert_eq!(parsed, DEFAULT_OBS_SEI_UUID);
    assert_eq!(parsed[..12], *b"strimserver\0");
    assert_eq!(&parsed[12..], &[0, 0, 0, 1]);
}

#[test]
fn parse_uuid_accepts_upper_compact_and_braced_dashes() {
    let expected = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd,
        0xef,
    ];
    assert_eq!(
        parse_uuid("01234567-89ab-cdef-0123-456789abcdef"),
        Some(expected)
    );
    assert_eq!(
        parse_uuid(" 01234567-89AB-CDEF-0123-456789ABCDEF "),
        Some(expected)
    );
    assert_eq!(parse_uuid("0123456789abcdef0123456789abcdef"), Some(expected));
}

#[test]
fn parse_uuid_rejects_malformed_values() {
    assert_eq!(parse_uuid(""), None);
    assert_eq!(parse_uuid("01234567-89ab-cdef-0123-456789abcde"), None);
    assert_eq!(parse_uuid("01234567-89ab-cdef-0123-456789abcdef0"), None);
    assert_eq!(parse_uuid("01234567-89ab-cdef-0123-456789abcdeg"), None);
    assert_eq!(parse_uuid("not-a-uuid-at-all"), None);
}

#[test]
fn payload_layout_is_fifty_little_endian_bytes() {
    let sei = ObsSei {
        session_id: 0x0102030405060708,
        frame_id: 0x1112131415161718,
        timeline_ns: 0x2122232425262728,
        unix_ns: 0x3132333435363738,
    };
    let payload = encode_obs_sei_payload(&sei, &DEFAULT_OBS_SEI_UUID, 0x5a);
    assert_eq!(payload.len(), 50);
    assert_eq!(&payload[..16], &DEFAULT_OBS_SEI_UUID);
    assert_eq!(payload[16], OBS_SEI_VERSION);
    assert_eq!(payload[17], 0x5a);
    assert_eq!(&payload[18..26], &0x0102030405060708u64.to_le_bytes());
    assert_eq!(&payload[26..34], &0x1112131415161718u64.to_le_bytes());
    assert_eq!(&payload[34..42], &0x2122232425262728u64.to_le_bytes());
    assert_eq!(&payload[42..50], &0x3132333435363738u64.to_le_bytes());
}

#[test]
fn payload_round_trips_fields_with_arbitrary_uuid() {
    let uuid = parse_uuid("deadbeef-cafe-babe-0123-456789abcdef").expect("uuid");
    let sei = ObsSei {
        session_id: 7,
        frame_id: 1_000_000,
        timeline_ns: 123_456_789,
        unix_ns: 1_767_225_600_000_000_000,
    };
    let payload = encode_obs_sei_payload(&sei, &uuid, 0);
    assert_eq!(&payload[..16], &uuid);
    assert_eq!(u64::from_le_bytes(payload[18..26].try_into().unwrap()), sei.session_id);
    assert_eq!(u64::from_le_bytes(payload[26..34].try_into().unwrap()), sei.frame_id);
    assert_eq!(u64::from_le_bytes(payload[34..42].try_into().unwrap()), sei.timeline_ns);
    assert_eq!(u64::from_le_bytes(payload[42..50].try_into().unwrap()), sei.unix_ns);
}

#[test]
fn hevc_writer_emits_annex_b_prefix_sei_matching_server_layout() {
    let uuid = parse_uuid("deadbeef-cafe-babe-0123-456789abcdef").expect("uuid");
    let writer = HevcSeiWriter::new(uuid, 0x5a);
    let sei = ObsSei {
        session_id: 42,
        frame_id: 7,
        timeline_ns: 123_456,
        unix_ns: 1_767_225_600_000_000_000,
    };
    let message = writer.encode_sei_message(&sei);
    assert_eq!(message[0], HEVC_SEI_PAYLOAD_TYPE_USER_DATA_UNREGISTERED);
    assert_eq!(usize::from(message[1]), OBS_SEI_PAYLOAD_LEN);
    assert_eq!(&message[2..52], &writer.payload(&sei));
    assert_eq!(message[52], 0x80);
    let annex_b = writer.encode_prefix_sei_annex_b(&sei);
    assert_eq!(&annex_b[..4], &HEVC_ANNEX_B_START_CODE);
    assert_eq!(annex_b[4], HEVC_NAL_TYPE_PREFIX_SEI << 1);
    assert_eq!(annex_b[5], 1);
    assert_eq!(&annex_b[6..], escape_rbsp(&message).as_slice());
}

#[test]
fn hevc_writer_supports_suffix_nal_and_round_trips_arbitrary_payloads() {
    let writer = HevcSeiWriter::new(DEFAULT_OBS_SEI_UUID, 0xff);
    let sei = ObsSei {
        session_id: u64::MAX,
        frame_id: 0,
        timeline_ns: 0,
        unix_ns: 9,
    };
    let nal = writer.encode_nal(&sei, HEVC_NAL_TYPE_SUFFIX_SEI);
    assert_eq!((nal[0] >> 1) & 0x3f, HEVC_NAL_TYPE_SUFFIX_SEI);
    assert_eq!(nal[1], 1);
    let payload = writer.payload(&sei);
    assert!(payload.starts_with(&DEFAULT_OBS_SEI_UUID));
    assert_eq!(payload[16], OBS_SEI_VERSION);
    assert_eq!(payload[17], 0xff);
    assert_eq!(u64::from_le_bytes(payload[18..26].try_into().unwrap()), u64::MAX);
    assert_eq!(u64::from_le_bytes(payload[42..50].try_into().unwrap()), 9);
}

#[test]
fn rbsp_escaping_inserts_prevention_bytes_for_start_code_patterns() {
    let raw = vec![0x72, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x03, 0x04];
    let escaped = escape_rbsp(&raw);
    assert_eq!(
        escaped,
        vec![
            0x72, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x03, 0x04
        ]
    );
    assert!(!escaped.windows(3).any(|window| window == [0x00, 0x00, 0x01]));
    assert!(!escaped.windows(3).any(|window| window == [0x00, 0x00, 0x00]));
}

#[test]
fn prefix_sei_nal_escapes_the_default_uuid_rbsp() {
    let writer = HevcSeiWriter::new(DEFAULT_OBS_SEI_UUID, 0);
    let sei = ObsSei {
        session_id: 0,
        frame_id: 0,
        timeline_ns: 0,
        unix_ns: 0,
    };
    let message = writer.encode_sei_message(&sei);
    let nal = writer.encode_nal(&sei, HEVC_NAL_TYPE_PREFIX_SEI);
    assert_eq!(&nal[..2], &[HEVC_NAL_TYPE_PREFIX_SEI << 1, 1]);
    assert_eq!(&nal[2..], escape_rbsp(&message).as_slice());
    assert!(nal.len() > 2 + 3 + OBS_SEI_PAYLOAD_LEN);
    assert!(!nal[2..].windows(3).any(|window| window == [0x00, 0x00, 0x01]));
}
