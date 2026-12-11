    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TryRecvError};

    use strimserver_v2::config::Config;
    use strimserver_v2::ffi::av::demuxer::{
        video_source_args, video_source_params, DEFAULT_DEMUX_TIMEOUT,
    };
    use strimserver_v2::ffi::av::{
        AVERROR_EAGAIN, AVERROR_EOF, AVRational, AV_CODEC_FLAG_GLOBAL_HEADER, AV_CODEC_ID_HEVC,
        AV_EF_IGNORE_ERR, AV_PICTURE_TYPE_I, AV_PIX_FMT_CUDA, AV_PIX_FMT_NV12, AV_PIX_FMT_P010LE,
        AV_PIX_FMT_P210LE, AV_PIX_FMT_YUV420P, AV_PIX_FMT_YUV420P10LE, AV_PIX_FMT_YUV422P10LE,
        AV_SAMPLE_FMT_S16,
    };
    use strimserver_v2::ffi::srt::SrtListener;
    use strimserver_v2::media::av::{
        AvError, Decoder, EncodedPacket, Encoder, FilterGraph, Frame, HwDevice, HwFramesContext,
        InputDemuxer, Packet, RtmpMuxer, SourceId, StreamKind, VideoSourceParams,
    };
    use strimserver_v2::media::decode::{
        decode_packet_timed, packet_media_time_us, DecodeAction, DecodeErrorTracker,
        DecodeTiming, DecoderConfig, SOFTWARE_DECODER_NAME,
    };
    use strimserver_v2::ffi::av::demuxer::StreamInfo;
    use strimserver_v2::media::demux::{self, DemuxedPacket, PacketKind, PacketTiming};
    use strimserver_v2::media::dts_gen::resolve_reorder_delay;
    use strimserver_v2::media::encode_video::{
        NvencMultipass, NvencPreset, NvencTune, VideoEncoderConfig,
    };
    use strimserver_v2::media::filter::{audio_filter_chain, rescale, video_filter_chain};
    use strimserver_v2::media::ingest_srt::ListenerConfig;
    use strimserver_v2::media::session_source::{
        run_srt_listener_with_paths, HandoffGuard, LiveReadEnd, LiveSession,
        LiveSessionGuard, LiveSessionSource, SessionSource,
    };
    use strimserver_v2::media::mux_rtmp::{
        IngestUrl, MuxConfig, RtmpSession, WriteDeadline,
    };
    use strimserver_v2::media::pacing::{
        MonotonicClock, PaceResult, PacerSleeper, PacingController, SystemClock, ThreadSleeper,
        VideoSource,
    };
    use strimserver_v2::media::rebase::{AudioPacketClock, OutputRebaser, OUTPUT_TIME_BASE};
    use strimserver_v2::telemetry::{
        self as trace, FrameTrace,
        MEDIA_AUDIO, MEDIA_VIDEO, SOURCE_LIVE, SOURCE_OFFLINE,
        STAGE_DECODE, STAGE_DEMUX, STAGE_ENCODE, STAGE_FILTER, STAGE_MUX, STAGE_RTMP, STAGE_SRT,
        DROP_BOUNDARY, DROP_DECODE_ERROR, DROP_FILTER_ERROR,
    };
    use strimserver_v2::media::timer_clock::{
        AnchorPolicy, MediaTimerClock, TimerProgramSnapshot, TIMER_TICKS_PER_SECOND,
    };
    use strimserver_v2::media::silence::{AudioPresence, SilenceGenerator};
    use strimserver_v2::media::video_ledger::{
        DropReason, LedgerDecision, VideoPacketLedger,
    };
    use strimserver_v2::supervisor::lifecycle::{
        BoundedJoin, DrainCoordinator, DrainHooks, DrainOutcome, DrainReport, JoinStage,
        Supervisor, SupervisorAction,
    };
    use strimserver_v2::supervisor::task::{
        ActualEgress, ActualState, DesiredCommand, FatalError, RestartClass, RestartableError,
        ShutdownToken, StopCause, TaskCtx, TaskError, TaskEvent, TaskEventKind, TaskSpec,
    };
    use strimserver_v2::supervisor::SupervisorEvent;

    const VIDEO_FPS: i32 = 60;
    /// Overall packet bound for one encoder's graceful-stop tail drain (D95).
    /// A real tail is <=4 video frames / ~1 AAC frame; 64 leaves generous
    /// headroom while keeping shutdown bounded even against a misbehaving
    /// codec.
    const MAX_TAIL_PACKETS: usize = 64;
    /// Pending input frames kept for encoder-PTS matching.  The configured
    /// B-frame reorder depth is 4; this margin covers encoder lookahead so a
    /// stalled frame is evicted as submit-only instead of growing memory.
    const MAX_PENDING_ENCODE_TRACES: usize = 32;
    /// Audio packet duration used as the floor after the last real frame.
    const AUDIO_TAIL_FRAME_SAMPLES: i64 = 1_024;
    const MEDIA_TASK_NAME: &str = "media";
    const SUPERVISOR_SLICE: Duration = Duration::from_millis(25);
    /// Bounded wait for the listener's drain worker to hand off its open
    /// demuxer at a whole-packet boundary on egress start (D120).
    const SRT_HANDOFF_TIMEOUT: Duration = Duration::from_secs(2);
    const VIDEO_ENCODER_TIME_BASE: AVRational = AVRational { num: 1, den: VIDEO_FPS };
    const AUDIO_ENCODER_TIME_BASE: AVRational = AVRational {
        num: 1,
        den: 48_000,
    };
    const OUTPUT_90K: AVRational = AVRational {
        num: 1,
        den: OUTPUT_TIME_BASE as i32,
    };

    /// Build-time `software_build` toggle (D44).  The software/dev build uses
    /// the non-CUDA decoder, filter chain, and encoder; a release build never
    /// silently falls back.
    const SOFTWARE_BUILD: bool = cfg!(feature = "software");

    #[cfg(test)]
    pub(crate) fn software_build() -> bool {
        SOFTWARE_BUILD
    }

    pub(crate) fn selected_video_encoder() -> &'static str {
        if SOFTWARE_BUILD { "mpeg4" } else { "h264_nvenc" }
    }

    pub(crate) fn selected_decoder() -> &'static str {
        if SOFTWARE_BUILD {
            SOFTWARE_DECODER_NAME
        } else {
            "hevc_cuvid"
        }
    }

    /// Values captured from [`Config`] before the media thread starts.
    struct RuntimeConfig {
        ingest_url: IngestUrl,
        offline_file: String,
        scaled_height: u32,
        video_encoder: VideoEncoderConfig,
        audio_bitrate: i64,
        mux_config: MuxConfig,
    }

    impl RuntimeConfig {
        fn from_config(config: &Config) -> Result<Self, String> {
            // One typed encoder config is the single source of truth for the
            // v1 NVENC profile (D79).
            let video_encoder = VideoEncoderConfig::new(
                config.egress_video_bitrate,
                config.egress_video_maxrate,
                config.egress_video_minrate,
                config.egress_video_bufsize,
                NvencPreset::parse(&config.egress_nvenc_preset)
                    .map_err(|error| error.to_string())?,
                NvencTune::parse(&config.egress_nvenc_tune)
                    .map_err(|error| error.to_string())?,
                config.egress_nvenc_gop,
                u32::from(config.egress_nvenc_bframes),
                NvencMultipass::parse(&config.egress_nvenc_multipass)
                    .map_err(|error| error.to_string())?,
                config.egress_nvenc_spatial_aq,
                u32::from(config.egress_nvenc_aq_strength),
                config.egress_nvenc_temporal_aq,
            )
            .map_err(|error| error.to_string())?;
            let mut mux_config = MuxConfig::default();
            mux_config.write_stall = Duration::from_millis(config.rtmp_write_stall_ms);
            Ok(Self {
                ingest_url: IngestUrl::new(
                    config.twitch_ingest_server.clone(),
                    config.twitch_stream_key.expose().to_owned(),
                    if config.bandwidth_test {
                        strimserver_v2::media::mux_rtmp::BandwidthTest::Enabled
                    } else {
                        strimserver_v2::media::mux_rtmp::BandwidthTest::Disabled
                    },
                ),
                offline_file: config.offline_file.to_string_lossy().into_owned(),
                scaled_height: config.scaled_video_height_pixels.max(2),
                video_encoder,
                audio_bitrate: config.egress_audio_bitrate as i64,
                mux_config,
            })
        }
    }

    /// Everything that depends on the active input source: decoders, the
    /// decoded-pixel frames context, and the filter graphs.  The encoder and
    /// muxer are deliberately *not* here: they stay fixed to the output canvas
    /// and are never rebuilt when a live source replaces the offline clip
    /// (D74).
    struct SourcePipeline {
        video_decoder: Decoder,
        /// `None` for a video-only source (D74/Q8a).
        audio_decoder: Option<Decoder>,
        video_filter: FilterGraph,
        /// `None` when the source has no audio stream (D74/Q8a).
        audio_filter: Option<FilterGraph>,
        video_chain: String,
        video_source_args: String,
        video_params: VideoSourceParams,
        audio_source_args: Option<String>,
        /// Decoded pixels: the buffer-source frames context (D73).
        source_frames: Option<HwFramesContext>,
    }

    impl SourcePipeline {
        /// Build every source-dependent wrapper from a demuxer's codecpar.
        /// Used for the offline clip at probe, for each accepted live
        /// publisher, and again when falling back to offline (D74).
        fn build(
            hw: Option<&HwDevice>,
            demux: &InputDemuxer,
            scaled_height: u32,
        ) -> Result<Self, String> {
            let video_chain = video_filter_chain(scaled_height, SOFTWARE_BUILD)
                .map_err(|error| format!("video filter chain: {error}"))?;
            Self::build_with_chain(hw, demux, video_chain)
        }

        /// Build the production source pipeline with an explicit video chain.
        /// The software test vehicle uses this to substitute the linked
        /// software encoder's `yuv420p` for the production `nv12` terminator
        /// while every other source fact (geometry, pixel format, time base)
        /// still comes from the real stream (D101).
        fn build_with_chain(
            hw: Option<&HwDevice>,
            demux: &InputDemuxer,
            video_chain: String,
        ) -> Result<Self, String> {
            let video_info = demux.video_stream_info().ok_or_else(|| {
                "source has no video stream".to_owned()
            })?;
            // Enforce the same AAC-only/HEVC selector the live listener uses
            // before any decoder is opened (MAJ-08). This is the common offline
            // and live production path; a non-AAC audio track fails closed
            // instead of reaching `Decoder::new("aac")`.
            demux::select_streams(&demux.stream_descriptors())
                .map_err(|error| error.message())?;
            let audio_info = demux.audio_stream_info();
            let decoder_config = if SOFTWARE_BUILD {
                DecoderConfig::software()
            } else {
                DecoderConfig::production()
            };

            let mut video_decoder = match hw {
                Some(hw) => Decoder::with_hw(
                    selected_decoder(),
                    hw.try_clone().map_err(|error| fatal("CUVID init", error))?,
                )
                .map_err(|error| fatal("CUVID init", error))?,
                None => Decoder::new(selected_decoder())
                    .map_err(|error| fatal("decoder init", error))?,
            };
            video_decoder
                .set_thread_count(1)
                .map_err(|error| fatal("decoder init", error))?;
            video_decoder
                .apply_config(&decoder_config)
                .map_err(|error| fatal("decoder policy", error))?;
            demux
                .configure_video_decoder(&mut video_decoder)
                .map_err(|error| fatal("decoder parameters", error))?;
            video_decoder
                .open()
                .map_err(|error| fatal("decoder open", error))?;

            let audio_decoder = match audio_info {
                Some(_) => {
                    let mut decoder =
                        Decoder::new("aac").map_err(|error| fatal("audio decoder init", error))?;
                    decoder
                        .apply_config(&decoder_config)
                        .map_err(|error| fatal("audio decoder policy", error))?;
                    demux
                        .configure_audio_decoder(&mut decoder)
                        .map_err(|error| fatal("audio decoder parameters", error))?;
                    decoder
                        .open()
                        .map_err(|error| fatal("audio decoder open", error))?;
                    Some(decoder)
                }
                None => None,
            };

            // The buffer source describes the *decoded* input; the fixed chain
            // scales and pads it to the output canvas (D63/D74).
            let source_pix_fmt = if SOFTWARE_BUILD {
                video_info.format
            } else {
                AV_PIX_FMT_CUDA
            };
            let video_source_args = video_source_args(&video_info, source_pix_fmt);
            let video_params = video_source_params(&video_info, source_pix_fmt);
            let audio_source_args = demux.audio_source_args();
            if audio_info.is_some() && audio_source_args.is_none() {
                return Err(
                    "source has an audio stream with no usable sample format/layout".to_owned(),
                );
            }

            // The decoded CUDA frames need a matching buffer-source
            // AVHWFramesContext or libav rejects the graph (D73).
            let source_frames = match hw {
                Some(hw) => {
                    let sw_format = hardware_sw_format(video_info.format).ok_or_else(|| {
                        format!(
                            "decoded pixel format {} has no supported CUDA sw_format",
                            video_info.format
                        )
                    })?;
                    Some(
                        hw.create_frames(
                            AV_PIX_FMT_CUDA,
                            sw_format,
                            video_info.width,
                            video_info.height,
                        )
                        .map_err(|error| fatal("buffer frames context", error))?,
                    )
                }
                None => None,
            };
            let video_filter = build_video_filter(
                hw,
                source_frames.as_ref(),
                &video_chain,
                &video_source_args,
                video_params,
            )?;
            let audio_filter = match audio_source_args.as_ref() {
                Some(args) => Some(
                    FilterGraph::audio(audio_filter_chain(), args)
                        .map_err(|error| fatal("audio filter graph", error))?,
                ),
                None => None,
            };

            if let Some(audio_info) = audio_info {
                log::info!(
                    target: "media",
                    "audio source format={} rate={} channels={}",
                    audio_info.format,
                    audio_info.sample_rate,
                    audio_info.channels
                );
            }

            Ok(Self {
                video_decoder,
                audio_decoder,
                video_filter,
                audio_filter,
                video_chain,
                video_source_args,
                video_params,
                audio_source_args,
                source_frames,
            })
        }

        /// Rebuild just the filter graphs (same source) after an epoch reset
        /// (D68/D75).
        fn rebuild_filters(&mut self, hw: Option<&HwDevice>) -> Result<(), String> {
            let video_filter = build_video_filter(
                hw,
                self.source_frames.as_ref(),
                &self.video_chain,
                &self.video_source_args,
                self.video_params,
            )?;
            let audio_filter = match self.audio_source_args.as_ref() {
                Some(args) => Some(
                    FilterGraph::audio(audio_filter_chain(), args)
                        .map_err(|error| fatal("audio filter graph rebuild", error))?,
                ),
                None => None,
            };
            self.video_filter = video_filter;
            self.audio_filter = audio_filter;
            Ok(())
        }
    }

    /// Build one video filter graph for the current device/frames context.
    fn build_video_filter(
        hw: Option<&HwDevice>,
        frames: Option<&HwFramesContext>,
        chain: &str,
        source_args: &str,
        params: VideoSourceParams,
    ) -> Result<FilterGraph, String> {
        match (hw, frames) {
            (Some(hw), Some(frames)) => FilterGraph::video_with_hw_frames(
                chain, source_args, params, hw, frames,
            ),
            (Some(hw), None) => FilterGraph::video_with_hw(chain, source_args, hw),
            (None, _) => FilterGraph::video(chain, source_args),
        }
        .map_err(|error| fatal("filter graph", error))
    }

    /// The fixed output canvas derived from `SCALED_VIDEO_HEIGHT_PIXELS`:
    /// 16:9 with an even width (e.g. 936 -> 1664x936).
    pub(crate) fn canvas_size(scaled_height: u32) -> (i32, i32) {
        strimserver_v2::media::filter::canvas_size(scaled_height)
            .expect("configuration validates a positive, even scaled height")
    }

    /// Resolve the reorder delay passed to [`Encoder::enable_video_dts`].
    ///
    /// The configured `b_frames` is the real depth for the pinned NVENC:
    /// `nvenc.c` sets `frameIntervalP = max_b_frames + 1`, and its own DTS uses
    /// `frameIntervalP - 1`.  `avctx->has_b_frames` is only a lower-bound hint
    /// (pinned NVENC hard-codes it to 2 for any B-frames), so the resolver takes
    /// the maximum.  A delay below the real depth makes DTS non-monotonic; a
    /// delay above it only lowers DTS, which the FLV mux absorbs (D90).
    fn resolved_video_reorder_delay(encoder: &Encoder, configured_b_frames: i32) -> i32 {
        resolve_reorder_delay(encoder.declared_reorder_depth(), configured_b_frames)
    }

    /// The wrappers constructed at startup.  They are moved to the media
    /// task and reused across supervisor restarts; each restart reopens the
    /// muxer but keeps the fixed-canvas encoder and rebuilds only the
    /// source-dependent pipeline (D74).
    struct StartupResources {
        /// The one CUDA device shared by the decoder, filter graph, and encoder
        /// (D67).  The decoder holds a ref-counted clone of the same context.
        hw: Option<HwDevice>,
        source: SourcePipeline,
        video_encoder: Encoder,
        audio_encoder: Encoder,
        scaled_height: u32,
        offline: InputDemuxer,
        metrics: Arc<strimserver_v2::control::metrics::Metrics>,
        telemetry: strimserver_v2::telemetry::TelemetryHandle,
        /// Video traces waiting for the encoded packet that carries their PTS.
        pending_encode: BTreeMap<i64, FrameTrace>,
        /// Audio traces waiting for the encoded packet that carries their PTS.
        /// Kept separate from video so equal PTS values can never steal each
        /// other's trace.
        pending_audio_encode: BTreeMap<i64, FrameTrace>,
    }

    impl StartupResources {
        fn probe(
            config: &RuntimeConfig,
            metrics: Arc<strimserver_v2::control::metrics::Metrics>,
            telemetry: strimserver_v2::telemetry::TelemetryHandle,
        ) -> Result<Self, String> {
            let hw = if SOFTWARE_BUILD {
                None
            } else {
                Some(HwDevice::cuda(None).map_err(|error| fatal("GPU init", error))?)
            };

            // Open and select the demuxer streams first so the decoders receive
            // their AVCodecParameters/extradata and time bases (D62).
            let offline = InputDemuxer::open_url_with_timeout(
                &config.offline_file,
                DEFAULT_DEMUX_TIMEOUT,
            )
            .map_err(|error| fatal("offline file", error))?;
            let video_info = offline.video_stream_info().ok_or_else(|| {
                format!(
                    "offline file {} has no video stream",
                    config.offline_file
                )
            })?;
            let _ = video_info;

            let source =
                SourcePipeline::build(hw.as_ref(), &offline, config.scaled_height)?;

            // The encoder and muxer are bound to a fixed 16:9 canvas; verify
            // the chain actually negotiates it before opening the encoder
            // (D74).
            let canvas = canvas_size(config.scaled_height);
            let (output_width, output_height) = canvas;
            let sink = (
                source.video_filter.sink_width(),
                source.video_filter.sink_height(),
            );
            if sink != canvas {
                return Err(format!(
                    "video filter sink {}x{} does not match fixed canvas {}x{}",
                    sink.0, sink.1, canvas.0, canvas.1
                ));
            }

            let mut video_encoder = Encoder::new(selected_video_encoder())
                .map_err(|error| fatal("video encoder init", error))?;
            if let Some(hw) = hw.as_ref() {
                video_encoder
                    .attach_hw(hw)
                    .map_err(|error| fatal("video encoder init", error))?;
                // NVENC with a CUDA input requires a frames context, not just
                // hw_device_ctx (D60).
                video_encoder
                    .attach_hw_frames(
                        hw,
                        AV_PIX_FMT_CUDA,
                        AV_PIX_FMT_NV12,
                        output_width,
                        output_height,
                    )
                    .map_err(|error| fatal("video frames context", error))?;
            }
            video_encoder
                .set_time_base(VIDEO_ENCODER_TIME_BASE)
                .map_err(|error| fatal("video encoder init", error))?;
            video_encoder
                .set_frame_rate(AVRational {
                    num: VIDEO_FPS,
                    den: 1,
                })
                .map_err(|error| fatal("video encoder init", error))?;
            video_encoder
                .set_pixel_format(if SOFTWARE_BUILD {
                    AV_PIX_FMT_YUV420P
                } else {
                    AV_PIX_FMT_CUDA
                })
                .map_err(|error| fatal("video encoder init", error))?;
            video_encoder
                .set_dimensions(output_width, output_height)
                .map_err(|error| fatal("video encoder init", error))?;
            video_encoder
                .set_bit_rate(
                    config.video_encoder.bit_rate() as i64,
                    Some(config.video_encoder.max_rate() as i64),
                    Some(config.video_encoder.min_rate() as i64),
                    Some(config.video_encoder.buffer_size() as i32),
                )
                .map_err(|error| fatal("video encoder init", error))?;
            video_encoder
                .set_gop(
                    config.video_encoder.gop() as i32,
                    config.video_encoder.b_frames() as i32,
                )
                .map_err(|error| fatal("video encoder init", error))?;
            if !SOFTWARE_BUILD {
                apply_nvenc_options(&mut video_encoder, &config.video_encoder)
                    .map_err(|error| fatal("NVENC options", error))?;
                // FLV needs in-band avcC: request global-header extradata and
                // the intended H.264 profile (D66).
                apply_video_codec_flags(&mut video_encoder, &config.video_encoder)
                    .map_err(|error| fatal("video encoder flags", error))?;
            } else {
                video_encoder
                    .set_global_header()
                    .map_err(|error| fatal("video encoder flags", error))?;
            }
            video_encoder
                .open()
                .map_err(|error| fatal("video encoder open", error))?;
            // One DTS generator for the whole encoder lifetime.  `Encoder::flush`
            // never resets it: the in-run epoch boundaries (offline EOF, live
            // install, live-end) keep the same rebaser clock, so its timeline
            // must continue (D90/D91).  A supervisor restart reuses this encoder
            // but creates a fresh rebaser clock at zero, so `begin_media_run`
            // resets the generator exactly once at the start of each media run.
            let reorder_delay = resolved_video_reorder_delay(
                &video_encoder,
                config.video_encoder.b_frames() as i32,
            );
            video_encoder
                .enable_video_dts(reorder_delay)
                .map_err(|error| fatal("video DTS generator", error))?;

            let mut audio_encoder =
                Encoder::new("libfdk_aac").map_err(|error| fatal("AAC init", error))?;
            audio_encoder
                .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
                .map_err(|error| fatal("AAC init", error))?;
            audio_encoder
                .set_time_base(AUDIO_ENCODER_TIME_BASE)
                .map_err(|error| fatal("AAC init", error))?;
            audio_encoder
                .set_bit_rate(config.audio_bitrate, None, None, None)
                .map_err(|error| fatal("AAC init", error))?;
            // The FLV muxer needs the AudioSpecificConfig in extradata.
            audio_encoder
                .set_global_header()
                .map_err(|error| fatal("AAC flags", error))?;
            audio_encoder
                .open()
                .map_err(|error| fatal("AAC open", error))?;

            Ok(Self {
                hw,
                source,
                video_encoder,
                audio_encoder,
                scaled_height: config.scaled_height,
                offline,
                metrics,
                telemetry,
                pending_encode: BTreeMap::new(),
                pending_audio_encode: BTreeMap::new(),
            })
        }

        /// Rebuild the filter graphs after an offline EOF flush: `setpts` and
        /// `aresample` restart their epochs, so a fresh graph is required
        /// before the next loop (D68).
        fn rebuild_filters(&mut self) -> Result<(), String> {
            self.source.rebuild_filters(self.hw.as_ref())
        }

        /// Start a clean in-run epoch at a source boundary (D75/D92): flush the
        /// decoders and rebuild both filter graphs so `setpts` and `aresample`
        /// restart from a known state.
        ///
        /// The encoders are deliberately **not** flushed and no EOS is sent.
        /// They are source-independent (fixed geometry/format, D74), the
        /// rebased timeline is continuous across the boundary, and NVENC's
        /// flush does not clear its output-surface queue, so a stale encoded
        /// packet could otherwise leak into the next epoch (D92).  A true
        /// run-start reset (fresh clock, new mux session) is
        /// [`begin_media_run`], never here.
        fn reset_epoch(&mut self) -> Result<(), String> {
            self.flush_pending_encode_traces();
            self.source.video_decoder.flush();
            if let Some(decoder) = self.source.audio_decoder.as_mut() {
                decoder.flush();
            }
            self.rebuild_filters()
        }

        /// Hold one video trace until its encoded packet arrives.  Evicting the
        /// oldest pending trace as submit-only keeps the map bounded.
        fn stash_pending_encode(&mut self, pts: i64, trace: FrameTrace) {
            if self.pending_encode.len() >= MAX_PENDING_ENCODE_TRACES {
                if let Some((_, oldest)) = self.pending_encode.pop_first() {
                    self.telemetry.record(oldest);
                }
            }
            self.pending_encode.insert(pts, trace);
        }

        /// Emit every video and audio frame still waiting for a packet
        /// (encode submit only).
        fn flush_pending_encode_traces(&mut self) {
            let telemetry = self.telemetry.clone();
            flush_pending_map(&mut self.pending_encode, |trace| telemetry.record(trace));
            flush_pending_map(&mut self.pending_audio_encode, |trace| {
                telemetry.record(trace)
            });
        }

        /// Replace the source-dependent pipeline for an accepted live
        /// publisher; the fixed encoder and muxer are untouched (D74).
        fn install_live_source(&mut self, demux: &InputDemuxer) -> Result<(), String> {
            // The software test harness encodes with mpeg4, which accepts only
            // `yuv420p`; the production chain ends in `nv12`. Test builds must
            // therefore use the software vehicle's matching terminator so the
            // real `run_media` live path is reachable (D138).
            #[cfg(all(test, feature = "software"))]
            let source =
                SourcePipeline::software_test_from_demux(self.scaled_height, demux)?;
            #[cfg(not(all(test, feature = "software")))]
            let source =
                SourcePipeline::build(self.hw.as_ref(), demux, self.scaled_height)?;
            self.source = source;
            Ok(())
        }

        /// Restore the offline clip's source pipeline after a live end or a
        /// failed reconfiguration (D74/Q9a).
        fn restore_offline_source(&mut self) -> Result<(), String> {
            // The software test harness encodes with mpeg4, which accepts only
            // `yuv420p`; the production chain ends in `nv12`. Test builds must
            // use the software vehicle's matching terminator so the real
            // `run_media` offline/live transitions are reachable (D138).
            #[cfg(all(test, feature = "software"))]
            let source =
                SourcePipeline::software_test_from_demux(self.scaled_height, &self.offline)?;
            #[cfg(not(all(test, feature = "software")))]
            let source = SourcePipeline::build(
                self.hw.as_ref(),
                &self.offline,
                self.scaled_height,
            )?;
            self.source = source;
            Ok(())
        }

        /// A live publisher only has to be HEVC video; geometry, pixel format,
        /// and audio layout are reconfigured from its codecpar (D74/Q7a).
        fn validate_live_source(&self, demux: &InputDemuxer) -> Result<(), String> {
            validate_live_video(demux.video_stream_info())
        }
    }

    #[cfg(all(test, feature = "software"))]
    impl SourcePipeline {
        /// Hardware-independent software source with no audio, used to drive
        /// the real `finish_epoch`/`rebuild_filters` production paths (D78).
        fn software_test(scaled_height: u32) -> Result<Self, String> {
            let source_video = StreamInfo {
                index: 0,
                codec_type: 0,
                codec_id: AV_CODEC_ID_HEVC,
                width: 64,
                height: 64,
                format: AV_PIX_FMT_YUV420P,
                time_base: AVRational { num: 1, den: 90_000 },
                sample_rate: 0,
                channels: 0,
                color_space: strimserver_v2::ffi::av::AVCOL_SPC_UNSPECIFIED,
                color_range: strimserver_v2::ffi::av::AVCOL_RANGE_UNSPECIFIED,
            };
            let video_source_args = video_source_args(&source_video, AV_PIX_FMT_YUV420P);
            // The software chain normally ends in NV12, but the only linked
            // software video encoder (`mpeg4`) accepts yuv420p only.  This
            // test-only pipeline therefore swaps the final format so the real
            // filter/encoder epoch path can run without a swscale step.
            let video_chain = video_filter_chain(scaled_height, true)
                .map_err(|error| format!("video filter chain: {error}"))?
                .replace("format=nv12", "format=yuv420p");
            let video_filter = FilterGraph::video(&video_chain, &video_source_args)
                .map_err(|error| fatal("test filter graph", error))?;
            let video_decoder = Decoder::new(SOFTWARE_DECODER_NAME)
                .map_err(|error| fatal("test decoder", error))?;
            Ok(Self {
                video_decoder,
                audio_decoder: None,
                video_filter,
                audio_filter: None,
                video_chain,
                video_source_args,
                video_params: VideoSourceParams {
                    width: source_video.width,
                    height: source_video.height,
                    format: source_video.format,
                    time_base: source_video.time_base,
                    color_space: source_video.color_space,
                    color_range: source_video.color_range,
                },
                audio_source_args: None,
                source_frames: None,
            })
        }

        /// Build the software test vehicle from a real stream's facts (D101).
        ///
        /// This reuses the production [`SourcePipeline::build_with_chain`]
        /// with the real demuxer, so the buffer source geometry, pixel format,
        /// and time base match the decoded frames.  Only the fixed graph's
        /// final pixel format is swapped from `nv12` to `yuv420p` because the
        /// linked software encoder (`mpeg4`) accepts yuv420p only.
        fn software_test_from_demux(
            scaled_height: u32,
            demux: &InputDemuxer,
        ) -> Result<Self, String> {
            let video_chain = video_filter_chain(scaled_height, true)
                .map_err(|error| format!("video filter chain: {error}"))?
                .replace("format=nv12", "format=yuv420p");
            Self::build_with_chain(None, demux, video_chain)
        }
    }

    #[cfg(all(test, feature = "software"))]
    fn software_test_encoders(scaled_height: u32) -> Result<(Encoder, Encoder), String> {
        let (width, height) = canvas_size(scaled_height);

        let mut video_encoder = Encoder::new(selected_video_encoder())
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_time_base(VIDEO_ENCODER_TIME_BASE)
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_frame_rate(AVRational { num: VIDEO_FPS, den: 1 })
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_pixel_format(AV_PIX_FMT_YUV420P)
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_dimensions(width, height)
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_bit_rate(1_000_000, None, None, None)
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_gop(12, 0)
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .set_global_header()
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .open()
            .map_err(|error| fatal("test video encoder", error))?;
        video_encoder
            .enable_video_dts(0)
            .map_err(|error| fatal("test video DTS generator", error))?;

        let mut audio_encoder =
            Encoder::new("libfdk_aac").map_err(|error| fatal("test audio encoder", error))?;
        audio_encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .map_err(|error| fatal("test audio encoder", error))?;
        audio_encoder
            .set_time_base(AUDIO_ENCODER_TIME_BASE)
            .map_err(|error| fatal("test audio encoder", error))?;
        audio_encoder
            .set_bit_rate(160_000, None, None, None)
            .map_err(|error| fatal("test audio encoder", error))?;
        audio_encoder
            .set_global_header()
            .map_err(|error| fatal("test audio encoder", error))?;
        audio_encoder
            .open()
            .map_err(|error| fatal("test audio encoder", error))?;

        Ok((video_encoder, audio_encoder))
    }

    /// A live publisher is accepted only when it carries HEVC video; every
    /// other stream property is reconfigured from its codecpar (D74/Q7a).
    pub(crate) fn validate_live_video(video: Option<StreamInfo>) -> Result<(), String> {
        let video = video.ok_or_else(|| "live source has no video stream".to_owned())?;
        if video.codec_id != AV_CODEC_ID_HEVC {
            return Err(format!(
                "live video codec {} is not HEVC ({AV_CODEC_ID_HEVC})",
                video.codec_id
            ));
        }
        Ok(())
    }

    /// Map a decoded software format to the NVDEC hardware sw_format.
    ///
    /// Already-hardware forms pass through unchanged (D80).  The decoder does
    /// not expose its negotiated `AVHWFramesContext` through the safe wrapper
    /// after `open`, so this explicit table stays authoritative; the codecpar
    /// value is the boundary input.
    pub(crate) fn hardware_sw_format(format: i32) -> Option<i32> {
        match format {
            AV_PIX_FMT_YUV420P => Some(AV_PIX_FMT_NV12),
            AV_PIX_FMT_YUV420P10LE => Some(AV_PIX_FMT_P010LE),
            AV_PIX_FMT_YUV422P10LE => Some(AV_PIX_FMT_P210LE),
            AV_PIX_FMT_NV12 => Some(AV_PIX_FMT_NV12),
            AV_PIX_FMT_P010LE => Some(AV_PIX_FMT_P010LE),
            AV_PIX_FMT_P210LE => Some(AV_PIX_FMT_P210LE),
            _ => None,
        }
    }

    /// Apply the complete v1 NVENC option set and force IDR on request (D76,
    /// D79).  Kept separate so tests exercise the same production path.
    pub(crate) fn apply_nvenc_options(
        encoder: &mut Encoder,
        config: &VideoEncoderConfig,
    ) -> Result<(), AvError> {
        for (name, value) in config.nvenc_options() {
            encoder.set_option(name, &value)?;
        }
        // Default NVENC maps a forced I frame to FORCEINTRA; this makes it a
        // true IDR for a new RTMP session.
        encoder.set_option("forced-idr", "1")?;
        Ok(())
    }

    /// Apply the production H.264 profile and FLV global-header flag (D66).
    pub(crate) fn apply_video_codec_flags(
        encoder: &mut Encoder,
        config: &VideoEncoderConfig,
    ) -> Result<(), AvError> {
        encoder.set_codec_flags(
            config.profile(),
            AV_CODEC_FLAG_GLOBAL_HEADER,
            0,
            AV_EF_IGNORE_ERR,
        )
    }

    fn fatal(operation: &str, error: strimserver_v2::media::av::AvError) -> String {
        format!(
            "{operation} failed in {}: {}",
            error.operation,
            error.description()
        )
    }

    static RUNTIME_CONFIG: OnceLock<RuntimeConfig> = OnceLock::new();
    static SRT_SESSIONS: OnceLock<Arc<LiveSessionSource>> = OnceLock::new();

    /// One task exit delivered to the supervisor, tagged with the generation
    /// that produced it so a detached task's late exit cannot be mistaken for
    /// the current run.
    struct TaskOutcome {
        generation: u64,
        error: Option<TaskError>,
        /// Output media ticks produced by this run (run-relative).
        produced_ticks: i64,
        /// Why the run ended without a restart.
        cause: Option<StopCause>,
    }

    /// What a completed media run reports back to the supervisor.
    #[derive(Debug, Clone, Copy, Default)]
    struct RunReport {
        produced_ticks: i64,
        cause: Option<StopCause>,
    }

    mod media_run;
    mod timer;

    use media_run::{DrainTargets, EpochState, MediaRun};
    use timer::{MediaTimerRun, VideoGate};

