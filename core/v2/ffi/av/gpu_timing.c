/*
 * CUDA driver-API event timing.  No libcudart; libcuda.so.1 is dlopen()ed at
 * first use.  Every per-frame call is non-blocking: `query`/`elapsed` never
 * call cuEventSynchronize.
 */
#include "../gpu_timing.h"

#include <dlfcn.h>
#include <stddef.h>

#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_cuda.h>

typedef CUresult (*cuEventCreate_fn)(CUevent *, unsigned int);
typedef CUresult (*cuEventRecord_fn)(CUevent, CUstream);
typedef CUresult (*cuEventQuery_fn)(CUevent);
typedef CUresult (*cuEventSynchronize_fn)(CUevent);
typedef CUresult (*cuEventElapsedTime_fn)(float *, CUevent, CUevent);
typedef CUresult (*cuEventDestroy_fn)(CUevent);
typedef CUresult (*cuCtxPushCurrent_fn)(CUcontext);
typedef CUresult (*cuCtxPopCurrent_fn)(CUcontext *);

static void *g_cuda;
static cuEventCreate_fn p_cuEventCreate;
static cuEventRecord_fn p_cuEventRecord;
static cuEventQuery_fn p_cuEventQuery;
static cuEventSynchronize_fn p_cuEventSynchronize;
static cuEventElapsedTime_fn p_cuEventElapsedTime;
static cuEventDestroy_fn p_cuEventDestroy;
static cuCtxPushCurrent_fn p_cuCtxPushCurrent;
static cuCtxPopCurrent_fn p_cuCtxPopCurrent;
static int g_loaded;

static void load_cuda(void)
{
    if (g_loaded)
        return;
    g_loaded = 1;
    g_cuda = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!g_cuda)
        return;
    p_cuEventCreate = (cuEventCreate_fn)dlsym(g_cuda, "cuEventCreate");
    p_cuEventRecord = (cuEventRecord_fn)dlsym(g_cuda, "cuEventRecord");
    p_cuEventQuery = (cuEventQuery_fn)dlsym(g_cuda, "cuEventQuery");
    p_cuEventSynchronize =
        (cuEventSynchronize_fn)dlsym(g_cuda, "cuEventSynchronize");
    p_cuEventElapsedTime =
        (cuEventElapsedTime_fn)dlsym(g_cuda, "cuEventElapsedTime");
    p_cuEventDestroy = (cuEventDestroy_fn)dlsym(g_cuda, "cuEventDestroy");
    p_cuCtxPushCurrent = (cuCtxPushCurrent_fn)dlsym(g_cuda, "cuCtxPushCurrent");
    p_cuCtxPopCurrent = (cuCtxPopCurrent_fn)dlsym(g_cuda, "cuCtxPopCurrent");
}

int strim_gpu_available(void)
{
    load_cuda();
    return p_cuEventCreate && p_cuEventRecord && p_cuEventQuery &&
           p_cuEventElapsedTime && p_cuEventDestroy && p_cuCtxPushCurrent &&
           p_cuCtxPopCurrent;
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

static void push_ctx(AVCUDADeviceContext *cuda)
{
    if (p_cuCtxPushCurrent && cuda && cuda->cuda_ctx)
        p_cuCtxPushCurrent(cuda->cuda_ctx);
}

static void pop_ctx(void)
{
    CUcontext ignored = NULL;
    if (p_cuCtxPopCurrent)
        p_cuCtxPopCurrent(&ignored);
}

int strim_gpu_event_create(AVBufferRef *device_ref, uint64_t *out_event)
{
    CUevent event = NULL;
    AVCUDADeviceContext *cuda;
    CUresult rc;
    if (!out_event)
        return -1;
    if (!strim_gpu_available())
        return -1;
    cuda = cuda_device(device_ref);
    if (!cuda)
        return -1;
    push_ctx(cuda);
    rc = p_cuEventCreate(&event, 0 /* CU_EVENT_DEFAULT */);
    pop_ctx();
    if (rc != CUDA_SUCCESS)
        return (int)rc;
    *out_event = (uint64_t)(uintptr_t)event;
    return 0;
}

int strim_gpu_event_record(AVBufferRef *device_ref, uint64_t event)
{
    AVCUDADeviceContext *cuda;
    CUresult rc;
    if (!event)
        return -1;
    if (!strim_gpu_available())
        return -1;
    cuda = cuda_device(device_ref);
    if (!cuda)
        return -1;
    push_ctx(cuda);
    /* Read .stream at record time; it is NULL on a default-context build and
     * libcuda interprets NULL as the legacy default stream. */
    rc = p_cuEventRecord((CUevent)(uintptr_t)event, (CUstream)cuda->stream);
    pop_ctx();
    return (int)rc;
}

int strim_gpu_event_query(uint64_t event)
{
    CUresult rc;
    if (!event || !strim_gpu_available())
        return -1;
    rc = p_cuEventQuery((CUevent)(uintptr_t)event);
    if (rc == CUDA_SUCCESS)
        return 0;
    if (rc == CUDA_ERROR_NOT_READY)
        return 1;
    return (int)rc;
}

int strim_gpu_event_elapsed(uint64_t start, uint64_t end, uint64_t *out_ns)
{
    float ms = 0.0f;
    CUresult rc;
    if (!start || !end || !out_ns || !strim_gpu_available())
        return -1;
    rc = p_cuEventElapsedTime(&ms, (CUevent)(uintptr_t)start,
                              (CUevent)(uintptr_t)end);
    if (rc != CUDA_SUCCESS)
        return (int)rc;
    *out_ns = (uint64_t)((double)ms * 1000000.0);
    return 0;
}

void strim_gpu_event_destroy(uint64_t event)
{
    if (!event || !strim_gpu_available())
        return;
    p_cuEventDestroy((CUevent)(uintptr_t)event);
}
