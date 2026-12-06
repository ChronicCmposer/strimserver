//! EF5 bound proof for the control/SRT/RTMP waits (D10).
//!
//! The RTMP write-stall domain is asserted here; the header/trailer deadline
//! arming is covered against the real `RtmpMuxer` in its unit tests (the old
//! `MuxWriter` harness was retired with MAJ-06).

use strimserver_v2::control::{
    COMMAND_TIMEOUT, CONTROLLER_SHUTDOWN_TIMEOUT, HTTP_IO_TIMEOUT, WEBSOCKET_POLL_INTERVAL,
};
use strimserver_v2::media::ingest_srt::{RECV_TIMEOUT_MS, SEND_TIMEOUT_MS};
use strimserver_v2::media::mux_rtmp::MuxConfig;

#[test]
fn control_and_srt_waits_are_bounded() {
    for (name, value) in [
        ("COMMAND_TIMEOUT", COMMAND_TIMEOUT),
        ("HTTP_IO_TIMEOUT", HTTP_IO_TIMEOUT),
        ("CONTROLLER_SHUTDOWN_TIMEOUT", CONTROLLER_SHUTDOWN_TIMEOUT),
        ("WEBSOCKET_POLL_INTERVAL", WEBSOCKET_POLL_INTERVAL),
    ] {
        assert!(!value.is_zero(), "{name} must be a named nonzero bound");
    }
    assert!(RECV_TIMEOUT_MS > 0, "SRTO_RCVTIMEO must be bounded");
    assert!(SEND_TIMEOUT_MS > 0, "SRTO_SNDTIMEO must be bounded");
    assert!(
        !MuxConfig::default().write_stall.is_zero(),
        "RTMP_WRITE_STALL_MS must be a nonzero bound"
    );
}
