use super::*;

fn uuid(seed: u8) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    for (index, slot) in bytes.iter_mut().enumerate() {
        *slot = seed.wrapping_add(index as u8);
    }
    bytes
}

fn obs_payload(uuid: &[u8; 16], version: u8, flags: u8, obs: ObsSei) -> Vec<u8> {
    let mut payload = Vec::with_capacity(OBS_SEI_PAYLOAD_LEN);
    payload.extend_from_slice(uuid);
    payload.push(version);
    payload.push(flags);
    payload.extend_from_slice(&obs.session_id.to_le_bytes());
    payload.extend_from_slice(&obs.frame_id.to_le_bytes());
    payload.extend_from_slice(&obs.timeline_ns.to_le_bytes());
    payload.extend_from_slice(&obs.unix_ns.to_le_bytes());
    payload
}

fn sei_message(payload: &[u8]) -> Vec<u8> {
    let mut message = vec![OBS_SEI_PAYLOAD_TYPE];
    let mut remaining = payload.len();
    while remaining >= 255 {
        message.push(255);
        remaining -= 255;
    }
    message.push(remaining as u8);
    message.extend_from_slice(payload);
    message.push(0x80);
    message
}

fn sei_nal(nal_type: u8, body: &[u8]) -> Vec<u8> {
    let mut nal = vec![nal_type << 1, 1];
    nal.extend_from_slice(body);
    nal
}

fn annex_b(start_code: &[u8], nal: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(start_code);
    payload.extend_from_slice(nal);
    payload
}

fn sample() -> ObsSei {
    ObsSei {
        session_id: 0x0102_0304_0506_0708,
        frame_id: 42,
        timeline_ns: 1_234_567_890,
        unix_ns: 1_700_000_000_000_000_000,
    }
}

#[test]
fn parses_a_valid_obs_payload_and_ignores_flags() {
    let expected = uuid(7);
    let obs = sample();
    let payload = obs_payload(&expected, OBS_SEI_VERSION, 0xa5, obs);
    assert_eq!(parse_obs_sei(&payload, &expected), Some(obs));
}

#[test]
fn rejects_wrong_uuid_wrong_version_truncated_and_long_payloads() {
    let expected = uuid(7);
    let obs = sample();
    let payload = obs_payload(&expected, OBS_SEI_VERSION, 0, obs);

    assert_eq!(parse_obs_sei(&payload, &uuid(9)), None);

    let mut wrong_version = payload.clone();
    wrong_version[16] = 2;
    assert_eq!(parse_obs_sei(&wrong_version, &expected), None);

    let mut wrong_session = payload.clone();
    wrong_session[17] = 0;
    assert_eq!(parse_obs_sei(&wrong_session, &expected), Some(obs));

    assert_eq!(parse_obs_sei(&payload[..49], &expected), None);
    let mut too_long = payload.clone();
    too_long.push(0);
    assert_eq!(parse_obs_sei(&too_long, &expected), None);
    assert_eq!(parse_obs_sei(&[], &expected), None);
}

#[test]
fn parses_valid_hevc_prefix_and_suffix_sei_nals() {
    let expected = uuid(3);
    let obs = sample();
    let payload = obs_payload(&expected, OBS_SEI_VERSION, 0, obs);
    let nal = sei_nal(HEVC_NAL_TYPE_PREFIX_SEI, &sei_message(&payload));

    for start_code in [&b"\x00\x00\x01"[..], &b"\x00\x00\x00\x01"[..]] {
        let packet = annex_b(start_code, &nal);
        assert_eq!(
            parse_obs_sei_from_hevc_payload(&packet, &expected),
            Some(obs)
        );
    }

    let suffix = sei_nal(HEVC_NAL_TYPE_SUFFIX_SEI, &sei_message(&payload));
    let packet = annex_b(b"\x00\x00\x00\x01", &suffix);
    assert_eq!(
        parse_obs_sei_from_hevc_payload(&packet, &expected),
        Some(obs)
    );
}

#[test]
fn scans_multiple_sei_and_non_sei_nals_for_a_matching_payload() {
    let expected = uuid(5);
    let obs = sample();
    let other = uuid(11);
    let wrong = obs_payload(&other, OBS_SEI_VERSION, 0, obs);
    let right = obs_payload(&expected, OBS_SEI_VERSION, 0, obs);

    let mut packet = Vec::new();
    packet.extend_from_slice(b"\x00\x00\x00\x01");
    packet.extend_from_slice(&sei_nal(32, &[0xde, 0xad]));
    packet.extend_from_slice(b"\x00\x00\x01");
    packet.extend_from_slice(&sei_nal(HEVC_NAL_TYPE_PREFIX_SEI, &sei_message(&wrong)));
    packet.extend_from_slice(b"\x00\x00\x01");
    packet.extend_from_slice(&sei_nal(HEVC_NAL_TYPE_PREFIX_SEI, &sei_message(&right)));

    assert_eq!(
        parse_obs_sei_from_hevc_payload(&packet, &expected),
        Some(obs)
    );
}

