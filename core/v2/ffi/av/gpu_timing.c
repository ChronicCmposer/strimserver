/*
 * CUDA driver-API event timing.  No libcudart; libcuda.so.1 is dlopen()ed at
 * first use.  Every per-frame call is non-blocking: `query`/`elapsed` never
 * call cuEventSynchronize.
 */
#include "../gpu_timing.h"

#include <dlfcn.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_cuda.h>

#ifndef STRIM_GPU_TIMING_TESTING
typedef struct StrimGpuDriverApi {
    CUresult (*event_create)(CUevent *, unsigned int);
    CUresult (*event_record)(CUevent, CUstream);
    CUresult (*event_query)(CUevent);
    CUresult (*event_synchronize)(CUevent);
    CUresult (*event_elapsed_time)(float *, CUevent, CUevent);
    CUresult (*event_destroy)(CUevent);
    CUresult (*ctx_push_current)(CUcontext);
    CUresult (*ctx_pop_current)(CUcontext *);
} StrimGpuDriverApi;
#endif

typedef struct StrimGpuEvent {
    CUevent event;
    AVBufferRef *device_ref;
    int refs;
    struct StrimGpuEvent *next;
} StrimGpuEvent;

static StrimGpuDriverApi g_api;
#ifndef STRIM_GPU_TIMING_TESTING
static void *g_cuda;
static int g_loaded;
#endif
static StrimGpuEvent *g_events;
static volatile int g_events_lock;

static void lock_events(void)
{
    while (__atomic_test_and_set(&g_events_lock, __ATOMIC_ACQUIRE))
        ;
}

static void unlock_events(void)
{
    __atomic_clear(&g_events_lock, __ATOMIC_RELEASE);
}

static void load_cuda(void)
{
#ifdef STRIM_GPU_TIMING_TESTING
    return;
#else
    if (g_loaded)
        return;
    g_loaded = 1;
    g_cuda = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!g_cuda)
        return;
    g_api.event_create =
        (CUresult (*)(CUevent *, unsigned int))dlsym(g_cuda, "cuEventCreate");
    g_api.event_record =
        (CUresult (*)(CUevent, CUstream))dlsym(g_cuda, "cuEventRecord");
    g_api.event_query =
        (CUresult (*)(CUevent))dlsym(g_cuda, "cuEventQuery");
    g_api.event_synchronize =
        (CUresult (*)(CUevent))dlsym(g_cuda, "cuEventSynchronize");
    g_api.event_elapsed_time =
        (CUresult (*)(float *, CUevent, CUevent))dlsym(g_cuda,
                                                        "cuEventElapsedTime");
    g_api.event_destroy =
        (CUresult (*)(CUevent))dlsym(g_cuda, "cuEventDestroy");
    g_api.ctx_push_current =
        (CUresult (*)(CUcontext))dlsym(g_cuda, "cuCtxPushCurrent");
    g_api.ctx_pop_current =
        (CUresult (*)(CUcontext *))dlsym(g_cuda, "cuCtxPopCurrent");
#endif
}

#ifdef STRIM_GPU_TIMING_TESTING
void strim_gpu_test_set_driver_api(const StrimGpuDriverApi *api)
{
    if (api)
        g_api = *api;
    else
        memset(&g_api, 0, sizeof(g_api));
}

void strim_gpu_test_reset_driver_api(void)
{
    memset(&g_api, 0, sizeof(g_api));
}
#endif

int strim_gpu_available(void)
{
    load_cuda();
    return g_api.event_create && g_api.event_record && g_api.event_query &&
           g_api.event_elapsed_time && g_api.event_destroy &&
           g_api.ctx_push_current && g_api.ctx_pop_current;
}

static AVCUDADeviceContext *cuda_device(AVBufferRef *device_ref)
{
    AVHWDeviceContext *device;
    if (!device_ref || !device_ref->data)
        return NULL;
    device = (AVHWDeviceContext *)device_ref->data;
    if (device->type != AV_HWDEVICE_TYPE_CUDA)
        return NULL;
    return (AVCUDADeviceContext *)device->hwctx;
}

static int push_context(AVCUDADeviceContext *cuda)
{
    CUresult rc;
    if (!g_api.ctx_push_current || !cuda || !cuda->cuda_ctx)
        return -1;
    rc = g_api.ctx_push_current(cuda->cuda_ctx);
    return rc == CUDA_SUCCESS ? 0 : (int)rc;
}

static void pop_context(void)
{
    CUcontext ignored = NULL;
    if (g_api.ctx_pop_current)
        g_api.ctx_pop_current(&ignored);
}

static StrimGpuEvent *acquire_event(uint64_t handle)
{
    StrimGpuEvent *target = (StrimGpuEvent *)(uintptr_t)handle;
    StrimGpuEvent *it;
    if (!handle)
        return NULL;
    lock_events();
    for (it = g_events; it; it = it->next) {
        if (it == target) {
            it->refs++;
            unlock_events();
            return it;
        }
    }
    unlock_events();
    return NULL;
}

static StrimGpuEvent *unlink_event(uint64_t handle)
{
    StrimGpuEvent *target = (StrimGpuEvent *)(uintptr_t)handle;
    StrimGpuEvent **link;
    if (!handle)
        return NULL;
    lock_events();
    for (link = &g_events; *link; link = &(*link)->next) {
        if (*link == target) {
            *link = target->next;
            target->next = NULL;
            unlock_events();
            return target;
        }
    }
    unlock_events();
    return NULL;
}

