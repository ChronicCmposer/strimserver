/*
 * CUDA stream event timing shim.
 *
 * The v2 binary does not link libcudart.  This file dlopen()s libcuda.so.1
 * (injected by CDI) and resolves the driver-API entry points it needs.
 * Event handles are opaque uint64_t values owned by the caller.  Each handle
 * owns its CUevent and a cloned AVBufferRef to the device context, so every
 * event API can push/pop the owning CUDA context around the driver call.
 * `record` reads the current AVCUDADeviceContext.stream at call time.
 */
#ifndef STRIM_GPU_TIMING_H
#define STRIM_GPU_TIMING_H

#include <stdint.h>

#include <libavutil/buffer.h>

#ifdef STRIM_GPU_TIMING_TESTING
#include <cuda.h>
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* 1 when libcuda.so.1 and every required symbol resolved. */
int strim_gpu_available(void);

/* Create an event for `device_ref` (an AV_HWDEVICE_TYPE_CUDA buffer ref). */
int strim_gpu_event_create(AVBufferRef *device_ref, uint64_t *out_event);

/* Record `event` on `device_ref`'s current stream. */
int strim_gpu_event_record(AVBufferRef *device_ref, uint64_t event);

/* 0 = complete, 1 = not ready, negative = CUDA error. Never synchronizes. */
int strim_gpu_event_query(uint64_t event);

/* Elapsed nanoseconds between two completed events. */
int strim_gpu_event_elapsed(uint64_t start, uint64_t end, uint64_t *out_ns);

void strim_gpu_event_destroy(uint64_t event);

#ifdef STRIM_GPU_TIMING_TESTING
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

void strim_gpu_test_set_driver_api(const StrimGpuDriverApi *api);
void strim_gpu_test_reset_driver_api(void);
#endif

#ifdef __cplusplus
}
#endif

#endif /* STRIM_GPU_TIMING_H */
