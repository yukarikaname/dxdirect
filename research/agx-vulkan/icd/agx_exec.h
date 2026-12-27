// agx_exec.h - C ABI bridge to the private AGX stack (implemented in
// agx_exec.m, Objective-C).
//
// The bridge encapsulates every P6-verified pattern so the pure-C Vulkan
// layer (agx_icd.c) never touches ObjC runtime details:
//  - private selectors via objc_msgSend for simple-argument methods
//  - @protocol-typed calls for struct-argument methods (manual casts
//    corrupt the ABI - P6 finding)
//  - NO respondsToSelector guards on AGXG18GFamily* encoder objects (the
//    classes lie - P6 finding)
//  - commit-only lifecycle (commit schedules the internal submission;
//    manual submit double-submits and trips an assertion - P6 finding)
//
// Ownership: returned objects are +1 and intentionally leaked (skeleton
// policy: no teardown paths yet).
#ifndef AGX_EXEC_H
#define AGX_EXEC_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Bootstrap the AGX stack through public Metal (once). Returns the
// MTLDevice object (AGXG18GDevice on M6) or NULL.
void *agx_exec_bootstrap(void);

// Public-queue bootstrap on the device (T2-verified path; bare-init
// queues SEGV in the encoder HAL context). Returns the queue object.
void *agx_exec_new_queue(void *dev);

// Private-selector allocations.
// Shared-storage-only options (Read|Write usage bits trip
// "Invalid cacheMode 3" inside the private buffer init).
void *agx_exec_new_buffer(void *dev, uint64_t length);
// fmt: 0 = BGRA8Unorm (only format wired so far).
void *agx_exec_new_texture(void *dev, uint32_t w, uint32_t h, uint32_t fmt);
// Private command buffer on a queue object from agx_exec_new_queue.
void *agx_exec_new_command_buffer(void *queue);

// Encoder operations (P6-verified; never guard these with
// respondsToSelector - the encoder classes lie about it).
void agx_exec_render_clear(void *cb, void *tex, float r, float g, float b,
                           float a);
void agx_exec_blit_copy(void *cb, void *tex, void *buf, uint64_t offset,
                        uint64_t bytesPerRow, uint64_t bytesPerImage,
                        uint32_t w, uint32_t h);

// Lifecycle: commit-only (commit schedules the internal submission).
void agx_exec_commit(void *cb);
void agx_exec_wait(void *cb);

// Accessors.
void *agx_exec_buffer_contents(void *buf);
const char *agx_exec_class_name(void *obj);

// Compute path (Part 3). Pipeline compilation goes through public Metal
// (MSL source -> library -> compute pipeline state); the dispatch itself
// runs on the private compute encoder (protocol-typed call, single atomic
// operation - one encoder lifecycle per dispatch, no cross-call state).
void *agx_exec_new_compute_pipeline_msl(void *dev, const char *source,
                                        const char *entry);
void agx_exec_compute_dispatch(void *cb, void *pso, void *buf,
                               uint64_t offset, uint32_t index, uint32_t x,
                               uint32_t y, uint32_t z);

// Buffer-to-buffer copy via the private blit encoder
// (copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size: - all
// scalar args; still routed through the protocol-typed bridge for
// consistency with the P6 findings).
void agx_exec_blit_copy_buffers(void *cb, void *src, uint64_t srcOffset,
                                void *dst, uint64_t dstOffset,
                                uint64_t size);

#ifdef __cplusplus
}
#endif
#endif // AGX_EXEC_H
