use super::*;

#[derive(Clone, Copy)]
pub(super) struct BuildProfile {
    pub(super) software: bool,
}

impl BuildProfile {
    pub(super) const SOFTWARE: Self = Self { software: true };
    pub(super) const PRODUCTION: Self = Self { software: false };

    const fn current() -> Self {
        if SOFTWARE_BUILD {
            Self::SOFTWARE
        } else {
            Self::PRODUCTION
        }
    }

    pub(super) fn is_software(self) -> bool {
        self.software
    }

    pub(super) fn video_encoder_name(self) -> &'static str {
        if self.software {
            "mpeg4"
        } else {
            "h264_nvenc"
        }
    }

    pub(super) fn video_decoder_name(self) -> &'static str {
        if self.software {
            SOFTWARE_DECODER_NAME
        } else {
            "hevc_cuvid"
        }
    }

    pub(super) fn decoder_config(self) -> DecoderConfig {
        if self.software {
            DecoderConfig::software()
        } else {
            DecoderConfig::production()
        }
    }

    pub(super) fn video_chain(self, scaled_height: u32) -> Result<String, String> {
        video_filter_chain(scaled_height, self.software)
            .map_err(|error| format!("video filter chain: {error}"))
    }

    pub(super) fn source_pixel_format(self, native: i32) -> i32 {
        if self.software {
            native
        } else {
            AV_PIX_FMT_CUDA
        }
    }

    pub(super) fn encoder_pixel_format(self) -> i32 {
        if self.software {
            AV_PIX_FMT_YUV420P
        } else {
            AV_PIX_FMT_CUDA
        }
    }

    pub(super) fn open_hw(self) -> Result<Option<HwDevice>, String> {
        if self.software {
            return Ok(None);
        }
        HwDevice::cuda(None)
            .map(Some)
            .map_err(|error| operation_error("GPU init", error))
    }

    pub(super) fn configure_video_encoder(
        self,
        encoder: &mut Encoder,
        config: &VideoEncoderConfig,
    ) -> Result<(), String> {
        if self.software {
            return encoder
                .set_global_header()
                .map_err(|error| operation_error("video encoder flags", error));
        }
        apply_nvenc_options(encoder, config)
            .map_err(|error| operation_error("NVENC options", error))?;
        apply_video_codec_flags(encoder, config)
            .map_err(|error| operation_error("video encoder flags", error))
    }
}

#[cfg(test)]
pub(crate) fn software_build() -> bool {
    BuildProfile::current().is_software()
}

#[cfg(test)]
pub(crate) fn selected_video_encoder() -> &'static str {
    BuildProfile::current().video_encoder_name()
}

#[cfg(test)]
pub(crate) fn selected_decoder() -> &'static str {
    BuildProfile::current().video_decoder_name()
}

pub(super) struct RuntimeConfig {
    pub(super) ingest_url: IngestUrl,
    pub(super) offline_file: String,
    pub(super) scaled_height: u32,
    pub(super) video_encoder: VideoEncoderConfig,
    pub(super) audio_bitrate: i64,
    pub(super) mux_config: MuxConfig,
    pub(super) obs_sei_uuid: [u8; 16],
}

impl RuntimeConfig {
    pub(super) fn from_config(config: &Config) -> Result<Self, String> {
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
        let obs_sei_uuid = strimserver_v2::media::sei::parse_uuid(&config.obs_sei_uuid)
            .ok_or_else(|| "OBS_SEI_UUID must be a 16-byte hex UUID".to_owned())?;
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
            obs_sei_uuid,
        })
    }
}

pub(super) struct SourcePipeline {
    pub(super) video_decoder: Decoder,
    pub(super) audio_decoder: Decoder,
    pub(super) video_filter: FilterGraph,
    pub(super) audio_filter: FilterGraph,
    pub(super) video_chain: String,
    pub(super) video_source_args: String,
    pub(super) video_params: VideoSourceParams,
    pub(super) audio_source_args: String,
    pub(super) source_frames: Option<HwFramesContext>,
}

impl SourcePipeline {
    pub(super) fn build(
        profile: BuildProfile,
        hw: Option<&HwDevice>,
        demux: &InputDemuxer,
        scaled_height: u32,
    ) -> Result<Self, String> {
        let video_chain = profile.video_chain(scaled_height)?;
        Self::build_with_chain(profile, hw, demux, video_chain)
    }