#[test]
fn malformed_and_absent_sei_return_none_without_panicking() {
    let expected = uuid(1);
    let obs = sample();
    let payload = obs_payload(&expected, OBS_SEI_VERSION, 0, obs);

    let mut truncated_size = sei_nal(HEVC_NAL_TYPE_PREFIX_SEI, &[OBS_SEI_PAYLOAD_TYPE, 50, 1, 2]);
    truncated_size.push(0);
    let packet = annex_b(b"\x00\x00\x00\x01", &truncated_size);
    assert_eq!(parse_obs_sei_from_hevc_payload(&packet, &expected), None);

    let short_nal = annex_b(b"\x00\x00\x01", &[0x4e]);
    assert_eq!(
        parse_obs_sei_from_hevc_payload(&short_nal, &expected),
        None
    );

    let empty_sei = annex_b(
        b"\x00\x00\x01",
        &sei_nal(HEVC_NAL_TYPE_PREFIX_SEI, &[0x80]),
    );
    assert_eq!(
        parse_obs_sei_from_hevc_payload(&empty_sei, &expected),
        None
    );

    let oversized_field = annex_b(
        b"\x00\x00\x01",
        &sei_nal(
            HEVC_NAL_TYPE_PREFIX_SEI,
            &[OBS_SEI_PAYLOAD_TYPE, 0xff, 0xff, 0xff, 0xff, 0x01, 0x00],
        ),
    );
    assert_eq!(
        parse_obs_sei_from_hevc_payload(&oversized_field, &expected),
        None
    );

    assert_eq!(parse_obs_sei_from_hevc_payload(&payload, &expected), None);
    assert_eq!(parse_obs_sei_from_hevc_payload(&[], &expected), None);
}

#[test]
fn boundary_values_round_trip_through_sei() {
    let expected = uuid(0);
    for obs in [
        ObsSei {
            session_id: 0,
            frame_id: 0,
            timeline_ns: 0,
            unix_ns: 0,
        },
        ObsSei {
            session_id: u64::MAX,
            frame_id: u64::MAX,
            timeline_ns: u64::MAX,
            unix_ns: u64::MAX,
        },
    ] {
        let payload = obs_payload(&expected, OBS_SEI_VERSION, 0xff, obs);
        let packet = annex_b(
            b"\x00\x00\x01",
            &sei_nal(HEVC_NAL_TYPE_PREFIX_SEI, &sei_message(&payload)),
        );
        assert_eq!(
            parse_obs_sei_from_hevc_payload(&packet, &expected),
            Some(obs)
        );
    }
}

#[test]
fn uuid_text_parsing_matches_the_default_and_rejects_malformed_values() {
    assert_eq!(
        parse_uuid(DEFAULT_OBS_SEI_UUID_STRING),
        Some(DEFAULT_OBS_SEI_UUID)
    );
    assert_eq!(
        parse_uuid("737472696d7365727665720000000001"),
        Some(DEFAULT_OBS_SEI_UUID)
    );
    assert_eq!(
        parse_uuid("73747269-6D73-6572-7665-720000000001"),
        Some(DEFAULT_OBS_SEI_UUID)
    );
    assert_eq!(parse_uuid(""), None);
    assert_eq!(parse_uuid("73747269-6d73-6572-7665-72000000000"), None);
    assert_eq!(parse_uuid("73747269-6d73-6572-7665-720000000001ff"), None);
    assert_eq!(parse_uuid("zzzzzzzz-6d73-6572-7665-720000000001"), None);
}

#[test]
fn parses_rbsp_escaped_sei_nal_with_the_default_uuid() {
    let obs = ObsSei {
        session_id: 0x0102_0304_0506_0708,
        frame_id: 7,
        timeline_ns: 99,
        unix_ns: 100,
    };
    let payload = obs_payload(&DEFAULT_OBS_SEI_UUID, OBS_SEI_VERSION, 0, obs);
    let message = sei_message(&payload);
    let escaped = escape_rbsp_for_test(&message);
    let mut nal = vec![HEVC_NAL_TYPE_PREFIX_SEI << 1, 1];
    nal.extend_from_slice(&escaped);
    let mut packet = annex_b(b"\x00\x00\x00\x01", &nal);
    packet.extend_from_slice(&[0, 0, 0, 1, 0x02, 0x01, 0xaa]);
    assert_eq!(
        parse_obs_sei_from_hevc_payload(&packet, &DEFAULT_OBS_SEI_UUID),
        Some(obs)
    );
}

fn escape_rbsp_for_test(rbsp: &[u8]) -> Vec<u8> {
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
