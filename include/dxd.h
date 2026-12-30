/*
 * dxdirect C ABI.
 *
 * This header is the boundary between the C++ Direct3D/Vulkan frontends and
 * the Rust native core. Handles are opaque to callers. Every function returns
 * a dxd_status; functions that produce values take out-pointers. On failure the
 * thread-local message from dxd_last_error() describes the error until the
 * next dxd_* call on the same thread.
 *
 * Threading: a device may be used from multiple threads. A command list is not
 * thread-safe; record it on one thread, then submit it.
 */
#ifndef DXD_H
#define DXD_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define DXD_ABI_VERSION 3u

typedef enum dxd_status {
  DXD_OK = 0,
  DXD_ERR_UNSUPPORTED = -1,
  DXD_ERR_INVALID_ARGUMENT = -2,
  DXD_ERR_OUT_OF_MEMORY = -3,
  DXD_ERR_DEVICE_LOST = -4,
  DXD_ERR_BACKEND = -5,
  DXD_ERR_PANIC = -6,
} dxd_status;

typedef enum dxd_backend_kind {
  DXD_BACKEND_MOCK = 0,
  DXD_BACKEND_AGX = 1,
  DXD_BACKEND_NVIDIA_RM = 2,
  DXD_BACKEND_AMD_DRM = 3,
  DXD_BACKEND_INTEL_DRM = 4,
  DXD_BACKEND_MSM_DRM = 5,
  DXD_BACKEND_ADRENO_KGSL = 6,
  DXD_BACKEND_MALI_KBASE = 7,
  DXD_BACKEND_POWERVR = 8,
} dxd_backend_kind;

typedef enum dxd_buffer_usage {
  DXD_BUFFER_USAGE_COPY_SRC = 1u << 0,
  DXD_BUFFER_USAGE_COPY_DST = 1u << 1,
  DXD_BUFFER_USAGE_SHADER_READ = 1u << 2,
  DXD_BUFFER_USAGE_SHADER_WRITE = 1u << 3,
  DXD_BUFFER_USAGE_HOST_VISIBLE = 1u << 4,
} dxd_buffer_usage;

typedef enum dxd_shader_stage {
  DXD_STAGE_VERTEX = 0,
  DXD_STAGE_HULL = 1,
  DXD_STAGE_DOMAIN = 2,
  DXD_STAGE_GEOMETRY = 3,
  DXD_STAGE_PIXEL = 4,
  DXD_STAGE_COMPUTE = 5,
} dxd_shader_stage;

typedef enum dxd_shader_source_kind {
  DXD_SHADER_DXBC = 0,
  DXD_SHADER_DXIL = 1,
  DXD_SHADER_SPIRV = 2,
} dxd_shader_source_kind;

typedef enum dxd_texture_format {
  DXD_FORMAT_R8G8B8A8_UNORM = 0,
  DXD_FORMAT_R32G32B32A32_FLOAT = 1,
  DXD_FORMAT_D32_FLOAT = 2,
} dxd_texture_format;

typedef enum dxd_texture_usage {
  DXD_TEXTURE_USAGE_COPY_SRC = 1u << 0,
  DXD_TEXTURE_USAGE_COPY_DST = 1u << 1,
  DXD_TEXTURE_USAGE_SHADER_READ = 1u << 2,
  DXD_TEXTURE_USAGE_SHADER_WRITE = 1u << 3,
  DXD_TEXTURE_USAGE_RENDER_TARGET = 1u << 4,
} dxd_texture_usage;

typedef enum dxd_binding_kind {
  DXD_BINDING_BUFFER = 0,
  DXD_BINDING_TEXTURE = 1,
} dxd_binding_kind;

typedef enum dxd_index_format {
  DXD_INDEX_FORMAT_U16 = 0,
  DXD_INDEX_FORMAT_U32 = 1,
} dxd_index_format;

/* Graphics pipeline lowering state (ABI v3.4). Enum values are ABI. */
typedef enum dxd_vertex_format {
  DXD_VERTEX_FORMAT_FLOAT32X2 = 0,
  DXD_VERTEX_FORMAT_FLOAT32X3 = 1,
  DXD_VERTEX_FORMAT_FLOAT32X4 = 2,
  DXD_VERTEX_FORMAT_UINT32X1 = 3,
  DXD_VERTEX_FORMAT_UINT32X2 = 4,
  DXD_VERTEX_FORMAT_UINT32X3 = 5,
  DXD_VERTEX_FORMAT_UINT32X4 = 6,
  DXD_VERTEX_FORMAT_SINT32X1 = 7,
  DXD_VERTEX_FORMAT_SINT32X2 = 8,
  DXD_VERTEX_FORMAT_SINT32X3 = 9,
  DXD_VERTEX_FORMAT_SINT32X4 = 10,
  DXD_VERTEX_FORMAT_UNORM8X4 = 11,
  DXD_VERTEX_FORMAT_SNORM8X4 = 12,
  DXD_VERTEX_FORMAT_UNORM16X2 = 13,
  DXD_VERTEX_FORMAT_UNORM16X4 = 14,
  DXD_VERTEX_FORMAT_FLOAT16X2 = 15,
  DXD_VERTEX_FORMAT_FLOAT16X4 = 16,
} dxd_vertex_format;

