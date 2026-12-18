#include "../gpu_timing.h"

#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <cuda.h>
#include <libavutil/buffer.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_cuda.h>

enum fake_call {
    CALL_PUSH,
    CALL_POP,
    CALL_CREATE,
    CALL_RECORD,
    CALL_QUERY,
    CALL_ELAPSED,
    CALL_DESTROY,
};

struct call_record {
    enum fake_call call;
    const void *arg;
};

#define MAX_CALLS 64

static struct call_record g_calls[MAX_CALLS];
static int g_call_count;
static CUcontext g_context_stack[8];
static int g_context_depth;

static CUresult g_push_result;
static CUresult g_pop_result;
static CUresult g_create_result;
static CUresult g_record_result;
static CUresult g_query_result;
static CUresult g_elapsed_result;
static CUresult g_destroy_result;
static float g_elapsed_ms;
static int g_next_event_id;

static CUevent g_created_event;
static CUevent g_recorded_event;
static CUstream g_recorded_stream;
static CUevent g_queried_event;
static CUevent g_elapsed_start_event;
static CUevent g_elapsed_end_event;
static CUevent g_destroyed_event;
static int g_destroy_count;

struct fake_device {
    AVHWDeviceContext hw;
    AVCUDADeviceContext cuda;
};

static int g_device_free_count;

static void fake_device_free(void *opaque, uint8_t *data)
{
    (void)opaque;
    g_device_free_count++;
    free(data);
}

static void record_call(enum fake_call call, const void *arg)
{
    assert(g_call_count < MAX_CALLS);
    g_calls[g_call_count].call = call;
    g_calls[g_call_count].arg = arg;
    g_call_count++;
}

static void clear_calls(void)
{
    g_call_count = 0;
}

static CUresult fake_ctx_push(CUcontext ctx)
{
    record_call(CALL_PUSH, ctx);
    if (g_push_result != CUDA_SUCCESS)
        return g_push_result;
    assert(g_context_depth < 8);
    g_context_stack[g_context_depth++] = ctx;
    return CUDA_SUCCESS;
}

static CUresult fake_ctx_pop(CUcontext *out)
{
    CUcontext popped = NULL;
    record_call(CALL_POP, NULL);
    if (g_context_depth > 0)
        popped = g_context_stack[--g_context_depth];
    if (out)
        *out = popped;
    return g_pop_result;
}

static CUresult fake_event_create(CUevent *out, unsigned int flags)
{
    CUevent event = NULL;
    (void)flags;
    assert(g_context_depth == 1);
    if (g_create_result == CUDA_SUCCESS) {
        event = (CUevent)(uintptr_t)(0x1000 + g_next_event_id++);
        *out = event;
    }
    g_created_event = event;
    record_call(CALL_CREATE, event);
    return g_create_result;
}

static CUresult fake_event_record(CUevent event, CUstream stream)
{
    assert(g_context_depth == 1);
    g_recorded_event = event;
    g_recorded_stream = stream;
    record_call(CALL_RECORD, event);
    return g_record_result;
}

static CUresult fake_event_query(CUevent event)
{
    assert(g_context_depth == 1);
    g_queried_event = event;
    record_call(CALL_QUERY, event);
    return g_query_result;
}

static CUresult fake_event_synchronize(CUevent event)
{
    (void)event;
    assert(0 && "cuEventSynchronize must never be called");
    return CUDA_ERROR_NOT_SUPPORTED;
}

static CUresult fake_event_elapsed_time(float *ms, CUevent start, CUevent end)
{
    assert(g_context_depth == 1);
    g_elapsed_start_event = start;
    g_elapsed_end_event = end;
    record_call(CALL_ELAPSED, start);
    if (g_elapsed_result == CUDA_SUCCESS)
        *ms = g_elapsed_ms;
    return g_elapsed_result;
}

static CUresult fake_event_destroy(CUevent event)
{
    assert(g_context_depth == 1);
    g_destroyed_event = event;
    g_destroy_count++;
    record_call(CALL_DESTROY, event);
    return g_destroy_result;
}

static void install_api(void)
{
    StrimGpuDriverApi api;
    memset(&api, 0, sizeof(api));
    api.event_create = fake_event_create;
    api.event_record = fake_event_record;
    api.event_query = fake_event_query;
    api.event_synchronize = fake_event_synchronize;
    api.event_elapsed_time = fake_event_elapsed_time;
    api.event_destroy = fake_event_destroy;
    api.ctx_push_current = fake_ctx_push;
    api.ctx_pop_current = fake_ctx_pop;
    strim_gpu_test_set_driver_api(&api);
}

