use super::*;

pub(super) enum FrameEmit {
    Continue,
    StopPacket,
    AtBoundary,
}

#[derive(Clone, Copy)]
pub(super) struct DecodeSpan {
    pub(super) enter_ns: u64,
    pub(super) exit_ns: u64,
}

pub(super) fn tolerate_audio_decode_error(
    tracker: &mut DecodeErrorTracker,
    media_time_us: i64,
    operation: &str,
    detail: &str,
) -> Result<(), TaskError> {
    match tracker.record_error(media_time_us) {
        DecodeAction::Continue => {
            strimserver_v2::logging::log_tolerated_warn(
                "media",
                format_args!("tolerating recoverable audio {operation} error: {detail}"),
            );
            Ok(())
        }
        DecodeAction::Restart => Err(restartable(RestartableError::DecodeDied(
            format!("audio {operation} error window exceeded: {detail}"),
        ))),
    }
}

pub(super) enum PacketTimestamps<'a> {
    Video,
    Audio {
        clock: &'a mut AudioPacketClock,
        frame_pts: i64,
        frame_duration: i64,
    },
}

impl<'a> PacketTimestamps<'a> {
    pub(super) fn video() -> Self {
        Self::Video
    }

    pub(super) fn audio(clock: &'a mut AudioPacketClock, frame_pts: i64, frame_duration: i64) -> Self {
        Self::Audio {
            clock,
            frame_pts,
            frame_duration,
        }
    }

    pub(super) fn stream(&self) -> StreamKind {
        match self {
            Self::Video => StreamKind::Video,
            Self::Audio { .. } => StreamKind::Audio,
        }
    }

    pub(super) fn apply(&mut self, encoded: &mut EncodedPacket) {
        let Self::Audio {
            clock,
            frame_pts,
            frame_duration,
        } = self
        else {
            return;
        };
        let timestamp = clock.stamp(*frame_pts, *frame_duration);
        encoded.set_dts(timestamp);
        encoded.set_pts(timestamp);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct EncodedDrainOutcome {
    pub(super) request_idr: bool,
    pub(super) boundary_keyframe: bool,
    pub(super) packets_written: u64,
    pub(super) bytes_written: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DrainBoundary {
    #[default]
    None,
    StopAtNextKeyframe,
}

pub(super) trait EncodedPacketSource {
    fn receive_encoded(&mut self) -> Result<Option<Packet>, AvError>;
    fn classify_video(&mut self, pts: i64, size: usize, is_key: bool) -> LedgerDecision;
    fn fill_video_dts(&mut self, pts: i64) -> Option<i64>;
    fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger>;
}

impl EncodedPacketSource for Encoder {
    fn receive_encoded(&mut self) -> Result<Option<Packet>, AvError> {
        self.receive_packet()
    }

    fn classify_video(&mut self, pts: i64, size: usize, is_key: bool) -> LedgerDecision {
        self.classify_video_packet(pts, size, is_key)
    }

    fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
        Encoder::fill_video_dts(self, pts)
    }

    fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
        self.video_ledger_mut()
    }
}

#[cfg(test)]
pub(super) fn drain_encoded<S: RtmpSession, P: EncodedPacketSource>(
    source: &mut P,
    mux: &mut S,
    clock: PacketTimestamps<'_>,
) -> Result<EncodedDrainOutcome, TaskError> {
    let mut spans = Vec::new();
    drain_encoded_limited(
        source,
        mux,
        clock,
        usize::MAX,
        DrainBoundary::None,
        &mut spans,
    )
}

pub(super) fn drain_encoded_limited<S: RtmpSession, P: EncodedPacketSource>(
    source: &mut P,
    mux: &mut S,
    mut clock: PacketTimestamps<'_>,
    max_packets: usize,
    boundary: DrainBoundary,
    spans: &mut Vec<PacketSpan>,
) -> Result<EncodedDrainOutcome, TaskError> {
    let kind = clock.stream();
    let mut outcome = EncodedDrainOutcome::default();
    let mut processed = 0usize;
    spans.clear();
    loop {
        if processed >= max_packets {
            return Ok(outcome);
        }
        let receive_enter_ns = trace::monotonic_ns();
        let packet = match source.receive_encoded() {
            Ok(Some(packet)) => packet,
            Ok(None) => return Ok(outcome),
            Err(error) => {
                return Err(restartable(RestartableError::EncodeDied(
                    error.description(),
                )));
            }
        };
        let receive_exit_ns = trace::monotonic_ns();
        processed += 1;
        let dts = packet.dts();
        let pts = packet.pts();
        let duration = packet.duration();
        let size = packet.size();
        let is_key = packet.is_key();

        if kind == StreamKind::Video
            && boundary == DrainBoundary::StopAtNextKeyframe
            && is_key
        {
            outcome.boundary_keyframe = true;
            return Ok(outcome);
        }

        if kind == StreamKind::Video {
            match source.classify_video(pts, size, is_key) {
                LedgerDecision::Accept => {}
                LedgerDecision::Drop(reason) => {
                    let mut desync = false;
                    if let Some(ledger) = source.video_ledger_mut() {
                        if reason == DropReason::StaleOrUnknown {
                            desync = ledger.note_unknown_nonempty_drop();
                        }
                        if ledger.take_drop_log_permit() {
                            let counters = ledger.counters();
                            let bounds = ledger.outstanding_bounds();
                            log::error!(
                                target: "media",
                                "dropped video packet pts={pts} encoder_dts={dts} size={size} \
                                 key={is_key} reason={} outstanding={} min={:?} max={:?} \
                                 submitted={} accepted={}",
                                reason.label(),
                                ledger.outstanding_len(),
                                bounds.map(|bound| bound.0),
                                bounds.map(|bound| bound.1),
                                counters.submitted,
                                counters.accepted
                            );
                        }
                    }
                    if reason.is_non_empty() {
                        outcome.request_idr = true;
                    }
                    if desync {
                        return Err(restartable(RestartableError::EncodeDied(format!(
                            "encoder timestamp desync: more than 8 non-empty video \
                             packets inside the last 600 accepted packets had no \
                             submitted PTS (latest pts={pts} encoder_dts={dts} \
                             size={size})"
                        ))));
                    }
                    continue;
                }
            }
        }

        let mut encoded = EncodedPacket::new(packet, kind, dts, pts, duration);
        clock.apply(&mut encoded);
        if kind == StreamKind::Video {
            if let Some(generated) = source.fill_video_dts(encoded.pts()) {
                encoded.set_dts(generated);
            }
            if let Some(ledger) = source.video_ledger_mut() {
                if let Err(violation) =
                    ledger.accept_written_dts(encoded.dts(), encoded.pts())
                {
                    return Err(restartable(RestartableError::EncodeDied(format!(
                        "video timestamp invariant failed: dts={} pts={} \
                         previous_dts={:?}",
                        violation.dts, violation.pts, violation.previous_dts
                    ))));
                }
            }
        }
        let write_enter_ns = trace::monotonic_ns();
        mux.write_packet(&mut encoded).map_err(|error| {
            restartable(RestartableError::RtmpDisconnect(error.to_string()))
        })?;
        let write_exit_ns = trace::monotonic_ns();
        outcome.packets_written += 1;
        outcome.bytes_written = outcome.bytes_written.saturating_add(size as u64);
        spans.push(PacketSpan {
            receive_enter_ns,
            receive_exit_ns,
            write_enter_ns,
            write_exit_ns,
            pts: encoded.pts(),
            dts: encoded.dts(),
            size: size.max(0) as u64,
            keyframe: is_key,
            stream: if kind == StreamKind::Audio {
                MEDIA_AUDIO
            } else {
                MEDIA_VIDEO
            },
        });
    }
}

pub(super) fn open_session(
    resources: &PipelineResources,
    config: &RuntimeConfig,
    deadline: Arc<WriteDeadline>,
) -> Result<RtmpMuxer, TaskError> {
    let mut mux = RtmpMuxer::open_with_flv_and_stall(
        &config.ingest_url.url(),
        deadline.clone(),
        config.mux_config.flv,
        config.mux_config.write_stall,
    )
    .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    mux.add_video_stream(&resources.video_encoder)
        .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    mux.add_audio_stream(&resources.audio_encoder)
        .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    mux.set_metrics(resources.metrics.clone());
    mux.write_header()
        .map_err(|error| restartable(RestartableError::RtmpDisconnect(error.to_string())))?;
    resources.metrics.set_rtmp_connected(true);
    Ok(mux)
}

pub(super) fn restartable(error: RestartableError) -> TaskError {
    TaskError::Restartable(error)
}

pub(super) struct MediaShutdownHooks<'a> {
    pub(super) token: &'a mut Option<ShutdownToken>,
    pub(super) task: &'a mut Option<JoinHandle<()>>,
    pub(super) exit_rx: &'a Receiver<TaskOutcome>,
    pub(super) generation: u64,
    pub(super) joined: bool,
    pub(super) detached: bool,
}