typedef enum dxd_input_classification {
  DXD_INPUT_PER_VERTEX = 0,
  DXD_INPUT_PER_INSTANCE = 1,
} dxd_input_classification;

typedef enum dxd_topology_type {
  DXD_TOPOLOGY_TYPE_POINT = 0,
  DXD_TOPOLOGY_TYPE_LINE = 1,
  DXD_TOPOLOGY_TYPE_TRIANGLE = 2,
  DXD_TOPOLOGY_TYPE_PATCH = 3,
} dxd_topology_type;

typedef enum dxd_fill_mode {
  DXD_FILL_WIREFRAME = 0,
  DXD_FILL_SOLID = 1,
} dxd_fill_mode;

typedef enum dxd_cull_mode {
  DXD_CULL_NONE = 0,
  DXD_CULL_FRONT = 1,
  DXD_CULL_BACK = 2,
} dxd_cull_mode;

typedef enum dxd_compare_op {
  DXD_COMPARE_NEVER = 0,
  DXD_COMPARE_LESS = 1,
  DXD_COMPARE_EQUAL = 2,
  DXD_COMPARE_LESS_EQUAL = 3,
  DXD_COMPARE_GREATER = 4,
  DXD_COMPARE_NOT_EQUAL = 5,
  DXD_COMPARE_GREATER_EQUAL = 6,
  DXD_COMPARE_ALWAYS = 7,
} dxd_compare_op;

#define DXD_MAX_RENDER_TARGETS 8u
#define DXD_MAX_VERTEX_INPUT_ELEMENTS 16u

typedef struct dxd_vertex_input_element {
  uint32_t slot;
  uint32_t offset;
  int32_t format;         /* dxd_vertex_format */
  int32_t classification; /* dxd_input_classification */
  uint32_t instance_step_rate;
} dxd_vertex_input_element;

/* Full graphics pipeline description (ABI v3.4). `layout`, `vertex_shader`
 * and optional `pixel_shader` (0 = none) identify the base pipeline; the
 * remaining fields carry output formats and fixed-function state a hardware
 * backend lowers. `sample_count` 0 is treated as 1. `depth_format` is a
 * dxd_texture_format or -1 for none. */
typedef struct dxd_graphics_pipeline_desc {
  uint64_t layout;
  uint64_t vertex_shader;
  uint64_t pixel_shader;
  int32_t topology_type; /* dxd_topology_type */
  uint32_t sample_count;
  int32_t fill_mode;     /* dxd_fill_mode */
  int32_t cull_mode;     /* dxd_cull_mode */
  uint32_t front_ccw;
  uint32_t depth_clip;
  uint32_t alpha_to_coverage;
  uint32_t blend_enable_mask;
  uint32_t num_render_targets;
  int32_t render_target_formats[DXD_MAX_RENDER_TARGETS]; /* dxd_texture_format */
  uint32_t render_target_write_mask[DXD_MAX_RENDER_TARGETS];
  int32_t depth_format;
  uint32_t depth_enable;
  uint32_t depth_write;
  int32_t depth_compare; /* dxd_compare_op */
  uint32_t num_input_elements;
  dxd_vertex_input_element input_elements[DXD_MAX_VERTEX_INPUT_ELEMENTS];
} dxd_graphics_pipeline_desc;

typedef struct dxd_viewport {
  float x;
  float y;
  float width;
  float height;
  float min_depth;
  float max_depth;
} dxd_viewport;

typedef struct dxd_rect {
  int32_t left;
  int32_t top;
  int32_t right;
  int32_t bottom;
} dxd_rect;

/* One slot of a descriptor set layout (a D3D12 descriptor table / root
 * descriptor range, or a Vulkan descriptor binding). */
typedef struct dxd_descriptor_slot {
  uint32_t index;
  int32_t kind; /* dxd_binding_kind */
} dxd_descriptor_slot;