static void reset_state(void)
{
    clear_calls();
    memset(g_context_stack, 0, sizeof(g_context_stack));
    g_context_depth = 0;
    g_push_result = CUDA_SUCCESS;
    g_pop_result = CUDA_SUCCESS;
    g_create_result = CUDA_SUCCESS;
    g_record_result = CUDA_SUCCESS;
    g_query_result = CUDA_SUCCESS;
    g_elapsed_result = CUDA_SUCCESS;
    g_destroy_result = CUDA_SUCCESS;
    g_elapsed_ms = 1.5f;
    g_next_event_id = 1;
    g_created_event = NULL;
    g_recorded_event = NULL;
    g_recorded_stream = NULL;
    g_queried_event = NULL;
    g_elapsed_start_event = NULL;
    g_elapsed_end_event = NULL;
    g_destroyed_event = NULL;
    g_destroy_count = 0;
    g_device_free_count = 0;
    install_api();
}

static AVBufferRef *make_device(CUcontext ctx, CUstream stream)
{
    struct fake_device *device = calloc(1, sizeof(*device));
    AVBufferRef *ref;
    assert(device);
    device->hw.type = AV_HWDEVICE_TYPE_CUDA;
    device->hw.hwctx = &device->cuda;
    device->cuda.cuda_ctx = ctx;
    device->cuda.stream = stream;
    ref = av_buffer_create((uint8_t *)device, sizeof(*device), fake_device_free,
                           NULL, 0);
    assert(ref);
    return ref;
}

static void assert_bracket(enum fake_call middle, CUcontext ctx)
{
    assert(g_call_count == 3);
    assert(g_calls[0].call == CALL_PUSH);
    assert(g_calls[0].arg == ctx);
    assert(g_calls[1].call == middle);
    assert(g_calls[2].call == CALL_POP);
    assert(g_context_depth == 0);
}

static void test_create_record_query_bracket_context_and_results(void)
{
    CUcontext ctx = (CUcontext)(uintptr_t)0xC1;
    CUstream stream = (CUstream)(uintptr_t)0x51;
    AVBufferRef *device;
    uint64_t event = 0;
    int rc;

    reset_state();
    device = make_device(ctx, stream);

    clear_calls();
    rc = strim_gpu_event_create(device, &event);
    assert(rc == 0);
    assert(event != 0);
    assert_bracket(CALL_CREATE, ctx);
    assert(g_created_event != NULL);

    clear_calls();
    rc = strim_gpu_event_record(device, event);
    assert(rc == 0);
    assert_bracket(CALL_RECORD, ctx);
    assert(g_recorded_event == g_created_event);
    assert(g_recorded_stream == stream);

    clear_calls();
    g_query_result = CUDA_SUCCESS;
    rc = strim_gpu_event_query(event);
    assert(rc == 0);
    assert_bracket(CALL_QUERY, ctx);
    assert(g_queried_event == g_created_event);

    clear_calls();
    g_query_result = CUDA_ERROR_NOT_READY;
    rc = strim_gpu_event_query(event);
    assert(rc == 1);
    assert_bracket(CALL_QUERY, ctx);

    clear_calls();
    g_query_result = CUDA_ERROR_LAUNCH_FAILED;
    rc = strim_gpu_event_query(event);
    assert(rc == (int)CUDA_ERROR_LAUNCH_FAILED);
    assert_bracket(CALL_QUERY, ctx);

    clear_calls();
    strim_gpu_event_destroy(event);
    assert_bracket(CALL_DESTROY, ctx);
    assert(g_destroy_count == 1);
    assert(g_destroyed_event == g_created_event);
    assert(g_device_free_count == 0);

    av_buffer_unref(&device);
    assert(g_device_free_count == 1);
}

static void test_record_uses_handle_context_and_passed_stream(void)
{
    CUcontext ctx1 = (CUcontext)(uintptr_t)0xC1;
    CUcontext ctx2 = (CUcontext)(uintptr_t)0xC2;
    CUstream stream2 = (CUstream)(uintptr_t)0x52;
    AVBufferRef *device1;
    AVBufferRef *device2;
    uint64_t event = 0;
    int rc;

    reset_state();
    device1 = make_device(ctx1, (CUstream)(uintptr_t)0x51);
    device2 = make_device(ctx2, stream2);
    rc = strim_gpu_event_create(device1, &event);
    assert(rc == 0);
    assert(event != 0);

    clear_calls();
    rc = strim_gpu_event_record(device2, event);
    assert(rc == 0);
    assert_bracket(CALL_RECORD, ctx1);
    assert(g_recorded_stream == stream2);

    strim_gpu_event_destroy(event);
    av_buffer_unref(&device2);
    av_buffer_unref(&device1);
    assert(g_device_free_count == 2);
}

