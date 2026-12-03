//! SRT listener/session lifecycle coverage for CONTRACT §5.1 and EF5.
//!
//! The listener policy is pure, but its socket-option values and error codes
//! are only meaningful if they match the linked libsrt ABI.  These tests drive
//! the real policy types and then cross-check the pinned constants and a real
//! `srt_startup` → socket → `srt_setsockflag` → close → `srt_cleanup` cycle.
//!
//! Test-side `unsafe` is the ABI probe permitted by CONTRACT Amendment 2 under
//! `core/v2/tests/**`; the single block carries a SAFETY comment.

use strimserver_v2::ffi::srt::{
    srt_cleanup, srt_close, srt_create_socket, srt_setsockflag, srt_startup, SRTT_LIVE,
    SRT_INVALID_SOCK, SRTO_LATENCY, SRTO_PASSPHRASE, SRTO_PBKEYLEN, SRTO_RCVTIMEO,
    SRTO_REUSEADDR, SRTO_SNDTIMEO, SRTO_STREAMID, SRTO_TRANSTYPE,
};
use strimserver_v2::media::demux::IngestMode;
use strimserver_v2::media::ingest_srt::{
    classify_receive, classify_send, decide_accept, live_socket_options, stream_id_allowed,
    stream_id_allowed_c, AcceptDecision, IngressReadiness, IngestSession, ListenerConfig,
    NotReadyReason, PublisherId, PublisherTracker, PublisherTransition, ReceiveOutcome,
    SendOutcome, SockOptValue, SrtConfigError, PBKEYLEN, PUBLISH_STREAM_ID, RECV_TIMEOUT_MS,
    SEND_TIMEOUT_MS,
};

fn config() -> ListenerConfig {
    ListenerConfig::new(9000, 200, "test-passphrase").expect("valid listener config")
}

#[test]
fn listener_config_validates_and_redacts_the_passphrase() {
    assert_eq!(
        ListenerConfig::new(0, 200, "secret").unwrap_err(),
        SrtConfigError::ZeroPort
    );
    assert_eq!(
        ListenerConfig::new(9000, 0, "secret").unwrap_err(),
        SrtConfigError::LatencyOutOfRange(0)
    );
    assert_eq!(
        ListenerConfig::new(9000, 8001, "secret").unwrap_err(),
        SrtConfigError::LatencyOutOfRange(8001)
    );
    assert_eq!(
        ListenerConfig::new(9000, 200, "").unwrap_err(),
        SrtConfigError::EmptyPassphrase
    );

    let listener = config();
    assert_eq!(listener.bind_addr().port(), 9000);
    assert_eq!(listener.latency_ms(), 200);
    assert_eq!(listener.passphrase(), "test-passphrase");

    let debug = format!("{listener:?}");
    assert!(!debug.contains("test-passphrase"));
    assert!(debug.contains("redacted"));
}