/* One filled binding of a descriptor set; `resource` is a buffer or texture
 * handle matching `kind`. */
typedef struct dxd_descriptor_binding {
  uint32_t slot;
  int32_t kind; /* dxd_binding_kind */
  uint64_t resource;
} dxd_descriptor_binding;

/* Opaque handles. Buffer, texture, shader, pipeline, descriptor-layout and
 * descriptor-set handles are 64-bit ids; 0 is never a valid id. */
typedef struct dxd_device dxd_device;
typedef struct dxd_command_list dxd_command_list;
typedef struct dxd_fence dxd_fence; /* ABI v3: D3D12-style timeline fence */

/* Library identity. */
uint32_t dxd_abi_version(void);
const char *dxd_error_string(int32_t status);
const char *dxd_last_error(void);

/* Device lifecycle. kind is a dxd_backend_kind value. */
int32_t dxd_device_create(int32_t kind, dxd_device **out_device);
void dxd_device_destroy(dxd_device *device);
int32_t dxd_device_backend_kind(const dxd_device *device);

/* Buffers. usage is a bitmask of dxd_buffer_usage. */
int32_t dxd_device_create_buffer(dxd_device *device, uint64_t size, uint32_t usage,
                                 uint64_t *out_buffer);
int32_t dxd_device_destroy_buffer(dxd_device *device, uint64_t buffer);
int32_t dxd_device_write_buffer(dxd_device *device, uint64_t buffer, uint64_t offset,
                                const void *data, size_t len);
int32_t dxd_device_read_buffer(const dxd_device *device, uint64_t buffer, uint64_t offset,
                               void *dst, size_t len);

/* CPU mapping of a host-visible buffer (the ID3D12Resource::Map shape). The
 * pointer stays valid until dxd_buffer_unmap or buffer destruction.
 * Backends without a persistent mapping answer DXD_ERR_UNSUPPORTED — fall
 * back to dxd_device_write_buffer/read_buffer there. */
int32_t dxd_buffer_map(const dxd_device *device, uint64_t buffer, uint64_t offset,
                       size_t len, void **out_ptr);
int32_t dxd_buffer_unmap(const dxd_device *device, uint64_t buffer);

/* GPU virtual address of a resource (the ID3D12Resource::
 * GetGPUVirtualAddress shape). The mock backend synthesizes a deterministic
 * nonzero address from the resource id. */
int32_t dxd_buffer_get_gpu_address(const dxd_device *device, uint64_t buffer,
                                   uint64_t *out_address);
int32_t dxd_texture_get_gpu_address(const dxd_device *device, uint64_t texture,
                                    uint64_t *out_address);

/* Textures. format is a dxd_texture_format value; usage is a bitmask of
 * dxd_texture_usage. Textures are single-mip, tightly packed at level 0. */
int32_t dxd_device_create_texture(dxd_device *device, uint32_t width, uint32_t height,
                                  int32_t format, uint32_t usage, uint64_t *out_texture);
int32_t dxd_device_destroy_texture(dxd_device *device, uint64_t texture);

/* Shaders. source_kind is a dxd_shader_source_kind value. */
int32_t dxd_device_create_shader(dxd_device *device, int32_t stage, int32_t source_kind,
                                 const void *bytecode, size_t len, uint64_t *out_shader);
int32_t dxd_device_destroy_shader(dxd_device *device, uint64_t shader);

/* Descriptor sets. A layout is an immutable slot list (may be empty); a set
 * fills a layout's slots with buffers/textures. `slots`/`bindings` may be NULL
 * when count is 0. */
int32_t dxd_device_create_descriptor_set_layout(dxd_device *device,
                                                const dxd_descriptor_slot *slots, size_t count,
                                                uint64_t *out_layout);
int32_t dxd_device_destroy_descriptor_set_layout(dxd_device *device, uint64_t layout);
int32_t dxd_device_create_descriptor_set(dxd_device *device, uint64_t layout,
                                         const dxd_descriptor_binding *bindings, size_t count,
                                         uint64_t *out_set);
int32_t dxd_device_destroy_descriptor_set(dxd_device *device, uint64_t set);

/* Pipelines. layout is a descriptor set layout created on `device`; sets bound
 * while the pipeline draws/dispatches must use that layout. pixel_shader may
 * be 0 for a vertex-only pipeline. */
int32_t dxd_device_create_graphics_pipeline(dxd_device *device, uint64_t layout,
                                            uint64_t vertex_shader, uint64_t pixel_shader,
                                            uint64_t *out_pipeline);
