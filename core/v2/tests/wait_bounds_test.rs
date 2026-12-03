//! EF5 bound proof for the control/SRT/RTMP waits (D10).
//!
//! `CONTRACT.md` EF5 names `core/v2/src` and requires every control, SRT, and
//! RTMP wait to carry a timeout. This suite pins the exported timeout domains
//! and drives the RTMP writer through the exact header/trailer paths D7 fixed,
//! proving both writes run with the write deadline armed and that a header
//! failure reconnects (while a trailer failure during stop stays non-fatal).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use strimserver_v2::control::{
    COMMAND_TIMEOUT, CONTROLLER_SHUTDOWN_TIMEOUT, HTTP_IO_TIMEOUT, WEBSOCKET_POLL_INTERVAL,
};
use strimserver_v2::media::av::EncodedPacket;
use strimserver_v2::media::ingest_srt::{RECV_TIMEOUT_MS, SEND_TIMEOUT_MS};
use strimserver_v2::media::mux_rtmp::{
    BandwidthTest, DeterministicJitter, IngestUrl, MuxConfig, MuxError, MuxQueues,
    MuxWriter,
    RtmpConnector, RtmpSession, WriteDeadline,
};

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

/// One scripted RTMP session: fail the header, succeed and request stop, or
/// fail the trailer.
enum Script {
    HeaderFails,
    HeaderOkThenStop,
}

#[derive(Default)]
struct Records {
    header_armed: Vec<bool>,
    trailer_armed: Vec<bool>,
}

struct FakeSession {
    script: Script,
    deadline: Arc<WriteDeadline>,
    stop: Arc<AtomicBool>,
    records: Arc<Mutex<Records>>,
}

impl RtmpSession for FakeSession {
    fn write_header(&mut self) -> Result<(), MuxError> {
        self.records
            .lock()
            .expect("records")
            .header_armed
            .push(self.deadline.is_armed());
        match self.script {
            Script::HeaderFails => Err(MuxError::Header("scripted header failure".to_owned())),
            Script::HeaderOkThenStop => {
                // Request stop only after the header succeeded so the run loop
                // reaches the trailer path with a live session.
                self.stop.store(true, Ordering::Release);
                Ok(())
            }
        }
    }

    fn write_packet(&mut self, _packet: &mut EncodedPacket) -> Result<(), MuxError> {
        Ok(())
    }

    fn write_trailer(&mut self) -> Result<(), MuxError> {
        self.records
            .lock()
            .expect("records")
            .trailer_armed
            .push(self.deadline.is_armed());
        // D7: a trailer failure during stop must not fail the writer.
        Err(MuxError::Trailer("scripted trailer failure".to_owned()))
    }
}

struct FakeConnector {
    scripts: VecDeque<Script>,
    stop: Arc<AtomicBool>,
    records: Arc<Mutex<Records>>,
    connects: Arc<AtomicUsize>,
}

impl RtmpConnector for FakeConnector {
    type Session = FakeSession;

    fn connect(
        &mut self,
        _url: &str,
        deadline: Arc<WriteDeadline>,
    ) -> Result<Self::Session, MuxError> {
        self.connects.fetch_add(1, Ordering::AcqRel);
        let script = self
            .scripts
            .pop_front()
            .ok_or_else(|| MuxError::Connect("no scripted session left".to_owned()))?;
        Ok(FakeSession {
            script,
            deadline,
            stop: self.stop.clone(),
            records: self.records.clone(),
        })
    }
}

#[test]
fn rtmp_header_failure_reconnects_and_trailer_runs_bounded_and_nonfatal() {
    let stop = Arc::new(AtomicBool::new(false));
    let records = Arc::new(Mutex::new(Records::default()));
    let connects = Arc::new(AtomicUsize::new(0));
    let connector = FakeConnector {
        scripts: VecDeque::from([Script::HeaderFails, Script::HeaderOkThenStop]),
        stop: stop.clone(),
        records: records.clone(),
        connects: connects.clone(),
    };

    let mut writer = MuxWriter::new(
        MuxQueues::new(50, 1_048_576),
        connector,
        DeterministicJitter::new(7),
        IngestUrl::new("localhost", "stream-key", BandwidthTest::Disabled),
        MuxConfig::default(),
    );

    writer
        .run(&stop)
        .expect("a failed header reconnects and a failed trailer is non-fatal");

    assert_eq!(
        connects.load(Ordering::Acquire),
        2,
        "the writer must reconnect after a header failure"
    );
    let records = records.lock().expect("records");
    assert_eq!(
        records.header_armed,
        vec![true, true],
        "both header writes must run under the write deadline"
    );
    assert_eq!(
        records.trailer_armed,
        vec![true],
        "the trailer write must run under the write deadline"
    );
}