static void test_elapsed_uses_start_context_and_preserves_error(void)
{
    CUcontext ctx1 = (CUcontext)(uintptr_t)0xC1;
    CUcontext ctx2 = (CUcontext)(uintptr_t)0xC2;
    AVBufferRef *device1;
    AVBufferRef *device2;
    CUevent created_start;
    CUevent created_end;
    uint64_t start = 0;
    uint64_t end = 0;
    uint64_t ns = 123;
    int rc;

    reset_state();
    device1 = make_device(ctx1, (CUstream)(uintptr_t)0x51);
    device2 = make_device(ctx2, (CUstream)(uintptr_t)0x52);
    assert(strim_gpu_event_create(device1, &start) == 0);
    created_start = g_created_event;
    assert(strim_gpu_event_create(device2, &end) == 0);
    created_end = g_created_event;
    assert(start != 0 && end != 0);
    assert(created_start != created_end);

    clear_calls();
    g_elapsed_ms = 2.25f;
    rc = strim_gpu_event_elapsed(start, end, &ns);
    assert(rc == 0);
    assert_bracket(CALL_ELAPSED, ctx1);
    assert(g_elapsed_start_event == created_start);
    assert(g_elapsed_end_event == created_end);
    assert(ns == 2250000);

    clear_calls();
    g_elapsed_result = CUDA_ERROR_LAUNCH_FAILED;
    ns = 123;
    rc = strim_gpu_event_elapsed(start, end, &ns);
    assert(rc == (int)CUDA_ERROR_LAUNCH_FAILED);
    assert(ns == 123);
    assert_bracket(CALL_ELAPSED, ctx1);

    strim_gpu_event_destroy(end);
    strim_gpu_event_destroy(start);
    av_buffer_unref(&device2);
    av_buffer_unref(&device1);
    assert(g_device_free_count == 2);
}

static void test_destroy_is_exactly_once_and_unrefs_cloned_device(void)
{
    CUcontext ctx = (CUcontext)(uintptr_t)0xC1;
    AVBufferRef *device;
    uint64_t event = 0;
    int rc;

    reset_state();
    device = make_device(ctx, (CUstream)(uintptr_t)0x51);
    rc = strim_gpu_event_create(device, &event);
    assert(rc == 0);
    assert(event != 0);

    av_buffer_unref(&device);
    assert(g_device_free_count == 0);

    clear_calls();
    strim_gpu_event_destroy(event);
    assert_bracket(CALL_DESTROY, ctx);
    assert(g_destroy_count == 1);
    assert(g_destroyed_event == g_created_event);
    assert(g_device_free_count == 1);

    clear_calls();
    strim_gpu_event_destroy(event);
    assert(g_call_count == 0);
    assert(g_destroy_count == 1);
    assert(g_device_free_count == 1);

    clear_calls();
    assert(strim_gpu_event_query(event) == -1);
    assert(g_call_count == 0);
}

static void test_create_error_paths_pop_and_unref_clone(void)
{
    CUcontext ctx = (CUcontext)(uintptr_t)0xC1;
    AVBufferRef *device;
    uint64_t event = 0;
    int rc;

    reset_state();
    device = make_device(ctx, (CUstream)(uintptr_t)0x51);
    g_create_result = CUDA_ERROR_OUT_OF_MEMORY;
    clear_calls();
    rc = strim_gpu_event_create(device, &event);
    assert(rc == (int)CUDA_ERROR_OUT_OF_MEMORY);
    assert(event == 0);
    assert_bracket(CALL_CREATE, ctx);
    assert(g_created_event == NULL);
    assert(g_device_free_count == 0);
    av_buffer_unref(&device);
    assert(g_device_free_count == 1);

    reset_state();
    device = make_device(ctx, (CUstream)(uintptr_t)0x51);
    g_push_result = CUDA_ERROR_INVALID_CONTEXT;
    clear_calls();
    rc = strim_gpu_event_create(device, &event);
    assert(rc != 0);
    assert(event == 0);
    assert(g_call_count == 1);
    assert(g_calls[0].call == CALL_PUSH);
    assert(g_calls[0].arg == ctx);
    assert(g_context_depth == 0);
    assert(g_device_free_count == 0);
    av_buffer_unref(&device);
    assert(g_device_free_count == 1);
}