impl DrainHooks for MediaShutdownHooks<'_> {
    fn stop_producers(&mut self) {
        if let Some(token) = self.token.as_ref() {
            token.request_stop();
        }
    }
    fn send_eos(&mut self) {}
    fn drain_filter(&mut self) {}
    fn drain_encoders(&mut self) {}
    fn drain_mux(&mut self) {}
    fn publish_desired_stopped(&mut self) {}

    fn join(&mut self, stage: JoinStage, timeout: Duration) -> DrainOutcome {
        if stage != JoinStage::Mux {
            return DrainOutcome::Joined;
        }
        if self.detached {
            return DrainOutcome::Detached;
        }
        if self.joined {
            return DrainOutcome::NotRunning;
        }
        let Some(handle) = self.task.take() else {
            self.joined = true;
            return DrainOutcome::NotRunning;
        };
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.exit_rx.recv_timeout(remaining) {
                Ok(outcome) if outcome.generation != self.generation => continue,
                Ok(_) => {
                    self.joined = true;
                    return match handle.join() {
                        Ok(()) => DrainOutcome::Joined,
                        Err(_) => DrainOutcome::Panicked,
                    };
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.joined = true;
                    return match handle.join() {
                        Ok(()) => DrainOutcome::Disconnected,
                        Err(_) => DrainOutcome::Panicked,
                    };
                }
                Err(RecvTimeoutError::Timeout) => {
                    *self.task = Some(handle);
                    return DrainOutcome::Timeout;
                }
            }
        }
    }

    fn force_unblock(&mut self, _stage: JoinStage) {
        if let Some(token) = self.token.take() {
            token.cancel();
        }
        self.task.take();
        self.joined = true;
        self.detached = true;
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinCompletion {
    Joined,
    TimedOut,
    Disconnected,
}

#[cfg(test)]
pub(crate) fn await_completion(receiver: &Receiver<()>, timeout: Duration) -> JoinCompletion {
    match receiver.recv_timeout(timeout) {
        Ok(()) => JoinCompletion::Joined,
        Err(RecvTimeoutError::Timeout) => JoinCompletion::TimedOut,
        Err(RecvTimeoutError::Disconnected) => JoinCompletion::Disconnected,
    }
}