static void release_event_ref(StrimGpuEvent *event)
{
    int last;
    if (!event)
        return;
    lock_events();
    last = --event->refs == 0;
    unlock_events();
    if (!last)
        return;
    if (event->event) {
        AVCUDADeviceContext *cuda = cuda_device(event->device_ref);
        if (cuda && push_context(cuda) == 0) {
            if (g_api.event_destroy)
                g_api.event_destroy(event->event);
            pop_context();
        }
    }
    if (event->device_ref)
        av_buffer_unref(&event->device_ref);
    free(event);
}

int strim_gpu_event_create(AVBufferRef *device_ref, uint64_t *out_event)
{
    CUevent cuda_event = NULL;
    AVCUDADeviceContext *cuda;
    StrimGpuEvent *wrapper;
    AVBufferRef *held_ref;
    CUresult rc;

    if (!out_event || !strim_gpu_available())
        return -1;
    cuda = cuda_device(device_ref);
    if (!cuda || !cuda->cuda_ctx)
        return -1;
    held_ref = av_buffer_ref(device_ref);
    if (!held_ref)
        return -1;
    wrapper = (StrimGpuEvent *)calloc(1, sizeof(*wrapper));
    if (!wrapper) {
        av_buffer_unref(&held_ref);
        return -1;
    }
    if (push_context(cuda) != 0) {
        av_buffer_unref(&held_ref);
        free(wrapper);
        return -1;
    }
    rc = g_api.event_create(&cuda_event, 0 /* CU_EVENT_DEFAULT */);
    pop_context();
    if (rc != CUDA_SUCCESS || !cuda_event) {
        av_buffer_unref(&held_ref);
        free(wrapper);
        return rc != CUDA_SUCCESS ? (int)rc : -1;
    }
    wrapper->event = cuda_event;
    wrapper->device_ref = held_ref;
    wrapper->refs = 1;
    lock_events();
    wrapper->next = g_events;
    g_events = wrapper;
    unlock_events();
    *out_event = (uint64_t)(uintptr_t)wrapper;
    return 0;
}

int strim_gpu_event_record(AVBufferRef *device_ref, uint64_t event)
{
    StrimGpuEvent *wrapper;
    AVCUDADeviceContext *stream_device;
    AVCUDADeviceContext *cuda;
    CUresult rc;

    if (!event || !strim_gpu_available())
        return -1;
    stream_device = cuda_device(device_ref);
    if (!stream_device)
        return -1;
    wrapper = acquire_event(event);
    if (!wrapper)
        return -1;
    cuda = cuda_device(wrapper->device_ref);
    if (!cuda || push_context(cuda) != 0) {
        release_event_ref(wrapper);
        return -1;
    }
    /* Read .stream at record time; it is NULL on a default-context build and
     * libcuda interprets NULL as the legacy default stream. */
    rc = g_api.event_record(wrapper->event, (CUstream)stream_device->stream);
    pop_context();
    release_event_ref(wrapper);
    return (int)rc;
}

int strim_gpu_event_query(uint64_t event)
{
    StrimGpuEvent *wrapper;
    AVCUDADeviceContext *cuda;
    CUresult rc;

    if (!event || !strim_gpu_available())
        return -1;
    wrapper = acquire_event(event);
    if (!wrapper)
        return -1;
    cuda = cuda_device(wrapper->device_ref);
    if (!cuda || push_context(cuda) != 0) {
        release_event_ref(wrapper);
        return -1;
    }
    rc = g_api.event_query(wrapper->event);
    pop_context();
    release_event_ref(wrapper);
    if (rc == CUDA_SUCCESS)
        return 0;
    if (rc == CUDA_ERROR_NOT_READY)
        return 1;
    return (int)rc;
}

int strim_gpu_event_elapsed(uint64_t start, uint64_t end, uint64_t *out_ns)
{
    StrimGpuEvent *start_event;
    StrimGpuEvent *end_event;
    AVCUDADeviceContext *cuda;
    float ms = 0.0f;
    CUresult rc;

    if (!start || !end || !out_ns || !strim_gpu_available())
        return -1;
    start_event = acquire_event(start);
    if (!start_event)
        return -1;
    end_event = acquire_event(end);
    if (!end_event) {
        release_event_ref(start_event);
        return -1;
    }
    cuda = cuda_device(start_event->device_ref);
    if (!cuda || push_context(cuda) != 0) {
        release_event_ref(end_event);
        release_event_ref(start_event);
        return -1;
    }
    rc = g_api.event_elapsed_time(&ms, start_event->event, end_event->event);
    pop_context();
    release_event_ref(end_event);
    release_event_ref(start_event);
    if (rc != CUDA_SUCCESS)
        return (int)rc;
    *out_ns = (uint64_t)((double)ms * 1000000.0);
    return 0;
}

void strim_gpu_event_destroy(uint64_t event)
{
    StrimGpuEvent *wrapper;
    if (!event)
        return;
    wrapper = unlink_event(event);
    if (!wrapper)
        return;
    release_event_ref(wrapper);
}