static void test_record_and_destroy_driver_errors_still_pop(void)
{
    CUcontext ctx = (CUcontext)(uintptr_t)0xC1;
    AVBufferRef *device;
    uint64_t event = 0;
    int rc;

    reset_state();
    device = make_device(ctx, (CUstream)(uintptr_t)0x51);
    assert(strim_gpu_event_create(device, &event) == 0);

    clear_calls();
    g_record_result = CUDA_ERROR_LAUNCH_FAILED;
    rc = strim_gpu_event_record(device, event);
    assert(rc == (int)CUDA_ERROR_LAUNCH_FAILED);
    assert_bracket(CALL_RECORD, ctx);

    av_buffer_unref(&device);
    assert(g_device_free_count == 0);

    clear_calls();
    g_destroy_result = CUDA_ERROR_INVALID_VALUE;
    strim_gpu_event_destroy(event);
    assert_bracket(CALL_DESTROY, ctx);
    assert(g_destroy_count == 1);
    assert(g_device_free_count == 1);

    clear_calls();
    strim_gpu_event_destroy(event);
    assert(g_call_count == 0);
    assert(g_destroy_count == 1);
    assert(g_device_free_count == 1);
}

static void test_elapsed_invalid_handles_are_safe(void)
{
    CUcontext ctx = (CUcontext)(uintptr_t)0xC1;
    AVBufferRef *device;
    uint64_t event = 0;
    uint64_t ns = 7;
    uint64_t invalid = (uint64_t)(uintptr_t)0x12345;

    reset_state();
    device = make_device(ctx, (CUstream)(uintptr_t)0x51);
    assert(strim_gpu_event_create(device, &event) == 0);

    clear_calls();
    assert(strim_gpu_event_elapsed(0, event, &ns) == -1);
    assert(strim_gpu_event_elapsed(event, 0, &ns) == -1);
    assert(strim_gpu_event_elapsed(event, event, NULL) == -1);
    assert(strim_gpu_event_elapsed(invalid, event, &ns) == -1);
    assert(strim_gpu_event_elapsed(event, invalid, &ns) == -1);
    assert(g_call_count == 0);
    assert(ns == 7);

    clear_calls();
    assert(strim_gpu_event_query(0) == -1);
    assert(strim_gpu_event_query(invalid) == -1);
    assert(strim_gpu_event_record(device, invalid) == -1);
    assert(strim_gpu_event_record(NULL, event) == -1);
    strim_gpu_event_destroy(0);
    strim_gpu_event_destroy(invalid);
    assert(g_call_count == 0);

    uint64_t out = 0;
    assert(strim_gpu_event_create(device, NULL) == -1);
    assert(strim_gpu_event_create(NULL, &out) == -1);
    assert(out == 0);
    assert(g_call_count == 0);

    strim_gpu_event_destroy(event);
    av_buffer_unref(&device);
    assert(g_device_free_count == 1);
}

static void test_unavailable_driver_fails_closed(void)
{
    CUcontext ctx = (CUcontext)(uintptr_t)0xC1;
    AVBufferRef *device;
    uint64_t event = 0;
    uint64_t ns = 0;

    reset_state();
    strim_gpu_test_reset_driver_api();
    assert(strim_gpu_available() == 0);

    device = make_device(ctx, (CUstream)(uintptr_t)0x51);
    clear_calls();
    assert(strim_gpu_event_create(device, &event) == -1);
    assert(event == 0);
    assert(strim_gpu_event_record(device, 1) == -1);
    assert(strim_gpu_event_query(1) == -1);
    assert(strim_gpu_event_elapsed(1, 2, &ns) == -1);
    strim_gpu_event_destroy(1);
    assert(g_call_count == 0);

    av_buffer_unref(&device);
    assert(g_device_free_count == 1);
}

int main(void)
{
    test_create_record_query_bracket_context_and_results();
    test_record_uses_handle_context_and_passed_stream();
    test_elapsed_uses_start_context_and_preserves_error();
    test_destroy_is_exactly_once_and_unrefs_cloned_device();
    test_create_error_paths_pop_and_unref_clone();
    test_record_and_destroy_driver_errors_still_pop();
    test_elapsed_invalid_handles_are_safe();
    test_unavailable_driver_fails_closed();
    puts("gpu_timing_test: ok");
    return 0;
}
