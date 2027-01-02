#include <obs-module.h>
#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

OBS_DECLARE_MODULE()

struct strimserver_engine;

extern struct strimserver_engine *strimserver_engine_create(char *error_buffer, size_t error_length);
extern bool strimserver_engine_start(struct strimserver_engine *engine, char *error_buffer, size_t error_length);
extern void strimserver_engine_stop(struct strimserver_engine *engine);
extern void strimserver_engine_destroy(struct strimserver_engine *engine);
extern bool strimserver_engine_video_format(struct strimserver_engine *engine, int32_t *format_code,
					    uint32_t *width, uint32_t *height, int32_t *range_code,
					    int32_t *colorspace_code);
extern bool strimserver_engine_audio_format(struct strimserver_engine *engine, uint32_t *sample_rate,
					    uint32_t *channels);
extern int32_t strimserver_engine_push_video(struct strimserver_engine *engine, const uint8_t *plane0,
					     uint32_t linesize0, const uint8_t *plane1, uint32_t linesize1,
					     uint64_t timestamp_ns);
extern int32_t strimserver_engine_push_audio(struct strimserver_engine *engine, const float *samples,
					     size_t sample_count, uint32_t frames, uint64_t timestamp_ns);
extern int32_t strimserver_engine_dropped_frames(struct strimserver_engine *engine);
extern bool strimserver_engine_error(struct strimserver_engine *engine, char *error_buffer, size_t error_length);

struct strimserver_output {
	obs_output_t *output;
	struct strimserver_engine *engine;
	pthread_mutex_t error_mutex;
	char last_reported_error[512];
};

static obs_output_t *active_output;

static enum video_format video_format_from_code(int32_t code)
{
	switch (code) {
	case 2:
		return VIDEO_FORMAT_NV12;
	case 1:
	default:
		return VIDEO_FORMAT_P010;
	}
}

static enum video_range_type video_range_from_code(int32_t code)
{
	switch (code) {
	case 2:
		return VIDEO_RANGE_FULL;
	case 1:
	default:
		return VIDEO_RANGE_PARTIAL;
	}
}

static enum video_colorspace video_colorspace_from_code(int32_t code)
{
	switch (code) {
	case 1:
		return VIDEO_CS_601;
	case 2:
		return VIDEO_CS_709;
	case 4:
		return VIDEO_CS_2100_PQ;
	case 5:
		return VIDEO_CS_2100_HLG;
	case 3:
		return VIDEO_CS_SRGB;
	default:
		return VIDEO_CS_DEFAULT;
	}
}

static enum speaker_layout speaker_layout_from_channels(uint32_t channels)
{
	switch (channels) {
	case 1:
		return SPEAKERS_MONO;
	case 2:
		return SPEAKERS_STEREO;
	case 3:
		return SPEAKERS_2POINT1;
	case 4:
		return SPEAKERS_4POINT0;
	case 5:
		return SPEAKERS_4POINT1;
	case 6:
		return SPEAKERS_5POINT1;
	case 8:
		return SPEAKERS_7POINT1;
	default:
		return SPEAKERS_STEREO;
	}
}

static void check_engine_error(struct strimserver_output *context)
{
	char error[512];

	if (!context || !context->output || !context->engine)
		return;
	pthread_mutex_lock(&context->error_mutex);
	error[0] = '\0';
	if (strimserver_engine_error(context->engine, error, sizeof(error))) {
		if (strcmp(context->last_reported_error, error) != 0) {
			snprintf(context->last_reported_error, sizeof(context->last_reported_error), "%s", error);
			obs_output_set_last_error(context->output, error);
			blog(LOG_WARNING, "strimserver: %s", error);
		}
	} else if (context->last_reported_error[0] != '\0') {
		context->last_reported_error[0] = '\0';
		blog(LOG_INFO, "strimserver: runtime recovered");
	}
	pthread_mutex_unlock(&context->error_mutex);
}

void strimserver_obs_log(const char *message)
{
	blog(LOG_INFO, "strimserver: %s", message);
}

static const char *strimserver_output_get_name(void *type_data)
{
	(void)type_data;
	return "Strimserver Output";
}