/// The runtime's handle on the supervisor thread and its shutdown report.
    pub struct MediaRuntime {
        desired_tx: Sender<DesiredCommand>,
        report: Receiver<DrainReport>,
        handle: Option<JoinHandle<()>>,
        listener_cancel: Arc<AtomicBool>,
        listener_handle: Option<JoinHandle<()>>,
        sessions: Arc<LiveSessionSource>,
    }

    impl MediaRuntime {
        /// Probe the required resources and start the supervisor thread.
        pub fn start(
            config: &Config,
            desired_rx: Receiver<DesiredCommand>,
            event_tx: Sender<SupervisorEvent>,
            desired_tx: Sender<DesiredCommand>,
            metrics: Arc<strimserver_v2::control::metrics::Metrics>,
            telemetry: strimserver_v2::telemetry::TelemetryHandle,
            path_events: Sender<strimserver_v2::control::state::PathEvent>,
            timer_clock: MediaTimerClock,
        ) -> Result<Self, String> {
            let runtime_config = RuntimeConfig::from_config(config)?;
            // The supervisor owns the single startup-resource slot and hands it
            // to the media task; there is no process-global mutex (MAJ-11).
            let resources = Arc::new(Mutex::new(Some(StartupResources::probe(
                &runtime_config,
                metrics.clone(),
                telemetry,
            )?)));
            install(runtime_config)?;

            // SRT bind is a real startup fail-fast condition (D61): bind the
            // libsrt listener now, before the control plane starts.
            let listener_config = ListenerConfig::new(
                config.srt_port,
                config.srt_latency_ms,
                config.srt_publish_passphrase.expose().to_owned(),
            )
            .map_err(|error| format!("SRT config: {error}"))?;
            let listener = SrtListener::bind(&listener_config).map_err(|error| {
                format!("SRT bind 0.0.0.0:{}: {error}", config.srt_port)
            })?;
            let sessions: Arc<LiveSessionSource> = Arc::new(SessionSource::new());
            SRT_SESSIONS
                .set(sessions.clone())
                .map_err(|_| "SRT session source already installed".to_owned())?;
            let listener_cancel = Arc::new(AtomicBool::new(false));
            let listener_shutdown_timeout = config.derived_shutdown_bound();
            let listener_handle = {
                let cancel = listener_cancel.clone();
                let listener_sessions = sessions.clone();
                let listener_metrics = metrics.clone();
                thread::Builder::new()
                    .name("srt-listener".to_owned())
                    .spawn(move || {
                        run_srt_listener_with_paths(
                            listener,
                            listener_sessions,
                            cancel,
                            DEFAULT_DEMUX_TIMEOUT,
                            listener_shutdown_timeout,
                            None,
                            Some(path_events),
                            Some(listener_metrics),
                        )
                    })
                    .map_err(|error| format!("spawn SRT listener thread: {error}"))?
            };

            let supervisor = Supervisor::new(vec![TaskSpec {
                name: MEDIA_TASK_NAME,
                class: RestartClass::Restartable,
            }])
            .map_err(|error| error.to_string())?;
            let stage_timeout = config.derived_shutdown_bound();
            let (report_tx, report) = bounded(1);
            let supervisor_resources = resources.clone();
            let handle = thread::Builder::new()
                .name("supervisor".to_owned())
                .spawn(move || {
                    supervisor_thread(
                        supervisor,
                        desired_rx,
                        event_tx,
                        stage_timeout,
                        report_tx,
                        supervisor_resources,
                        metrics.clone(),
                        timer_clock,
                    );
                })
                .map_err(|error| format!("spawn supervisor thread: {error}"))?;

            Ok(Self {
                desired_tx,
                report,
                handle: Some(handle),
                listener_cancel,
                listener_handle: Some(listener_handle),
                sessions,
            })
        }

        /// Ask the supervisor to run the §4.7 drain with a bounded join and
        /// return its report.  The outer wait is bounded as well (D18/EF5).
        pub fn shutdown(&mut self, stage_timeout: Duration) -> DrainReport {
            let _ = self.desired_tx.send(DesiredCommand::Shutdown);
            // The outer wait is derived from the total budget plus one margin
            // second, not from a second per-stage timeout. The join clock uses
            // the same outer bound: starting it at `stage_timeout` would let
            // the report wait consume the whole budget and leave the listener
            // and SRT-session joins no time to run.
            let outer_bound = stage_timeout.saturating_add(Duration::from_secs(1));
            let clock = BoundedJoin::with_budget(outer_bound);
            let mut report = match self.report.recv_timeout(outer_bound) {
                Ok(report) => report,
                Err(RecvTimeoutError::Timeout) => {
                    // The supervisor did not deliver its drain report in time:
                    // record the timeout instead of synthesising success.
                    log::error!(
                        target: "supervisor",
                        "media supervisor did not report its drain within {:?}",
                        outer_bound
                    );
                    DrainReport {
                        outcome: DrainOutcome::Timeout,
                        ..DrainReport::default()
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    // A disconnected report channel means the supervisor died
                    // (typically a panic); surface it rather than logging a
                    // clean drain.
                    log::error!(
                        target: "supervisor",
                        "media supervisor report channel disconnected before drain"
                    );
                    DrainReport {
                        outcome: DrainOutcome::Disconnected,
                        ..DrainReport::default()
                    }
                }
            };
            if let Some(handle) = self.handle.take() {
                merge_drain_outcome(&mut report, clock.join_thread(handle));
            }
            // Stop the listener last: the media task may still be draining.
            self.listener_cancel.store(true, Ordering::SeqCst);
            if let Some(handle) = self.listener_handle.take() {
                merge_drain_outcome(&mut report, clock.join_thread(handle));
            }
            // The listener no longer offers new sessions; stop and bounded-join
            // every drain worker so no SRT socket outlives shutdown (D120/EF5).
            merge_drain_outcome(&mut report, self.sessions.shutdown(clock.remaining()));
            report
        }
    }

    /// Fold one join outcome into the aggregate drain report.
    fn merge_drain_outcome(report: &mut DrainReport, outcome: DrainOutcome) {
        fn rank(outcome: DrainOutcome) -> u8 {
            match outcome {
                DrainOutcome::Joined => 0,
                DrainOutcome::NotRunning => 1,
                DrainOutcome::Timeout => 2,
                DrainOutcome::Detached => 3,
                DrainOutcome::Disconnected => 4,
                DrainOutcome::Panicked => 5,
            }
        }
        if rank(outcome) > rank(report.outcome) {
            report.outcome = outcome;
        }
    }

    /// The supervisor thread: the only caller of `TaskSpec.run` and
    /// `on_task_exit`.
    fn supervisor_thread(
        mut supervisor: Supervisor,
        desired_rx: Receiver<DesiredCommand>,
        event_tx: Sender<SupervisorEvent>,
        stage_timeout: Duration,
        report_tx: Sender<DrainReport>,
        resources: Arc<Mutex<Option<StartupResources>>>,
        metrics: Arc<strimserver_v2::control::metrics::Metrics>,
        timer_clock: MediaTimerClock,
    ) {
        let ticker = crossbeam_channel::tick(SUPERVISOR_SLICE);
        let (exit_tx, exit_rx) = bounded::<TaskOutcome>(4);
        let mut task: Option<JoinHandle<()>> = None;
        let mut token: Option<ShutdownToken> = None;
        let mut generation = 0u64;
        // Output media time produced by earlier runs of this supervisor. Each
        // run publishes `offset + rebased_output`, so media time is monotonic
        // across restarts and never restarts the timer's anchor.
        let mut media_time_offset: i64 = 0;
        let mut desired = false;
        let mut restart_at: Option<Instant> = None;

        publish_actual(&event_tx, &supervisor, ActualEgress::Stopped);

        loop {
            crossbeam_channel::select! {
                recv(desired_rx) -> message => match message {
                    Ok(DesiredCommand::StartEgress) => {
                        if !supervisor.is_shutting_down() {
                            // Recover a terminal failure and grant a fresh
                            // backoff window on an explicit start (MAJ-09).
                            let _ = supervisor
                                .apply_desired(DesiredCommand::StartEgress);
                            desired = true;
                            restart_at = None;
                        }
                    }
                    Ok(DesiredCommand::StopEgress) => {
                        let _ =
                            supervisor.apply_desired(DesiredCommand::StopEgress);
                        desired = false;
                        restart_at = None;
                    }
                    Ok(DesiredCommand::Shutdown) | Err(_) => {
                        desired = false;
                        let _ = supervisor.apply_desired(DesiredCommand::Shutdown);
                    }
                },
                recv(exit_rx) -> message => {
                    let Ok(outcome) = message else { continue };
                    if outcome.generation != generation || task.is_none() {
                        // A stale exit from a detached task; ignore it.
                        continue;
                    }
                    task = None;
                    token = None;
                    media_time_offset =
                        media_time_offset.saturating_add(outcome.produced_ticks);
                    if matches!(outcome.cause, Some(StopCause::TimerExpired { .. })) {
                        // The media thread expired the timer: commit desired
                        // stopped, publish the cause, and never restart.
                        desired = false;
                        restart_at = None;
                        settle_timer_expiry(&mut supervisor);
                        publish_actual_with_cause(
                            &event_tx,
                            &supervisor,
                            ActualEgress::Stopped,
                            outcome.cause,
                        );
                        publish_task_stopped(&event_tx);
                    } else if desired && !supervisor.is_shutting_down() {
                        handle_task_exit(
                            &mut supervisor,
                            outcome.error,
                            &event_tx,
                            &mut restart_at,
                            &mut desired,
                            &metrics,
                        );
                    } else {
                        supervisor.set_actual_egress(ActualEgress::Stopped);
                        publish_actual_with_cause(
                            &event_tx,
                            &supervisor,
                            ActualEgress::Stopped,
                            outcome.cause,
                        );
                        publish_task_stopped(&event_tx);
                    }
                },
                recv(ticker) -> _ => {
                    if supervisor.is_shutting_down() {
                        let mut hooks = MediaShutdownHooks {
                            token: &mut token,
                            task: &mut task,
                            exit_rx: &exit_rx,
                            generation,
                            joined: false,
                            detached: false,
                        };
                        let report = supervisor.run_shutdown(
                            &mut hooks,
                            &DrainCoordinator::with_timeout(stage_timeout),
                        );
                        publish_actual(&event_tx, &supervisor, ActualEgress::Stopped);
                        let _ = report_tx.send(report);
                        return;
                    }

                    // A task thread can terminate without delivering an exit
                    // (e.g. an abortive panic before the send). Detect the
                    // finished handle and synthesize the missing outcome
                    // (MAJ-10).
                    if task.as_ref().is_some_and(|handle| handle.is_finished()) {
                        // Drain all queued outcomes: a detached earlier task may
                        // have left a stale one in front of the current run's
                        // (F3). Only the current generation is authoritative.
                        let mut current = None;
                        loop {
                            match exit_rx.try_recv() {
                                Ok(outcome) if outcome.generation == generation => {
                                    current = Some(outcome);
                                    break;
                                }
                                Ok(_) => continue,
                                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                            }
                        }
                        task = None;
                        token = None;
                        if let Some(outcome) = &current {
                            media_time_offset =
                                media_time_offset.saturating_add(outcome.produced_ticks);
                        }
                        if matches!(
                            current.as_ref().and_then(|outcome| outcome.cause),
                            Some(StopCause::TimerExpired { .. })
                        ) {
                            desired = false;
                            restart_at = None;
                            settle_timer_expiry(&mut supervisor);
                            publish_actual_with_cause(
                                &event_tx,
                                &supervisor,
                                ActualEgress::Stopped,
                                current.and_then(|outcome| outcome.cause),
                            );
                            publish_task_stopped(&event_tx);
                        } else if desired {
                            let error = match current {
                                Some(outcome) => outcome.error,
                                None => Some(TaskError::Restartable(RestartableError::Join(
                                    "media task exited without reporting an outcome"
                                        .to_owned(),
                                ))),
                            };
                            handle_task_exit(
                                &mut supervisor,
                                error,
                                &event_tx,
                                &mut restart_at,
                                &mut desired,
                                &metrics,
                            );
                        } else {
                            supervisor.set_actual_egress(ActualEgress::Stopped);
                            publish_actual_with_cause(
                                &event_tx,
                                &supervisor,
                                ActualEgress::Stopped,
                                current.and_then(|outcome| outcome.cause),
                            );
                        }
                    }

                    if desired && task.is_none() {
                        let due = restart_at.map_or(true, |at| Instant::now() >= at);
                        if due {
                            restart_at = None;
                            generation = generation.wrapping_add(1);
                            let new_token = ShutdownToken::new();
                            match spawn_media(
                                new_token.clone(),
                                generation,
                                media_time_offset,
                                timer_clock.clone(),
                                exit_tx.clone(),
                                resources.clone(),
                            ) {
                                Ok(handle) => {
                                    task = Some(handle);
                                    token = Some(new_token);
                                    let _ = supervisor.on_task_started(MEDIA_TASK_NAME);
                                    let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                                        name: MEDIA_TASK_NAME,
                                        kind: TaskEventKind::Started,
                                        error: None,
                                        at: Instant::now(),
                                    }));
                                    publish_actual(&event_tx, &supervisor, ActualEgress::Running);
                                }
                                Err(error) => {
                                    log::error!(target: "supervisor", "spawn media task: {error}");
                                    desired = false;
                                    supervisor.note_spawn_failed();
                                    let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                                        name: MEDIA_TASK_NAME,
                                        kind: TaskEventKind::Failed,
                                        error: Some(format!("spawn media task: {error}")),
                                        at: Instant::now(),
                                    }));
                                    publish_actual(
                                        &event_tx,
                                        &supervisor,
                                        ActualEgress::Stopped,
                                    );
                                }
                            }
                        }
                    } else if !desired && task.is_some() {
                        let (outcome, join_outcome) = cancel_and_join(
                            &mut token,
                            &mut task,
                            &exit_rx,
                            generation,
                            stage_timeout,
                        );
                        if join_outcome != DrainOutcome::Joined
                            && join_outcome != DrainOutcome::NotRunning
                        {
                            log::warn!(
                                target: "supervisor",
                                "media task stop ended with {join_outcome:?}"
                            );
                        }
                        if let Some(outcome) = &outcome {
                            media_time_offset =
                                media_time_offset.saturating_add(outcome.produced_ticks);
                        }
                        supervisor.set_actual_egress(ActualEgress::Stopped);
                        publish_actual_with_cause(
                            &event_tx,
                            &supervisor,
                            ActualEgress::Stopped,
                            outcome.and_then(|outcome| outcome.cause),
                        );
                    }
                },
            }
        }
    }

    /// Extract a printable message from a `catch_unwind` payload.
    fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
        if let Some(message) = payload.downcast_ref::<&str>() {
            (*message).to_owned()
        } else if let Some(message) = payload.downcast_ref::<String>() {
            message.clone()
        } else {
            "non-string panic payload".to_owned()
        }
    }

    /// Run `body` with the supervisor-owned startup resources, restoring them
    /// on **both** the normal and panic paths (MAJ-10/MAJ-11).
    ///
    /// The resources are moved out of the slot only for the duration of the
    /// run (never holding the lock across `run_media`). A panic inside `body`
    /// is caught here, the resources are put back, and the panic is translated
    /// into a restartable task error so the next start can take them again.
    fn run_with_startup_resources<F, R>(
        resources: &Arc<Mutex<Option<StartupResources>>>,
        body: F,
    ) -> Result<R, TaskError>
    where
        F: FnOnce(&mut StartupResources) -> Result<R, TaskError>,
    {
        let mut guard = resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(mut owned) = guard.take() else {
            return Err(TaskError::Fatal(FatalError::Config(
                "previous media task still owns startup resources".to_owned(),
            )));
        };
        drop(guard);

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            body(&mut owned)
        }));

        // Restore before interpreting the panic so a restarted task never sees
        // an empty slot (D-02). This is outside the inner catch on purpose.
        let mut guard = resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(owned);
        drop(guard);

        match outcome {
            Ok(result) => result,
            Err(payload) => {
                let message = panic_payload_message(&payload);
                let redacted = strimserver_v2::logging::redact_error(&message);
                log::error!(target: "media", "media task panicked: {redacted}");
                Err(TaskError::Restartable(RestartableError::Join(format!(
                    "media task panicked: {redacted}"
                ))))
            }
        }
    }

    fn spawn_media(
        token: ShutdownToken,
        generation: u64,
        media_time_offset: i64,
        timer_clock: MediaTimerClock,
        exit_tx: Sender<TaskOutcome>,
        resources: Arc<Mutex<Option<StartupResources>>>,
    ) -> std::io::Result<JoinHandle<()>> {
        thread::Builder::new()
            .name(MEDIA_TASK_NAME.to_owned())
            .spawn(move || {
                let context = TaskCtx::new(MEDIA_TASK_NAME, token);
                let mut report_slot = RunReport::default();
                // A panic must still produce an exit outcome; otherwise the
                // supervisor believes the task is alive forever (MAJ-10).
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_with_startup_resources(&resources, |owned| {
                        media_task(
                            context,
                            owned,
                            media_time_offset,
                            &timer_clock,
                            &mut report_slot,
                        )
                    })
                }));
                let (error, report) = match outcome {
                    Ok(Ok(())) => (None, report_slot),
                    // The report is still valid on error: forward the media
                    // this failed run produced (F1).
                    Ok(Err(error)) => (Some(error), report_slot),
                    Err(payload) => {
                        // The helper restores resources on the inner panic; this
                        // outer arm only covers a panic before/after that call.
                        let message = panic_payload_message(&payload);
                        let redacted = strimserver_v2::logging::redact_error(&message);
                        log::error!(target: "media", "media task panicked: {redacted}");
                        (
                            Some(TaskError::Restartable(RestartableError::Join(format!(
                                "media task panicked: {redacted}"
                            )))),
                            RunReport::default(),
                        )
                    }
                };
                let _ = exit_tx.send(TaskOutcome {
                    generation,
                    error,
                    produced_ticks: report.produced_ticks,
                    cause: report.cause,
                });
            })
    }

    /// Stop a running media task gracefully, then force it after the bound.
    ///
    /// A soft stop asks the media loop to finish the current output GOP; only
    /// if the derived bound expires is the hard cancel raised and the thread
    /// detached, so shutdown can never block on a stuck stage (EF5).
    fn cancel_and_join(
        token: &mut Option<ShutdownToken>,
        task: &mut Option<JoinHandle<()>>,
        exit_rx: &Receiver<TaskOutcome>,
        generation: u64,
        timeout: Duration,
    ) -> (Option<TaskOutcome>, DrainOutcome) {
        if let Some(token) = token.as_ref() {
            token.request_stop();
        }
        let Some(handle) = task.take() else {
            token.take();
            return (None, DrainOutcome::NotRunning);
        };
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match exit_rx.recv_timeout(remaining) {
                Ok(outcome) if outcome.generation == generation => {
                    token.take();
                    return (
                        Some(outcome),
                        match handle.join() {
                            Ok(()) => DrainOutcome::Joined,
                            Err(_) => DrainOutcome::Panicked,
                        },
                    );
                }
                // A stale outcome from a detached earlier task: keep waiting
                // for the current run instead of joining the wrong thread.
                Ok(_) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    token.take();
                    return (
                        None,
                        match handle.join() {
                            Ok(()) => DrainOutcome::Disconnected,
                            Err(_) => DrainOutcome::Panicked,
                        },
                    );
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(token) = token.take() {
                        token.cancel();
                    }
                    log::warn!(target: "supervisor", "media task exceeded its stop bound; detaching");
                    drop(handle);
                    return (None, DrainOutcome::Detached);
                }
            }
        }
    }

    fn handle_task_exit(
        supervisor: &mut Supervisor,
        error: Option<TaskError>,
        event_tx: &Sender<SupervisorEvent>,
        restart_at: &mut Option<Instant>,
        desired: &mut bool,
        metrics: &strimserver_v2::control::metrics::Metrics,
    ) {
        let error = error.unwrap_or_else(|| {
            TaskError::Restartable(RestartableError::Join(
                "media task exited while egress was desired".to_owned(),
            ))
        });
        let rtmp_disconnect = matches!(
            &error,
            TaskError::Restartable(RestartableError::RtmpDisconnect(_))
        );
        let action = supervisor.on_task_exit(MEDIA_TASK_NAME, error, Instant::now());
        let last_error = supervisor
            .runtime(MEDIA_TASK_NAME)
            .and_then(|runtime| runtime.last_error.clone());
        match action {
            Ok(SupervisorAction::Restart { delay, .. }) => {
                // Only an RTMP session failure counts as a reconnect (MAJ-05).
                if rtmp_disconnect {
                    metrics.inc_rtmp_reconnects();
                }
                let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                    name: MEDIA_TASK_NAME,
                    kind: TaskEventKind::Backoff,
                    error: last_error,
                    at: Instant::now(),
                }));
                *restart_at = Some(Instant::now() + delay);
                publish_actual(event_tx, supervisor, ActualEgress::Stopped);
            }
            Ok(SupervisorAction::Fatal { .. }) | Ok(SupervisorAction::Exhausted { .. }) => {
                *desired = false;
                let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
                    name: MEDIA_TASK_NAME,
                    kind: TaskEventKind::Failed,
                    error: last_error,
                    at: Instant::now(),
                }));
                publish_actual(event_tx, supervisor, ActualEgress::Stopped);
            }
            Ok(SupervisorAction::Tolerated { .. }) | Ok(SupervisorAction::None) => {
                *desired = false;
                publish_actual(event_tx, supervisor, ActualEgress::Stopped);
            }
            Err(error) => {
                *desired = false;
                log::error!(target: "supervisor", "fold media exit: {error}");
                publish_actual(event_tx, supervisor, ActualEgress::Stopped);
            }
        }
    }

    /// A normal/terminal stop must update task state even when no restart
    /// follows (timer expiry or operator stop), not just on failure.
    fn publish_task_stopped(event_tx: &Sender<SupervisorEvent>) {
        let _ = event_tx.send(SupervisorEvent::task(TaskEvent {
            name: MEDIA_TASK_NAME,
            kind: TaskEventKind::Stopped,
            error: None,
            at: Instant::now(),
        }));
    }

    fn publish_actual(
        event_tx: &Sender<SupervisorEvent>,
        supervisor: &Supervisor,
        egress: ActualEgress,
    ) {
        publish_actual_with_cause(event_tx, supervisor, egress, None);
    }

    /// Commit a timer-expiry stop through the same desired-state path as an
    /// operator stop.
    ///
    /// The supervisor owns the authoritative `desired` bit that
    /// `publish_actual_with_cause` publishes; setting only the loop-local
    /// mirror would leave `desired=true` in `/status` after a completed timer.
    fn settle_timer_expiry(supervisor: &mut Supervisor) {
        let _ = supervisor.apply_desired(DesiredCommand::StopEgress);
        supervisor.set_actual_egress(ActualEgress::Stopped);
    }

    fn publish_actual_with_cause(
        event_tx: &Sender<SupervisorEvent>,
        supervisor: &Supervisor,
        egress: ActualEgress,
        cause: Option<StopCause>,
    ) {
        let actual = ActualState {
            egress,
            desired: supervisor.egress_desired(),
            supervisor: supervisor.state(),
            cause,
        };
        let _ = event_tx.send(SupervisorEvent::Actual(actual));
    }

    fn install(config: RuntimeConfig) -> Result<(), String> {
        RUNTIME_CONFIG
            .set(config)
            .map_err(|_| "media runtime already installed".to_owned())
    }

    fn media_task(
        context: TaskCtx,
        resources: &mut StartupResources,
        media_time_offset: i64,
        timer_clock: &MediaTimerClock,
        report_out: &mut RunReport,
    ) -> Result<(), TaskError> {
        let config = RUNTIME_CONFIG.get().ok_or_else(|| {
            TaskError::Fatal(FatalError::Config(
                "media runtime config not installed".to_owned(),
            ))
        })?;
        run_media(
            resources,
            config,
            &context,
            media_time_offset,
            timer_clock,
            report_out,
        )
    }

    /// The single run-start reset for a new media run (D91/D92).
    ///
    /// `run_media` runs once per supervisor task, including every restart.
    /// Each run owns a fresh `OutputRebaser` whose clock starts at zero and a
    /// fresh mux session, while `StartupResources` (and therefore both
    /// encoders, the video DTS generator and the packet ledger) is reused.
    /// This function drops every piece of previous-run state in order:
    ///
    /// 1. seek the offline demuxer back to the clip's first packet (D92), so a
    ///    restart never resumes mid-file after a decoder flush;
    /// 2. flush the decoders;
    /// 3. `discard_pending` on both encoders (drains a flush-capable codec's
    ///    stale packets, then `avcodec_flush_buffers`);
    /// 4. rebuild the filter graphs;
    /// 5. reset the video DTS generator and packet ledger together with the
    ///    fresh clock.
    ///
    /// In-run epoch boundaries (offline EOF, live install, live-end) keep the
    /// same clock and must not call this; they only [`StartupResources::reset_epoch`].
    fn begin_media_run(resources: &mut StartupResources) -> Result<OutputRebaser, TaskError> {
        // The restarted run always reads the offline clip, so the source
        // pipeline must be rebuilt for that source before any seek/flush. A
        // live pipeline left over from the previous run would decode the
        // offline packets through the wrong graph and emit zero frames (D129).
        resources.restore_offline_source().map_err(|error| {
            restartable(RestartableError::DecodeDied(format!(
                "offline pipeline rebuild at run start: {error}"
            )))
        })?;
        resources.offline.seek_to_start().map_err(|error| {
            restartable(RestartableError::OfflineDecode(error.description()))
        })?;
        resources.source.video_decoder.flush();
        if let Some(decoder) = resources.source.audio_decoder.as_mut() {
            decoder.flush();
        }
        resources.flush_pending_encode_traces();
        resources.video_encoder.discard_pending();
        resources.audio_encoder.discard_pending();
        resources
            .rebuild_filters()
            .map_err(|error| restartable(RestartableError::DecodeDied(error)))?;
        resources.video_encoder.reset_video_dts();
        resources.video_encoder.reset_video_ledger();
        Ok(OutputRebaser::new())
    }

    /// Start a fresh source epoch after the caller has rebuilt the filter
    /// graph with [`StartupResources::reset_epoch`].
    ///
    /// This is the shared 8-step bookkeeping for every in-run discontinuity
    /// (offline EOF loop, live install, live reconfig fallback, live end): the
    /// rebuilt graph's zero-based PTS continue the output timeline, both
    /// decoder error windows start clean, and the next encoded frame is forced
    /// to an IDR under a new generation. The caller decides whether to
    /// re-anchor the pacer, which is the one behaviour that legitimately
    /// differs between the offline loop (no re-anchor, D105) and the live
    /// transitions.
    fn begin_source_epoch(resources: &mut StartupResources, state: &mut EpochState<'_>) {
        resources.flush_pending_encode_traces();
        *state.video_sink_tb = resources.source.video_filter.sink_time_base();
        state.rebaser.on_discontinuity();
        resources.metrics.inc_pipeline_discontinuities();
        *state.audio_samples = 0;
        state.video_tracker.reset();
        state.audio_tracker.reset();
        *state.generation = state.generation.wrapping_add(1);
        *state.force_idr = true;
    }

    /// The production offline EOF-loop transition (D68/D91/D104/D105).
    ///
    /// At the end of the offline clip this flushes the current epoch, seeks the
    /// demuxer back to the clip's first packet, starts a clean source epoch, and
    /// continues the monotonic output clock:
    ///
    /// 1. [`finish_epoch`] drains the filter tails into the encoders so the last
    ///    frames of the loop are not lost;
    /// 2. `seek_to_start` rewinds the real offline demuxer;
    /// 3. `reset_epoch` flushes the decoders and rebuilds both filter graphs;
    /// 4. the rebaser records the discontinuity so the rebuilt graph's
    ///    zero-based PTS continue the output timeline;
    /// 5. the tracker/generation/IDR state is cleared for the new epoch.
    ///
    /// It deliberately does **not** re-anchor the pacer: an offline EOF loop
    /// continues the same output timeline, so re-anchoring here would re-pay
    /// the initial lead on every loop (a per-loop burst) and break the D93
    /// real-time pacing (D105).  `pacing` is threaded through only so that this
    /// "no re-anchor" contract is visible and mutation-testable from the
    /// production call site and the outcome test.
    ///
    /// `run_media` and the D104 loop outcome test call this same function.
    fn handle_offline_eof<S: RtmpSession, C: MonotonicClock, P: PacerSleeper>(
        resources: &mut StartupResources,
        mux: &mut S,
        state: &mut EpochState<'_>,
        pacing: &mut PacingController<C, P>,
        cut_output_pts: Option<i64>,
        media_time_offset: i64,
    ) -> Result<(), TaskError> {
        // No `pacing.request_reanchor()` here; see the doc comment (D105).
        let _ = pacing;

        finish_epoch(resources, mux, state, cut_output_pts, media_time_offset)?;
        resources.offline.seek_to_start().map_err(|error| {
            restartable(RestartableError::OfflineDecode(error.description()))
        })?;
        resources
            .reset_epoch()
            .map_err(|error| restartable(RestartableError::DecodeDied(error)))?;
        // Each decoder owns its own error window (D131), so both are cleared
        // at an epoch boundary inside the shared helper.
        begin_source_epoch(resources, state);
        Ok(())
    }

    /// Run the real single-stage pipeline until cancellation or a restartable
    /// failure.  The supervisor owns restart/backoff; this function only
    /// reports the taxonomy.
    fn run_media(
        resources: &mut StartupResources,
        config: &RuntimeConfig,
        context: &TaskCtx,
        media_time_offset: i64,
        timer_clock: &MediaTimerClock,
        report_out: &mut RunReport,
    ) -> Result<(), TaskError> {
        run_media_with(
            resources,
            config,
            context,
            open_session,
            media_time_offset,
            timer_clock,
            report_out,
        )
    }

    /// The testable body of [`run_media`] with an injectable mux opener (D138).
    ///
    /// Production passes [`open_session`] verbatim, so behaviour is unchanged;
    /// the reachability test drives the same loop with a recording mux and a
    /// real live publisher to prove the install seam actually adopts it.
    fn run_media_with<S, F>(
        resources: &mut StartupResources,
        config: &RuntimeConfig,
        context: &TaskCtx,
        open: F,
        media_time_offset: i64,
        timer_clock: &MediaTimerClock,
        report_out: &mut RunReport,
    ) -> Result<(), TaskError>
    where
        S: RtmpSession,
        F: FnOnce(
            &StartupResources,
            &RuntimeConfig,
            Arc<WriteDeadline>,
        ) -> Result<S, TaskError>,
    {
        let sessions = SRT_SESSIONS.get().ok_or_else(|| {
            TaskError::Fatal(FatalError::Config(
                "SRT session source not installed".to_owned(),
            ))
        })?;
        let cancelled = context.shutdown.shared_flag();

        log::info!(
            target: "media",
            "wrappers ready: offline_video={} filter_configured={} software={}",
            resources.offline.has_video(),
            resources.source.video_filter.is_configured(),
            SOFTWARE_BUILD
        );

        let deadline = Arc::new(WriteDeadline::new());
        // Video and audio decode faults are tracked in separate media-time
        // windows (D131): isolated cross-stream errors must not jointly trip
        // the sustained-error restart rule.
        let mut video_tracker = DecodeErrorTracker::new();
        let mut audio_tracker = DecodeErrorTracker::new();
        let mut mux = open(resources, config, deadline)?;
        log::info!(target: "media", "egress started url={}", config.ingest_url);

        // A fresh media run gets a fresh output clock; seek the offline clip
        // to its start and drop every previous-run decoder/encoder/generator
        // state together with that clock (D91/D92).  This is the only
        // run-start reset.
        let mut rebaser = begin_media_run(resources)?;
        // Offline-only real-time pacer (D93).  Live SRT is paced by the
        // publisher; the pacer is reset at run start and re-anchored on every
        // transition into the offline source, but not at an offline EOF loop.
        let mut pacing = PacingController::new(SystemClock::start(), ThreadSleeper);
        pacing.reset();
        // Authoritative audio packet clock: follows the rebased audio frames so
        // an encoder flush cannot restart the muxer's DTS near zero (D88).
        let mut audio_packet_clock = AudioPacketClock::new();
        let mut video_sink_tb = resources.source.video_filter.sink_time_base();
        let mut audio_samples = 0i64;
        // Audio-less sources are filled with AAC silence on the audio clock
        // (MAJ-07); `last_video_output` is the latest rebased video timestamp.
        let mut last_video_output = 0i64;
        let mut silence = SilenceGenerator::new();
        // Every new RTMP session (including a supervisor restart after a
        // reconnect) must start with an IDR (D70).
        let mut force_idr = true;
        // RAII live-session ownership (D132/D138/D139): `Drop` returns the
        // publisher to the listener-owned Discard drain at end of run, so the
        // retention cannot be omitted. The demuxer and its accept sequence are
        // one value (`LiveSession`), so they can never be split.
        let mut live = LiveSessionGuard::new(sessions.as_ref());
        // After a handoff start the live epoch on the publisher's first video
        // keyframe instead of mid-GOP (D125).
        let mut live_await_keyframe = false;
        let mut generation = 1u64;
        // Media-time timer driver. The GOP length decides whether a target
        // aligned to a GOP boundary stops exactly before the deadline frame.
        let gop_ticks = i64::from(config.video_encoder.gop())
            .saturating_mul(TIMER_TICKS_PER_SECOND / i64::from(VIDEO_FPS));
        let mut timer = MediaTimerRun::new(timer_clock.clone(), media_time_offset, gop_ticks);

        let mut stats_last = Instant::now() - Duration::from_secs(2);
        let stats_interval = Duration::from_secs(1);
        let mut last_trace_source = SOURCE_OFFLINE;
        let result = loop {
            if stats_last.elapsed() >= stats_interval {
                if let Some(session) = live.session_mut() {
                    if let Some(stats) = session.srt_stats() {
                        resources.metrics.set_srt_snapshot(&[
                            stats.ms_rtt.round() as u64,
                            (stats.mbps_bandwidth * 1000.0).round() as u64,
                            (stats.mbps_recv_rate * 1000.0).round() as u64,
                            stats.pkt_flight_size.max(0) as u64,
                            stats.byte_avail_rcv_buf.max(0) as u64,
                            stats.byte_rcv_buf.max(0) as u64,
                            stats.ms_rcv_buf.max(0) as u64,
                            stats.ms_rcv_tsbpd_delay.max(0) as u64,
                            stats.pkt_recv_total.max(0) as u64,
                            stats.pkt_rcv_loss_total.max(0) as u64,
                            stats.pkt_retrans_total.max(0) as u64,
                            stats.byte_recv_total,
                            stats.byte_rcv_loss_total,
                        ]);
                    }
                }
                if let Some(info) = mux.tcp_info() {
                    resources.metrics.set_rtmp_tcp(&[
                        info.rtt_us,
                        info.rttvar_us,
                        info.min_rtt_us,
                        info.snd_cwnd,
                        info.snd_ssthresh,
                        info.unacked,
                        info.retransmits,
                        info.total_retrans,
                        info.sndbuf,
                        info.notsent_bytes,
                        info.rcv_space,
                        info.segs_out,
                        info.bytes_acked,
                        info.delivery_rate,
                    ]);
                    if info.delivery_rate != 0 {
                        resources
                            .metrics
                            .set_telemetry_egress_bitrate_bps(info.delivery_rate.saturating_mul(8));
                    }
                }
                stats_last = Instant::now();
            }
            if context.shutdown.is_cancelled() {
                break Ok(());
            }
            if context.shutdown.is_stop_requested() {
                timer.request_stop();
            }
            if timer.is_done() {
                break Ok(());
            }

            // A newer publisher replaces the current session (`overridePublisher`):
            // dropping the old demuxer closes its SRT socket first. The
            // listener has been draining this same open demuxer since accept
            // (D120), so the handoff reconnects nothing and loses no sequence.
            // The rejected-publisher skip is session state now, so it survives
            // a restart (D140).
            let handoff = if timer.is_finishing() {
                // A finishing run takes no new publisher.
                None
            } else {
                sessions.take_with_sequence(cancelled.clone(), SRT_HANDOFF_TIMEOUT)
            };
            if let Some((demux, sequence)) = handoff {
                // Own the session from the instant it is taken: if any branch
                // below drops this guard without installing it into `live`, the
                // guard retains the publisher in the drain as rejected (D135),
                // so a forgotten or unreachable explicit retain call cannot
                // close it (D138).
                let handoff =
                    HandoffGuard::new(sessions.as_ref(), LiveSession::new(demux, sequence));
                // A handoff that completes after the media token was set (the
                // egress stop began while take was waiting) is already
                // cancelled. Keep the publisher and leave the loop so the
                // guardian's drop retains it instead of closing it (D134).
                if cancelled.load(Ordering::Acquire) {
                    log::info!(
                        target: "srt",
                        "live handoff completed after cancellation; retaining publisher"
                    );
                    handoff.install_into(&mut live);
                    break Ok(());
                }
                // HEVC-only live input (Q7a); geometry/format/audio
                // are reconfigured from the live codecpar below.
                if let Err(error) = resources.validate_live_source(handoff.source()) {
                    log::warn!(
                        target: "srt",
                        "rejecting live publisher: {error}; offline fallback remains active"
                    );
                    continue;
                }
                if let Err(error) = resources.install_live_source(handoff.source()) {
                    log::error!(
                        target: "srt",
                        "live source reconfigure failed: {error}; rebuilding the offline pipeline"
                    );
                    if let Err(rebuild) = resources.restore_offline_source() {
                        break Err(restartable(RestartableError::DecodeDied(format!(
                            "offline pipeline rebuild after live reconfigure failure: {rebuild}"
                        ))));
                    }
                    if let Err(reset) = resources.reset_epoch() {
                        break Err(restartable(RestartableError::DecodeDied(reset)));
                    }
                    begin_source_epoch(
                        resources,
                        &mut EpochState {
                            rebaser: &mut rebaser,
                            audio_packet_clock: &mut audio_packet_clock,
                            audio_samples: &mut audio_samples,
                            video_sink_tb: &mut video_sink_tb,
                            force_idr: &mut force_idr,
                            video_tracker: &mut video_tracker,
                            audio_tracker: &mut audio_tracker,
                            generation: &mut generation,
                        },
                    );
                    pacing.request_reanchor();
                    continue;
                }
                if let Err(error) = resources.reset_epoch() {
                    break Err(restartable(RestartableError::DecodeDied(error)));
                }
                video_sink_tb = resources.source.video_filter.sink_time_base();
                log::info!(target: "srt", "live publisher connected");
                // The publisher is now a successful live install: only now does
                // it become media authority (D141). A newer accept that fails
                // validation/reconfigure before this point never supersedes the
                // live publisher it would otherwise close at egress end.
                sessions.confirm_authority(sequence);
                // Installing a newer session drops (closes) the old one, which
                // is the documented override behavior.
                handoff.install_into(&mut live);
                live_await_keyframe = true;
                begin_source_epoch(
                    resources,
                    &mut EpochState {
                        rebaser: &mut rebaser,
                        audio_packet_clock: &mut audio_packet_clock,
                        audio_samples: &mut audio_samples,
                        video_sink_tb: &mut video_sink_tb,
                        force_idr: &mut force_idr,
                        video_tracker: &mut video_tracker,
                        audio_tracker: &mut audio_tracker,
                        generation: &mut generation,
                    },
                );
            }

            let mut live_ended = false;
            let read = match live.session_mut() {
                Some(session) => Some(session.next_packet()),
                None => None,
            };
            let live_item = match read {
                Some(Ok(Some(item))) => Some(item),
                Some(Ok(None)) => {
                    log::info!(target: "srt", "live publisher ended the stream");
                    // The stream itself ended: the socket is closed, not
                    // retained.
                    live.publisher_ended();
                    live_await_keyframe = false;
                    live_ended = true;
                    None
                }
                Some(Err(error)) => match live.end_read_on_error(&cancelled) {
                    LiveReadEnd::GracefulStop => {
                        log::info!(
                            target: "srt",
                            "live read interrupted by graceful stop: {error}; retaining publisher"
                        );
                        break Ok(());
                    }
                    LiveReadEnd::PublisherLost => {
                        log::warn!(target: "srt", "live read failed: {error}");
                        live_await_keyframe = false;
                        live_ended = true;
                        None
                    }
                },
                None => None,
            };

            if let Some(item) = live_item.as_ref() {
                if drop_before_live_keyframe(item, &mut live_await_keyframe) {
                    if item.kind == PacketKind::Audio {
                        resources
                            .metrics
                            .inc_audio_frames_dropped("reconnect");
                    }
                    continue;
                }
            }

            if live_ended && timer.is_finishing() {
                // A publisher that ends while we are finishing must not switch
                // us back to the offline fallback: the run is closing.
                break Ok(());
            }

            if live_ended {
                // Switching back to the offline fallback rebuilds the offline
                // source pipeline and starts a clean epoch (D74/Q9a).
                if let Err(error) = resources.restore_offline_source() {
                    break Err(restartable(RestartableError::DecodeDied(format!(
                        "offline pipeline rebuild after live end: {error}"
                    ))));
                }
                if let Err(error) = resources.reset_epoch() {
                    break Err(restartable(RestartableError::DecodeDied(error)));
                }
                begin_source_epoch(
                    resources,
                    &mut EpochState {
                        rebaser: &mut rebaser,
                        audio_packet_clock: &mut audio_packet_clock,
                        audio_samples: &mut audio_samples,
                        video_sink_tb: &mut video_sink_tb,
                        force_idr: &mut force_idr,
                        video_tracker: &mut video_tracker,
                        audio_tracker: &mut audio_tracker,
                        generation: &mut generation,
                    },
                );
                pacing.request_reanchor();
            }

            let item_from_live = live_item.is_some();
            let item = match live_item {
                Some(item) => item,
                None if live.is_live() => continue,
                None => {
                    // No publisher/session active: fall back to the offline
                    // BRB clip.  EOF is never a task exit.
                    match resources.offline.next_packet() {
                        Ok(Some(item)) => item,
                        Ok(None) => {
                            if let Err(error) = handle_offline_eof(
                                resources,
                                &mut mux,
                                &mut EpochState {
                                    rebaser: &mut rebaser,
                                    audio_packet_clock: &mut audio_packet_clock,
                                    audio_samples: &mut audio_samples,
                                    video_sink_tb: &mut video_sink_tb,
                                    force_idr: &mut force_idr,
                                    video_tracker: &mut video_tracker,
                                    audio_tracker: &mut audio_tracker,
                                    generation: &mut generation,
                                },
                                &mut pacing,
                                timer.tail_cut_pts(),
                                timer.offset,
                            ) {
                                break Err(error);
                            }
                            continue;
                        }
                        Err(error) => {
                            break Err(restartable(RestartableError::DecodeDied(format!(
                                "{error:?}"
                            ))));
                        }
                    }
                }
            };

            if item_from_live {
                resources
                    .metrics
                    .add_srt_bytes_in(item.packet.size().max(0) as u64);
            }
            {
                let mut run = MediaRun {
                    resources,
                    mux: &mut mux,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation,
                    rebaser: &mut rebaser,
                    video_sink_tb,
                    force_idr: &mut force_idr,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    last_video_output: &mut last_video_output,
                    silence: &mut silence,
                    pacing: &mut pacing,
                    cancelled: cancelled.as_ref(),
                    timer: &mut timer,
                    packet_spans: Vec::new(),
                };
                if item.kind == PacketKind::Video {
                    last_trace_source = if item_from_live {
                        SOURCE_LIVE
                    } else {
                        SOURCE_OFFLINE
                    };
                }
                if let Err(error) = run.process_item(&item, item_from_live) {
                    break Err(error);
                }
            }
            if timer.is_done() {
                break Ok(());
            }
        };

        // A run that reached the deadline/stop reports why; a restartable
        // error has no graceful cause. Publish the report now so a panic in
        // the tail drain or trailer below cannot lose the media produced so
        // far; `produced_ticks` is refreshed after the drain.
        *report_out = RunReport {
            // The rebaser's output clock is the *end* of produced media, not
            // the start PTS of the last submitted frame (off by one interval).
            produced_ticks: rebaser.next_video_out(),
            cause: match &result {
                Ok(()) => Some(timer.cause()),
                Err(_) => None,
            },
        };

        // D132/D133/D138: egress end (graceful stop, timer expiry, or a
        // restartable error) must not close an established publisher. Return
        // the still-live demuxer to the listener-owned Discard drain on its
        // existing socket; the next egress start takes the same connection with
        // no reconnect. Publisher loss already cleared `live`, and override
        // happens in the loop above, so anything left here is worth retaining.
        // Even if this explicit call is ever deleted, `live`'s `Drop` performs
        // the same retention, so the ownership transfer cannot be omitted.
        live.return_to_drain();

        // A graceful stop (cancellation/egress stop) is the only true run end:
        // drain the filter and encoder tails before the trailer so the last
        // few delayed frames are not lost (D95).  Restartable errors leave the
        // mux broken and must not attempt this.
        if let Err(error) = finish_graceful_tail_if_ok(
            &result,
            &mut DrainTargets {
                video_filter: &mut resources.source.video_filter,
                audio_filter: resources.source.audio_filter.as_mut(),
                video_encoder: &mut resources.video_encoder,
                audio_encoder: &mut resources.audio_encoder,
                mux: &mut mux,
                telemetry: &resources.telemetry,
                pending_encode: Some(&mut resources.pending_encode),
                pending_audio_encode: Some(&mut resources.pending_audio_encode),
                trace_source: last_trace_source,
            },
            &mut EpochState {
                rebaser: &mut rebaser,
                audio_packet_clock: &mut audio_packet_clock,
                audio_samples: &mut audio_samples,
                video_sink_tb: &mut video_sink_tb,
                force_idr: &mut force_idr,
                video_tracker: &mut video_tracker,
                audio_tracker: &mut audio_tracker,
                generation: &mut generation,
            },
            timer.tail_cut_pts(),
            media_time_offset,
        ) {
            log::warn!(target: "media", "graceful stop tail drain failed: {error}");
        }

        // The graceful tail drains additional video frames, so re-read the
        // output clock *after* it: the supervisor advances `media_time_offset`
        // by this value, which must cover every produced frame to keep media
        // time monotonic across restarts.
        report_out.produced_ticks = rebaser.next_video_out();

        if let Err(error) = mux.write_trailer() {
            log::warn!(target: "media", "egress trailer failed: {error}");
        }
        let ledger = resources.video_encoder.video_ledger_counters();
        log::info!(
            target: "media",
            "media pipeline ledger submitted={} accepted={} dropped_empty={} \
             dropped_duplicate={} dropped_stale={} expired={} pacing_sleeps={} \
             pacing_slept_ms={} pacing_behind={}",
            ledger.submitted,
            ledger.accepted,
            ledger.dropped_empty,
            ledger.dropped_duplicate,
            ledger.dropped_stale,
            ledger.expired,
            pacing.sleeps(),
            pacing.total_slept().as_millis(),
            pacing.behind_count()
        );
        resources.metrics.set_rtmp_connected(false);
        log::info!(target: "media", "media pipeline stopped");
        // The run report was published before the tail drain (and refreshed
        // after it), so it survives even a panic in the trailer path (F1).
        result
    }

    /// Flush the filter graphs and encoders at offline EOF, then leave them
    /// reset for the next loop.  All emitted timestamps are rebased onto the
    /// monotonic output clock so the second loop cannot go backward (D68).
    ///
    /// `cut_output_pts`/`media_time_offset` carry an in-progress exact timer
    /// deadline through the EOF drain so buffered tail frames are not written
    /// past it.
    fn finish_epoch<S: RtmpSession>(
        resources: &mut StartupResources,
        mux: &mut S,
        state: &mut EpochState<'_>,
        cut_output_pts: Option<i64>,
        media_time_offset: i64,
    ) -> Result<(), TaskError> {
        let mut targets = DrainTargets {
            video_filter: &mut resources.source.video_filter,
            audio_filter: resources.source.audio_filter.as_mut(),
            video_encoder: &mut resources.video_encoder,
            audio_encoder: &mut resources.audio_encoder,
            mux,
            telemetry: &resources.telemetry,
            pending_encode: Some(&mut resources.pending_encode),
            pending_audio_encode: Some(&mut resources.pending_audio_encode),
            trace_source: SOURCE_OFFLINE,
        };
        finish_epoch_pipeline(&mut targets, state, cut_output_pts, media_time_offset)
    }

    /// Finish the video filter graph and encode every remaining filtered frame,
    /// rebasing each PTS onto the monotonic output clock.  This is the real
    /// production drain loop; `finish_epoch_pipeline` adds the encoder EOF
    /// flush around it, and the software two-epoch test drives this loop
    /// directly when its codec cannot be flushed (D91).
    fn drain_filtered_video_epoch<S: RtmpSession>(
        targets: &mut DrainTargets<'_, S>,
        state: &mut EpochState<'_>,
        cut_output_pts: Option<i64>,
        media_time_offset: i64,
    ) -> Result<(), TaskError> {
        targets
            .video_filter
            .finish()
            .map_err(|error| restartable(RestartableError::DecodeDied(error.description())))?;
        let mut spans = Vec::new();
        loop {
            match targets.video_filter.pull_frame() {
                Ok(Some(mut filtered)) => {
                    let input =
                        rescale(filtered.pts(), *state.video_sink_tb, OUTPUT_90K).unwrap_or(0);
                    let output = state.rebaser.rebase_video(input);
                    // The graceful tail must never submit a frame at/after the
                    // timer's exact deadline.
                    if cut_output_pts
                        .is_some_and(|cut| media_time_offset.saturating_add(output) >= cut)
                    {
                        break;
                    }
                    let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE).unwrap_or(output);
                    filtered.set_pts(pts);
                    apply_forced_idr(&mut filtered, state.force_idr);
                    targets.video_encoder.send_frame(Some(&filtered)).map_err(|error| {
                        restartable(RestartableError::EncodeDied(error.description()))
                    })?;
                    let outcome = drain_encoded_limited(
                        targets.video_encoder,
                        targets.mux,
                        PacketClock::video(),
                        usize::MAX,
                        DrainBoundary::None,
                        &mut spans,
                    )?;
                    trace_drained_spans(targets, &spans, *state.generation);
                    if outcome.request_idr {
                        *state.force_idr = true;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    return Err(restartable(RestartableError::DecodeDied(
                        error.description(),
                    )));
                }
            }
        }
        Ok(())
    }

    /// The source-independent body of an epoch flush.  Split out so the
    /// software integration test can drive the same production drain without a
    /// real offline demuxer (D78).
    fn finish_epoch_pipeline<S: RtmpSession>(
        targets: &mut DrainTargets<'_, S>,
        state: &mut EpochState<'_>,
        cut_output_pts: Option<i64>,
        media_time_offset: i64,
    ) -> Result<(), TaskError> {
        drain_filtered_video_epoch(targets, state, cut_output_pts, media_time_offset)?;

        // A video-only source has no audio graph to drain (D74/Q8a).
        if targets.audio_filter.is_some() {
            // Take the filter out of the target view so its pull loop can also
            // borrow the encoder, mux, telemetry, and pending map.
            let audio_filter = targets
                .audio_filter
                .take()
                .expect("audio filter checked present");
            audio_filter
                .finish()
                .map_err(|error| restartable(RestartableError::DecodeDied(error.description())))?;
            let generation = *state.generation;
            // Reused across the epoch-tail frames; the drain clears it.
            let mut spans = Vec::new();
            loop {
                match audio_filter.pull_frame() {
                    Ok(Some(mut filtered)) => {
                        let samples = filtered.nb_samples().max(0) as i64;
                        let output = state.rebaser.rebase_audio(*state.audio_samples, samples);
                        *state.audio_samples = state.audio_samples.saturating_add(samples);
                        if cut_output_pts.is_some_and(|cut| {
                            media_time_offset.saturating_add(output) >= cut
                        }) {
                            break;
                        }
                        let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                            .unwrap_or(output);
                        filtered.set_pts(pts);
                        let mut audio_trace =
                            FrameTrace::new(MEDIA_AUDIO, targets.trace_source, generation);
                        // Same anchor as `process_audio`: the trace is created
                        // before the submit and keyed by the PTS the packet
                        // will actually carry.
                        let encode_enter_ns = trace::monotonic_ns();
                        targets.audio_encoder.send_frame(Some(&filtered)).map_err(|error| {
                            restartable(RestartableError::EncodeDied(error.description()))
                        })?;
                        let encode_submit_exit_ns = trace::monotonic_ns();
                        audio_trace.stage_mut(STAGE_ENCODE).mark(
                            encode_enter_ns,
                            encode_submit_exit_ns,
                        );
                        let packet_pts = state.audio_packet_clock.next_out().max(pts);
                        let mut submit_only_trace = Some(audio_trace);
                        if let Some(pending) = targets.pending_audio_encode.as_deref_mut() {
                            if let Some(trace) = submit_only_trace.take() {
                                stash_pending_audio(
                                    pending,
                                    targets.telemetry,
                                    packet_pts,
                                    trace,
                                );
                            }
                        }
                        let outcome = drain_encoded_limited(
                            targets.audio_encoder,
                            targets.mux,
                            PacketClock::audio(state.audio_packet_clock, pts, samples),
                            usize::MAX,
                            DrainBoundary::None,
                            &mut spans,
                        )?;
                        // Without a pending map, a zero-packet submit has no
                        // other way to be reported; a written packet is
                        // emitted standalone from its span below.
                        if let Some(trace) = submit_only_trace.take() {
                            if outcome.packets_written == 0 {
                                targets.telemetry.record(trace);
                            }
                        }
                        trace_drained_spans(targets, &spans, generation);
                    }
                    Ok(None) => break,
                    Err(error) => {
                        return Err(restartable(RestartableError::DecodeDied(
                            error.description(),
                        )));
                    }
                }
            }
            targets.audio_filter = Some(audio_filter);
        }

        // Frames whose packets were never emitted before the boundary are
        // still reported (encode-submit only) rather than silently lost.
        flush_target_pending(targets);

        // No encoder EOS and no `avcodec_flush_buffers` here: in-run epoch
        // boundaries keep the source-independent encoders and their reordered
        // tail packets live.  The next epoch's frames continue the same
        // rebased timeline, and a flush would leak NVENC's un-drained output
        // surfaces into the next epoch (D92).  The caller rebuilds the
        // source-dependent filter graphs and calls `rebaser.on_discontinuity`.
        Ok(())
    }

    /// A graceful stop is the only true run end.  Drain the filter graph tails
    /// into the encoders (through the normal rebased/ledger path), then send
    /// EOS and drain the encoder tails that advertise
    /// `AV_CODEC_CAP_ENCODER_FLUSH` (D95).
    ///
    /// Restartable errors leave the mux/encoder session broken, so the result
    /// gate keeps them from attempting this.  In-run epoch boundaries never
    /// call this function.
    fn finish_graceful_tail_if_ok<S: RtmpSession>(
        result: &Result<(), TaskError>,
        targets: &mut DrainTargets<'_, S>,
        state: &mut EpochState<'_>,
        cut_output_pts: Option<i64>,
        media_time_offset: i64,
    ) -> Result<(), TaskError> {
        // Guard first: a restartable failure must not touch the encoders.
        if result.is_err() {
            return Ok(());
        }

        // Same rebased/ledger-checked drain as an offline EOF boundary.
        finish_epoch_pipeline(targets, state, cut_output_pts, media_time_offset)?;

        let video_boundary = if cut_output_pts.is_some() {
            DrainBoundary::StopAtNextKeyframe
        } else {
            DrainBoundary::None
        };
        let mut spans = Vec::new();
        drain_encoder_tail(
            targets.video_encoder,
            targets.mux,
            PacketClock::video(),
            "video",
            video_boundary,
            &mut spans,
        )?;
        trace_drained_spans(targets, &spans, *state.generation);

        // An audio encoder's flushed packet timestamps are not authoritative;
        // the AudioPacketClock continues from the last written packet.
        let audio_tail_pts = state.audio_packet_clock.next_out();
        let mut spans = Vec::new();
        drain_encoder_tail(
            targets.audio_encoder,
            targets.mux,
            PacketClock::audio(
                state.audio_packet_clock,
                audio_tail_pts,
                AUDIO_TAIL_FRAME_SAMPLES,
            ),
            "audio",
            DrainBoundary::None,
            &mut spans,
        )?;
        trace_drained_spans(targets, &spans, *state.generation);
        flush_target_pending(targets);
        Ok(())
    }

    /// Send EOS to a flush-capable encoder and drain its delayed tail through
    /// the normal [`drain_encoded`] path.  Non-flush codecs are reused across
    /// runs and are deliberately left untouched.
    fn drain_encoder_tail<S: RtmpSession>(
        encoder: &mut Encoder,
        mux: &mut S,
        clock: PacketClock<'_>,
        stream: &'static str,
        boundary: DrainBoundary,
        spans: &mut Vec<PacketSpan>,
    ) -> Result<(), TaskError> {
        if !encoder.advertises_encoder_flush() {
            log::info!(
                target: "media",
                "graceful stop: {stream} encoder does not advertise AV_CODEC_CAP_ENCODER_FLUSH; skipping tail drain"
            );
            return Ok(());
        }
        encoder.send_frame(None).map_err(|error| {
            restartable(RestartableError::EncodeDied(error.description()))
        })?;
        drain_encoded_limited(encoder, mux, clock, MAX_TAIL_PACKETS, boundary, spans)?;
        log::info!(target: "media", "graceful stop: {stream} encoder tail drained");
        Ok(())
    }

    /// Emit every pending trace as encode-submit only.
    fn flush_pending_map<F: FnMut(FrameTrace)>(
        pending: &mut BTreeMap<i64, FrameTrace>,
        mut emit: F,
    ) {
        for (_, trace) in std::mem::take(pending) {
            emit(trace);
        }
    }

    /// Hold one audio trace until the encoded packet carrying `packet_pts`
    /// arrives.  Evicting the oldest pending trace as submit-only keeps the map
    /// bounded across a stuck drain.
    fn stash_pending_audio(
        pending: &mut BTreeMap<i64, FrameTrace>,
        telemetry: &strimserver_v2::telemetry::TelemetryHandle,
        packet_pts: i64,
        trace: FrameTrace,
    ) {
        if pending.len() >= MAX_PENDING_ENCODE_TRACES {
            if let Some((_, oldest)) = pending.pop_first() {
                telemetry.record(oldest);
            }
        }
        pending.insert(packet_pts, trace);
    }

    /// One encoded packet's receive and write timestamps, captured by
    /// [`drain_encoded_limited`].  `packet` values are the final encoder
    /// timestamps handed to the muxer.
    #[derive(Clone, Copy, Debug, Default)]
    struct PacketSpan {
        receive_enter_ns: u64,
        receive_exit_ns: u64,
        write_enter_ns: u64,
        write_exit_ns: u64,
        pts: i64,
        dts: i64,
        size: u64,
        keyframe: bool,
        /// 0 = video, 1 = audio (the trace media discriminants).
        stream: u8,
    }

    /// Attach one written packet's mux/RTMP spans and output metadata.
    fn apply_packet_output(trace: &mut FrameTrace, span: &PacketSpan) {
        trace.stage_mut(STAGE_MUX).mark(span.write_enter_ns, span.write_exit_ns);
        trace.stages[STAGE_MUX].bytes = span.size;
        trace.stage_mut(STAGE_RTMP).mark(span.write_enter_ns, span.write_exit_ns);
        trace.stages[STAGE_RTMP].bytes = span.size;
        trace.out_bytes = span.size;
        trace.out_stream_index = if span.stream == MEDIA_AUDIO { 1 } else { 0 };
        trace.media = span.stream;
        trace.keyframe = u8::from(span.keyframe);
        trace.pts_us = span.pts;
        trace.dts_us = span.dts;
    }

    /// A packet with no matching submitted frame (flush/epoch tail) gets its
    /// own trace id and packet PTS.  The receive span stands in for encode
    /// completion because there is no send_frame to anchor it.
    fn standalone_packet_trace(span: &PacketSpan, source: u8, generation: u64) -> FrameTrace {
        let mut trace = FrameTrace::new(span.stream, source, generation);
        trace
            .stage_mut(STAGE_ENCODE)
            .mark(span.receive_enter_ns, span.receive_exit_ns);
        trace.stages[STAGE_ENCODE].wait_ns = span
            .receive_exit_ns
            .saturating_sub(span.receive_enter_ns);
        trace
    }

    /// Match each written packet to the pending frame of the same media stream
    /// keyed by encoder PTS.  Video and audio maps are separate so equal PTS
    /// values can never consume each other's trace.  The first packet for a
    /// frame owns its trace; extra or unmatched packets are emitted standalone.
    fn attribute_packet_spans_split<F: FnMut(FrameTrace)>(
        spans: &[PacketSpan],
        pending_video: &mut BTreeMap<i64, FrameTrace>,
        pending_audio: &mut BTreeMap<i64, FrameTrace>,
        source: u8,
        generation: u64,
        mut emit: F,
    ) {
        for span in spans {
            let pending = if span.stream == MEDIA_AUDIO {
                &mut *pending_audio
            } else {
                &mut *pending_video
            };
            let matched = pending.remove(&span.pts);
            let mut trace = match matched {
                Some(mut trace) => {
                    let encode_enter = trace.stages[STAGE_ENCODE].enter_ns;
                    trace
                        .stage_mut(STAGE_ENCODE)
                        .mark(encode_enter, span.receive_exit_ns);
                    trace.stages[STAGE_ENCODE].wait_ns = span
                        .receive_exit_ns
                        .saturating_sub(span.receive_enter_ns);
                    trace
                }
                None => standalone_packet_trace(span, source, generation),
            };
            apply_packet_output(&mut trace, span);
            emit(trace);
        }
    }

    /// Video-only convenience wrapper retained for the video-path tests: an
    /// audio packet never consumes the video pending map.
    #[cfg(test)]
    fn attribute_packet_spans<F: FnMut(FrameTrace)>(
        spans: &[PacketSpan],
        pending_video: &mut BTreeMap<i64, FrameTrace>,
        source: u8,
        generation: u64,
        emit: F,
    ) {
        let mut pending_audio = BTreeMap::new();
        attribute_packet_spans_split(
            spans,
            pending_video,
            &mut pending_audio,
            source,
            generation,
            emit,
        );
    }

    /// Attribute spans from an epoch/tail drain using the targets' telemetry
    /// and pending-frame maps.  A target without a map still emits standalone
    /// packet traces.
    fn trace_drained_spans<S>(
        targets: &mut DrainTargets<'_, S>,
        spans: &[PacketSpan],
        generation: u64,
    ) {
        let telemetry = targets.telemetry.clone();
        let source = targets.trace_source;
        let mut fallback_video = BTreeMap::new();
        let mut fallback_audio = BTreeMap::new();
        let pending_video = match targets.pending_encode.as_deref_mut() {
            Some(pending) => pending,
            None => &mut fallback_video,
        };
        let pending_audio = match targets.pending_audio_encode.as_deref_mut() {
            Some(pending) => pending,
            None => &mut fallback_audio,
        };
        attribute_packet_spans_split(
            spans,
            pending_video,
            pending_audio,
            source,
            generation,
            |trace| telemetry.record(trace),
        );
    }

    /// Emit frames still waiting for a packet at an epoch boundary.
    fn flush_target_pending<S>(targets: &mut DrainTargets<'_, S>) {
        let telemetry = targets.telemetry.clone();
        if let Some(pending) = targets.pending_encode.as_deref_mut() {
            flush_pending_map(pending, |trace| telemetry.record(trace));
        }
        if let Some(pending) = targets.pending_audio_encode.as_deref_mut() {
            flush_pending_map(pending, |trace| telemetry.record(trace));
        }
    }

    /// The narrow production seam between the run loop and the processing
    /// stages: it owns the single source decision (live vs offline) and routes
    /// one demultiplexed packet to the video or audio stage.
    ///
    /// Keeping the decision here lets an outcome test drive the real
    /// `process_video` (filter graph, encoder, drain, mux) for both sources
    /// without standing up an SRT listener.  The clock and sleeper are already
    /// injected through `PacingController`; `run_media` constructs the
    /// production `SystemClock`/`ThreadSleeper`, tests construct a fake.
    fn process_video<S: RtmpSession, C: MonotonicClock, P: PacerSleeper>(
        resources: &mut StartupResources,
        packet: &strimserver_v2::media::av::Packet,
        timing: PacketTiming,
        mux: &mut S,
        tracker: &mut DecodeErrorTracker,
        generation: u64,
        rebaser: &mut OutputRebaser,
        sink_time_base: AVRational,
        force_idr: &mut bool,
        video_source: VideoSource,
        last_video_output: &mut i64,
        pacing: &mut PacingController<C, P>,
        cancelled: &std::sync::atomic::AtomicBool,
        timer: &mut MediaTimerRun,
        packet_spans: &mut Vec<PacketSpan>,
    ) -> Result<(), TaskError> {
        let mut frames = Vec::new();
        // Tag decoded frames with their real provenance so the ledger/arbiter
        // admits offline vs live correctly (MAJ-14).
        let source_id = match video_source {
            VideoSource::Live => SourceId::Live,
            VideoSource::Offline => SourceId::Offline,
        };
        let source_label = match source_id {
            SourceId::Live => "live",
            SourceId::Offline => "offline",
        };
        let decode_errors_before = tracker.total_errors();
        let mut decode_timing = DecodeTiming::default();
        let action = decode_packet_timed(
            &mut resources.source.video_decoder,
            packet,
            source_id,
            generation,
            tracker,
            &mut frames,
            &mut decode_timing,
            &mut trace::monotonic_ns,
        );
        let decode_enter_ns = decode_timing.decode_enter_ns();
        let decode_exit_ns = decode_timing.decode_exit_ns();
        let decode_wait_ns = decode_timing.wait_ns();
        // A tolerated decode error consumed the unit without producing a
        // frame; count it at the real drop point (MAJ-01/D-06). The tracker's
        // total is monotonic, so a burst reset cannot hide the first error of
        // the next burst (D-18).
        let decode_errors = tracker.total_errors().saturating_sub(decode_errors_before);
        for _ in 0..decode_errors {
            resources
                .metrics
                .inc_video_frames_dropped("decode", "decode-error");
            let mut failed = trace_base(
                timing,
                MEDIA_VIDEO,
                trace_source(video_source),
                generation,
                packet,
            );
            failed.stage_mut(STAGE_DECODE).mark(decode_enter_ns, decode_exit_ns);
            failed.stages[STAGE_DECODE].wait_ns = decode_wait_ns;
            failed.mark_drop(STAGE_DECODE, DROP_DECODE_ERROR);
            resources.telemetry.record(failed);
        }
        if action == DecodeAction::Restart {
            resources.metrics.inc_video_decode_errors(source_label);
            return Err(restartable(RestartableError::DecodeDied(
                "decode error window exceeded".to_owned(),
            )));
        }
        for _ in &frames {
            resources.metrics.inc_video_frames_decoded(source_label);
        }

        let mut unused_audio_pending = BTreeMap::new();
        for mut frame in frames {
            let filter_enter_ns = trace::monotonic_ns();
            let mut filter_gpu_start = resources
                .hw
                .as_ref()
                .and_then(|hw| hw.record_gpu_event());
            resources
                .source
                .video_filter
                .push_frame(frame.frame_mut())
                .map_err(|error| {
                    resources
                        .metrics
                        .inc_video_frames_dropped("filter", "filter-error");
                    let mut failed = trace_base(
                        timing,
                        MEDIA_VIDEO,
                        trace_source(video_source),
                        generation,
                        packet,
                    );
                    failed.stage_mut(STAGE_DECODE).mark(decode_enter_ns, decode_exit_ns);
                    failed.stages[STAGE_DECODE].wait_ns = decode_wait_ns;
                    failed.stage_mut(STAGE_FILTER).mark(filter_enter_ns, trace::monotonic_ns());
                    failed.stages[STAGE_FILTER].gpu_start_event =
                        filter_gpu_start.take().unwrap_or(0);
                    failed.mark_drop(STAGE_FILTER, DROP_FILTER_ERROR);
                    resources.telemetry.record(failed);
                    restartable(RestartableError::DecodeDied(error.description()))
                })?;
            loop {
                match resources.source.video_filter.pull_frame() {
                    Ok(Some(mut filtered)) => {
                        let input = rescale(filtered.pts(), sink_time_base, OUTPUT_90K)
                            .unwrap_or(0);
                        let output = rebaser.rebase_video(input);
                        *last_video_output = output;
                        // Latch the timer on an encoded keyframe and decide
                        // whether this frame is past the stop boundary.
                        let frame_is_key = filtered.is_key() || *force_idr;
                        let gate = timer.before_submit(timer.media_pts(output), frame_is_key);
                        if gate == VideoGate::StopBeforeSubmit {
                            let mut failed = trace_base(
                                timing,
                                MEDIA_VIDEO,
                                trace_source(video_source),
                                generation,
                                packet,
                            );
                            failed
                                .stage_mut(STAGE_DECODE)
                                .mark(decode_enter_ns, decode_exit_ns);
                            failed.stages[STAGE_DECODE].wait_ns = decode_wait_ns;
                            failed
                                .stage_mut(STAGE_FILTER)
                                .mark(filter_enter_ns, trace::monotonic_ns());
                            failed.stages[STAGE_FILTER].gpu_start_event =
                                filter_gpu_start.take().unwrap_or(0);
                            failed.mark_drop(STAGE_ENCODE, DROP_BOUNDARY);
                            resources.telemetry.record(failed);
                            return Ok(());
                        }
                        let boundary = if gate == VideoGate::SubmitBoundary {
                            DrainBoundary::StopAtNextKeyframe
                        } else {
                            DrainBoundary::None
                        };
                        let mut frame_trace = trace_base(
                            timing,
                            MEDIA_VIDEO,
                            trace_source(video_source),
                            generation,
                            packet,
                        );
                        frame_trace
                            .stage_mut(STAGE_DECODE)
                            .mark(decode_enter_ns, decode_exit_ns);
                        frame_trace.stages[STAGE_DECODE].wait_ns = decode_wait_ns;
                        frame_trace
                            .stage_mut(STAGE_FILTER)
                            .mark(filter_enter_ns, trace::monotonic_ns());
                        frame_trace.stages[STAGE_FILTER].gpu_start_event =
                            filter_gpu_start.take().unwrap_or(0);
                        frame_trace.stages[STAGE_FILTER].gpu_end_event = resources
                            .hw
                            .as_ref()
                            .and_then(|hw| hw.record_gpu_event())
                            .unwrap_or(0);
                        // Pace the rebased output timeline before submitting
                        // the frame.  Audio packets are interleaved in file
                        // order, so this wait cannot let audio run ahead by
                        // more than the file's interleave or starve it.
                        match pacing.pace(video_source, output, cancelled) {
                            PaceResult::Cancelled { .. } => return Ok(()),
                            PaceResult::Behind { lag, warned: true } => log::warn!(
                                target: "media",
                                "offline pacing is behind real time by {} ms; not sleeping",
                                lag.as_millis()
                            ),
                            PaceResult::Reanchored { requested } => log::warn!(
                                target: "media",
                                "offline pacing re-anchored: a {} ms wait exceeded the sanity bound",
                                requested.as_millis()
                            ),
                            PaceResult::NotPaced
                            | PaceResult::OnTime
                            | PaceResult::Anchored
                            | PaceResult::Slept(_)
                            | PaceResult::Behind { warned: false, .. } => {}
                        }
                        let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE)
                            .unwrap_or(output);
                        filtered.set_pts(pts);
                        if *force_idr {
                            resources.metrics.inc_force_idr("reconnect");
                        }
                        apply_forced_idr(&mut filtered, force_idr);
                        let encode_enter_ns = trace::monotonic_ns();
                        let encode_gpu_start = resources
                            .hw
                            .as_ref()
                            .and_then(|hw| hw.record_gpu_event());
                        resources
                            .video_encoder
                            .send_frame(Some(&filtered))
                            .map_err(|error| {
                                restartable(RestartableError::EncodeDied(error.description()))
                            })?;
                        let encode_submit_exit_ns = trace::monotonic_ns();
                        resources.metrics.inc_video_frames_encoded();
                        // Hold the trace until the packet carrying this PTS is
                        // written; B-frames reorder completion across sends.
                        frame_trace
                            .stage_mut(STAGE_ENCODE)
                            .mark(encode_enter_ns, encode_submit_exit_ns);
                        frame_trace.stages[STAGE_ENCODE].gpu_start_event =
                            encode_gpu_start.unwrap_or(0);
                        frame_trace.stages[STAGE_ENCODE].gpu_end_event = resources
                            .hw
                            .as_ref()
                            .and_then(|hw| hw.record_gpu_event())
                            .unwrap_or(0);
                        resources.stash_pending_encode(pts, frame_trace);
                        let before = resources.video_encoder.video_ledger_counters();
                        let outcome = drain_encoded_limited(
                            &mut resources.video_encoder,
                            mux,
                            PacketClock::video(),
                            usize::MAX,
                            boundary,
                            packet_spans,
                        )?;
                        let telemetry = resources.telemetry.clone();
                        attribute_packet_spans_split(
                            packet_spans,
                            &mut resources.pending_encode,
                            &mut unused_audio_pending,
                            trace_source(video_source),
                            generation,
                            |trace| telemetry.record(trace),
                        );
                        let after = resources.video_encoder.video_ledger_counters();
                        let ledger_dropped = (after.dropped_empty
                            .saturating_sub(before.dropped_empty)
                            + after.dropped_duplicate
                                .saturating_sub(before.dropped_duplicate)
                            + after
                                .dropped_stale
                                .saturating_sub(before.dropped_stale)
                            + after.expired.saturating_sub(before.expired))
                            as u64;
                        if ledger_dropped > 0 {
                            resources
                                .metrics
                                .add_video_frames_dropped("encoder", "ledger", ledger_dropped);
                        }
                        if outcome.request_idr {
                            resources.metrics.inc_drop_windows();
                            *force_idr = true;
                        }
                        if outcome.boundary_keyframe {
                            timer.note_boundary();
                            return Ok(());
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        resources
                            .metrics
                            .inc_video_frames_dropped("filter", "filter-error");
                        return Err(restartable(RestartableError::DecodeDied(
                            error.description(),
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// Emit AAC silence up to the latest rebased video output timestamp so a
    /// video-only source still carries continuous audio (MAJ-07).
    ///
    /// Drives the existing [`SilenceGenerator`] on the 48 kHz audio clock and
    /// encodes through the same encoder/drain path as real audio, preserving
    /// A/V continuity and the rebaser invariants.
    fn emit_silence_until<S: RtmpSession>(
        resources: &mut StartupResources,
        mux: &mut S,
        rebaser: &mut OutputRebaser,
        clock: &mut AudioPacketClock,
        audio_samples: &mut i64,
        silence: &mut SilenceGenerator,
        target_output_90k: i64,
        source: u8,
        generation: u64,
        packet_spans: &mut Vec<PacketSpan>,
    ) -> Result<(), TaskError> {
        if target_output_90k <= 0 {
            return Ok(());
        }
        let target_samples =
            (target_output_90k as i128 * 48_000 / 90_000).min(i64::MAX as i128) as i64;
        silence.set_presence(AudioPresence::Absent);
        while silence.next_sample_position() < target_samples {
            let (silent, output_pts) = silence.rebase(rebaser);
            let nb_samples = silent.nb_samples() as i32;
            let mut frame =
                Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, nb_samples, 2, 0).map_err(|error| {
                    restartable(RestartableError::EncodeDied(error.description()))
                })?;
            frame.fill_silence();
            let pts = rescale(output_pts, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                .unwrap_or(output_pts);
            frame.set_pts(pts);
            let mut audio_trace = FrameTrace::new(MEDIA_AUDIO, source, generation);
            let encode_enter_ns = trace::monotonic_ns();
            resources
                .audio_encoder
                .send_frame(Some(&frame))
                .map_err(|error| {
                    restartable(RestartableError::EncodeDied(error.description()))
                })?;
            let encode_submit_exit_ns = trace::monotonic_ns();
            audio_trace
                .stage_mut(STAGE_ENCODE)
                .mark(encode_enter_ns, encode_submit_exit_ns);
            resources.metrics.inc_audio_frames_encoded();
            *audio_samples = audio_samples.saturating_add(i64::from(nb_samples));
            let packet_pts = clock.next_out().max(pts);
            stash_pending_audio(
                &mut resources.pending_audio_encode,
                &resources.telemetry,
                packet_pts,
                audio_trace,
            );
            drain_encoded_limited(
                &mut resources.audio_encoder,
                mux,
                PacketClock::audio(clock, pts, i64::from(nb_samples)),
                usize::MAX,
                DrainBoundary::None,
                packet_spans,
            )?;
            let telemetry = resources.telemetry.clone();
            let mut unused_video_pending = BTreeMap::new();
            attribute_packet_spans_split(
                packet_spans,
                &mut unused_video_pending,
                &mut resources.pending_audio_encode,
                source,
                generation,
                |trace| telemetry.record(trace),
            );
        }
        Ok(())
    }

    /// Whether a freshly installed live source must drop this packet because
    /// the first video keyframe has not arrived yet (D125).
    ///
    /// Draining in `Discard` from accept can drop the publisher's initial
    /// GOP; starting the media epoch on the next keyframe keeps the decoder
    /// from beginning mid-GOP. Audio/other packets before that keyframe are
    /// dropped too, so the epoch stays aligned.
    fn drop_before_live_keyframe(item: &DemuxedPacket, await_keyframe: &mut bool) -> bool {
        if !*await_keyframe {
            return false;
        }
        if item.kind == PacketKind::Video && item.packet.is_key() {
            *await_keyframe = false;
            return false;
        }
        true
    }

    /// Build the ingress half of a trace (SRT + demux) from the demux timing.
    fn trace_base(
        timing: PacketTiming,
        media: u8,
        source: u8,
        generation: u64,
        packet: &Packet,
    ) -> FrameTrace {
        let mut trace = FrameTrace::new(media, source, generation);
        trace.pts_us = packet.pts();
        trace.dts_us = packet.dts();
        trace.keyframe = u8::from(packet.is_key());
        if timing.read_exit_ns != 0 {
            let srt = trace.stage_mut(STAGE_SRT);
            srt.mark(timing.srt_enter_ns, timing.srt_exit_ns);
            srt.bytes = timing.srt_bytes;
            srt.wait_ns = timing.srt_wait_ns;
            let demux = trace.stage_mut(STAGE_DEMUX);
            demux.mark(timing.read_enter_ns, timing.read_exit_ns);
            demux.bytes = packet.size() as u64;
        }
        trace
    }

    fn trace_source(source: VideoSource) -> u8 {
        match source {
            VideoSource::Live => SOURCE_LIVE,
            VideoSource::Offline => SOURCE_OFFLINE,
        }
    }

    /// Mark exactly the next frame as an IDR after a (re)connect (D70).
    pub(crate) fn apply_forced_idr(frame: &mut Frame, force_idr: &mut bool) {
        if *force_idr {
            frame.set_picture_type(AV_PICTURE_TYPE_I);
            frame.set_key(true);
            *force_idr = false;
        }
    }

    fn process_audio<S: RtmpSession>(
        resources: &mut StartupResources,
        packet: &strimserver_v2::media::av::Packet,
        timing: PacketTiming,
        source: u8,
        generation: u64,
        mux: &mut S,
        rebaser: &mut OutputRebaser,
        audio_packet_clock: &mut AudioPacketClock,
        audio_samples: &mut i64,
        tracker: &mut DecodeErrorTracker,
        boundary_pts: Option<i64>,
        media_time_offset: i64,
        packet_spans: &mut Vec<PacketSpan>,
    ) -> Result<(), TaskError> {
        // A video-only source has no audio decoder to feed (D74/Q8a).
        let Some(audio_decoder) = resources.source.audio_decoder.as_mut() else {
            return Ok(());
        };
        let Some(audio_filter) = resources.source.audio_filter.as_mut() else {
            return Err(restartable(RestartableError::DecodeDied(
                "audio decoder present without an audio filter graph".to_owned(),
            )));
        };
        let media_time_us = packet_media_time_us(packet);

        // A recoverable AAC fault (a corrupt channel element, a transient
        // filter error) must not abort egress. Mirrors v1's
        // `-err_detect ignore_err`: count it against media time, drop the bad
        // unit, and only restart after the sustained-error window (D127).
        let decode_enter_ns = trace::monotonic_ns();
        let send_result = audio_decoder.send_packet(packet);
        let decode_exit_ns = trace::monotonic_ns();
        if let Err(error) = send_result {
            if error.code != AVERROR_EAGAIN {
                resources
                    .metrics
                    .inc_audio_frames_dropped("decode");
                let mut failed = trace_base(
                    timing,
                    MEDIA_AUDIO,
                    source,
                    generation,
                    packet,
                );
                failed.stage_mut(STAGE_DECODE).mark(decode_enter_ns, decode_exit_ns);
                failed.mark_drop(STAGE_DECODE, DROP_DECODE_ERROR);
                resources.telemetry.record(failed);
                tolerate_audio_decode_error(
                    tracker,
                    media_time_us,
                    "send_packet",
                    &error.description(),
                )?;
            }
        }

        let mut unused_video_pending = BTreeMap::new();
        loop {
            match audio_decoder.receive_frame() {
                Ok(Some(mut frame)) => {
                    tracker.record_success();
                    let filter_enter_ns = trace::monotonic_ns();
                    if let Err(error) = audio_filter.push_frame(&mut frame) {
                        resources
                            .metrics
                            .inc_audio_frames_dropped("filter");
                        tolerate_audio_decode_error(
                            tracker,
                            media_time_us,
                            "filter push_frame",
                            &error.description(),
                        )?;
                        break;
                    }
                    loop {
                        match audio_filter.pull_frame() {
                            Ok(Some(mut filtered)) => {
                                let samples = filtered.nb_samples().max(0) as i64;
                                let output = rebaser.rebase_audio(*audio_samples, samples);
                                *audio_samples = audio_samples.saturating_add(samples);
                                // Cut audio at the same boundary as video: no
                                // packet at/after the exact deadline is written.
                                if boundary_pts.is_some_and(|cut| {
                                    media_time_offset.saturating_add(output) >= cut
                                }) {
                                    return Ok(());
                                }
                                let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                                    .unwrap_or(output);
                                filtered.set_pts(pts);
                                let mut audio_trace = trace_base(
                                    timing,
                                    MEDIA_AUDIO,
                                    source,
                                    generation,
                                    packet,
                                );
                                audio_trace
                                    .stage_mut(STAGE_DECODE)
                                    .mark(decode_enter_ns, decode_exit_ns);
                                audio_trace
                                    .stage_mut(STAGE_FILTER)
                                    .mark(filter_enter_ns, trace::monotonic_ns());
                                // Hold the trace until the packet carrying this
                                // encoder PTS is written; a zero-packet submit
                                // is later flushed as encode-submit only.
                                let encode_enter_ns = trace::monotonic_ns();
                                resources
                                    .audio_encoder
                                    .send_frame(Some(&filtered))
                                    .map_err(|error| {
                                        restartable(RestartableError::EncodeDied(
                                            error.description(),
                                        ))
                                    })?;
                                let encode_submit_exit_ns = trace::monotonic_ns();
                                resources.metrics.inc_audio_frames_encoded();
                                audio_trace.stage_mut(STAGE_ENCODE).mark(
                                    encode_enter_ns,
                                    encode_submit_exit_ns,
                                );
                                // Key by the PTS the packet will actually carry:
                                // `AudioPacketClock` clamps to its monotonic
                                // next-out value, which can differ from the
                                // frame PTS by a tick after a discontinuity.
                                // Reading it here only observes the clock.
                                let packet_pts = audio_packet_clock.next_out().max(pts);
                                stash_pending_audio(
                                    &mut resources.pending_audio_encode,
                                    &resources.telemetry,
                                    packet_pts,
                                    audio_trace,
                                );
                                drain_encoded_limited(
                                    &mut resources.audio_encoder,
                                    mux,
                                    PacketClock::audio(audio_packet_clock, pts, samples),
                                    usize::MAX,
                                    DrainBoundary::None,
                                    packet_spans,
                                )?;
                                let telemetry = resources.telemetry.clone();
                                attribute_packet_spans_split(
                                    packet_spans,
                                    &mut unused_video_pending,
                                    &mut resources.pending_audio_encode,
                                    source,
                                    generation,
                                    |trace| telemetry.record(trace),
                                );
                            }
                            Ok(None) => break,
                            Err(error) => {
                                resources
                                    .metrics
                                    .inc_audio_frames_dropped("filter");
                                tolerate_audio_decode_error(
                                    tracker,
                                    media_time_us,
                                    "filter pull_frame",
                                    &error.description(),
                                )?;
                                break;
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    if error.code == AVERROR_EAGAIN || error.code == AVERROR_EOF {
                        break;
                    }
                    resources
                        .metrics
                        .inc_audio_frames_dropped("decode");
                    tolerate_audio_decode_error(
                        tracker,
                        media_time_us,
                        "receive_frame",
                        &error.description(),
                    )?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Count one recoverable audio decode/filter error and decide whether the
    /// run must restart. `DecodeDied` is reserved for errors sustained across
    /// the media-time window (D127).
    fn tolerate_audio_decode_error(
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

    /// How an encoded packet's timestamps are chosen before it reaches the
    /// muxer.  Video timestamps are already rebased from the frame PTS by the
    /// encoder; audio is stamped by the monotonic [`AudioPacketClock`] so an
    /// encoder flush cannot restart the reused muxer's DTS (D88).
    enum PacketClock<'a> {
        Video,
        Audio {
            clock: &'a mut AudioPacketClock,
            frame_pts: i64,
            frame_duration: i64,
        },
    }

    impl<'a> PacketClock<'a> {
        fn video() -> Self {
            Self::Video
        }

        fn audio(clock: &'a mut AudioPacketClock, frame_pts: i64, frame_duration: i64) -> Self {
            Self::Audio {
                clock,
                frame_pts,
                frame_duration,
            }
        }

        fn stream(&self) -> StreamKind {
            match self {
                Self::Video => StreamKind::Video,
                Self::Audio { .. } => StreamKind::Audio,
            }
        }

        /// Audio is a non-reordering stream, so DTS and PTS share one value.
        fn apply(&mut self, encoded: &mut EncodedPacket) {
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

    /// What the caller must do after a drain (D92): a dropped, non-empty
    /// packet may have been a reference picture, so the next submitted frame
    /// must be an IDR.
    #[derive(Clone, Copy, Debug, Default)]
    struct EncodedDrainOutcome {
        request_idr: bool,
        /// A graceful-finish drain saw and dropped the next GOP's keyframe.
        boundary_keyframe: bool,
        /// Packets accepted and written by this drain, and their payload bytes.
        packets_written: u64,
        bytes_written: u64,
    }

    /// Whether a drain must stop at the first encoded keyframe of the next GOP.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum DrainBoundary {
        #[default]
        None,
        StopAtNextKeyframe,
    }

    /// The small packet-source seam `drain_encoded` needs.  Production uses
    /// [`Encoder`] directly; the canary-shape regression test wraps it to
    /// interpose a bogus packet once while exercising the real drain logic.
    trait EncodedPacketSource {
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

    /// Drain every currently-available encoded packet into the muxer.
    ///
    /// Video packets are classified against the app-authoritative ledger
    /// **before** DTS generation; only accepted packets reach
    /// `fill_video_dts` and the muxer.  Audio is unchanged (D88).
    ///
    /// Retained as the unbounded convenience form for the drain tests; every
    /// production path now uses [`drain_encoded_limited`] so it can trace the
    /// written packets.
    #[allow(dead_code)]
    fn drain_encoded<S: RtmpSession, P: EncodedPacketSource>(
        source: &mut P,
        mux: &mut S,
        clock: PacketClock<'_>,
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

    /// Bounded form of [`drain_encoded`] used by the graceful-stop tail drain.
    /// It stops after `max_packets` encoded packets even if the encoder would
    /// keep producing, so a stuck codec cannot make shutdown unbounded (EF5).
    fn drain_encoded_limited<S: RtmpSession, P: EncodedPacketSource>(
        source: &mut P,
        mux: &mut S,
        mut clock: PacketClock<'_>,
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
                // The next GOP's first keyframe must never reach the mux: the
                // graceful close ends with the previous GOP's last packet.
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
                        // Dropped packets are never written.
                        continue;
                    }
                }
            }

            let mut encoded = EncodedPacket::new(packet, kind, dts, pts, duration);
            clock.apply(&mut encoded);
            // Video DTS is generated in the encoder time base from the
            // recorded display-order input PTS, before the muxer rescales it to
            // the FLV base (D90).  Audio keeps its D88 clock.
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

    fn open_session(
        resources: &StartupResources,
        config: &RuntimeConfig,
        deadline: Arc<WriteDeadline>,
    ) -> Result<RtmpMuxer, TaskError> {
        // The configured stall bounds connect, header, trailer, and packets;
        // it is installed on the muxer before `avio_open2`.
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

    fn restartable(error: RestartableError) -> TaskError {
        TaskError::Restartable(error)
    }

    struct MediaShutdownHooks<'a> {
        token: &'a mut Option<ShutdownToken>,
        task: &'a mut Option<JoinHandle<()>>,
        exit_rx: &'a Receiver<TaskOutcome>,
        generation: u64,
        joined: bool,
        detached: bool,
    }

    impl DrainHooks for MediaShutdownHooks<'_> {
        fn stop_producers(&mut self) {
            // Graceful first: finish the current GOP. The coordinator's bounded
            // join is the wait; `force_unblock` raises the hard cancel.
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
            // The media task is a single thread that owns every stage; join it
            // once, at the canonical mux slot, and treat the rest as already
            // joined.
            if stage != JoinStage::Mux {
                return DrainOutcome::Joined;
            }
            if self.detached {
                // force_unblock already abandoned the thread; never report a
                // force-detached task as cleanly joined.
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
                    // Ignore a stale outcome from a detached older task.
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
            // The soft stop did not finish within the derived bound: raise the
            // hard cancel so every blocking read/pacing wait unblocks, then
            // detach so the drain itself cannot block.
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
    pub(crate) enum Completion {
        Joined,
        TimedOut,
        Disconnected,
    }

    /// Wait for the media thread's completion signal, bounded by `timeout`.
    #[cfg(test)]
    pub(crate) fn await_completion(receiver: &Receiver<()>, timeout: Duration) -> Completion {
        match receiver.recv_timeout(timeout) {
            Ok(()) => Completion::Joined,
            Err(RecvTimeoutError::Timeout) => Completion::TimedOut,
            Err(RecvTimeoutError::Disconnected) => Completion::Disconnected,
        }
    }
    #[cfg(all(test, feature = "software"))]
    mod software_pipeline_d78_tests {
        use super::*;
        use std::cell::Cell;
        use std::net::TcpListener;
        use std::rc::Rc;
        use std::sync::atomic::AtomicUsize;
        use strimserver_v2::media::av::RtmpMuxer;
        use strimserver_v2::media::mux_rtmp::{
            FlvOptions, MuxError, RtmpSession, WriteDeadline,
        };
        use strimserver_v2::media::pacing::INITIAL_LEAD;
        use strimserver_v2::media::rebase::OutputRebaser;
        use strimserver_v2::media::video_ledger::DESYNC_DROP_LIMIT;

        #[test]
        fn d78_finish_epoch_drains_and_rebuild_filters_recreates_the_software_graph() {
            // The production buffer source, filter chain, and encoders run
            // without a GPU or a real offline clip.
            let mut source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let (mut video_encoder, mut audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let canvas = canvas_size(36);
            assert_eq!(
                (source.video_filter.sink_width(), source.video_filter.sink_height()),
                canvas,
                "the rebuilt graph must negotiate the fixed canvas"
            );

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let peer = std::thread::spawn(move || {
                let (_stream, _) = listener.accept().expect("accept peer");
                std::thread::sleep(Duration::from_millis(500));
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut mux = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");
            // No frame is pushed, so the epoch flush must drain cleanly
            // without writing a header-dependent packet.

            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut sink_tb = source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            finish_epoch_pipeline(
                &mut DrainTargets {
                    video_filter: &mut source.video_filter,
                    audio_filter: source.audio_filter.as_mut(),
                    video_encoder: &mut video_encoder,
                    audio_encoder: &mut audio_encoder,
                    mux: &mut mux,
                    telemetry: &strimserver_v2::telemetry::TelemetryHandle::disabled(),
                    pending_encode: None,
                    pending_audio_encode: None,
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                },
                None,
                0,
            )
            .expect("finish_epoch drains the software pipeline");

            source
                .rebuild_filters(None)
                .expect("a fresh video graph rebuilds after finish");
            assert!(source.video_filter.is_configured());
            assert_eq!(
                (source.video_filter.sink_width(), source.video_filter.sink_height()),
                canvas
            );

            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// Records the exact AVPacket timestamps `drain_encoded` hands to the
        /// real FLV muxer, then forwards the packet.  Reading the raw packet
        /// fields (not the `EncodedPacket` metadata) catches a missed write.
        struct RecordingMux {
            inner: RtmpMuxer,
            timestamps: Vec<(StreamKind, i64, i64)>,
            /// Number of packets written when the trailer was requested (D95).
            trailer_at: Option<usize>,
        }

        impl RtmpSession for RecordingMux {
            fn write_header(&mut self) -> Result<(), MuxError> {
                self.inner.write_header()
            }

            fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
                self.timestamps.push((
                    packet.stream(),
                    packet.packet().dts(),
                    packet.packet().pts(),
                ));
                self.inner.write_packet(packet)
            }

            fn write_trailer(&mut self) -> Result<(), MuxError> {
                self.trailer_at = Some(self.timestamps.len());
                self.inner.write_trailer()
            }
        }

        /// Fake monotonic clock driven by [`FakePacingSleeper`] so the pacer's
        /// waits are deterministic and instantaneous.
        struct FakeClock(Rc<Cell<Duration>>);

        impl MonotonicClock for FakeClock {
            fn now(&self) -> Duration {
                self.0.get()
            }
        }

        struct FakePacingSleeper {
            clock: Rc<Cell<Duration>>,
            calls: Rc<Cell<u64>>,
            slept: Rc<Cell<Duration>>,
        }

        impl PacerSleeper for FakePacingSleeper {
            fn sleep(&mut self, duration: Duration) {
                self.clock.set(self.clock.get() + duration);
                self.calls.set(self.calls.get() + 1);
                self.slept.set(self.slept.get() + duration);
            }
        }

        fn fake_pacing_controller() -> (
            PacingController<FakeClock, FakePacingSleeper>,
            Rc<Cell<Duration>>,
            Rc<Cell<u64>>,
            Rc<Cell<Duration>>,
        ) {
            let clock = Rc::new(Cell::new(Duration::ZERO));
            let calls = Rc::new(Cell::new(0));
            let slept = Rc::new(Cell::new(Duration::ZERO));
            let controller = PacingController::new(
                FakeClock(Rc::clone(&clock)),
                FakePacingSleeper {
                    clock: Rc::clone(&clock),
                    calls: Rc::clone(&calls),
                    slept: Rc::clone(&slept),
                },
            );
            (controller, clock, calls, slept)
        }

        /// Build production [`StartupResources`] from the real fixture stream's
        /// facts.  The source graph is resolution/format matched to the decoded
        /// frames, so real 4K frames pass through the software filter graph
        /// (D101); the offline demuxer is retained to feed those packets.
        fn real_stream_startup_resources(video_encoder: Encoder) -> StartupResources {
            let path = offline_clip_path();
            let offline = InputDemuxer::open_url(path.to_str().expect("utf8 fixture path"))
                .expect("the offline fixture opens");
            let source = SourcePipeline::software_test_from_demux(36, &offline)
                .expect("real-stream software source pipeline builds");
            let (_unused, audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            StartupResources {
                hw: None,
                source,
                video_encoder,
                audio_encoder,
                scaled_height: 36,
                offline,
                metrics: Arc::new(
                    strimserver_v2::control::metrics::Metrics::new("test", "test"),
                ),
                telemetry: strimserver_v2::telemetry::TelemetryHandle::disabled(),
                pending_encode: BTreeMap::new(),
                pending_audio_encode: BTreeMap::new(),
            }
        }

        struct PumpState {
            video_tracker: DecodeErrorTracker,
            audio_tracker: DecodeErrorTracker,
            generation: u64,
            rebaser: OutputRebaser,
            force_idr: bool,
            audio_clock: AudioPacketClock,
            audio_samples: i64,
            cancelled: AtomicBool,
        }

        impl PumpState {
            fn new() -> Self {
                Self {
                    video_tracker: DecodeErrorTracker::new(),
                    audio_tracker: DecodeErrorTracker::new(),
                    generation: 1,
                    rebaser: OutputRebaser::new(),
                    force_idr: true,
                    audio_clock: AudioPacketClock::new(),
                    audio_samples: 0,
                    cancelled: AtomicBool::new(false),
                }
            }
        }

        /// Feed exactly `count` video packets from the fixture through the
        /// production dispatch (`process_media_item` → `process_video`).
        fn pump_fixture_video<S: RtmpSession, C: MonotonicClock, P: PacerSleeper>(
            resources: &mut StartupResources,
            mux: &mut S,
            count: usize,
            item_from_live: bool,
            pacing: &mut PacingController<C, P>,
            state: &mut PumpState,
        ) {
            let mut pumped = 0usize;
            let mut last_video_output = 0i64;
            let mut silence = SilenceGenerator::new();
            let mut timer =
                MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);
            while pumped < count {
                let item = match resources.offline.next_packet() {
                    Ok(Some(item)) => item,
                    Ok(None) => panic!("the fixture ended after {pumped} video packets"),
                    Err(error) => panic!("fixture read failed: {error:?}"),
                };
                if item.kind != PacketKind::Video {
                    continue;
                }
                let sink_tb = resources.source.video_filter.sink_time_base();
                {
                    let mut run = MediaRun {
                        resources,
                        mux,
                        video_tracker: &mut state.video_tracker,
                        audio_tracker: &mut state.audio_tracker,
                        generation: state.generation,
                        rebaser: &mut state.rebaser,
                        video_sink_tb: sink_tb,
                        force_idr: &mut state.force_idr,
                        audio_packet_clock: &mut state.audio_clock,
                        audio_samples: &mut state.audio_samples,
                        last_video_output: &mut last_video_output,
                        silence: &mut silence,
                        pacing,
                        cancelled: &state.cancelled,
                        timer: &mut timer,
                        packet_spans: Vec::new(),
                    };
                    run.process_item(&item, item_from_live)
                        .expect("production media dispatch succeeds");
                }
                pumped += 1;
            }
        }

        fn assert_strictly_increasing_video_dts(mux: &RecordingMux) {
            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "written video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }
            assert!(!mux.timestamps.is_empty(), "the fixture frames must be written");
        }

        /// Locate the shipped offline clip in the test runfiles.  It is the
        /// real fixture for the run-start seek regression (D92 T4b); the test
        /// only demuxes it and never decodes.
        fn offline_clip_path() -> std::path::PathBuf {
            fn find(dir: &std::path::Path, depth: usize) -> Option<std::path::PathBuf> {
                if depth == 0 {
                    return None;
                }
                for entry in std::fs::read_dir(dir).ok()? {
                    let entry = entry.ok()?;
                    let path = entry.path();
                    if path.file_name().is_some_and(|name| {
                        name == "strimserver-offline-2160p60.mp4"
                    }) {
                        return Some(path);
                    }
                    if path.is_dir() {
                        if let Some(found) = find(&path, depth - 1) {
                            return Some(found);
                        }
                    }
                }
                None
            }
            let root = std::env::var("TEST_SRCDIR").expect("TEST_SRCDIR is set by bazel test");
            find(std::path::Path::new(&root), 8)
                .expect("the offline clip is in the test runfiles")
        }

        /// D-01: the real demuxer exposes descriptors that the production AAC
        /// selector consumes; this is the live/offline gate seam, not the
        /// unused `parse_pat_pmt` parser.
        #[test]
        fn d01_real_demuxer_descriptors_pass_the_production_selector() {
            let demux = InputDemuxer::open_url(
                offline_clip_path().to_str().expect("utf8 fixture path"),
            )
            .expect("the offline fixture opens");
            let descriptors = demux.stream_descriptors();
            assert!(
                descriptors
                    .iter()
                    .any(|stream| stream.codec_type == 0),
                "the fixture must advertise a video stream"
            );
            let selected = demux::select_streams(&descriptors)
                .expect("the production selector accepts the real fixture");
            assert_eq!(selected.video_index, 0);
        }

        /// D114: the production `build_with_chain` call site must store the
        /// mapped `StreamInfo → VideoSourceParams` value (bt709/tv for the real
        /// fixture), not a hardware-only or inline literal. Building through
        /// the real demuxer kills both D113-regression mutations (MB/MC).
        #[test]
        fn d114_build_with_chain_stores_the_mapped_video_params() {
            let path = offline_clip_path();
            let demux = InputDemuxer::open_url(path.to_str().expect("utf8 fixture path"))
                .expect("the offline fixture opens");
            let info = demux
                .video_stream_info()
                .expect("the fixture has a video stream");

            let source = SourcePipeline::software_test_from_demux(36, &demux)
                .expect("the production build_with_chain path succeeds");

            let expected = video_source_params(&info, info.format);
            assert_eq!(
                source.video_params, expected,
                "build_with_chain must store the production StreamInfo -> VideoSourceParams mapping"
            );
            assert_eq!(
                source.video_params.color_space,
                strimserver_v2::ffi::av::AVCOL_SPC_BT709,
                "the real fixture signals bt709 and the stored params must keep it"
            );
            assert_eq!(
                source.video_params.color_range,
                strimserver_v2::ffi::av::AVCOL_RANGE_MPEG,
                "the real fixture signals tv/mpeg range and the stored params must keep it"
            );
        }

        fn software_startup_resources(video_encoder: Encoder) -> StartupResources {
            let path = offline_clip_path();
            let offline = InputDemuxer::open_url(path.to_str().expect("utf8 fixture path"))
                .expect("the offline fixture opens");
            let source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let (_unused, audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            StartupResources {
                hw: None,
                source,
                video_encoder,
                audio_encoder,
                scaled_height: 36,
                offline,
                metrics: Arc::new(
                    strimserver_v2::control::metrics::Metrics::new("test", "test"),
                ),
                telemetry: strimserver_v2::telemetry::TelemetryHandle::disabled(),
                pending_encode: BTreeMap::new(),
                pending_audio_encode: BTreeMap::new(),
            }
        }

        fn tcp_recording_mux(
            encoder: &Encoder,
        ) -> (RecordingMux, std::thread::JoinHandle<()>, Arc<std::sync::Mutex<Vec<u8>>>) {
            use std::io::Read;
            use std::sync::Mutex;

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&captured);
            let peer = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept peer");
                let mut buffer = [0u8; 4096];
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => sink
                            .lock()
                            .expect("capture lock")
                            .extend_from_slice(&buffer[..n]),
                    }
                }
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut inner = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");
            inner.allow_software_test_codecs();
            inner
                .add_video_stream(encoder)
                .expect("video stream is configured");
            inner.write_header().expect("FLV header writes");
            let mux = RecordingMux {
                inner,
                timestamps: Vec::new(),
                trailer_at: None,
            };
            (mux, peer, captured)
        }

        fn tcp_recording_av_mux(
            video: &Encoder,
            audio: &Encoder,
        ) -> (RecordingMux, std::thread::JoinHandle<()>, Arc<std::sync::Mutex<Vec<u8>>>) {
            use std::io::Read;
            use std::sync::Mutex;

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&captured);
            let peer = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept peer");
                let mut buffer = [0u8; 4096];
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => sink
                            .lock()
                            .expect("capture lock")
                            .extend_from_slice(&buffer[..n]),
                    }
                }
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut inner = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");
            inner.allow_software_test_codecs();
            inner
                .add_video_stream(video)
                .expect("video stream is configured");
            inner
                .add_audio_stream(audio)
                .expect("audio stream is configured");
            inner.write_header().expect("FLV header writes");
            let mux = RecordingMux {
                inner,
                timestamps: Vec::new(),
                trailer_at: None,
            };
            (mux, peer, captured)
        }

        /// D138: a real `run_media` body (`run_media_with`) must adopt the
        /// publisher taken from `SessionSource` into its live guard and keep it
        /// there. Wrapping the recording mux lets the test observe the first
        /// media packet and then request a graceful stop, so the fixture never
        /// reaches EOF before cancellation.
        struct AdoptionRecordingMux {
            inner: RecordingMux,
            sessions: Arc<LiveSessionSource>,
            live_packets: Arc<AtomicUsize>,
            cancel_on_first_packet: Arc<AtomicBool>,
        }

        impl RtmpSession for AdoptionRecordingMux {
            fn write_header(&mut self) -> Result<(), MuxError> {
                self.inner.write_header()
            }

            fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
                // Media authority is confirmed only after a successful live
                // install, so any packet produced after that is live. The first
                // one requests a graceful stop; offline packets before the
                // install must not end the run.
                if self.sessions.authority_sequence().is_some()
                    && self.live_packets.fetch_add(1, Ordering::AcqRel) == 0
                {
                    self.cancel_on_first_packet.store(true, Ordering::Release);
                }
                self.inner.write_packet(packet)
            }

            fn write_trailer(&mut self) -> Result<(), MuxError> {
                self.inner.write_trailer()
            }
        }

        /// D138: the install seam is production-reachable. This drives the real
        /// `run_media` loop with a real `InputDemuxer` offered to a real
        /// `SessionSource`, a recording mux, and the production handoff/guard
        /// path. The media task must confirm the publisher as authority and
        /// produce a live packet; a graceful stop must return it to the drain,
        /// not close it. Wrapping `install_into` in `if false { ... }` leaves
        /// the publisher rejected in the drain, so the reclaim fails.
        #[test]
        fn d138_run_media_adopts_and_retains_a_live_publisher() {
            // A real, never-EOF HEVC publisher over TCP, like an SRT publisher:
            // the drain worker must never reach EOF while `take` races it.
            const LIVE_TS: &[u8] = include_bytes!("../tests/data/live_loop_fixture.ts");
            const OFFLINE_TS: &[u8] = include_bytes!("../tests/data/ingest_fixture.ts");
            let offline_fixture = std::env::temp_dir()
                .join(format!("strimserver-d138-offline-{}.ts", std::process::id()));
            std::fs::write(&offline_fixture, OFFLINE_TS).expect("offline fixture writes");

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("live listener binds");
            let live_port = listener.local_addr().expect("live listener addr").port();
            let live_stop = Arc::new(AtomicBool::new(false));
            let server_stop = live_stop.clone();
            let server = thread::spawn(move || {
                use std::io::Write;
                let (mut stream, _) = listener.accept().expect("media demuxer connects");
                'streaming: while !server_stop.load(Ordering::Acquire) {
                    // One 188-byte TS packet per millisecond keeps reads
                    // returning promptly without ever closing the stream.
                    for packet in LIVE_TS.chunks(188) {
                        if server_stop.load(Ordering::Acquire) {
                            break 'streaming;
                        }
                        if stream.write_all(packet).is_err() {
                            break 'streaming;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            });

            let (video_encoder, _audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let mut resources = software_startup_resources(video_encoder);
            // Keep the offline fallback small so it does not perturb the live
            // handoff timing.
            resources.offline =
                InputDemuxer::open_url(offline_fixture.to_str().expect("utf8 fixture path"))
                    .expect("the offline fixture opens");
            let config = RuntimeConfig {
                ingest_url: IngestUrl::new(
                    "127.0.0.1:1935",
                    "d138",
                    strimserver_v2::media::mux_rtmp::BandwidthTest::Disabled,
                ),
                offline_file: String::new(),
                scaled_height: 36,
                video_encoder: VideoEncoderConfig::default(),
                audio_bitrate: 0,
                mux_config: MuxConfig::default(),
            };

            let sessions: Arc<LiveSessionSource> = Arc::new(SessionSource::new());
            assert!(
                SRT_SESSIONS.set(sessions.clone()).is_ok(),
                "the test installs the session source once"
            );
            let shutdown = ShutdownToken::new();
            let context = TaskCtx::new(MEDIA_TASK_NAME, shutdown.clone());
            let cancel = context.shutdown.shared_flag();
            // Production `open_session` always configures both output streams;
            // the audio-less software source still emits generated silence, so
            // the recording mux must mirror that shape or the first silence
            // packet is rejected as an unconfigured stream.
            let (recording, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let live_packets = Arc::new(AtomicUsize::new(0));
            let mux = AdoptionRecordingMux {
                inner: recording,
                sessions: sessions.clone(),
                live_packets: live_packets.clone(),
                cancel_on_first_packet: cancel.clone(),
            };

            let timer_clock = MediaTimerClock::new();
            let media_clock = timer_clock.clone();
            let media = thread::spawn(move || {
                let config = config;
                let context = context;
                let mut report = RunReport::default();
                run_media_with(
                    &mut resources,
                    &config,
                    &context,
                    move |_res, _cfg, _deadline| Ok(mux),
                    0,
                    &media_clock,
                    &mut report,
                )
            });

            // Offer the publisher only after the media loop is already polling
            // `take`. The TCP stream never ends, so the drain worker always
            // reaches a handoff boundary for the next `take` request.
            thread::sleep(Duration::from_millis(50));
            let demux = InputDemuxer::open_url(&format!("tcp://127.0.0.1:{live_port}"))
                .expect("the real HEVC TCP publisher opens");
            let sequence = sessions.accept();
            sessions
                .offer_sequenced(demux, Arc::new(AtomicBool::new(false)), sequence)
                .expect("the live publisher installs into the drain");

            // The first media packet requests a graceful stop, so the run
            // ends on its own. Wait for it, then prove it owned the publisher
            // while producing that packet.
            let deadline = Instant::now() + Duration::from_secs(15);
            while !media.is_finished() {
                if Instant::now() >= deadline {
                    shutdown.cancel();
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }

            let result = media.join().expect("the media thread exits");
            assert!(
                live_packets.load(Ordering::Acquire) >= 1,
                "the media task must adopt the publisher and produce a live packet (D138)"
            );
            assert!(
                sessions.authority_sequence().is_some(),
                "a successful live install must confirm media authority (D141)"
            );
            assert!(
                result.is_ok(),
                "the graceful stop requested by the first live packet must end the run cleanly: {result:?}"
            );

            assert_eq!(sessions.len(), 1, "the publisher must be retained in the drain");
            // The return worker may be mid-read on the live stream; retry until
            // it reaches a handoff boundary.
            let reclaim_deadline = Instant::now() + Duration::from_secs(10);
            let (retained, retained_sequence) = loop {
                if let Some(retained) = sessions.take_with_sequence(
                    Arc::new(AtomicBool::new(false)),
                    Duration::from_secs(2),
                ) {
                    break retained;
                }
                assert!(
                    Instant::now() < reclaim_deadline,
                    "a retained publisher must be reusable, not rejected (D138)"
                );
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(
                sessions.authority_sequence(),
                Some(retained_sequence),
                "the media task must confirm the publisher it successfully installed (D141)"
            );
            assert_eq!(
                retained_sequence, sequence,
                "the reclaimed publisher must be the one media installed (D138)"
            );
            drop(retained);

            sessions.shutdown(Duration::from_secs(1));
            live_stop.store(true, Ordering::Release);
            server.join().expect("the live publisher exits");
            peer.join().expect("the recording peer exits");
            std::fs::remove_file(&offline_fixture).ok();
        }

        /// Test seam: replies from a real `Encoder`, but emits injected packets
        /// first so the real `drain_encoded` path can be probed with a bogus
        /// encoder packet.
        struct InterposingSource<'a> {
            inner: &'a mut Encoder,
            injected: std::collections::VecDeque<Packet>,
        }

        impl EncodedPacketSource for InterposingSource<'_> {
            fn receive_encoded(&mut self) -> Result<Option<Packet>, AvError> {
                if let Some(packet) = self.injected.pop_front() {
                    return Ok(Some(packet));
                }
                self.inner.receive_packet()
            }

            fn classify_video(&mut self, pts: i64, size: usize, is_key: bool) -> LedgerDecision {
                self.inner.classify_video_packet(pts, size, is_key)
            }

            fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
                Encoder::fill_video_dts(self.inner, pts)
            }

            fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
                self.inner.video_ledger_mut()
            }
        }

        /// D92 canary-shape regression: a bogus encoder packet with PTS 0 (one
        /// empty, one non-empty) must be dropped by the ledger, never written,
        /// and must not stop egress.  Only the non-empty drop requests an IDR.
        #[test]
        fn d92_bogus_encoder_packet_is_dropped_and_egress_continues() {
            const FRAMES: i64 = 60;
            const SOURCE_TICKS_PER_FRAME: i64 = 90_000 / VIDEO_FPS as i64;

            let mut source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let mut encoder = software_reordering_video_encoder(36, 2, 2);
            let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);

            let mut rebaser = OutputRebaser::new();
            let mut force_idr = true;
            let mut empty_outcome = None;
            let mut nonempty_outcome = None;
            let mut written_at_injection = 0usize;

            for index in 0..FRAMES {
                let sink_tb = source.video_filter.sink_time_base();
                let mut frame = Frame::new_video(
                    64,
                    64,
                    AV_PIX_FMT_YUV420P,
                    index * SOURCE_TICKS_PER_FRAME,
                )
                .expect("video frame allocates");
                source
                    .video_filter
                    .push_frame(&mut frame)
                    .expect("filter accepts the frame");
                while let Some(mut filtered) =
                    source.video_filter.pull_frame().expect("filter pull")
                {
                    let input = rescale(filtered.pts(), sink_tb, OUTPUT_90K).unwrap_or(0);
                    let output = rebaser.rebase_video(input);
                    let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE)
                        .unwrap_or(output);
                    filtered.set_pts(pts);
                    apply_forced_idr(&mut filtered, &mut force_idr);
                    encoder
                        .send_frame(Some(&filtered))
                        .expect("video frame accepted");

                    if index == 30 {
                        written_at_injection = mux.timestamps.len();
                        let empty = Packet::new_with_payload(0, 0, 32, false)
                            .expect("empty bogus packet");
                        let mut injected = InterposingSource {
                            inner: &mut encoder,
                            injected: std::collections::VecDeque::from(vec![empty]),
                        };
                        let outcome =
                            drain_encoded(&mut injected, &mut mux, PacketClock::video())
                                .expect("the empty bogus packet is dropped, not fatal");
                        empty_outcome = Some(outcome);
                    } else if index == 40 {
                        let nonempty = Packet::new_with_payload(256, 0, 32, false)
                            .expect("non-empty bogus packet");
                        let mut injected = InterposingSource {
                            inner: &mut encoder,
                            injected: std::collections::VecDeque::from(vec![nonempty]),
                        };
                        let outcome =
                            drain_encoded(&mut injected, &mut mux, PacketClock::video())
                                .expect("the non-empty bogus packet is dropped, not fatal");
                        nonempty_outcome = Some(outcome);
                    } else {
                        let outcome =
                            drain_encoded(&mut encoder, &mut mux, PacketClock::video())
                                .expect("video packet writes");
                        if outcome.request_idr {
                            force_idr = true;
                        }
                    }
                }
            }

            let empty_outcome = empty_outcome.expect("the empty variant was injected");
            let nonempty_outcome = nonempty_outcome.expect("the non-empty variant was injected");
            assert!(
                !empty_outcome.request_idr,
                "an empty packet must not request an IDR"
            );
            assert!(
                nonempty_outcome.request_idr,
                "a dropped non-empty packet must request an IDR"
            );

            let counters = encoder.video_ledger_counters();
            assert_eq!(counters.dropped_empty, 1, "empty bogus packet counted");
            assert!(
                counters.dropped_duplicate >= 1,
                "non-empty PTS 0 is a duplicate after the first real packet"
            );
            assert!(
                !encoder.video_dts_warned(),
                "the DTS generator must never see the bogus PTS"
            );

            let mut previous_dts = None;
            let mut zero_pts = 0usize;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "written video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                if pts == 0 {
                    zero_pts += 1;
                }
                previous_dts = Some(dts);
            }
            assert_eq!(
                zero_pts, 1,
                "the injected PTS-0 packets must not be written"
            );
            assert!(
                mux.timestamps.len() > written_at_injection + 5,
                "egress must continue after the bogus packets"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D94 (a): a non-empty PTS-0 packet injected beyond the ledger
        /// horizon lands in the StaleOrUnknown branch, is dropped, requests an
        /// IDR and never stops egress.  This is the real `drain_encoded` +
        /// real FLV/TCP mux path, unlike the D92 canary-shape test which
        /// injects inside the duplicate window.
        #[test]
        fn d94_stale_pts_zero_beyond_horizon_is_dropped_and_requests_idr() {
            const FRAMES: i64 = 300;
            const INJECT_AT: i64 = 290;

            let mut encoder = software_reordering_video_encoder(36, 0, 0);
            let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);
            let mut stale_outcome = None;
            let mut written_at_injection = 0usize;

            for index in 0..FRAMES {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, index)
                    .expect("video frame allocates");
                encoder
                    .send_frame(Some(&frame))
                    .expect("video frame accepted");

                if index == INJECT_AT {
                    written_at_injection = mux.timestamps.len();
                    // PTS 0 was submitted and accepted at frame 0, but by now
                    // it is >256 accepted frames behind the newest PTS and has
                    // expired from the duplicate set.
                    let bogus = Packet::new_with_payload(256, 0, 32, false)
                        .expect("stale bogus packet");
                    let mut injected = InterposingSource {
                        inner: &mut encoder,
                        injected: std::collections::VecDeque::from(vec![bogus]),
                    };
                    stale_outcome = Some(
                        drain_encoded(&mut injected, &mut mux, PacketClock::video())
                            .expect("a stale packet is dropped, not fatal"),
                    );
                } else {
                    drain_encoded(&mut encoder, &mut mux, PacketClock::video())
                        .expect("video packet writes");
                }
            }

            let stale = stale_outcome.expect("the stale packet was injected");
            assert!(
                stale.request_idr,
                "a stale non-empty drop must request an IDR"
            );
            let counters = encoder.video_ledger_counters();
            assert!(
                counters.dropped_stale >= 1,
                "beyond the horizon the PTS-0 packet is stale: {counters:?}"
            );
            assert_eq!(
                counters.dropped_duplicate, 0,
                "the packet must not land in the duplicate branch: {counters:?}"
            );
            assert_eq!(counters.dropped_empty, 0);
            assert!(
                !encoder.video_dts_warned(),
                "the DTS generator must never see the stale PTS"
            );

            let mut previous_dts = None;
            let mut zero_pts = 0usize;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "written video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                if pts == 0 {
                    zero_pts += 1;
                }
                previous_dts = Some(dts);
            }
            assert_eq!(zero_pts, 1, "only the real first frame has PTS 0");
            assert!(
                mux.timestamps.len() > written_at_injection + 5,
                "egress must continue after the stale drop"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D94 (b): nine stale non-empty packets inside the 600-accepted
        /// window trip the desync restart; eight is the boundary and must not.
        #[test]
        fn d94_nine_stale_nonempty_packets_trip_the_desync_restart() {
            fn inject_stale(count: usize) -> (Result<(), TaskError>, usize, u64) {
                let mut encoder = software_reordering_video_encoder(36, 0, 0);
                let (mut mux, peer, _captured) = tcp_recording_mux(&encoder);
                let mut result = Ok(());
                for index in 0..count {
                    let pts = 1_000_000 + index as i64;
                    let bogus = Packet::new_with_payload(256, pts, pts, false)
                        .expect("stale bogus packet");
                    let mut injected = InterposingSource {
                        inner: &mut encoder,
                        injected: std::collections::VecDeque::from(vec![bogus]),
                    };
                    if let Err(error) =
                        drain_encoded(&mut injected, &mut mux, PacketClock::video())
                    {
                        result = Err(error);
                        break;
                    }
                }
                let written = mux.timestamps.len();
                let dropped = encoder.video_ledger_counters().dropped_stale;
                mux.write_trailer().expect("FLV trailer writes");
                drop(mux);
                peer.join().expect("peer thread exits");
                (result, written, dropped)
            }

            let (eight, written_eight, dropped_eight) =
                inject_stale(DESYNC_DROP_LIMIT);
            assert!(
                eight.is_ok(),
                "eight stale drops are below the desync bound"
            );
            assert_eq!(dropped_eight, 8);
            assert_eq!(written_eight, 0, "no stale packet may reach the muxer");

            let (nine, written_nine, _dropped_nine) =
                inject_stale(DESYNC_DROP_LIMIT + 1);
            let error = nine.expect_err("the ninth stale drop must restart");
            match error {
                TaskError::Restartable(RestartableError::EncodeDied(message)) => assert!(
                    message.contains("encoder timestamp desync"),
                    "unexpected desync message: {message}"
                ),
                other => panic!("expected Restartable(EncodeDied), got {other:?}"),
            }
            assert_eq!(written_nine, 0, "no bogus packet may reach the muxer");
        }

        /// D93 controller-level check: the pacing controller delays offline
        /// frames to real time and leaves live frames untouched.
        ///
        /// This calls `PacingController::pace` directly, so it does **not**
        /// pin the production call site in `process_video`.  The D98 tests
        /// below drive the real `process_media_item` → `process_video` path
        /// with decoded fixture frames and are the ones that kill call-site
        /// mutations.
        #[test]
        fn d93_production_pacing_controller_paces_offline_only() {
            use std::cell::Cell;
            use std::rc::Rc;
            use std::sync::atomic::AtomicBool;
            use std::time::Duration;

            struct FakeClock(Rc<Cell<Duration>>);
            impl MonotonicClock for FakeClock {
                fn now(&self) -> Duration {
                    self.0.get()
                }
            }
            struct FakeSleeper {
                clock: Rc<Cell<Duration>>,
                slept: Rc<Cell<Duration>>,
            }
            impl PacerSleeper for FakeSleeper {
                fn sleep(&mut self, duration: Duration) {
                    self.clock.set(self.clock.get() + duration);
                    self.slept.set(self.slept.get() + duration);
                }
            }
            let clock = Rc::new(Cell::new(Duration::ZERO));
            let slept = Rc::new(Cell::new(Duration::ZERO));
            let cancel = AtomicBool::new(false);
            let mut offline = PacingController::new(
                FakeClock(Rc::clone(&clock)),
                FakeSleeper {
                    clock: Rc::clone(&clock),
                    slept: Rc::clone(&slept),
                },
            );
            const FRAME_90K: i64 = strimserver_v2::media::pacing::OUTPUT_TICKS_PER_SECOND / 60;
            for index in 0..180i64 {
                let _ = offline.pace(VideoSource::Offline, index * FRAME_90K, &cancel);
            }
            assert!(
                offline.total_slept() > Duration::from_secs(2),
                "offline frames must be paced (slept {:?})",
                offline.total_slept()
            );

            let live_clock = Rc::new(Cell::new(Duration::ZERO));
            let live_slept = Rc::new(Cell::new(Duration::ZERO));
            let mut live = PacingController::new(
                FakeClock(Rc::clone(&live_clock)),
                FakeSleeper {
                    clock: Rc::clone(&live_clock),
                    slept: Rc::clone(&live_slept),
                },
            );
            for index in 0..180i64 {
                assert_eq!(
                    live.pace(VideoSource::Live, index * FRAME_90K, &cancel),
                    PaceResult::NotPaced
                );
            }
            assert_eq!(
                live_slept.get(),
                Duration::ZERO,
                "a live publisher must never be delayed"
            );
        }

        /// D98 (offline outcome): real decoded 4K fixture frames driven through
        /// the production dispatch and `process_video`.  Offline pacing must
        /// sleep for approximately the media duration minus the initial lead,
        /// keep the pacer/sleeper counters consistent, and still write packets
        /// with strictly increasing DTS.
        #[test]
        fn d98_offline_process_video_paces_real_fixture_frames() {
            const FRAMES: usize = 180; // 3.0 s at 60 fps

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, sleep_calls, sleeper_slept) = fake_pacing_controller();
            let mut state = PumpState::new();

            pump_fixture_video(
                &mut resources,
                &mut mux,
                FRAMES,
                false,
                &mut pacing,
                &mut state,
            );

            let media = Duration::from_secs(3);
            let expected = media - INITIAL_LEAD;
            let actual = pacing.total_slept();
            let tolerance = Duration::from_millis(80);
            assert!(
                actual >= expected - tolerance && actual <= expected + tolerance,
                "offline processing must pace to media-minus-lead: slept {actual:?}, expected {expected:?}"
            );
            assert!(pacing.sleeps() > 0, "offline frames must sleep");
            assert_eq!(
                sleeper_slept.get(),
                actual,
                "the pacer's total must match the injected sleeper's total"
            );
            assert_eq!(
                sleep_calls.get(),
                pacing.sleeps(),
                "the sleeper call count must match the pacer's sleep count"
            );
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D98 (live outcome): the same real fixture frames tagged as live must
        /// produce zero sleep requests and zero pacer counters.
        #[test]
        fn d98_live_process_video_never_sleeps_for_real_fixture_frames() {
            const FRAMES: usize = 180;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, sleep_calls, sleeper_slept) = fake_pacing_controller();
            let mut state = PumpState::new();

            pump_fixture_video(
                &mut resources,
                &mut mux,
                FRAMES,
                true,
                &mut pacing,
                &mut state,
            );

            assert_eq!(pacing.sleeps(), 0, "live frames must never request a sleep");
            assert_eq!(
                pacing.total_slept(),
                Duration::ZERO,
                "live frames must never accrue pacing time"
            );
            assert_eq!(pacing.behind_count(), 0, "live frames must not be paced");
            assert_eq!(sleep_calls.get(), 0, "the sleeper must never be called");
            assert_eq!(sleeper_slept.get(), Duration::ZERO);
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D98 (live→offline transition): after a live stretch the first
        /// offline frame must re-anchor instead of sleeping away the media
        /// time that elapsed during the live session.  Without the re-anchor
        /// the second offline phase sleeps roughly the whole live duration
        /// more than the new anchor requires.
        #[test]
        fn d98_live_to_offline_transition_reanchors_instead_of_catching_up() {
            const OFFLINE_BEFORE: usize = 90;
            const LIVE: usize = 60;
            const OFFLINE_AFTER: usize = 90;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, _sleep_calls, _sleeper_slept) = fake_pacing_controller();
            let mut state = PumpState::new();

            pump_fixture_video(
                &mut resources,
                &mut mux,
                OFFLINE_BEFORE,
                false,
                &mut pacing,
                &mut state,
            );
            let slept_before_live = pacing.total_slept();
            assert!(slept_before_live > Duration::ZERO);

            pump_fixture_video(
                &mut resources,
                &mut mux,
                LIVE,
                true,
                &mut pacing,
                &mut state,
            );
            assert_eq!(
                pacing.total_slept(),
                slept_before_live,
                "the live stretch must not sleep"
            );

            let before_second_offline = pacing.total_slept();
            pump_fixture_video(
                &mut resources,
                &mut mux,
                OFFLINE_AFTER,
                false,
                &mut pacing,
                &mut state,
            );
            let after_switch = pacing.total_slept() - before_second_offline;
            let media = Duration::from_millis((OFFLINE_AFTER as u64) * 1000 / 60);
            let expected = media - INITIAL_LEAD;
            let tolerance = Duration::from_millis(80);
            assert!(
                after_switch >= expected - tolerance && after_switch <= expected + tolerance,
                "offline after live must track the new anchor: slept {after_switch:?}, expected {expected:?} (a catch-up stall means no re-anchor)"
            );
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// Convert a 90 kHz output-tick span to a duration with the same
        /// integer arithmetic the pacer's `ticks_between` uses.
        fn output_ticks_to_duration(ticks: i64) -> Duration {
            let ticks = ticks.max(0) as u128;
            let nanos = ticks.saturating_mul(1_000_000_000) / OUTPUT_TIME_BASE as u128;
            Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
        }

        /// D104/D105: drive two real offline EOF loops of the shipped fixture
        /// through the production path (`process_media_item` -> `process_video`
        /// for frames, `handle_offline_eof` at each EOF).  The real demuxer is
        /// rewound by the production seek/flush/filter-rebuild transition.
        ///
        /// Pacing must continue across the loop boundary on the rebased output
        /// timeline: total sleep tracks total media minus the one initial lead,
        /// the second loop sleeps for its full media duration, no frame is
        /// classified `Behind`, and the pacer is not re-anchored at the loop.
        ///
        /// This kills A1 (pacing on the pre-rebase `input` PTS, which resets to
        /// zero at each loop and would mark every post-loop frame Behind) and
        /// A3/A5 (re-anchoring or dropping the rebaser discontinuity at the EOF
        /// transition).  To keep the runtime sane the fixture is read for only
        /// `FRAMES_PER_LOOP` video packets per loop, then the production EOF
        /// handler performs the real `seek_to_start`.
        #[test]
        fn d104_offline_eof_loops_keep_pacing_on_rebased_output() {
            const LOOPS: usize = 2;
            const FRAMES_PER_LOOP: usize = 60; // 1.0 s at 60 fps
            const FRAME_TICKS: i64 = OUTPUT_TIME_BASE / VIDEO_FPS as i64;

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);
            let (mut pacing, _clock, _sleep_calls, sleeper_slept) = fake_pacing_controller();
            pacing.reset();
            let mut state = PumpState::new();

            let mut previous_paced_end = 0i64;
            let mut loop_media = Vec::with_capacity(LOOPS);
            let mut loop_slept = Vec::with_capacity(LOOPS);

            for loop_index in 0..LOOPS {
                let slept_before = pacing.total_slept();
                pump_fixture_video(
                    &mut resources,
                    &mut mux,
                    FRAMES_PER_LOOP,
                    false,
                    &mut pacing,
                    &mut state,
                );
                // `next_video_out` is last-emitted + one frame, and advances
                // once per rebased (and therefore paced) frame.
                let paced_end = state.rebaser.next_video_out();
                let media = if loop_index == 0 {
                    output_ticks_to_duration(paced_end - FRAME_TICKS)
                } else {
                    output_ticks_to_duration(paced_end - previous_paced_end)
                };
                loop_media.push(media);
                loop_slept.push(pacing.total_slept() - slept_before);
                previous_paced_end = paced_end;

                let mut sink_tb = resources.source.video_filter.sink_time_base();
                handle_offline_eof(
                    &mut resources,
                    &mut mux,
                    &mut EpochState {
                        rebaser: &mut state.rebaser,
                        audio_packet_clock: &mut state.audio_clock,
                        audio_samples: &mut state.audio_samples,
                        video_sink_tb: &mut sink_tb,
                        force_idr: &mut state.force_idr,
                        video_tracker: &mut state.video_tracker,
                        audio_tracker: &mut state.audio_tracker,
                        generation: &mut state.generation,
                    },
                    &mut pacing,
                    None,
                    0,
                )
                .expect("the production offline EOF transition succeeds");
            }

            let tolerance = Duration::from_millis(5);
            // The first loop sleeps for its media minus the single initial
            // lead; every later loop sleeps for its whole media duration.
            let first_expected = loop_media[0] - INITIAL_LEAD;
            assert!(
                loop_slept[0] >= first_expected - tolerance
                    && loop_slept[0] <= first_expected + tolerance,
                "first loop must pace to media-minus-lead: slept {:?}, expected {:?}",
                loop_slept[0],
                first_expected
            );
            for loop_index in 1..LOOPS {
                assert!(
                    loop_slept[loop_index] >= loop_media[loop_index] - tolerance
                        && loop_slept[loop_index] <= loop_media[loop_index] + tolerance,
                    "loop {loop_index} must sleep for its full media duration after the \
                     first loop: slept {:?}, expected {:?} (a re-anchor at the EOF loop \
                     would re-pay the lead)",
                    loop_slept[loop_index],
                    loop_media[loop_index]
                );
            }

            let total_media: Duration = loop_media.iter().copied().sum();
            let expected_total = total_media - INITIAL_LEAD;
            let actual_total = pacing.total_slept();
            assert!(
                actual_total >= expected_total - tolerance
                    && actual_total <= expected_total + tolerance,
                "two loops must pace to total media minus one lead: slept {actual_total:?}, \
                 expected {expected_total:?}"
            );
            assert_eq!(
                pacing.behind_count(),
                0,
                "a continuous output timeline must never be classified Behind (A1 paces on \
                 the looping input PTS)"
            );
            assert_eq!(
                pacing.anchor_count(),
                1,
                "an offline EOF loop must not re-anchor the pacer (D105); anchors={}",
                pacing.anchor_count()
            );
            assert_eq!(
                sleeper_slept.get(),
                actual_total,
                "the injected sleeper must see exactly the pacer's total"
            );
            assert_strictly_increasing_video_dts(&mux);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D92 run-start (a): buffered output from a previous run must never
        /// reach the new mux session, and the new run's DTS restart monotonically.
        #[test]
        fn d92_run_start_drops_previous_run_packets_and_restarts_dts() {
            const OLD_START: i64 = -2;

            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            // Previous run: submit frames and never drain, leaving encoded
            // output queued in the reused encoder.
            let old_pts: Vec<i64> = (OLD_START..OLD_START + 2).collect();
            for &pts in &old_pts {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, pts)
                    .expect("old video frame allocates");
                resources
                    .video_encoder
                    .send_frame(Some(&frame))
                    .expect("old frame accepted");
            }

            let _rebaser = begin_media_run(&mut resources).expect("the run-start reset succeeds");
            let (mut mux, peer, _captured) = tcp_recording_mux(&resources.video_encoder);

            // Drain whatever survived the reset: every old packet must be
            // dropped, never written.
            drain_encoded(
                &mut resources.video_encoder,
                &mut mux,
                PacketClock::video(),
            )
            .expect("stale packets are dropped, not fatal");
            assert!(
                resources.video_encoder.video_ledger_counters().dropped_stale
                    >= old_pts.len() as u64,
                "the reset ledger must drop every previous-run packet"
            );

            for pts in 0..24i64 {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, pts)
                    .expect("new video frame allocates");
                resources
                    .video_encoder
                    .send_frame(Some(&frame))
                    .expect("the encoder still accepts frames after the reset");
                drain_encoded(
                    &mut resources.video_encoder,
                    &mut mux,
                    PacketClock::video(),
                )
                .expect("new video packet writes");
            }

            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video);
                assert!(
                    !old_pts.contains(&pts),
                    "a previous-run packet (pts {pts}) reached the new mux"
                );
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "new-run video DTS must strictly increase: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }
            assert!(
                !mux.timestamps.is_empty(),
                "the new run must write its own packets"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D92 run-start (b): the production run-start function seeks the
        /// offline clip back to its first packet, so a supervisor restart can
        /// never resume mid-file after the decoder flush.
        #[test]
        fn d92_run_start_seeks_the_offline_clip_to_its_first_packet() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));

            let read_first_video = |demuxer: &mut InputDemuxer| loop {
                match demuxer.next_packet().expect("demux read") {
                    Some(item) if item.kind == PacketKind::Video => break item,
                    Some(_) => continue,
                    None => panic!("the test clip ended before its first video packet"),
                }
            };

            let first = read_first_video(&mut resources.offline);
            let first_pts = first.packet.pts();
            // Advance the demuxer away from the start.
            for _ in 0..3 {
                let _ = resources.offline.next_packet().expect("demux advance");
            }

            let _rebaser = begin_media_run(&mut resources).expect("the run-start reset succeeds");
            let after = read_first_video(&mut resources.offline);
            assert!(
                after.packet.is_key(),
                "run start must seek the offline clip back to its first keyframe"
            );
            assert!(
                after.packet.pts() <= first_pts,
                "run start must rewind, not advance: {} -> {}",
                first_pts,
                after.packet.pts()
            );
        }

        /// D88/D92: two audio source epochs written through one reused mux path
        /// must produce strictly monotonic audio DTS.  In-run boundaries no
        /// longer flush the encoder (D92), so the encoder keeps its own
        /// timeline while the AudioPacketClock remains the mux-side authority.
        #[test]
        fn d88_audio_dts_stay_monotonic_across_encoder_epochs() {
            let (_video_encoder, mut audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let peer = std::thread::spawn(move || {
                let (_stream, _) = listener.accept().expect("accept peer");
                std::thread::sleep(Duration::from_secs(1));
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut inner = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");
            inner
                .add_audio_stream(&audio_encoder)
                .expect("audio stream is configured");
            inner.write_header().expect("FLV header writes");
            let mut mux = RecordingMux {
                inner,
                timestamps: Vec::new(),
                trailer_at: None,
            };

            let mut rebaser = OutputRebaser::new();
            let mut packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            // Two source epochs.  The encoder is intentionally NOT flushed at
            // the boundary (production sends no in-run EOS/flush, D92); only
            // the source-side rebaser and sample clock restart.  The
            // AudioPacketClock must keep the mux timeline monotonic.
            for epoch in 0..2 {
                if epoch > 0 {
                    rebaser = OutputRebaser::new();
                    audio_samples = 0;
                }
                for _ in 0..8 {
                    let samples = 1_024i64;
                    let output = rebaser.rebase_audio(audio_samples, samples);
                    audio_samples = audio_samples.saturating_add(samples);
                    let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                        .unwrap_or(output);
                    let frame =
                        Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, pts)
                            .expect("audio frame allocates");
                    audio_encoder
                        .send_frame(Some(&frame))
                        .expect("libfdk_aac accepts the frame");
                    drain_encoded(
                        &mut audio_encoder,
                        &mut mux,
                        PacketClock::audio(&mut packet_clock, pts, samples),
                    )
                    .expect("audio packet writes");
                }
            }
            // A real run end may flush the tail; the monotonic invariant must
            // still hold.
            audio_encoder
                .send_frame(None)
                .expect("encoder accepts the final flush frame");
            drain_encoded(
                &mut audio_encoder,
                &mut mux,
                PacketClock::audio(&mut packet_clock, audio_samples, 1_024),
            )
            .expect("flushed audio packet writes");
            mux.write_trailer().expect("FLV trailer writes");

            let mut last_dts: Option<i64> = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Audio, "only audio was sent");
                if let Some(previous) = last_dts {
                    assert!(
                        dts > previous,
                        "audio DTS went backward across the epoch reset: {previous} -> {dts}"
                    );
                }
                assert!(pts >= dts, "audio PTS {pts} < DTS {dts}");
                last_dts = Some(dts);
            }
            assert!(
                mux.timestamps.len() >= 16,
                "expected both epochs' audio, saw {} packets",
                mux.timestamps.len()
            );
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// Build the software encoder with real B-frame reordering.  `mpeg4`
        /// is the only linked software video encoder; `set_gop(12, n)` makes
        /// it emit `I,P,B,B,...` decode order deterministically.
        fn software_reordering_video_encoder(
            scaled_height: u32,
            max_b_frames: i32,
            delay: i32,
        ) -> Encoder {
            let (width, height) = canvas_size(scaled_height);
            let mut encoder =
                Encoder::new(selected_video_encoder()).expect("software video encoder");
            encoder
                .set_time_base(VIDEO_ENCODER_TIME_BASE)
                .expect("video time base");
            encoder
                .set_frame_rate(AVRational {
                    num: VIDEO_FPS,
                    den: 1,
                })
                .expect("video frame rate");
            encoder
                .set_pixel_format(AV_PIX_FMT_YUV420P)
                .expect("video pixel format");
            encoder
                .set_dimensions(width, height)
                .expect("video dimensions");
            encoder
                .set_bit_rate(1_000_000, None, None, None)
                .expect("video bit rate");
            encoder.set_gop(12, max_b_frames).expect("video gop");
            encoder.open().expect("software video encoder opens");
            encoder
                .enable_video_dts(delay)
                .expect("video DTS generator enabled");
            encoder
        }

        /// The offline EOF epoch drain passes the in-progress timer deadline to
        /// the filter flush, so buffered frames at/after an exact cut are never
        /// written (finding 7).
        #[test]
        fn offline_eof_epoch_drain_respects_an_exact_timer_cut() {
            const FRAME_TICKS: i64 = OUTPUT_TIME_BASE / VIDEO_FPS as i64;
            const FRAMES: i64 = 6;
            // The fourth frame lands on the deadline.
            const CUT: i64 = FRAME_TICKS * 3;

            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let sink_tb = resources.source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let mut sink_tb = sink_tb;

            for index in 0..FRAMES {
                let mut frame = Frame::new_video(
                    64,
                    64,
                    AV_PIX_FMT_YUV420P,
                    index * FRAME_TICKS,
                )
                .expect("video frame allocates");
                resources
                    .source
                    .video_filter
                    .push_frame(&mut frame)
                    .expect("filter accepts the frame");
            }

            finish_epoch(
                &mut resources,
                &mut mux,
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                },
                Some(CUT),
                0,
            )
            .expect("the EOF epoch drain completes");

            let video_outputs: Vec<i64> = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Video)
                .map(|&(_, _, pts)| {
                    rescale(pts, VIDEO_ENCODER_TIME_BASE, OUTPUT_90K).unwrap_or(pts)
                })
                .collect();
            assert!(
                !video_outputs.is_empty(),
                "the drain must write the pre-boundary frames"
            );
            assert!(
                video_outputs.iter().all(|&pts| pts < CUT),
                "the EOF drain wrote a frame at/after the timer boundary: {video_outputs:?}"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D91: with a reordering software encoder and the real epoch pipeline,
        /// video DTS must stay non-decreasing across the offline-loop boundary.
        /// The old `Encoder::flush` reset reseeded the generator from a
        /// mid-epoch packet PTS and regressed the timeline.
        #[test]
        fn d91_video_dts_stays_monotonic_across_two_reordering_epochs() {
            use std::io::Read;
            use std::sync::Mutex;

            const FRAMES_PER_EPOCH: i64 = 24;
            const MAX_B_FRAMES: i32 = 2;
            const SOURCE_TICKS_PER_FRAME: i64 = 90_000 / VIDEO_FPS as i64;

            let mut source =
                SourcePipeline::software_test(36).expect("software source pipeline builds");
            let (_unused_video, mut audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            // The reordering mpeg4 encoder replaces the test helper's
            // non-reordering one; audio is unused (video-only source).
            let mut video_encoder =
                software_reordering_video_encoder(36, MAX_B_FRAMES, MAX_B_FRAMES);

            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("tcp listener");
            let port = listener.local_addr().expect("local addr").port();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&captured);
            let peer = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept peer");
                let mut buffer = [0u8; 4096];
                loop {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => sink
                            .lock()
                            .expect("capture lock")
                            .extend_from_slice(&buffer[..n]),
                    }
                }
            });
            let url = format!("tcp://127.0.0.1:{port}");
            let mut inner = RtmpMuxer::open_with_flv(
                &url,
                Arc::new(WriteDeadline::new()),
                FlvOptions::default(),
            )
            .expect("FLV output over TCP opens");
            inner.allow_software_test_codecs();
            inner
                .add_video_stream(&video_encoder)
                .expect("video stream is configured");
            inner.write_header().expect("FLV header writes");
            let mut mux = RecordingMux {
                inner,
                timestamps: Vec::new(),
                trailer_at: None,
            };

            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let mut epoch_packet_counts = Vec::new();
            let mut boundary_preserved_timeline = false;

            for _epoch in 0..2 {
                let mut sink_tb = source.video_filter.sink_time_base();
                for index in 0..FRAMES_PER_EPOCH {
                    let mut frame = Frame::new_video(
                        64,
                        64,
                        AV_PIX_FMT_YUV420P,
                        index * SOURCE_TICKS_PER_FRAME,
                    )
                    .expect("video frame allocates");
                    source
                        .video_filter
                        .push_frame(&mut frame)
                        .expect("filter accepts the frame");
                    while let Some(mut filtered) =
                        source.video_filter.pull_frame().expect("filter pull")
                    {
                        let input = rescale(filtered.pts(), sink_tb, OUTPUT_90K).unwrap_or(0);
                        let output = rebaser.rebase_video(input);
                        let pts = rescale(output, OUTPUT_90K, VIDEO_ENCODER_TIME_BASE)
                            .unwrap_or(output);
                        filtered.set_pts(pts);
                        apply_forced_idr(&mut filtered, &mut force_idr);
                        video_encoder
                            .send_frame(Some(&filtered))
                            .expect("video frame accepted");
                        drain_encoded(&mut video_encoder, &mut mux, PacketClock::video())
                            .expect("video packet writes");
                    }
                }

                // The exact production in-run boundary: finish the filter,
                // pull its tail through the encoder, drain the encoder, then
                // rebuild the source graph.  No EOS and no encoder flush are
                // sent (D92), so the encoder must still accept the next epoch's
                // frames and the generator timeline must survive.
                let recorded_before = video_encoder.video_dts_last_input_pts();
                finish_epoch_pipeline(
                    &mut DrainTargets {
                        video_filter: &mut source.video_filter,
                        audio_filter: source.audio_filter.as_mut(),
                        video_encoder: &mut video_encoder,
                        audio_encoder: &mut audio_encoder,
                        mux: &mut mux,
                        telemetry: &strimserver_v2::telemetry::TelemetryHandle::disabled(),
                        pending_encode: None,
                        pending_audio_encode: None,
                        trace_source: SOURCE_OFFLINE,
                    },
                    &mut EpochState {
                        rebaser: &mut rebaser,
                        audio_packet_clock: &mut audio_packet_clock,
                        audio_samples: &mut audio_samples,
                        video_sink_tb: &mut sink_tb,
                        force_idr: &mut force_idr,
                        video_tracker: &mut video_tracker,
                        audio_tracker: &mut audio_tracker,
                        generation: &mut generation,
                    },
                    None,
                    0,
                )
                .expect("the production epoch drain completes");
                // A reset would drop the recorded timeline (None) or rewind it;
                // the drain may legitimately record further tail frames.
                boundary_preserved_timeline = video_encoder
                    .video_dts_last_input_pts()
                    .is_some_and(|last| recorded_before.is_some_and(|before| last >= before));
                source
                    .rebuild_filters(None)
                    .expect("fresh video graph rebuilds after the boundary");
                rebaser.on_discontinuity();
                epoch_packet_counts.push(mux.timestamps.len());
            }

            assert!(
                epoch_packet_counts[0] > 0,
                "the first epoch must emit video packets"
            );
            assert!(
                epoch_packet_counts[1] > epoch_packet_counts[0],
                "the second epoch must add video packets: {epoch_packet_counts:?}"
            );
            assert!(
                !video_encoder.video_dts_warned(),
                "the session-global generator must not warn across the boundary"
            );

            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Video, "only video was sent");
                assert!(dts <= pts, "video PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "video DTS must strictly increase across the epoch boundary: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }
            assert!(
                boundary_preserved_timeline,
                "the in-run boundary must not reset the session-global DTS generator"
            );
            assert!(
                !captured.lock().expect("capture lock").is_empty(),
                "the real FLV/TCP peer must receive bytes"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D91 supervisor-restart regression: `run_media` reuses the encoder
        /// (and its generator) but creates a fresh `OutputRebaser` whose clock
        /// starts at zero.  The production restart point must drop the old
        /// timeline; an in-run `flush`/`reset_epoch` must not.
        #[test]
        fn d91_supervisor_restart_clock_reset_restores_monotonic_video_dts() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 2, 2));

            // Session 1 leaves a high reorder window near PTS 1000.
            for pts in [1000, 1001, 1002] {
                resources
                    .video_encoder
                    .fill_video_dts(pts)
                    .expect("the first session generates DTS");
            }

            // Flushing libav buffers alone does NOT reset the session-global
            // generator.  A new clock that restarts near zero then regresses:
            // prove the defect shape before the production restart reset.
            resources.video_encoder.flush();
            let stale: Vec<i64> = [0, 3, 1, 2]
                .into_iter()
                .map(|pts| {
                    resources
                        .video_encoder
                        .fill_video_dts(pts)
                        .expect("the retained generator still fills")
                })
                .collect();
            assert!(
                stale.windows(2).any(|pair| pair[1] < pair[0]),
                "a retained window fed a restarted clock must be non-monotonic: {stale:?}"
            );
            assert!(
                resources.video_encoder.video_dts_warned(),
                "the stale retained window must raise the non-increasing-DTS warning"
            );

            // The production restart point: seek, discard pending packets, and
            // reset the generator, ledger and clock together.  The same PTS
            // sequence must now be monotonic and warning-free.
            let _rebaser = begin_media_run(&mut resources).expect("the run-start reset succeeds");
            let fresh: Vec<i64> = [0, 3, 1, 2, 6, 4, 5]
                .into_iter()
                .map(|pts| {
                    resources
                        .video_encoder
                        .fill_video_dts(pts)
                        .expect("the reset generator fills")
                })
                .collect();
            assert!(
                fresh.windows(2).all(|pair| pair[1] >= pair[0]),
                "reset_video_dts at the clock restart must restore monotonic DTS: {fresh:?}"
            );
            assert!(
                !resources.video_encoder.video_dts_warned(),
                "a reset new session must not inherit the stale warning"
            );
        }

        /// Feeds `count` audio frames through the real encoder and drain,
        /// returning the rebased clock state for a following tail drain.
        fn encode_audio_frames(
            encoder: &mut Encoder,
            mux: &mut RecordingMux,
            rebaser: &mut OutputRebaser,
            packet_clock: &mut AudioPacketClock,
            audio_samples: &mut i64,
            count: usize,
        ) {
            for _ in 0..count {
                let samples = 1_024i64;
                let output = rebaser.rebase_audio(*audio_samples, samples);
                *audio_samples = audio_samples.saturating_add(samples);
                let pts = rescale(output, OUTPUT_90K, AUDIO_ENCODER_TIME_BASE)
                    .unwrap_or(output);
                let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, pts)
                    .expect("audio frame allocates");
                encoder
                    .send_frame(Some(&frame))
                    .expect("libfdk_aac accepts the frame");
                drain_encoded(
                    encoder,
                    mux,
                    PacketClock::audio(packet_clock, pts, samples),
                )
                .expect("audio packet writes");
            }
        }

        /// D95 (a): a graceful stop drains and writes the libfdk_aac tail
        /// before the trailer, keeps audio DTS monotonic, and leaves the
        /// encoder reusable through the production run-start reset.
        #[test]
        fn d95_graceful_stop_drains_aac_tail_before_trailer_and_reuses_encoder() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;

            encode_audio_frames(
                &mut resources.audio_encoder,
                &mut mux,
                &mut rebaser,
                &mut audio_packet_clock,
                &mut audio_samples,
                8,
            );
            let before_tail = mux.timestamps.len();
            let mut video_sink_tb = resources.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            finish_graceful_tail_if_ok(
                &Ok(()),
                &mut DrainTargets {
                    video_filter: &mut resources.source.video_filter,
                    audio_filter: resources.source.audio_filter.as_mut(),
                    video_encoder: &mut resources.video_encoder,
                    audio_encoder: &mut resources.audio_encoder,
                    mux: &mut mux,
                    telemetry: &resources.telemetry,
                    pending_encode: Some(&mut resources.pending_encode),
                    pending_audio_encode: Some(&mut resources.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut video_sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                },
                None,
                0,
            )
            .expect("a graceful stop drains the tail");
            let after_tail = mux.timestamps.len();
            assert!(
                after_tail > before_tail,
                "libfdk_aac's delayed tail must be drained"
            );
            assert!(
                mux.trailer_at.is_none(),
                "the tail must be written before the trailer"
            );

            let mut previous_dts = None;
            for &(stream, dts, pts) in &mux.timestamps {
                assert_eq!(stream, StreamKind::Audio, "only audio was sent");
                assert!(dts <= pts, "audio PTS {pts} < DTS {dts}");
                if let Some(previous) = previous_dts {
                    assert!(
                        dts > previous,
                        "audio DTS must strictly increase across the tail: {previous} -> {dts}"
                    );
                }
                previous_dts = Some(dts);
            }

            // A production run-start reset must tolerate the EOS/draining
            // encoder and leave it usable.
            let _rebaser =
                begin_media_run(&mut resources).expect("run start tolerates a drained encoder");
            let tail_pts = audio_packet_clock.next_out();
            let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, tail_pts)
                .expect("new audio frame allocates");
            resources
                .audio_encoder
                .send_frame(Some(&frame))
                .expect("the encoder is reusable after the tail drain");
            drain_encoded(
                &mut resources.audio_encoder,
                &mut mux,
                PacketClock::audio(
                    &mut audio_packet_clock,
                    tail_pts,
                    AUDIO_TAIL_FRAME_SAMPLES,
                ),
            )
            .expect("new audio still encodes");
            assert!(
                mux.timestamps.len() > after_tail,
                "the reused encoder must write new packets"
            );

            mux.write_trailer().expect("FLV trailer writes");
            assert_eq!(
                mux.trailer_at,
                Some(mux.timestamps.len()),
                "every tail/new packet precedes the trailer"
            );
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D95 (b): mpeg4 does not advertise the flush capability, so a
        /// graceful stop must not send it EOS; it stays usable for the next run.
        #[test]
        fn d95_non_flush_encoder_is_not_eos_and_remains_usable() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            assert!(
                !resources.video_encoder.advertises_encoder_flush(),
                "mpeg4 must not advertise AV_CODEC_CAP_ENCODER_FLUSH"
            );
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_sink_tb = resources.source.video_filter.sink_time_base();
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;

            for index in 0..4i64 {
                let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, index)
                    .expect("video frame allocates");
                resources
                    .video_encoder
                    .send_frame(Some(&frame))
                    .expect("mpeg4 accepts frames");
                drain_encoded(
                    &mut resources.video_encoder,
                    &mut mux,
                    PacketClock::video(),
                )
                .expect("video packet writes");
            }
            let before = mux.timestamps.len();

            finish_graceful_tail_if_ok(
                &Ok(()),
                &mut DrainTargets {
                    video_filter: &mut resources.source.video_filter,
                    audio_filter: resources.source.audio_filter.as_mut(),
                    video_encoder: &mut resources.video_encoder,
                    audio_encoder: &mut resources.audio_encoder,
                    mux: &mut mux,
                    telemetry: &resources.telemetry,
                    pending_encode: Some(&mut resources.pending_encode),
                    pending_audio_encode: Some(&mut resources.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut video_sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                },
                None,
                0,
            )
            .expect("the graceful stop skips the non-flush video tail");
            let video_after_tail = mux
                .timestamps
                .iter()
                .skip(before)
                .filter(|(stream, _, _)| *stream == StreamKind::Video)
                .count();
            assert_eq!(
                video_after_tail, 0,
                "a non-flush encoder must not receive EOS and emit a video tail"
            );

            // The next production run must still accept frames on the reused
            // mpeg4 encoder.
            let _rebaser =
                begin_media_run(&mut resources).expect("run start tolerates the reused encoder");
            let frame = Frame::new_video(64, 64, AV_PIX_FMT_YUV420P, 1_000)
                .expect("new video frame allocates");
            resources
                .video_encoder
                .send_frame(Some(&frame))
                .expect("mpeg4 is still usable after the graceful stop");
            drain_encoded(
                &mut resources.video_encoder,
                &mut mux,
                PacketClock::video(),
            )
            .expect("mpeg4 still encodes after the graceful stop");
            assert!(
                mux.timestamps.iter().skip(before).any(|(stream, _, _)| *stream == StreamKind::Video),
                "the next run must write video again"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D95 (c): a restartable failure leaves the mux broken and must not
        /// attempt the graceful tail drain or EOS the encoders.
        #[test]
        fn d95_restartable_error_does_not_attempt_the_tail_drain() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            encode_audio_frames(
                &mut resources.audio_encoder,
                &mut mux,
                &mut rebaser,
                &mut audio_packet_clock,
                &mut audio_samples,
                4,
            );
            let before = mux.timestamps.len();
            let mut video_sink_tb = resources.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 1u64;
            let error: Result<(), TaskError> =
                Err(restartable(RestartableError::EncodeDied("boom".to_owned())));

            finish_graceful_tail_if_ok(
                &error,
                &mut DrainTargets {
                    video_filter: &mut resources.source.video_filter,
                    audio_filter: resources.source.audio_filter.as_mut(),
                    video_encoder: &mut resources.video_encoder,
                    audio_encoder: &mut resources.audio_encoder,
                    mux: &mut mux,
                    telemetry: &resources.telemetry,
                    pending_encode: Some(&mut resources.pending_encode),
                    pending_audio_encode: Some(&mut resources.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut audio_packet_clock,
                    audio_samples: &mut audio_samples,
                    video_sink_tb: &mut video_sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                },
                None,
                0,
            )
            .expect("the restartable path skips the tail drain");
            assert_eq!(
                mux.timestamps.len(),
                before,
                "a restartable error must not write a tail"
            );

            // No EOS was sent: the encoder is still usable for the next run.
            let _rebaser =
                begin_media_run(&mut resources).expect("run start tolerates an un-drained encoder");
            let tail_pts = audio_packet_clock.next_out();
            let frame = Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 1_024, 2, tail_pts)
                .expect("new audio frame allocates");
            resources
                .audio_encoder
                .send_frame(Some(&frame))
                .expect("the encoder was never EOF'd");
            drain_encoded(
                &mut resources.audio_encoder,
                &mut mux,
                PacketClock::audio(
                    &mut audio_packet_clock,
                    tail_pts,
                    AUDIO_TAIL_FRAME_SAMPLES,
                ),
            )
            .expect("audio still encodes after the restartable path");

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D127: a recoverable AAC decode/filter error is tolerated by media
        /// time; only a sustained error window returns `DecodeDied`. The
        /// outcome test feeds a corrupt AAC packet mid-stream and asserts the
        /// real decoder pipeline keeps producing audio.
        #[test]
        fn d127_corrupt_aac_packet_mid_stream_keeps_audio_output() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut tracker = DecodeErrorTracker::new();
            let mut packet_spans = Vec::new();

            let mut audio_items = Vec::new();
            while audio_items.len() < 8 {
                match resources.offline.next_packet().expect("offline demux reads") {
                    Some(item) if item.kind == PacketKind::Audio => audio_items.push(item),
                    Some(_) => continue,
                    None => break,
                }
            }
            assert!(
                audio_items.len() >= 5,
                "the offline fixture must expose enough AAC packets"
            );

            for item in &audio_items[..3] {
                process_audio(
                    &mut resources,
                    &item.packet,
                    item.timing,
                    SOURCE_OFFLINE,
                    1,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    None,
                    0,
                    &mut packet_spans,
                )
                .expect("healthy AAC decodes");
            }
            let before = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();

            // Inject a corrupt packet with the same timeline position.
            let packet = &audio_items[3].packet;
            let corrupt = Packet::new_with_payload(64, packet.pts(), packet.dts(), false)
                .expect("corrupt AAC packet allocates");
            process_audio(
                &mut resources,
                &corrupt,
                audio_items[3].timing,
                SOURCE_OFFLINE,
                1,
                &mut mux,
                &mut rebaser,
                &mut audio_packet_clock,
                &mut audio_samples,
                &mut tracker,
                None,
                0,
                &mut packet_spans,
            )
            .expect("a recoverable AAC fault must not abort egress");
            assert!(
                tracker.errors() >= 1,
                "the corrupt AAC packet must be counted as a recoverable decode error"
            );

            for item in &audio_items[3..] {
                process_audio(
                    &mut resources,
                    &item.packet,
                    item.timing,
                    SOURCE_OFFLINE,
                    1,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    None,
                    0,
                    &mut packet_spans,
                )
                .expect("audio continues after a corrupt packet");
            }
            let after = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();
            assert!(
                after > before,
                "audio output must continue after a corrupt AAC packet: {before} -> {after}"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// The audio production seam cuts at the exact timer boundary: once a
        /// boundary is supplied, no audio frame at/after it may reach the mux.
        #[test]
        fn process_audio_drops_frames_at_or_after_the_boundary() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut audio_packet_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut tracker = DecodeErrorTracker::new();
            let mut packet_spans = Vec::new();

            let mut audio_items = Vec::new();
            while audio_items.len() < 16 {
                match resources.offline.next_packet().expect("offline demux reads") {
                    Some(item) if item.kind == PacketKind::Audio => audio_items.push(item),
                    Some(_) => continue,
                    None => break,
                }
            }
            assert!(
                audio_items.len() >= 4,
                "the offline fixture must expose enough AAC packets"
            );

            let audio_written = |mux: &RecordingMux| {
                mux.timestamps
                    .iter()
                    .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                    .count()
            };

            // Write at least one frame so the cut has a real output position.
            let mut fed = 0usize;
            while fed < audio_items.len() {
                process_audio(
                    &mut resources,
                    &audio_items[fed].packet,
                    audio_items[fed].timing,
                    SOURCE_OFFLINE,
                    1,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    None,
                    0,
                    &mut packet_spans,
                )
                .expect("healthy AAC decodes");
                fed += 1;
                if audio_written(&mux) > 0 && fed < audio_items.len() {
                    break;
                }
            }
            let before = audio_written(&mux);
            assert!(before > 0, "audio must be written before the boundary");

            let boundary = rebaser.next_audio_out();
            for item in &audio_items[fed..] {
                process_audio(
                    &mut resources,
                    &item.packet,
                    item.timing,
                    SOURCE_OFFLINE,
                    1,
                    &mut mux,
                    &mut rebaser,
                    &mut audio_packet_clock,
                    &mut audio_samples,
                    &mut tracker,
                    Some(boundary),
                    0,
                    &mut packet_spans,
                )
                .expect("a boundary cut is not an error");
            }
            assert_eq!(
                audio_written(&mux),
                before,
                "audio at/after the exact boundary must not be written"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D131: video and audio decode faults must be counted in separate
        /// media-time windows. Interleaving them through the production
        /// `process_media_item` dispatch so each stream's own gap exceeds the
        /// window must not produce a restart: only the shared window would see
        /// two errors spanning >2 s.
        #[test]
        fn d131_interleaved_video_and_audio_faults_do_not_share_a_restart_window() {
            fn corrupt_packet(kind: PacketKind, pts_90k: i64) -> DemuxedPacket {
                let mut packet = Packet::new_with_payload(
                    64,
                    pts_90k,
                    pts_90k,
                    kind == PacketKind::Video,
                )
                .expect("corrupt packet allocates");
                packet.set_time_base(AVRational { num: 1, den: 90_000 });
                DemuxedPacket::new(kind, packet)
            }

            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let (mut pacing, _clock, _calls, _slept) = fake_pacing_controller();
            pacing.reset();
            let mut rebaser = OutputRebaser::new();
            let mut audio_clock = AudioPacketClock::new();
            let mut audio_samples = 0i64;
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let cancelled = AtomicBool::new(false);
            let mut last_video_output = 0i64;
            let mut silence = SilenceGenerator::new();
            let mut timer =
                MediaTimerRun::new(MediaTimerClock::new(), 0, TIMER_TICKS_PER_SECOND);

            let mut dispatch = |item: &DemuxedPacket,
                                video_tracker: &mut DecodeErrorTracker,
                                audio_tracker: &mut DecodeErrorTracker,
                                resources: &mut StartupResources,
                                mux: &mut RecordingMux| {
                let sink_tb = resources.source.video_filter.sink_time_base();
                let mut run = MediaRun {
                    resources,
                    mux,
                    video_tracker,
                    audio_tracker,
                    generation: 1,
                    rebaser: &mut rebaser,
                    video_sink_tb: sink_tb,
                    force_idr: &mut force_idr,
                    audio_packet_clock: &mut audio_clock,
                    audio_samples: &mut audio_samples,
                    last_video_output: &mut last_video_output,
                    silence: &mut silence,
                    pacing: &mut pacing,
                    cancelled: &cancelled,
                    timer: &mut timer,
                    packet_spans: Vec::new(),
                };
                run.process_item(item, false)
            };

            // video fault at t=0
            dispatch(
                &corrupt_packet(PacketKind::Video, 0),
                &mut video_tracker,
                &mut audio_tracker,
                &mut resources,
                &mut mux,
            )
            .expect("a single video fault continues");
            assert!(
                video_tracker.errors() >= 1,
                "the corrupt video packet must be counted"
            );

            // audio fault at t=1.5 s keeps a *shared* window alive but is a
            // fresh window for the audio tracker.
            dispatch(
                &corrupt_packet(PacketKind::Audio, 135_000),
                &mut video_tracker,
                &mut audio_tracker,
                &mut resources,
                &mut mux,
            )
            .expect("a single audio fault continues");

            // video fault at t=2.6 s: >2 s after the previous video fault, so
            // the video tracker starts fresh. A shared tracker would instead
            // see count=3 across a 2.6 s window and return DecodeDied.
            dispatch(
                &corrupt_packet(PacketKind::Video, 234_000),
                &mut video_tracker,
                &mut audio_tracker,
                &mut resources,
                &mut mux,
            )
            .expect("isolated cross-stream faults must not trigger DecodeDied");
            assert_eq!(
                video_tracker.errors(),
                1,
                "the isolated video fault must start a fresh window"
            );
            assert_eq!(
                audio_tracker.errors(),
                1,
                "the audio window must be untouched by video faults"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        /// D127: the tracker tolerates the first fault and only restarts after
        /// errors sustained across the ~2 s media-time window.
        #[test]
        fn d127_tracker_restarts_only_after_the_sustained_window() {
            let mut tracker = DecodeErrorTracker::new();
            tolerate_audio_decode_error(&mut tracker, 0, "test", "one")
                .expect("a single recoverable audio fault continues");
            assert_eq!(tracker.errors(), 1);
            tolerate_audio_decode_error(&mut tracker, 1_500_000, "test", "two")
                .expect("a second fault inside the window continues");
            let sustained = tolerate_audio_decode_error(&mut tracker, 3_000_000, "test", "three");
            assert!(
                sustained.is_err(),
                "errors sustained past the window must return DecodeDied"
            );
        }

        /// D129: a restart after a live run must rebuild the offline source
        /// pipeline before reading the clip, so the restarted run emits frames
        /// instead of feeding offline packets to the stale live pipeline.
        #[test]
        fn d129_restart_after_live_death_restores_offline_source_and_emits_frames() {
            let mut resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let offline_info = resources
                .offline
                .video_stream_info()
                .expect("the offline clip has video");

            // Simulate the pipeline left over from a live run: the 64x64 fake
            // vehicle has neither the offline geometry nor an audio decoder.
            resources.source =
                SourcePipeline::software_test(36).expect("stale live-shaped pipeline builds");
            assert!(resources.source.audio_decoder.is_none());

            let _rebaser = begin_media_run(&mut resources)
                .expect("restart restores the offline source pipeline");
            assert!(
                resources.source.audio_decoder.is_some(),
                "the offline pipeline must restore the AAC decoder"
            );
            assert_eq!(
                resources.source.video_params.width, offline_info.width,
                "the restored pipeline must match the offline clip geometry"
            );

            // Decode and filter the clip until at least one frame comes out:
            // this is the exact source path a restarted run takes. `fflags
            // nobuffer` can present the pre-seek packet at offset 0, so read
            // across a small window rather than assuming the first packet.
            let mut emitted = false;
            let mut read = 0usize;
            while !emitted && read < 30 {
                let item = match resources.offline.next_packet().expect("offline demux reads") {
                    Some(item) => item,
                    None => break,
                };
                read += 1;
                if item.kind != PacketKind::Video {
                    continue;
                }
                resources
                    .source
                    .video_decoder
                    .send_packet(&item.packet)
                    .expect("the restored offline decoder accepts the clip");
                loop {
                    match resources.source.video_decoder.receive_frame() {
                        Ok(Some(mut frame)) => {
                            resources
                                .source
                                .video_filter
                                .push_frame(&mut frame)
                                .expect("the restored filter accepts the decoded frame");
                            loop {
                                match resources.source.video_filter.pull_frame() {
                                    Ok(Some(_)) => {
                                        emitted = true;
                                        break;
                                    }
                                    Ok(None) => break,
                                    Err(error) => panic!(
                                        "restored filter pull failed: {}",
                                        error.description()
                                    ),
                                }
                            }
                            if emitted {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(error) => panic!(
                            "restored offline decoder failed: {}",
                            error.description()
                        ),
                    }
                }
            }
            assert!(
                emitted,
                "a restarted run must emit frames from the restored offline source"
            );
        }

        /// D-02: a media-task panic must restore the supervisor-owned startup
        /// resources so the restart budget can actually start the next run.
        #[test]
        fn d02_panic_restores_startup_resources_then_restart_can_take_them() {
            let (video_encoder, _audio_encoder) =
                software_test_encoders(36).expect("software encoders build");
            let resources = Arc::new(Mutex::new(Some(software_startup_resources(
                video_encoder,
            ))));

            let result = run_with_startup_resources(&resources, |_owned| -> Result<(), TaskError> {
                panic!("synthetic media-task panic");
            });
            let error = result.expect_err("the panic must become a task error");
            assert!(
                matches!(
                    &error,
                    TaskError::Restartable(RestartableError::Join(message))
                        if message.contains("media task panicked")
                ),
                "panic must stay restartable, got {error:?}"
            );
            let available = resources
                .lock()
                .expect("resources lock")
                .is_some();
            assert!(
                available,
                "panic dropped StartupResources; the next start would fatal"
            );
            let taken = resources.lock().expect("resources lock").take();
            assert!(
                taken.is_some(),
                "a restart must be able to take the restored resources"
            );
        }

        /// D125: a newly handed-off live epoch drops packets until the first
        /// video keyframe, then accepts the stream.
        #[test]
        fn d125_live_epoch_starts_on_the_first_video_keyframe() {
            let non_key = Packet::new_with_payload(1, 0, 0, false).expect("packet");
            let audio = Packet::new_with_payload(1, 0, 0, false).expect("packet");
            let key = Packet::new_with_payload(1, 0, 0, true).expect("packet");
            let later = Packet::new_with_payload(1, 0, 0, false).expect("packet");

            let mut await_keyframe = true;
            assert!(drop_before_live_keyframe(
                &DemuxedPacket::new(PacketKind::Video, non_key),
                &mut await_keyframe,
            ));
            assert!(drop_before_live_keyframe(
                &DemuxedPacket::new(PacketKind::Audio, audio),
                &mut await_keyframe,
            ));
            assert!(await_keyframe);
            assert!(!drop_before_live_keyframe(
                &DemuxedPacket::new(PacketKind::Video, key),
                &mut await_keyframe,
            ));
            assert!(!await_keyframe);
            assert!(!drop_before_live_keyframe(
                &DemuxedPacket::new(PacketKind::Video, later),
                &mut await_keyframe,
            ));
        }

        /// D128: the configured tolerant decoder policy is actually applied to
        /// the libav decoder context at open time.
        #[test]
        fn d128_decoder_config_flags_reach_the_decoder_context() {
            use strimserver_v2::ffi::av::{
                AV_CODEC_FLAG_LOW_DELAY, AV_CODEC_FLAG_OUTPUT_CORRUPT, AV_CODEC_FLAG2_SHOW_ALL,
                AV_EF_IGNORE_ERR,
            };

            let config = DecoderConfig::production();
            let mut decoder = Decoder::new("aac").expect("the AAC decoder descriptor resolves");
            decoder
                .apply_config(&config)
                .expect("the decoder policy applies before open");

            assert_eq!(
                decoder.flags() & (AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT),
                AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT,
                "LOW_DELAY and OUTPUT_CORRUPT must reach AVCodecContext.flags"
            );
            assert_eq!(
                decoder.flags2() & AV_CODEC_FLAG2_SHOW_ALL,
                AV_CODEC_FLAG2_SHOW_ALL,
                "SHOW_ALL must reach AVCodecContext.flags2"
            );
            assert_eq!(
                decoder.err_recognition() & AV_EF_IGNORE_ERR,
                AV_EF_IGNORE_ERR,
                "AV_EF_IGNORE_ERR must reach AVCodecContext.err_recognition"
            );

            // The production source pipeline must actually consume the
            // config at decoder open, not just expose the wrapper method.
            let resources =
                real_stream_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let video_flags = resources.source.video_decoder.flags();
            assert_eq!(
                video_flags & (AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT),
                AV_CODEC_FLAG_LOW_DELAY | AV_CODEC_FLAG_OUTPUT_CORRUPT,
                "the pipeline's video decoder must be opened with the tolerant flags"
            );
            assert_eq!(
                resources.source.video_decoder.flags2() & AV_CODEC_FLAG2_SHOW_ALL,
                AV_CODEC_FLAG2_SHOW_ALL,
                "the pipeline's video decoder must be opened with SHOW_ALL"
            );
            let audio_decoder = resources
                .source
                .audio_decoder
                .as_ref()
                .expect("the offline fixture has AAC");
            assert_eq!(
                audio_decoder.err_recognition() & AV_EF_IGNORE_ERR,
                AV_EF_IGNORE_ERR,
                "the pipeline's AAC decoder must be opened with ignore-errors"
            );
        }

        /// D128: the generic input open applies the same
        /// `+nobuffer+discardcorrupt+genpts` `fflags` as `core/transcode.sh`.
        #[test]
        fn d128_generic_open_applies_transcode_fflags() {
            use strimserver_v2::ffi::av::{
                AVFMT_FLAG_DISCARD_CORRUPT, AVFMT_FLAG_GENPTS, AVFMT_FLAG_NOBUFFER,
            };

            let path = offline_clip_path();
            let demux = InputDemuxer::open_url(path.to_str().expect("utf8 fixture path"))
                .expect("the offline fixture opens");
            let flags = demux.input_flags();
            assert_ne!(flags & AVFMT_FLAG_NOBUFFER, 0, "nobuffer missing: {flags:#x}");
            assert_ne!(
                flags & AVFMT_FLAG_DISCARD_CORRUPT,
                0,
                "discardcorrupt missing: {flags:#x}"
            );
            assert_ne!(flags & AVFMT_FLAG_GENPTS, 0, "genpts missing: {flags:#x}");
        }

        #[test]
        fn epoch_audio_filter_drain_traces_every_written_packet_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);

            // `asetnsamples=n=1024` buffers this 512-sample frame until the
            // graph EOF, so the production epoch drain is what emits it.
            let mut audio_filter = FilterGraph::audio(
                audio_filter_chain(),
                "time_base=1/48000:sample_rate=48000:sample_fmt=s16:channel_layout=stereo",
            )
            .expect("test audio graph builds");
            let mut buffered =
                Frame::new_audio(48_000, AV_SAMPLE_FMT_S16, 512, 2, 0).expect("audio frame");
            buffered.fill_silence();
            audio_filter
                .push_frame(&mut buffered)
                .expect("the audio graph accepts the buffered frame");
            resources.source.audio_filter = Some(audio_filter);

            let mut rebaser = OutputRebaser::new();
            let mut clock = AudioPacketClock::new();
            let mut samples = 0i64;
            let mut sink_tb = resources.source.video_filter.sink_time_base();
            let mut force_idr = true;
            let mut video_tracker = DecodeErrorTracker::new();
            let mut audio_tracker = DecodeErrorTracker::new();
            let mut generation = 7u64;
            finish_epoch_pipeline(
                &mut DrainTargets {
                    video_filter: &mut resources.source.video_filter,
                    audio_filter: resources.source.audio_filter.as_mut(),
                    video_encoder: &mut resources.video_encoder,
                    audio_encoder: &mut resources.audio_encoder,
                    mux: &mut mux,
                    telemetry: &resources.telemetry,
                    pending_encode: Some(&mut resources.pending_encode),
                    pending_audio_encode: Some(&mut resources.pending_audio_encode),
                    trace_source: SOURCE_OFFLINE,
                },
                &mut EpochState {
                    rebaser: &mut rebaser,
                    audio_packet_clock: &mut clock,
                    audio_samples: &mut samples,
                    video_sink_tb: &mut sink_tb,
                    force_idr: &mut force_idr,
                    video_tracker: &mut video_tracker,
                    audio_tracker: &mut audio_tracker,
                    generation: &mut generation,
                },
                None,
                0,
            )
            .expect("the epoch audio filter drain succeeds");

            let written = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();
            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(written, 1, "the padded filter tail writes one AAC packet");
            assert_eq!(
                emitted.len(),
                written,
                "each written epoch packet must produce exactly one trace"
            );
            assert!(
                resources.pending_audio_encode.is_empty(),
                "the matching packet consumes the pending audio trace"
            );
            for trace in &emitted {
                assert_eq!(trace.media, MEDIA_AUDIO);
                assert_eq!(trace.generation, 7);
                assert!(trace.stages[STAGE_ENCODE].present > 0);
                assert!(trace.stages[STAGE_MUX].present > 0);
                assert!(trace.stages[STAGE_RTMP].present > 0);
                assert!(trace.stages[STAGE_MUX].bytes > 0);
            }

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn synthetic_silence_packets_are_traced_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut rebaser = OutputRebaser::new();
            let mut clock = AudioPacketClock::new();
            let mut samples = 0i64;
            let mut silence = SilenceGenerator::new();
            let mut spans = Vec::new();

            // 3840 output ticks => 2048 samples => two AAC frames.
            emit_silence_until(
                &mut resources,
                &mut mux,
                &mut rebaser,
                &mut clock,
                &mut samples,
                &mut silence,
                3_840,
                SOURCE_OFFLINE,
                7,
                &mut spans,
            )
            .expect("synthetic silence encodes and drains");

            let written = mux
                .timestamps
                .iter()
                .filter(|(stream, _, _)| *stream == StreamKind::Audio)
                .count();
            let mut emitted: Vec<_> = traces.try_iter().collect();
            assert!(written > 0, "two silence frames must write AAC packets");
            assert_eq!(
                emitted.len(),
                written,
                "each written silence packet must produce exactly one trace"
            );
            // A codec that buffers the first submit leaves its trace pending
            // with zero packets; the boundary flush reports it submit-only.
            let submit_only = resources.pending_audio_encode.len();
            resources.flush_pending_encode_traces();
            emitted.extend(traces.try_iter());
            assert_eq!(emitted.len(), written + submit_only);
            let mut with_output = 0usize;
            let mut without_output = 0usize;
            for trace in &emitted {
                assert_eq!(trace.media, MEDIA_AUDIO);
                assert_eq!(trace.generation, 7);
                assert!(trace.stages[STAGE_ENCODE].present > 0);
                if trace.stages[STAGE_MUX].present > 0 {
                    with_output += 1;
                    assert!(trace.stages[STAGE_RTMP].present > 0);
                    assert!(trace.stages[STAGE_MUX].bytes > 0);
                } else {
                    without_output += 1;
                    assert_eq!(trace.stages[STAGE_RTMP].present, 0);
                }
            }
            assert_eq!(with_output, written);
            assert_eq!(without_output, submit_only);

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn epoch_audio_submit_without_a_packet_is_flushed_submit_only_once() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut submit = FrameTrace::new(MEDIA_AUDIO, SOURCE_OFFLINE, 7);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            stash_pending_audio(
                &mut resources.pending_audio_encode,
                &resources.telemetry,
                7,
                submit,
            );

            let mut targets = DrainTargets {
                video_filter: &mut resources.source.video_filter,
                audio_filter: None,
                video_encoder: &mut resources.video_encoder,
                audio_encoder: &mut resources.audio_encoder,
                mux: &mut mux,
                telemetry: &resources.telemetry,
                pending_encode: None,
                pending_audio_encode: Some(&mut resources.pending_audio_encode),
                trace_source: SOURCE_OFFLINE,
            };
            flush_target_pending(&mut targets);
            drop(targets);

            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
            assert_eq!(emitted[0].stages[STAGE_MUX].present, 0);
            assert_eq!(emitted[0].stages[STAGE_RTMP].present, 0);
            assert!(resources.pending_audio_encode.is_empty());
            assert!(mux.timestamps.is_empty());

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }

        #[test]
        fn epoch_audio_unmatched_packet_is_standalone_and_keeps_pending() {
            let mut resources =
                software_startup_resources(software_reordering_video_encoder(36, 0, 0));
            let (telemetry, traces) =
                strimserver_v2::telemetry::TelemetryHandle::recording();
            resources.telemetry = telemetry;
            let (mut mux, peer, _captured) =
                tcp_recording_av_mux(&resources.video_encoder, &resources.audio_encoder);
            let mut pending = FrameTrace::new(MEDIA_AUDIO, SOURCE_OFFLINE, 7);
            pending.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = pending.trace_id;
            stash_pending_audio(
                &mut resources.pending_audio_encode,
                &resources.telemetry,
                999,
                pending,
            );

            let mut targets = DrainTargets {
                video_filter: &mut resources.source.video_filter,
                audio_filter: None,
                video_encoder: &mut resources.video_encoder,
                audio_encoder: &mut resources.audio_encoder,
                mux: &mut mux,
                telemetry: &resources.telemetry,
                pending_encode: None,
                pending_audio_encode: Some(&mut resources.pending_audio_encode),
                trace_source: SOURCE_OFFLINE,
            };
            let unmatched = PacketSpan {
                receive_enter_ns: 160,
                receive_exit_ns: 210,
                write_enter_ns: 220,
                write_exit_ns: 230,
                pts: 42,
                dts: 42,
                size: 10,
                keyframe: false,
                stream: MEDIA_AUDIO,
            };
            trace_drained_spans(&mut targets, &[unmatched], 7);
            drop(targets);

            let emitted: Vec<_> = traces.try_iter().collect();
            assert_eq!(emitted.len(), 1);
            assert_ne!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert_eq!(emitted[0].pts_us, 42);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert!(
                resources.pending_audio_encode.contains_key(&999),
                "an unmatched packet must not consume the pending frame"
            );

            mux.write_trailer().expect("FLV trailer writes");
            drop(mux);
            peer.join().expect("peer thread exits");
        }
    }

    /// Timer-expiry desired-state projection (non-software build).
    #[cfg(test)]
    mod timer_expiry_desired_tests {
        use super::*;

        #[test]
        fn settling_timer_expiry_clears_desired_and_reports_stopped() {
            let mut supervisor =
                Supervisor::new(Vec::<TaskSpec>::new()).expect("empty supervisor");
            let _ = supervisor.apply_desired(DesiredCommand::StartEgress);
            assert!(supervisor.egress_desired());

            settle_timer_expiry(&mut supervisor);

            assert!(
                !supervisor.egress_desired(),
                "timer expiry must commit desired=stopped so /status cannot lie"
            );
            assert_eq!(supervisor.actual_egress(), ActualEgress::Stopped);
        }
    }

    /// Media-time timer and GOP-boundary outcome tests (non-software build).
    #[cfg(test)]
    mod media_time_timer_tests {
        use super::*;
        use std::collections::VecDeque;

        use strimserver_v2::media::mux_rtmp::MuxError;
        use strimserver_v2::media::video_ledger::LedgerDecision;

        fn secs(n: i64) -> i64 {
            n.saturating_mul(TIMER_TICKS_PER_SECOND)
        }

        fn clock_with_program(
            generation: u64,
            target_ticks: i64,
            policy: AnchorPolicy,
            not_before_pts: i64,
        ) -> MediaTimerClock {
            let clock = MediaTimerClock::new();
            clock
                .program
                .publish(generation, true, target_ticks, policy, not_before_pts);
            clock
        }

        #[test]
        fn aligned_target_stops_exactly_before_the_deadline_frame() {
            let clock = clock_with_program(1, secs(2), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), 0, secs(1));

            // First encoded keyframe latches the anchor and deadline.
            assert_eq!(timer.before_submit(0, true), VideoGate::Submit);
            let state = clock.state_snapshot();
            assert_eq!(state.anchor_generation, 1);
            assert_eq!(state.deadline_pts, secs(2));

            // The frame just before the deadline is written.
            assert_eq!(timer.before_submit(secs(2) - 1, false), VideoGate::Submit);

            // The deadline lands on a GOP boundary, so its keyframe is refused.
            assert_eq!(
                timer.before_submit(secs(2), true),
                VideoGate::StopBeforeSubmit
            );
            assert!(timer.is_done());
            assert_eq!(timer.tail_cut_pts(), Some(secs(2)));
            assert_eq!(
                timer.cause(),
                StopCause::TimerExpired { generation: 1 }
            );
        }

        #[test]
        fn non_aligned_target_completes_the_current_gop() {
            let target = secs(2).saturating_add(TIMER_TICKS_PER_SECOND / 2);
            let clock = clock_with_program(3, target, AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), 0, secs(1));

            assert_eq!(timer.before_submit(0, true), VideoGate::Submit);
            let deadline = clock.state_snapshot().deadline_pts;
            assert_eq!(deadline, target);

            // The deadline falls mid-GOP: keep writing to the GOP end.
            assert_eq!(timer.before_submit(deadline + 1, false), VideoGate::Submit);
            assert!(
                timer.is_finishing(),
                "a non-aligned target enters GOP completion, not an exact cut"
            );
            // The next encoded keyframe is the boundary and is dropped.
            assert_eq!(
                timer.before_submit(secs(3), true),
                VideoGate::SubmitBoundary
            );
            assert!(timer.is_done());
            assert_eq!(timer.tail_cut_pts(), None);
            assert_eq!(
                timer.cause(),
                StopCause::TimerExpired { generation: 3 }
            );
        }

        #[test]
        fn soft_stop_finishes_the_gop_and_reports_completed() {
            let clock = clock_with_program(1, secs(10), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock, 0, secs(1));
            timer.request_stop();
            assert!(timer.is_finishing());

            assert_eq!(timer.before_submit(secs(1), false), VideoGate::Submit);
            assert_eq!(
                timer.before_submit(secs(2), true),
                VideoGate::SubmitBoundary
            );
            assert!(timer.is_done());
            assert_eq!(timer.cause(), StopCause::Completed);
            assert_eq!(timer.tail_cut_pts(), None);
        }

        #[test]
        fn rearm_next_keyframe_waits_for_not_before_pts() {
            let clock = clock_with_program(1, secs(5), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), 0, secs(1));
            assert_eq!(timer.before_submit(secs(1), true), VideoGate::Submit);
            assert_eq!(clock.state_snapshot().anchor_generation, 1);

            // Control re-arms while running: latch only on a keyframe at/after
            // the latest published PTS.
            clock
                .program
                .publish(2, true, secs(5), AnchorPolicy::NextKeyframe, secs(10));
            assert_eq!(timer.before_submit(secs(5), true), VideoGate::Submit);
            assert_eq!(
                clock.state_snapshot().anchor_generation,
                1,
                "a keyframe before not_before_pts must not latch the re-arm"
            );

            assert_eq!(timer.before_submit(secs(12), true), VideoGate::Submit);
            let state = clock.state_snapshot();
            assert_eq!(state.anchor_generation, 2);
            assert_eq!(state.anchor_pts, secs(12));
            assert_eq!(state.deadline_pts, secs(17));
        }

        #[test]
        fn media_time_offset_is_added_to_every_published_pts() {
            let clock = clock_with_program(1, secs(2), AnchorPolicy::FirstFrame, 0);
            let mut timer = MediaTimerRun::new(clock.clone(), secs(100), secs(1));
            assert_eq!(timer.media_pts(0), secs(100));

            assert_eq!(timer.before_submit(secs(100), true), VideoGate::Submit);
            let state = clock.state_snapshot();
            assert_eq!(state.media_pts, secs(100));
            assert_eq!(state.anchor_pts, secs(100));
            assert_eq!(state.deadline_pts, secs(102));
        }

        // --- Encoded drain boundary (Phase 3) -----------------------------

        struct FakeSource {
            packets: VecDeque<Packet>,
        }

        impl EncodedPacketSource for FakeSource {
            fn receive_encoded(&mut self) -> Result<Option<Packet>, strimserver_v2::media::av::AvError>
            {
                Ok(self.packets.pop_front())
            }

            fn classify_video(&mut self, _pts: i64, _size: usize, _is_key: bool) -> LedgerDecision {
                LedgerDecision::Accept
            }

            fn fill_video_dts(&mut self, pts: i64) -> Option<i64> {
                Some(pts)
            }

            fn video_ledger_mut(&mut self) -> Option<&mut VideoPacketLedger> {
                None
            }
        }

        #[derive(Default)]
        struct FakeMux {
            written_keys: Vec<bool>,
            trailer: bool,
        }

        impl RtmpSession for FakeMux {
            fn write_header(&mut self) -> Result<(), MuxError> {
                Ok(())
            }

            fn write_packet(&mut self, packet: &mut EncodedPacket) -> Result<(), MuxError> {
                self.written_keys.push(packet.packet().is_key());
                Ok(())
            }

            fn write_trailer(&mut self) -> Result<(), MuxError> {
                self.trailer = true;
                Ok(())
            }
        }

        fn packet(pts: i64, key: bool) -> Packet {
            Packet::new_with_payload(16, pts, pts, key).expect("fake packet allocates")
        }

        #[test]
        fn drain_stops_at_the_next_keyframe_and_never_writes_it() {
            let mut source = FakeSource {
                packets: VecDeque::from(vec![
                    packet(0, false),
                    packet(1, false),
                    packet(2, true),
                    packet(3, false),
                ]),
            };
            let mut mux = FakeMux::default();
            let mut spans = Vec::new();
            let outcome = drain_encoded_limited(
                &mut source,
                &mut mux,
                PacketClock::video(),
                usize::MAX,
                DrainBoundary::StopAtNextKeyframe,
                &mut spans,
            )
            .expect("boundary drain succeeds");

            assert!(outcome.boundary_keyframe);
            assert_eq!(
                mux.written_keys,
                vec![false, false],
                "the next GOP keyframe must never reach the mux"
            );
            assert_eq!(source.packets.len(), 1, "the drain stops at the boundary");

            mux.write_trailer().expect("trailer writes");
            assert!(mux.trailer);
        }

        #[test]
        fn drain_without_a_boundary_writes_every_packet() {
            let mut source = FakeSource {
                packets: VecDeque::from(vec![
                    packet(0, false),
                    packet(1, true),
                    packet(2, false),
                ]),
            };
            let mut mux = FakeMux::default();
            let mut spans = Vec::new();
            let outcome = drain_encoded_limited(
                &mut source,
                &mut mux,
                PacketClock::video(),
                usize::MAX,
                DrainBoundary::None,
                &mut spans,
            )
            .expect("plain drain succeeds");
            assert!(!outcome.boundary_keyframe);
            assert_eq!(mux.written_keys, vec![false, true, false]);
            assert_eq!(spans.len(), 3);
            for span in &spans {
                assert!(span.receive_exit_ns >= span.receive_enter_ns);
                assert!(span.write_enter_ns >= span.receive_exit_ns);
                assert!(span.write_exit_ns >= span.write_enter_ns);
                assert_eq!(span.stream, MEDIA_VIDEO);
            }
        }

        fn span(pts: i64, size: u64) -> PacketSpan {
            PacketSpan {
                receive_enter_ns: 160,
                receive_exit_ns: 210,
                write_enter_ns: 220,
                write_exit_ns: 230,
                pts,
                dts: pts - 2,
                size,
                keyframe: true,
                stream: MEDIA_VIDEO,
            }
        }

        #[test]
        fn pending_frame_attaches_encode_and_mux_spans_by_encoder_pts() {
            let mut submit = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(42, submit)]);
            let spans = [span(42, 777)];
            let mut emitted = Vec::new();
            attribute_packet_spans(&spans, &mut pending, SOURCE_LIVE, 3, |trace| {
                emitted.push(trace)
            });

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 1);
            let trace = &emitted[0];
            assert_eq!(trace.stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(trace.stages[STAGE_ENCODE].exit_ns, 210);
            assert_eq!(trace.stages[STAGE_ENCODE].wait_ns, 50);
            assert_eq!(trace.stages[STAGE_MUX].enter_ns, 220);
            assert_eq!(trace.stages[STAGE_MUX].exit_ns, 230);
            assert_eq!(trace.stages[STAGE_MUX].bytes, 777);
            assert_eq!(trace.stages[STAGE_RTMP].bytes, 777);
            assert_eq!(trace.out_bytes, 777);
            assert_eq!(trace.pts_us, 42);
        }

        #[test]
        fn unmatched_packet_gets_its_own_trace_and_keeps_pending_frames() {
            let mut pending_trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            pending_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = pending_trace.trace_id;
            let mut pending = BTreeMap::from([(999, pending_trace)]);
            let spans = [span(42, 10)];
            let mut emitted = Vec::new();
            attribute_packet_spans(&spans, &mut pending, SOURCE_LIVE, 3, |trace| {
                emitted.push(trace)
            });

            assert_eq!(emitted.len(), 1);
            assert_ne!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].pts_us, 42);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 160);
            assert!(pending.contains_key(&999));
        }

        #[test]
        fn audio_packet_never_consumes_video_pending() {
            let mut pending_trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            pending_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(42, pending_trace)]);
            let mut audio = span(42, 10);
            audio.stream = MEDIA_AUDIO;
            let mut emitted = Vec::new();
            attribute_packet_spans(&[audio], &mut pending, SOURCE_LIVE, 3, |trace| {
                emitted.push(trace)
            });

            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert!(pending.contains_key(&42), "video pending frame survives");
        }

        #[test]
        fn zero_packet_frame_is_flushed_with_submit_only() {
            let mut trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(7, trace)]);
            let mut emitted = Vec::new();
            flush_pending_map(&mut pending, |trace| emitted.push(trace));

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
            assert_eq!(emitted[0].stages[STAGE_MUX].present, 0);
            assert_eq!(emitted[0].stages[STAGE_RTMP].present, 0);
        }

        fn audio_span(pts: i64, size: u64) -> PacketSpan {
            let mut span = span(pts, size);
            span.dts = pts;
            span.keyframe = false;
            span.stream = MEDIA_AUDIO;
            span
        }

        #[test]
        fn audio_packet_attaches_encode_and_mux_spans_by_encoder_pts() {
            let mut submit = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = submit.trace_id;
            let mut video = BTreeMap::new();
            let mut audio = BTreeMap::from([(42, submit)]);
            let spans = [audio_span(42, 500)];
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &spans,
                &mut video,
                &mut audio,
                SOURCE_LIVE,
                3,
                |trace| emitted.push(trace),
            );

            assert!(audio.is_empty());
            assert_eq!(emitted.len(), 1);
            let trace = &emitted[0];
            assert_eq!(trace.trace_id, pending_id);
            assert_eq!(trace.media, MEDIA_AUDIO);
            assert_eq!(trace.stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(trace.stages[STAGE_ENCODE].exit_ns, 210);
            assert_eq!(trace.stages[STAGE_ENCODE].wait_ns, 50);
            assert_eq!(trace.stages[STAGE_MUX].enter_ns, 220);
            assert_eq!(trace.stages[STAGE_MUX].exit_ns, 230);
            assert_eq!(trace.stages[STAGE_MUX].bytes, 500);
            assert_eq!(trace.stages[STAGE_RTMP].bytes, 500);
            assert_eq!(trace.out_bytes, 500);
            assert_eq!(trace.out_stream_index, 1);
            assert_eq!(trace.pts_us, 42);
            assert_eq!(trace.dts_us, 42);
        }

        #[test]
        fn audio_zero_packet_frame_is_flushed_with_submit_only() {
            let mut trace = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut pending = BTreeMap::from([(7, trace)]);
            let mut emitted = Vec::new();
            flush_pending_map(&mut pending, |trace| emitted.push(trace));

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 1);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].enter_ns, 100);
            assert_eq!(emitted[0].stages[STAGE_ENCODE].exit_ns, 150);
            assert_eq!(emitted[0].stages[STAGE_MUX].present, 0);
            assert_eq!(emitted[0].stages[STAGE_RTMP].present, 0);
        }

        #[test]
        fn audio_multiple_packets_first_attaches_extras_standalone() {
            let mut submit = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            submit.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = submit.trace_id;
            let mut video = BTreeMap::new();
            let mut audio = BTreeMap::from([(42, submit)]);
            let spans = [
                audio_span(42, 10),
                audio_span(42, 11),
                audio_span(43, 12),
            ];
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &spans,
                &mut video,
                &mut audio,
                SOURCE_LIVE,
                3,
                |trace| emitted.push(trace),
            );

            assert!(audio.is_empty());
            assert_eq!(emitted.len(), 3);
            assert_eq!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert_ne!(emitted[1].trace_id, pending_id);
            assert_eq!(emitted[1].stages[STAGE_MUX].bytes, 11);
            assert_eq!(emitted[1].stages[STAGE_ENCODE].enter_ns, 160);
            assert_ne!(emitted[2].trace_id, pending_id);
            assert_eq!(emitted[2].stages[STAGE_MUX].bytes, 12);
        }

        #[test]
        fn audio_unmatched_packet_gets_standalone_trace() {
            let mut pending_trace = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            pending_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let pending_id = pending_trace.trace_id;
            let mut video = BTreeMap::new();
            let mut audio = BTreeMap::from([(999, pending_trace)]);
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &[audio_span(42, 10)],
                &mut video,
                &mut audio,
                SOURCE_LIVE,
                3,
                |trace| emitted.push(trace),
            );

            assert_eq!(emitted.len(), 1);
            assert_ne!(emitted[0].trace_id, pending_id);
            assert_eq!(emitted[0].media, MEDIA_AUDIO);
            assert_eq!(emitted[0].pts_us, 42);
            assert_eq!(emitted[0].stages[STAGE_MUX].bytes, 10);
            assert!(audio.contains_key(&999), "pending audio frame survives");
        }

        #[test]
        fn audio_and_video_pending_never_consume_each_other() {
            let mut video_trace = FrameTrace::new(MEDIA_VIDEO, SOURCE_LIVE, 3);
            video_trace.stage_mut(STAGE_ENCODE).mark(100, 150);
            let video_id = video_trace.trace_id;
            let mut audio_trace = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            audio_trace.stage_mut(STAGE_ENCODE).mark(200, 250);
            let audio_id = audio_trace.trace_id;
            let mut video = BTreeMap::from([(42, video_trace)]);
            let mut audio = BTreeMap::from([(42, audio_trace)]);
            let spans = [span(42, 10), audio_span(42, 11)];
            let mut emitted = Vec::new();
            attribute_packet_spans_split(
                &spans,
                &mut video,
                &mut audio,
                SOURCE_LIVE,
                3,
                |trace| emitted.push(trace),
            );

            assert!(video.is_empty());
            assert!(audio.is_empty());
            assert_eq!(emitted.len(), 2);
            assert_eq!(emitted[0].trace_id, video_id);
            assert_eq!(emitted[0].media, MEDIA_VIDEO);
            assert_eq!(emitted[1].trace_id, audio_id);
            assert_eq!(emitted[1].media, MEDIA_AUDIO);
        }

        #[test]
        fn audio_epoch_flush_emits_pending_audio_traces() {
            let mut first = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            first.stage_mut(STAGE_ENCODE).mark(100, 150);
            let mut second = FrameTrace::new(MEDIA_AUDIO, SOURCE_LIVE, 3);
            second.stage_mut(STAGE_ENCODE).mark(200, 250);
            let mut pending = BTreeMap::from([(7, first), (8, second)]);
            let mut emitted = Vec::new();
            flush_pending_map(&mut pending, |trace| emitted.push(trace));

            assert!(pending.is_empty());
            assert_eq!(emitted.len(), 2);
            assert!(emitted.iter().all(|trace| trace.media == MEDIA_AUDIO));
            assert!(emitted
                .iter()
                .all(|trace| trace.stages[STAGE_MUX].present == 0));
            assert!(emitted
                .iter()
                .all(|trace| trace.stages[STAGE_RTMP].present == 0));
        }
    }