    pub(super) fn build_with_chain(
        profile: BuildProfile,
        hw: Option<&HwDevice>,
        demux: &InputDemuxer,
        video_chain: String,
    ) -> Result<Self, String> {
        let descriptors = demux.stream_descriptors();
        let selection = select_streams(&descriptors).map_err(|error| error.message())?;
        let video_info = demux
            .stream_info(selection.video)
            .ok_or_else(|| "source has no video stream".to_owned())?;
        let audio_info = demux
            .stream_info(selection.audio)
            .ok_or_else(|| "source has no audio stream".to_owned())?;
        let decoder_config = profile.decoder_config();

        let mut video_decoder = match hw {
            Some(hw) => Decoder::with_hw(
                profile.video_decoder_name(),
                hw.try_clone().map_err(|error| operation_error("CUVID init", error))?,
            )
            .map_err(|error| operation_error("CUVID init", error))?,
            None => Decoder::new(profile.video_decoder_name())
                .map_err(|error| operation_error("decoder init", error))?,
        };
        video_decoder
            .set_thread_count(1)
            .map_err(|error| operation_error("decoder init", error))?;
        video_decoder
            .apply_config(&decoder_config)
            .map_err(|error| operation_error("decoder policy", error))?;
        demux
            .configure_decoder(selection.video, &mut video_decoder)
            .map_err(|error| operation_error("decoder parameters", error))?;
        video_decoder
            .open()
            .map_err(|error| operation_error("decoder open", error))?;

        let mut audio_decoder =
            Decoder::new("aac").map_err(|error| operation_error("audio decoder init", error))?;
        audio_decoder
            .apply_config(&decoder_config)
            .map_err(|error| operation_error("audio decoder policy", error))?;
        demux
            .configure_decoder(selection.audio, &mut audio_decoder)
            .map_err(|error| operation_error("audio decoder parameters", error))?;
        audio_decoder
            .open()
            .map_err(|error| operation_error("audio decoder open", error))?;

        let source_pix_fmt = profile.source_pixel_format(video_info.format);
        let video_source_args = video_source_args(&video_info, source_pix_fmt);
        let video_params = video_source_params(&video_info, source_pix_fmt);
        let sample_format = sample_format_name(audio_info.format)
            .ok_or_else(|| "source has an audio stream with no usable sample format".to_owned())?;
        let described_layout = demux.channel_layout_name(selection.audio);
        let layout = channel_layout(described_layout.as_deref(), audio_info.channels)
            .ok_or_else(|| "source has an audio stream with no usable channel layout".to_owned())?;
        let audio_source_args = audio_source_args(&audio_info, &sample_format, &layout);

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
                    .map_err(|error| operation_error("buffer frames context", error))?,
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
        let audio_filter = FilterGraph::audio(audio_filter_chain(), &audio_source_args)
            .map_err(|error| operation_error("audio filter graph", error))?;

        log::info!(
            target: "media",
            "audio source format={} rate={} channels={}",
            audio_info.format,
            audio_info.sample_rate,
            audio_info.channels
        );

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

    pub(super) fn rebuild_filters(&mut self, hw: Option<&HwDevice>) -> Result<(), String> {
        let video_filter = build_video_filter(
            hw,
            self.source_frames.as_ref(),
            &self.video_chain,
            &self.video_source_args,
            self.video_params,
        )?;
        let audio_filter =
            FilterGraph::audio(audio_filter_chain(), &self.audio_source_args)
                .map_err(|error| operation_error("audio filter graph rebuild", error))?;
        self.video_filter = video_filter;
        self.audio_filter = audio_filter;
        Ok(())
    }
}

pub(super) fn build_video_filter(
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
    .map_err(|error| operation_error("filter graph", error))
}

pub(crate) fn canvas_size(scaled_height: u32) -> (i32, i32) {
    strimserver_v2::media::filter::canvas_size(scaled_height)
        .expect("configuration validates a positive, even scaled height")
}

pub(super) fn resolved_video_reorder_delay(encoder: &Encoder, configured_b_frames: i32) -> i32 {
    resolve_reorder_delay(encoder.declared_reorder_depth(), configured_b_frames)
}

pub(super) struct PipelineResources {
    pub(super) profile: BuildProfile,
    pub(super) hw: Option<HwDevice>,
    pub(super) source: SourcePipeline,
    pub(super) video_encoder: Encoder,
    pub(super) audio_encoder: Encoder,
    pub(super) scaled_height: u32,
    pub(super) metrics: Arc<strimserver_v2::control::metrics::Metrics>,
    pub(super) telemetry: strimserver_v2::telemetry::TelemetryHandle,
    pub(super) pending_encode: BTreeMap<i64, PendingTrace>,
    pub(super) pending_audio_encode: BTreeMap<i64, FrameTrace>,
    /// Deferred GPU timing queue owned by the media thread.
    pub(super) gpu_timing_queue: GpuTimingQueue,
    pub(super) obs_sei_uuid: [u8; 16],
}

pub(super) struct MediaTaskResources {
    pub(super) pipeline: PipelineResources,
    pub(super) offline: Option<InputDemuxer>,
}

impl std::ops::Deref for MediaTaskResources {
    type Target = PipelineResources;