static void *strimserver_output_create(obs_data_t *settings, obs_output_t *output)
{
	struct strimserver_output *context;

	(void)settings;

	context = bzalloc(sizeof(*context));
	if (!context)
		return NULL;
	if (pthread_mutex_init(&context->error_mutex, NULL) != 0) {
		bfree(context);
		return NULL;
	}
	context->output = output;
	{
		char error[512];
		error[0] = '\0';
		context->engine = strimserver_engine_create(error, sizeof(error));
		if (!context->engine) {
			const char *message = error[0] ? error : "failed to create runtime engine";
			obs_output_set_last_error(output, message);
			blog(LOG_ERROR, "strimserver: %s", message);
			return context;
		}
	}
	{
		int32_t format_code = 1;
		int32_t range_code = 1;
		int32_t colorspace_code = 2;
		uint32_t width = 0;
		uint32_t height = 0;
		uint32_t sample_rate = 0;
		uint32_t channels = 0;

		if (strimserver_engine_video_format(context->engine, &format_code, &width, &height, &range_code,
						    &colorspace_code)) {
			struct video_scale_info conversion;
			memset(&conversion, 0, sizeof(conversion));
			conversion.format = video_format_from_code(format_code);
			conversion.width = width;
			conversion.height = height;
			conversion.range = video_range_from_code(range_code);
			conversion.colorspace = video_colorspace_from_code(colorspace_code);
			obs_output_set_video_conversion(output, &conversion);
		}
		if (strimserver_engine_audio_format(context->engine, &sample_rate, &channels)) {
			struct audio_convert_info conversion;
			memset(&conversion, 0, sizeof(conversion));
			conversion.samples_per_sec = sample_rate;
			conversion.format = AUDIO_FORMAT_FLOAT;
			conversion.speakers = speaker_layout_from_channels(channels);
			conversion.allow_clipping = false;
			obs_output_set_audio_conversion(output, &conversion);
		}
	}
	return context;
}

static void strimserver_output_destroy(void *data)
{
	struct strimserver_output *context = data;

	if (!context)
		return;
	if (context->engine) {
		strimserver_engine_stop(context->engine);
		strimserver_engine_destroy(context->engine);
		context->engine = NULL;
	}
	pthread_mutex_destroy(&context->error_mutex);
	bfree(context);
}

static bool strimserver_output_start(void *data)
{
	struct strimserver_output *context = data;
	char error[512];

	if (!context || !context->engine)
		return false;
	pthread_mutex_lock(&context->error_mutex);
	context->last_reported_error[0] = '\0';
	pthread_mutex_unlock(&context->error_mutex);
	error[0] = '\0';
	if (!strimserver_engine_start(context->engine, error, sizeof(error))) {
		const char *message = error[0] ? error : "failed to start runtime engine";
		obs_output_set_last_error(context->output, message);
		blog(LOG_ERROR, "strimserver: %s", message);
		return false;
	}
	if (!obs_output_begin_data_capture(context->output, 0)) {
		strimserver_engine_stop(context->engine);
		obs_output_set_last_error(context->output, "failed to begin OBS data capture");
		blog(LOG_ERROR, "strimserver: failed to begin OBS data capture");
		return false;
	}
	return true;
}

static void strimserver_output_stop(void *data, uint64_t ts)
{
	struct strimserver_output *context = data;
	(void)ts;

	if (!context)
		return;
	if (context->engine)
		strimserver_engine_stop(context->engine);
	obs_output_end_data_capture(context->output);
}

static void strimserver_output_raw_video(void *data, struct video_data *frame)
{
	struct strimserver_output *context = data;

	if (!context || !context->engine || !frame)
		return;
	check_engine_error(context);
	if (!frame->data[0] || !frame->data[1])
		return;
	(void)strimserver_engine_push_video(context->engine, frame->data[0], frame->linesize[0], frame->data[1],
					   frame->linesize[1], frame->timestamp);
}

static void strimserver_output_raw_audio(void *data, struct audio_data *frame)
{
	struct strimserver_output *context = data;
	uint32_t sample_rate = 0;
	uint32_t channels = 0;
	size_t sample_count;

	if (!context || !context->engine || !frame || !frame->data[0])
		return;
	check_engine_error(context);
	if (!strimserver_engine_audio_format(context->engine, &sample_rate, &channels) || channels == 0)
		return;
	sample_count = (size_t)frame->frames * (size_t)channels;
	(void)strimserver_engine_push_audio(context->engine, (const float *)frame->data[0], sample_count,
					    frame->frames, frame->timestamp);
}

static int strimserver_output_get_dropped_frames(void *data)
{
	struct strimserver_output *context = data;

	if (!context || !context->engine)
		return 0;
	check_engine_error(context);
	return strimserver_engine_dropped_frames(context->engine);
}

static struct obs_output_info strimserver_output_info = {
	.id = "strimserver_output",
	.flags = OBS_OUTPUT_AV,
	.get_name = strimserver_output_get_name,
	.create = strimserver_output_create,
	.destroy = strimserver_output_destroy,
	.start = strimserver_output_start,
	.stop = strimserver_output_stop,
	.raw_video = strimserver_output_raw_video,
	.raw_audio = strimserver_output_raw_audio,
	.get_dropped_frames = strimserver_output_get_dropped_frames,
};

bool obs_module_load(void)
{
	obs_register_output(&strimserver_output_info);
	return true;
}

void obs_module_post_load(void)
{
	if (active_output)
		return;
	active_output = obs_output_create("strimserver_output", "Strimserver Output", NULL, NULL);
	if (!active_output)
		return;
	if (!obs_output_start(active_output)) {
		obs_output_release(active_output);
		active_output = NULL;
	}
}

void obs_module_unload(void)
{
	if (!active_output)
		return;
	obs_output_stop(active_output);
	obs_output_release(active_output);
	active_output = NULL;
}