/* ABI v3.4: full graphics PSO (output formats, input layout, topology,
 * raster/blend/depth state). Validation happens in the core. */
int32_t dxd_device_create_graphics_pipeline2(dxd_device *device,
                                             const dxd_graphics_pipeline_desc *desc,
                                             uint64_t *out_pipeline);
int32_t dxd_device_create_compute_pipeline(dxd_device *device, uint64_t layout,
                                           uint64_t compute_shader, uint64_t *out_pipeline);
int32_t dxd_device_destroy_pipeline(dxd_device *device, uint64_t pipeline);

/* Command lists. A list records commands and is submitted without being
 * consumed; destroy it with dxd_cmdlist_destroy. */
int32_t dxd_cmdlist_create(dxd_command_list **out_list);
void dxd_cmdlist_destroy(dxd_command_list *list);
int32_t dxd_cmdlist_set_pipeline(dxd_command_list *list, uint64_t pipeline);
int32_t dxd_cmdlist_copy_buffer(dxd_command_list *list, uint64_t dst, uint64_t dst_offset,
                                uint64_t src, uint64_t src_offset, uint64_t size);
int32_t dxd_cmdlist_copy_buffer_to_texture(dxd_command_list *list, uint64_t buffer,
                                           uint64_t buffer_offset, uint64_t texture);
int32_t dxd_cmdlist_copy_texture_to_buffer(dxd_command_list *list, uint64_t texture,
                                           uint64_t buffer, uint64_t buffer_offset);
int32_t dxd_cmdlist_copy_texture_to_texture(dxd_command_list *list, uint64_t dst, uint64_t src);
int32_t dxd_cmdlist_bind_descriptor_set(dxd_command_list *list, uint64_t set);
int32_t dxd_cmdlist_dispatch(dxd_command_list *list, uint32_t x, uint32_t y, uint32_t z);
int32_t dxd_cmdlist_draw(dxd_command_list *list, uint32_t vertex_count, uint32_t instance_count,
                         uint32_t first_vertex, uint32_t first_instance);

/* Graphics command stream (ABI v3.3): render targets, clears, input assembly,
 * indexed draws, primitive topology and list reset. `targets` may be NULL
 * when count is 0 (unbind all render targets). `color` points to four FLOAT
 * components (RGBA). A `buffer` of 0 in the vertex/index bind functions
 * unbinds the slot. */
int32_t dxd_cmdlist_bind_render_targets(dxd_command_list *list, const uint64_t *targets,
                                        size_t count);
int32_t dxd_cmdlist_clear_render_target(dxd_command_list *list, uint64_t target,
                                        const float color[4]);
int32_t dxd_cmdlist_bind_vertex_buffer(dxd_command_list *list, uint32_t slot, uint64_t buffer,
                                       uint64_t offset, uint32_t stride);
int32_t dxd_cmdlist_bind_index_buffer(dxd_command_list *list, uint64_t buffer, uint64_t offset,
                                      int32_t format);
int32_t dxd_cmdlist_set_primitive_topology(dxd_command_list *list, uint32_t topology);
int32_t dxd_cmdlist_draw_indexed(dxd_command_list *list, uint32_t index_count,
                                 uint32_t instance_count, uint32_t first_index,
                                 int32_t base_vertex, uint32_t first_instance);
int32_t dxd_cmdlist_reset(dxd_command_list *list);

/* Graphics fixed-function state (ABI v3.4): up to 16 viewports / scissor
 * rects per call; a NULL pointer with count 0 clears the list's state. */
int32_t dxd_cmdlist_set_viewports(dxd_command_list *list, const dxd_viewport *viewports,
                                  size_t count);
int32_t dxd_cmdlist_set_scissor_rects(dxd_command_list *list, const dxd_rect *rects,
                                      size_t count);

int32_t dxd_cmdlist_barrier_all(dxd_command_list *list);

/* Queue submission. The queue owns a monotonic timeline fence starting at 0.
 * dxd_device_submit signals the returned value once the GPU retires the list;
 * dxd_device_submit_after also waits for wait_value (> 0) first. */
int32_t dxd_device_submit(dxd_device *device, const dxd_command_list *list,
                          uint64_t *out_signal_value);
int32_t dxd_device_submit_after(dxd_device *device, const dxd_command_list *list,
                                uint64_t wait_value, uint64_t *out_signal_value);
int32_t dxd_device_queue_poll(const dxd_device *device, uint64_t *out_value);
int32_t dxd_device_queue_wait(const dxd_device *device, uint64_t value);