    fn deref(&self) -> &Self::Target {
        &self.pipeline
    }
}

impl std::ops::DerefMut for MediaTaskResources {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.pipeline
    }
}

impl MediaTaskResources {
    pub(super) fn initialize(
        config: &RuntimeConfig,
        metrics: Arc<strimserver_v2::control::metrics::Metrics>,
        telemetry: strimserver_v2::telemetry::TelemetryHandle,
    ) -> Result<Self, String> {
        let profile = BuildProfile::current();
        let hw = profile.open_hw()?;

        let offline = open_offline_demux(&config.offline_file)
            .map_err(|error| operation_error("offline file", error))?;

        let source =
            SourcePipeline::build(profile, hw.as_ref(), &offline, config.scaled_height)?;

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

        let mut video_encoder = Encoder::new(profile.video_encoder_name())
            .map_err(|error| operation_error("video encoder init", error))?;
        if let Some(hw) = hw.as_ref() {
            video_encoder
                .attach_hw(hw)
                .map_err(|error| operation_error("video encoder init", error))?;
            video_encoder
                .attach_hw_frames(
                    hw,
                    AV_PIX_FMT_CUDA,
                    AV_PIX_FMT_NV12,
                    output_width,
                    output_height,
                )
                .map_err(|error| operation_error("video frames context", error))?;
        }
        video_encoder
            .set_time_base(VIDEO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_frame_rate(AVRational {
                num: VIDEO_FPS,
                den: 1,
            })
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_pixel_format(profile.encoder_pixel_format())
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_dimensions(output_width, output_height)
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_bit_rate(
                config.video_encoder.bit_rate() as i64,
                Some(config.video_encoder.max_rate() as i64),
                Some(config.video_encoder.min_rate() as i64),
                Some(config.video_encoder.buffer_size() as i32),
            )
            .map_err(|error| operation_error("video encoder init", error))?;
        video_encoder
            .set_gop(
                config.video_encoder.gop() as i32,
                config.video_encoder.b_frames() as i32,
            )
            .map_err(|error| operation_error("video encoder init", error))?;
        profile.configure_video_encoder(&mut video_encoder, &config.video_encoder)?;
        video_encoder
            .open()
            .map_err(|error| operation_error("video encoder open", error))?;
        let reorder_delay = resolved_video_reorder_delay(
            &video_encoder,
            config.video_encoder.b_frames() as i32,
        );
        video_encoder
            .enable_video_dts(reorder_delay)
            .map_err(|error| operation_error("video DTS generator", error))?;

        let mut audio_encoder =
            Encoder::new("libfdk_aac").map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_audio_format(48_000, AV_SAMPLE_FMT_S16, 1024, 2, 0)
            .map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_time_base(AUDIO_ENCODER_TIME_BASE)
            .map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_bit_rate(config.audio_bitrate, None, None, None)
            .map_err(|error| operation_error("AAC init", error))?;
        audio_encoder
            .set_global_header()
            .map_err(|error| operation_error("AAC flags", error))?;
        audio_encoder
            .open()
            .map_err(|error| operation_error("AAC open", error))?;

        Ok(Self {
            pipeline: PipelineResources {
                profile,
                hw,
                source,
                video_encoder,
                audio_encoder,
                scaled_height: config.scaled_height,
                metrics,
                telemetry,
                pending_encode: BTreeMap::new(),
                pending_audio_encode: BTreeMap::new(),
                gpu_timing_queue: GpuTimingQueue::new(),
                obs_sei_uuid: config.obs_sei_uuid,
            },
            offline: Some(offline),
        })
    }
}

impl PipelineResources {
    pub(super) fn rebuild_filters(&mut self) -> Result<(), String> {
        self.source.rebuild_filters(self.hw.as_ref())
    }

