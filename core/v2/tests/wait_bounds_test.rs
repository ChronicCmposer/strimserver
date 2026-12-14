use strimserver_v2::control::{
    COMMAND_TIMEOUT, CONTROLLER_SHUTDOWN_TIMEOUT, HTTP_IO_TIMEOUT,
};
use strimserver_v2::media::ingest_srt::{RECV_TIMEOUT_MS, SEND_TIMEOUT_MS};
use strimserver_v2::media::mux_rtmp::MuxConfig;

#[test]
fn control_and_srt_waits_are_bounded() {
    for (name, value) in [
        ("COMMAND_TIMEOUT", COMMAND_TIMEOUT),
        ("HTTP_IO_TIMEOUT", HTTP_IO_TIMEOUT),
        ("CONTROLLER_SHUTDOWN_TIMEOUT", CONTROLLER_SHUTDOWN_TIMEOUT),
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