/* ABI v3: D3D12-style fences — a fence is a value on the queue's monotonic
 * timeline. Create with an initial completed value, bind a submission with
 * dxd_fence_signal (ID3D12CommandQueue::Signal), observe with
 * dxd_fence_get_value (GetCompletedValue) and block with dxd_fence_wait
 * (WaitUntilCompleted). SetEventOnCompletion stays frontend-side: poll
 * dxd_fence_get_value and set your own OS event. */
int32_t dxd_fence_create(const dxd_device *device, uint64_t initial,
                         dxd_fence **out_fence);
void dxd_fence_destroy(dxd_fence *fence);
int32_t dxd_fence_signal(dxd_device *device, const dxd_command_list *list,
                         dxd_fence *fence, uint64_t *out_signal_value);
int32_t dxd_fence_get_value(const dxd_device *device, dxd_fence *fence,
                            uint64_t *out_value);
int32_t dxd_fence_wait(const dxd_device *device, dxd_fence *fence);
/* Bind a fence to an existing timeline value without submitting (the
 * ID3D12CommandQueue::Signal shape); frontends pass the value of the most
 * recent submission. */
int32_t dxd_fence_bind(const dxd_device *device, dxd_fence *fence,
                       uint64_t value);

#ifdef __cplusplus
}
#endif

#endif /* DXD_H */

/* ------------------------------------------------------------------ */
/* Compute session ABI (macOS/AGX): the native batch submission path  */
/* (captured G18G setup + dxdirect-authored dispatch stream, trap0).  */
/* Used by the Vulkan ICD for compute execution and self-tests.       */
/* Opaque handle; not thread-safe per handle.                         */
/* ------------------------------------------------------------------ */

typedef struct DxdComputeSession DxdComputeSession;

/* Open: G18G AGX service + captured setup replay. No GPU work. */
int dxd_compute_open(DxdComputeSession **session);

/* Run the built-in 64-dispatch workload once on the GPU and verify the
 * output against the capture's expected bytes. dispatches must be 64
 * (0 means 64); timeout_ms bounds the poll (0 means 5000).
 * Returns DXD_OK on bit-exact GPU output. */
int dxd_compute_run(DxdComputeSession *session, uint32_t dispatches,
                    uint32_t timeout_ms);

/* Copy len bytes from the live GPU-computed output window. */
int dxd_compute_read_output(DxdComputeSession *session, uint8_t *buf,
                            size_t len);

/* Expected output length in bytes (1024 for the captured workload). */
size_t dxd_compute_output_len(const DxdComputeSession *session);

/* Close the session. */
void dxd_compute_close(DxdComputeSession *session);

/* ------------------------------------------------------------------ */
/* Template-engine graphics ABI (macOS/AGX): the replay render path   */
/* behind the Vulkan ICD's graphics submit (NOTES 2026-12-30 carrier  */
/* map). Author one render pass (RT size, clear color, pixel format,  */
/* agx3c-compiled VS/FS machine code, clip-space triangle) into the   */
/* capture template, render it once on the GPU, and read back the     */
/* resolved output view. Opaque handle; not thread-safe.              */
/* ------------------------------------------------------------------ */

typedef struct DxdTemplateSession DxdTemplateSession;

/* Open a template session from a raw capture file (tri_m6.cap shape).
 * No GPU work. Returns 0 on success. */
int dxd_template_open(const char *cap_path, DxdTemplateSession **session);

/* Author one replayed render pass. `format` is VK_FORMAT_B8G8R8A8_UNORM
 * (44) or VK_FORMAT_R8G8B8A8_UNORM (37); `vs`/`vs_len` the agx3c-compiled
 * vertex code (<= 192 bytes); `fs`/`fs_len` the epilog-linked fragment
 * code (<= 128 bytes, NULL keeps the captured FS); `clear`/`verts` are
 * float arrays (4 and 6). Returns 0 on success. */
int dxd_template_author(DxdTemplateSession *session, uint32_t width,
                        uint32_t height, const float *clear, int32_t format,
                        const uint8_t *vs, size_t vs_len, const uint8_t *fs,
                        size_t fs_len, const float *verts);

/* Render the authored pass once (synchronous: execute, fixed 100 ms
 * window, read back) and copy the resolved output view (output heap
 * +0x200) into `buf` (`len` bytes, <= 64 KiB). Returns 0 on success. */
int dxd_template_render_view(DxdTemplateSession *session, uint8_t *buf,
                             size_t len);

/* 1 when `format` maps to a known surface format. */
int dxd_template_format_known(int32_t format);

/* Close the session. */
void dxd_template_close(DxdTemplateSession *session);