    pub(super) fn reset_source_pipeline(&mut self) -> Result<(), String> {
        self.flush_pending_encode_traces();
        self.force_flush_gpu_timing_queue();
        self.source.video_decoder.flush();
        self.source.audio_decoder.flush();
        self.rebuild_filters()
    }

    pub(super) fn emit_pending_trace(&mut self, pending: PendingTrace) {
        route_pending_trace(
            pending,
            &self.telemetry,
            Some(&mut self.gpu_timing_queue),
        );
    }

    pub(super) fn poll_gpu_timing_queue(&mut self) {
        let telemetry = self.telemetry.clone();
        self.gpu_timing_queue
            .poll(trace::monotonic_ns(), &mut |trace| telemetry.record(trace));
    }

    pub(super) fn force_flush_gpu_timing_queue(&mut self) {
        let telemetry = self.telemetry.clone();
        self.gpu_timing_queue
            .force_flush(&mut |trace| telemetry.record(trace));
    }

    pub(super) fn stash_pending_encode(&mut self, pts: i64, trace: PendingTrace) {
        if self.pending_encode.len() >= MAX_PENDING_ENCODE_TRACES {
            if let Some((_, oldest)) = self.pending_encode.pop_first() {
                self.emit_pending_trace(oldest);
            }
        }
        self.pending_encode.insert(pts, trace);
    }

    pub(super) fn flush_pending_encode_traces(&mut self) {
        let telemetry = self.telemetry.clone();
        {
            let queue = &mut self.gpu_timing_queue;
            flush_pending_map(&mut self.pending_encode, |pending| {
                route_pending_trace(pending, &telemetry, Some(queue))
            });
        }
        // Drain queued video traces before pending audio is recorded so segment
        // boundary ordering is preserved.
        self.force_flush_gpu_timing_queue();
        flush_pending_map(&mut self.pending_audio_encode, |trace| {
            telemetry.record(trace)
        });
    }

    pub(super) fn install_live_source(&mut self, demux: &InputDemuxer) -> Result<(), String> {
        #[cfg(all(test, feature = "software"))]
        let source =
            SourcePipeline::software_test_from_demux(self.scaled_height, demux)?;
        #[cfg(not(all(test, feature = "software")))]
        let source =
            SourcePipeline::build(self.profile, self.hw.as_ref(), demux, self.scaled_height)?;
        self.source = source;
        Ok(())
    }

    pub(super) fn restore_offline_source(&mut self, demux: &InputDemuxer) -> Result<(), String> {
        #[cfg(all(test, feature = "software"))]
        let source =
            SourcePipeline::software_test_from_demux(self.scaled_height, demux)?;
        #[cfg(not(all(test, feature = "software")))]
        let source =
            SourcePipeline::build(self.profile, self.hw.as_ref(), demux, self.scaled_height)?;
        self.source = source;
        Ok(())
    }

    pub(super) fn validate_live_source(&self, demux: &InputDemuxer) -> Result<(), String> {
        strimserver_v2::media::source::select_streams(&demux.stream_descriptors())
            .map(|_| ())
            .map_err(|error| error.message())
    }
}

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

pub(crate) fn apply_nvenc_options(
    encoder: &mut Encoder,
    config: &VideoEncoderConfig,
) -> Result<(), AvError> {
    for (name, value) in config.nvenc_options() {
        encoder.set_option(name, &value)?;
    }
    encoder.set_option("forced-idr", "1")?;
    Ok(())
}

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

pub(super) fn operation_error(operation: &str, error: strimserver_v2::media::av::AvError) -> String {
    format!(
        "{operation} failed in {}: {}",
        error.operation,
        error.description()
    )
}