#[test]
fn live_socket_options_are_the_v1_listener_set_in_order() {
    let options = live_socket_options(&config());
    let names: Vec<&str> = options.iter().map(|option| option.name).collect();
    assert_eq!(
        names,
        vec![
            "SRTO_TRANSTYPE",
            "SRTO_LATENCY",
            "SRTO_PASSPHRASE",
            "SRTO_PBKEYLEN",
            "SRTO_RCVTIMEO",
            "SRTO_SNDTIMEO",
            "SRTO_REUSEADDR",
        ]
    );

    let by_name = |name: &str| {
        options
            .iter()
            .find(|option| option.name == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    };

    assert_eq!(by_name("SRTO_TRANSTYPE").option, SRTO_TRANSTYPE);
    assert_eq!(by_name("SRTO_LATENCY").option, SRTO_LATENCY);
    assert_eq!(by_name("SRTO_PASSPHRASE").option, SRTO_PASSPHRASE);
    assert_eq!(by_name("SRTO_PBKEYLEN").option, SRTO_PBKEYLEN);
    assert_eq!(by_name("SRTO_RCVTIMEO").option, SRTO_RCVTIMEO);
    assert_eq!(by_name("SRTO_SNDTIMEO").option, SRTO_SNDTIMEO);
    assert_eq!(by_name("SRTO_REUSEADDR").option, SRTO_REUSEADDR);

    match &by_name("SRTO_TRANSTYPE").value {
        SockOptValue::Int(value) => assert_eq!(*value, SRTT_LIVE),
        SockOptValue::Str(_) => panic!("transtype must be an int"),
    }
    match &by_name("SRTO_LATENCY").value {
        SockOptValue::Int(value) => assert_eq!(*value, 200),
        SockOptValue::Str(_) => panic!("latency must be an int"),
    }
    match &by_name("SRTO_PBKEYLEN").value {
        SockOptValue::Int(value) => assert_eq!(*value, PBKEYLEN),
        SockOptValue::Str(_) => panic!("pbkeylen must be an int"),
    }
    match &by_name("SRTO_RCVTIMEO").value {
        SockOptValue::Int(value) => assert_eq!(*value, RECV_TIMEOUT_MS),
        SockOptValue::Str(_) => panic!("rcvtimeo must be an int"),
    }
    match &by_name("SRTO_SNDTIMEO").value {
        SockOptValue::Int(value) => assert_eq!(*value, SEND_TIMEOUT_MS),
        SockOptValue::Str(_) => panic!("sndtimeo must be an int"),
    }
    match &by_name("SRTO_REUSEADDR").value {
        SockOptValue::Int(value) => assert_eq!(*value, 1),
        SockOptValue::Str(_) => panic!("reuseaddr must be an int"),
    }
    match &by_name("SRTO_PASSPHRASE").value {
        SockOptValue::Str(value) => assert_eq!(value, "test-passphrase"),
        SockOptValue::Int(_) => panic!("passphrase must be a string"),
    }

    // Debug must not leak the passphrase value.
    let debug = format!("{options:?}");
    assert!(!debug.contains("test-passphrase"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn stream_id_gate_is_exact_and_mandatory() {
    assert!(stream_id_allowed(PUBLISH_STREAM_ID.as_bytes()));
    assert!(!stream_id_allowed(b"publish:ingress0x"));
    assert!(!stream_id_allowed(b"publish:ingress"));
    assert!(!stream_id_allowed(b"PUBLISH:INGRESS0"));
    assert!(!stream_id_allowed(b""));

    let mut c_buffer = PUBLISH_STREAM_ID.as_bytes().to_vec();
    c_buffer.extend_from_slice(&[0, b'g', b'a', b'r', b'b', b'a', b'g', b'e']);
    assert!(stream_id_allowed_c(&c_buffer));
    assert!(!stream_id_allowed_c(b"other"));
    assert!(!stream_id_allowed_c(b""));

    assert_eq!(
        decide_accept(PUBLISH_STREAM_ID.as_bytes()),
        AcceptDecision::Accept
    );
    assert_eq!(
        decide_accept(b"wrong"),
        AcceptDecision::RejectStreamId
    );
    assert_eq!(AcceptDecision::Accept.reject_reason(), None);
    assert_eq!(
        AcceptDecision::RejectStreamId.reject_reason(),
        Some("streamid")
    );
}

#[test]
fn publisher_tracker_models_first_override_and_stale_end() {
    let mut tracker = PublisherTracker::new();
    assert!(!tracker.is_active());
    assert_eq!(tracker.current(), None);

    let first = PublisherId(1);
    assert_eq!(tracker.on_accept(first), PublisherTransition::First(first));
    assert_eq!(tracker.current(), Some(first));
    assert!(tracker.is_active());

    assert_eq!(
        tracker.on_accept(first),
        PublisherTransition::Duplicate(first)
    );

    let second = PublisherId(2);
    assert_eq!(
        tracker.on_accept(second),
        PublisherTransition::Replaced {
            previous: first,
            current: second,
        }
    );

    // The old session ending after replacement must not clear the new one.
    assert!(!tracker.on_end(first));
    assert_eq!(tracker.current(), Some(second));
    assert!(tracker.on_end(second));
    assert_eq!(tracker.current(), None);
}

#[test]
fn receive_and_send_results_classify_into_session_events() {
    use strimserver_v2::ffi::srt::{
        SRT_EASYNCRCV, SRT_EASYNCSND, SRT_ECONNLOST, SRT_ESCLOSED, SRT_ETIMEOUT,
    };

    assert_eq!(classify_receive(128, 0), ReceiveOutcome::Bytes(128));
    assert_eq!(
        classify_receive(-1, SRT_ETIMEOUT),
        ReceiveOutcome::TimedOut
    );
    assert_eq!(
        classify_receive(-1, SRT_EASYNCRCV),
        ReceiveOutcome::TimedOut
    );
    assert_eq!(
        classify_receive(-1, SRT_ECONNLOST),
        ReceiveOutcome::Closed
    );
    assert_eq!(
        classify_receive(-1, SRT_ESCLOSED),
        ReceiveOutcome::Closed
    );
    assert_eq!(classify_receive(-1, 1234), ReceiveOutcome::Closed);

    assert_eq!(classify_send(64, 0), SendOutcome::Sent(64));
    assert_eq!(classify_send(-1, SRT_ETIMEOUT), SendOutcome::TimedOut);
    assert_eq!(classify_send(-1, SRT_EASYNCSND), SendOutcome::TimedOut);
    assert_eq!(classify_send(-1, SRT_ECONNLOST), SendOutcome::Closed);
}

#[test]
fn ingress_session_walks_probe_ready_and_loss_states() {
    let mut session = IngestSession::new(IngestMode::Discard);
    assert_eq!(session.mode(), IngestMode::Discard);
    assert_eq!(
        session.readiness(),
        IngressReadiness::NotReady(NotReadyReason::NoPublisher)
    );
    assert!(!session.is_ready());
    assert!(!session.session_should_end());

    session.set_mode(IngestMode::Pipeline);
    assert!(session.mode().emits());

    let publisher = PublisherId(7);
    session.on_publisher_connected(publisher);
    assert_eq!(session.publisher(), Some(publisher));
    assert_eq!(
        session.readiness(),
        IngressReadiness::NotReady(NotReadyReason::Probing)
    );
    assert!(!session.session_should_end());

    session.on_probe_ok();
    assert!(session.is_ready());
    assert_eq!(session.readiness(), IngressReadiness::Ready);

    session.on_publisher_loss(NotReadyReason::ReadTimeout);
    assert_eq!(session.publisher(), None);
    assert_eq!(session.readiness().reason(), Some(NotReadyReason::ReadTimeout));
    assert!(session.session_should_end());

    let mut codec = IngestSession::new(IngestMode::Pipeline);
    codec.on_publisher_connected(PublisherId(8));
    codec.on_codec_rejected();
    assert_eq!(
        codec.readiness().reason(),
        Some(NotReadyReason::UnsupportedCodec)
    );
    assert_eq!(NotReadyReason::UnsupportedCodec.metric_reason(), Some("codec"));
    assert!(!codec.session_should_end());
}

#[test]
fn stream_id_rejection_does_not_clobber_an_active_publisher() {
    let mut session = IngestSession::new(IngestMode::Pipeline);
    session.on_stream_id_rejected();
    assert_eq!(
        session.readiness().reason(),
        Some(NotReadyReason::StreamIdRejected)
    );
    assert_eq!(
        NotReadyReason::StreamIdRejected.metric_reason(),
        Some("streamid")
    );

    session.on_publisher_connected(PublisherId(1));
    session.on_probe_ok();
    session.on_stream_id_rejected();
    assert_eq!(session.readiness(), IngressReadiness::Ready);
}

#[test]
fn cancellation_ends_the_session_between_bounded_waits() {
    let mut session = IngestSession::new(IngestMode::Pipeline);
    session.on_publisher_connected(PublisherId(3));
    assert!(!session.is_cancelled());
    session.cancel();
    assert!(session.is_cancelled());
    assert!(session.session_should_end());

    let mut replaced = IngestSession::new(IngestMode::Pipeline);
    replaced.on_publisher_connected(PublisherId(4));
    replaced.on_publisher_loss(NotReadyReason::Replaced);
    assert!(replaced.session_should_end());
}

#[test]
fn pinned_srt_constants_match_the_linked_abi() {
    assert_eq!(SRTO_SNDTIMEO, 13);
    assert_eq!(SRTO_RCVTIMEO, 14);
    assert_eq!(SRTO_REUSEADDR, 15);
    assert_eq!(SRTO_LATENCY, 23);
    assert_eq!(SRTO_PASSPHRASE, 26);
    assert_eq!(SRTO_PBKEYLEN, 27);
    assert_eq!(SRTO_STREAMID, 46);
    assert_eq!(SRTO_TRANSTYPE, 50);
    assert_eq!(SRTT_LIVE, 0);
}

#[test]
fn real_libsrt_lifecycle_starts_sets_a_live_option_and_cleans_up() {
    // SAFETY: SRT is a process-global library.  This is the only test in this
    // binary that starts it, and it tears the same process state down before
    // returning.  Socket ownership stays in this thread.
    unsafe {
        assert_eq!(srt_startup(), 0, "srt_startup failed");

        let socket = srt_create_socket();
        assert_ne!(socket, SRT_INVALID_SOCK, "srt_create_socket failed");

        let transtype: i32 = SRTT_LIVE;
        let rc = srt_setsockflag(
            socket,
            SRTO_TRANSTYPE,
            (&transtype as *const i32).cast(),
            std::mem::size_of::<i32>() as i32,
        );
        assert_eq!(rc, 0, "srt_setsockflag(SRTO_TRANSTYPE) failed");

        assert_eq!(srt_close(socket), 0, "srt_close failed");
        assert_eq!(srt_cleanup(), 0, "srt_cleanup failed");
    }
}


// D20: `ffi_abi_test.rs` is the standalone home for the Rust ABI mirror; these
// assertions are mirrored here until that file has its own BUILD target, so the
// real-linked `srt_lifecycle_test` target exercises them today.
#[cfg(target_pointer_width = "64")]
#[test]
fn ffi_abi_mirror_matches_the_pinned_lp64_layout() {
    use std::mem::{offset_of, size_of};
    use strimserver_v2::ffi::av::{
        AVCodecParameters, AVFormatContext, AVFrame, AVIOContext, AVPacket, AVStream,
    };

    assert_eq!(size_of::<AVFrame>(), 424);
    assert_eq!(offset_of!(AVFrame, width), 104);
    assert_eq!(offset_of!(AVFrame, height), 108);
    assert_eq!(offset_of!(AVFrame, ch_layout), 384);
    assert_eq!(offset_of!(AVFrame, duration), 408);

    assert_eq!(size_of::<AVPacket>(), 104);
    assert_eq!(offset_of!(AVPacket, data), 24);
    assert_eq!(offset_of!(AVPacket, size), 32);
    assert_eq!(offset_of!(AVPacket, stream_index), 36);
    assert_eq!(offset_of!(AVPacket, time_base), 96);

    assert_eq!(size_of::<AVCodecParameters>(), 184);
    assert_eq!(offset_of!(AVCodecParameters, codec_id), 4);
    assert_eq!(offset_of!(AVCodecParameters, width), 72);
    assert_eq!(offset_of!(AVCodecParameters, ch_layout), 128);
    assert_eq!(offset_of!(AVCodecParameters, frame_size), 160);

    assert_eq!(size_of::<AVStream>(), 216);
    assert_eq!(offset_of!(AVStream, codecpar), 16);
    assert_eq!(offset_of!(AVStream, avg_frame_rate), 88);

    assert_eq!(size_of::<AVFormatContext>(), 480);
    assert_eq!(offset_of!(AVFormatContext, streams), 48);
    assert_eq!(offset_of!(AVFormatContext, probesize), 136);
    assert_eq!(offset_of!(AVFormatContext, interrupt_callback), 216);

    assert_eq!(size_of::<AVIOContext>(), 208);
    assert_eq!(offset_of!(AVIOContext, buffer), 8);
    assert_eq!(offset_of!(AVIOContext, pos), 72);
}
