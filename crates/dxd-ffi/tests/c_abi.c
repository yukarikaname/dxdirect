/* C smoke test for include/dxd.h against the mock backend. */
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "dxd.h"

static int failures = 0;

#define CHECK(cond)                                                          \
  do {                                                                       \
    if (!(cond)) {                                                           \
      fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond);        \
      failures++;                                                            \
    }                                                                        \
  } while (0)

int main(void) {
  CHECK(dxd_abi_version() == DXD_ABI_VERSION);
  CHECK(strcmp(dxd_error_string(DXD_ERR_UNSUPPORTED), "unsupported") == 0);

  dxd_device *device = NULL;
  CHECK(dxd_device_create(DXD_BACKEND_MOCK, &device) == DXD_OK);
  CHECK(device != NULL);
  CHECK(dxd_device_backend_kind(device) == DXD_BACKEND_MOCK);

  const uint32_t host_usage =
      DXD_BUFFER_USAGE_COPY_SRC | DXD_BUFFER_USAGE_COPY_DST |
      DXD_BUFFER_USAGE_HOST_VISIBLE;

#if defined(__APPLE__) && defined(__aarch64__)
  /* On Apple Silicon the AGX backend is real: open the GPU and round-trip
   * a buffer through actual AGXAccelerator BO memory. */
  dxd_device *agx = NULL;
  CHECK(dxd_device_create(DXD_BACKEND_AGX, &agx) == DXD_OK);
  CHECK(agx != NULL);
  CHECK(dxd_device_backend_kind(agx) == DXD_BACKEND_AGX);
  uint64_t abuf = 0;
  CHECK(dxd_device_create_buffer(agx, 256, host_usage, &abuf) == DXD_OK);
  CHECK(abuf != 0);
  CHECK(dxd_device_write_buffer(agx, abuf, 4, "dxdirect", 8) == DXD_OK);
  char aout[9] = {0};
  CHECK(dxd_device_read_buffer(agx, abuf, 4, aout, 8) == DXD_OK);
  CHECK(memcmp(aout, "dxdirect", 8) == 0);
  uint64_t ava = 0;
  CHECK(dxd_buffer_get_gpu_address(agx, abuf, &ava) == DXD_OK);
  CHECK(ava != 0);
  CHECK(dxd_device_destroy_buffer(agx, abuf) == DXD_OK);

  /* The full D3D12-shaped flow on the real GPU: copy command -> submit ->
   * fence wait -> readback. The 8-byte float-granular copy takes the
   * backend's GPU path (native session, region staging, replayed kernel). */
  uint64_t asrc = 0, adst = 0;
  CHECK(dxd_device_create_buffer(agx, 64, host_usage, &asrc) == DXD_OK);
  CHECK(dxd_device_create_buffer(agx, 64, host_usage, &adst) == DXD_OK);
  CHECK(dxd_device_write_buffer(agx, asrc, 8, "dxd-gpu", 8) == DXD_OK);
  dxd_command_list *alist = NULL;
  CHECK(dxd_cmdlist_create(&alist) == DXD_OK);
  CHECK(dxd_cmdlist_copy_buffer(alist, adst, 8, asrc, 8, 8) == DXD_OK);
  CHECK(dxd_cmdlist_barrier_all(alist) == DXD_OK);
  uint64_t aval = 0;
  CHECK(dxd_device_submit(agx, alist, &aval) == DXD_OK);
  CHECK(aval >= 1);
  CHECK(dxd_device_queue_wait(agx, aval) == DXD_OK);
  char aout2[9] = {0};
  CHECK(dxd_device_read_buffer(agx, adst, 8, aout2, 8) == DXD_OK);
  CHECK(memcmp(aout2, "dxd-gpu", 8) == 0);
  dxd_cmdlist_destroy(alist);
  CHECK(dxd_device_destroy_buffer(agx, asrc) == DXD_OK);
  CHECK(dxd_device_destroy_buffer(agx, adst) == DXD_OK);

  dxd_device_destroy(agx);
#else
  /* Backends not implemented on this platform must fail cleanly. */
  dxd_device *agx = (dxd_device *)0x1;
  CHECK(dxd_device_create(DXD_BACKEND_AGX, &agx) == DXD_ERR_UNSUPPORTED);
  CHECK(agx == NULL);
  CHECK(dxd_last_error()[0] != '\0');
#endif
  uint64_t src = 0, dst = 0;
  CHECK(dxd_device_create_buffer(device, 16, host_usage, &src) == DXD_OK);
  CHECK(dxd_device_create_buffer(device, 16, host_usage, &dst) == DXD_OK);
  CHECK(src != 0 && dst != 0);

  const char payload[9] = "dxdirect";
  CHECK(dxd_device_write_buffer(device, src, 4, payload, 8) == DXD_OK);

  dxd_command_list *list = NULL;
  CHECK(dxd_cmdlist_create(&list) == DXD_OK);
  CHECK(dxd_cmdlist_copy_buffer(list, dst, 8, src, 4, 8) == DXD_OK);
  CHECK(dxd_cmdlist_barrier_all(list) == DXD_OK);
  CHECK(dxd_cmdlist_copy_buffer(list, src, 0, dst, 8, 4) == DXD_OK);

  uint64_t value = 0;
  CHECK(dxd_device_submit(device, list, &value) == DXD_OK);
  CHECK(value == 1);
  uint64_t polled = 0;
  CHECK(dxd_device_queue_poll(device, &polled) == DXD_OK);
  CHECK(polled == 1);
  CHECK(dxd_device_queue_wait(device, value) == DXD_OK);

  char out[9] = {0};
  CHECK(dxd_device_read_buffer(device, dst, 8, out, 8) == DXD_OK);
  CHECK(memcmp(out, "dxdirect", 8) == 0);
  char head[5] = {0};
  CHECK(dxd_device_read_buffer(device, src, 0, head, 4) == DXD_OK);
  CHECK(memcmp(head, "dxdi", 4) == 0);

  /* CPU mapping (the ID3D12Resource::Map shape). */
  void *mapped = NULL;
  CHECK(dxd_buffer_map(device, src, 4, 8, &mapped) == DXD_OK);
  CHECK(mapped != NULL);
  CHECK(memcmp(mapped, "dxdirect", 8) == 0);
  CHECK(dxd_buffer_unmap(device, src) == DXD_OK);
  CHECK(dxd_buffer_map(device, src, 0, 16, NULL) == DXD_ERR_INVALID_ARGUMENT);

  /* GPU virtual addresses (ID3D12Resource::GetGPUVirtualAddress shape). */
  uint64_t va_src = 0, va_dst = 0, va_again = 0;
  CHECK(dxd_buffer_get_gpu_address(device, src, &va_src) == DXD_OK);
  CHECK(dxd_buffer_get_gpu_address(device, dst, &va_dst) == DXD_OK);
  CHECK(dxd_buffer_get_gpu_address(device, src, &va_again) == DXD_OK);
  CHECK(va_src != 0 && va_dst != 0 && va_src != va_dst && va_src == va_again);
  CHECK(va_src >= (1ull << 40));
  CHECK(dxd_buffer_get_gpu_address(device, 0xDEAD, &va_src) == DXD_ERR_INVALID_ARGUMENT);

  /* Validation errors are reported, not panics. */
  CHECK(dxd_cmdlist_copy_buffer(list, dst, 0, src, 0, 0) ==
        DXD_ERR_INVALID_ARGUMENT);
  CHECK(strstr(dxd_last_error(), "copy size") != NULL);
  CHECK(dxd_device_submit(NULL, list, &value) == DXD_ERR_INVALID_ARGUMENT);

  CHECK(dxd_device_create_buffer(device, 0, host_usage, &src) ==
        DXD_ERR_INVALID_ARGUMENT);

  /* Empty descriptor layout: pipelines and sets that bind nothing. */
  uint64_t layout_empty = 0;
  CHECK(dxd_device_create_descriptor_set_layout(device, NULL, 0, &layout_empty) ==
        DXD_OK);
  CHECK(layout_empty != 0);

  /* Shader stage checks through the C ABI. */
  const uint8_t fake_spirv[4] = {0x03, 0x02, 0x23, 0x07};
  uint64_t cs = 0, vs = 0, ps = 0, cpipeline = 0, gpipeline = 0;
  CHECK(dxd_device_create_shader(device, DXD_STAGE_COMPUTE, DXD_SHADER_SPIRV,
                                 fake_spirv, sizeof(fake_spirv), &cs) == DXD_OK);
  CHECK(dxd_device_create_shader(device, DXD_STAGE_VERTEX, DXD_SHADER_DXBC,
                                 fake_spirv, sizeof(fake_spirv), &vs) == DXD_OK);
  CHECK(dxd_device_create_shader(device, DXD_STAGE_PIXEL, DXD_SHADER_DXIL,
                                 fake_spirv, sizeof(fake_spirv), &ps) == DXD_OK);
  CHECK(dxd_device_create_compute_pipeline(device, layout_empty, cs,
                                           &cpipeline) == DXD_OK);
  CHECK(dxd_device_create_graphics_pipeline(device, layout_empty, vs, ps,
                                            &gpipeline) == DXD_OK);
  CHECK(dxd_device_create_graphics_pipeline(device, layout_empty, cs, 0,
                                            &gpipeline) ==
        DXD_ERR_INVALID_ARGUMENT);
  /* A pipeline cannot reference a layout that does not exist. */
  CHECK(dxd_device_create_compute_pipeline(device, 0x7777, cs, &cpipeline) ==
        DXD_ERR_INVALID_ARGUMENT);

  dxd_cmdlist_set_pipeline(list, cpipeline);
  CHECK(dxd_cmdlist_dispatch(list, 1, 1, 1) == DXD_OK);
  CHECK(dxd_device_submit(device, list, &value) == DXD_OK);
  CHECK(value == 2);

  CHECK(dxd_cmdlist_set_pipeline(list, gpipeline) == DXD_OK);
  CHECK(dxd_cmdlist_draw(list, 3, 1, 0, 0) == DXD_OK);
  CHECK(dxd_device_submit_after(device, list, 2, &value) == DXD_OK);
  CHECK(value == 3);

  /* Texture round trip: host buffer -> texture -> host buffer. */
  uint64_t tex = 0;
  const uint32_t tex_usage =
      DXD_TEXTURE_USAGE_COPY_SRC | DXD_TEXTURE_USAGE_COPY_DST;
  CHECK(dxd_device_create_texture(device, 4, 4, DXD_FORMAT_R8G8B8A8_UNORM,
                                  tex_usage, &tex) == DXD_OK);
  CHECK(tex != 0);
  CHECK(dxd_device_create_texture(device, 0, 4, DXD_FORMAT_D32_FLOAT, tex_usage,
                                  &tex) == DXD_ERR_INVALID_ARGUMENT);

  uint64_t tex_src = 0, tex_dst = 0;
  CHECK(dxd_device_create_buffer(device, 64, host_usage, &tex_src) == DXD_OK);
  CHECK(dxd_device_create_buffer(device, 128, host_usage, &tex_dst) == DXD_OK);
  uint8_t pattern[64];
  for (int i = 0; i < 64; ++i) {
    pattern[i] = (uint8_t)i;
  }
  CHECK(dxd_device_write_buffer(device, tex_src, 0, pattern, 64) == DXD_OK);

  dxd_command_list *texlist = NULL;
  CHECK(dxd_cmdlist_create(&texlist) == DXD_OK);
  CHECK(dxd_cmdlist_copy_buffer_to_texture(texlist, tex_src, 0, tex) == DXD_OK);
  CHECK(dxd_cmdlist_copy_texture_to_buffer(texlist, tex, tex_dst, 8) == DXD_OK);
  CHECK(dxd_device_submit(device, texlist, &value) == DXD_OK);
  CHECK(value == 4);

  uint8_t round_trip[16] = {0};
  CHECK(dxd_device_read_buffer(device, tex_dst, 8, round_trip, 16) == DXD_OK);
  CHECK(memcmp(round_trip, pattern, 16) == 0);

  /* Descriptor set validation. */
  uint64_t storage = 0;
  CHECK(dxd_device_create_buffer(device, 16, DXD_BUFFER_USAGE_SHADER_READ |
                                                 DXD_BUFFER_USAGE_SHADER_WRITE |
                                                 DXD_BUFFER_USAGE_COPY_SRC |
                                                 DXD_BUFFER_USAGE_COPY_DST,
                                 &storage) == DXD_OK);

  const dxd_descriptor_slot slots[2] = {
      {0, DXD_BINDING_BUFFER},
      {1, DXD_BINDING_TEXTURE},
  };
  uint64_t layout_buf = 0;
  CHECK(dxd_device_create_descriptor_set_layout(device, slots, 2, &layout_buf) ==
        DXD_OK);

  /* Wrong kind for slot 0. */
  const dxd_descriptor_binding wrong_kind[1] = {
      {0, DXD_BINDING_TEXTURE, tex},
  };
  uint64_t tmp_set = 0;
  CHECK(dxd_device_create_descriptor_set(device, layout_buf, wrong_kind, 1,
                                         &tmp_set) ==
        DXD_ERR_INVALID_ARGUMENT);
  /* Slot not in the layout. */
  const dxd_descriptor_binding bad_slot[1] = {
      {7, DXD_BINDING_BUFFER, storage},
  };
  CHECK(dxd_device_create_descriptor_set(device, layout_buf, bad_slot, 1,
                                         &tmp_set) ==
        DXD_ERR_INVALID_ARGUMENT);
  /* Missing resource. */
  uint64_t doomed = 0;
  CHECK(dxd_device_create_buffer(device, 16, host_usage, &doomed) == DXD_OK);
  CHECK(dxd_device_destroy_buffer(device, doomed) == DXD_OK);
  const dxd_descriptor_binding missing[1] = {
      {0, DXD_BINDING_BUFFER, doomed},
  };
  CHECK(dxd_device_create_descriptor_set(device, layout_buf, missing, 1,
                                         &tmp_set) ==
        DXD_ERR_INVALID_ARGUMENT);
  /* Unknown layout. */
  const dxd_descriptor_binding good[1] = {
      {0, DXD_BINDING_BUFFER, storage},
  };
  CHECK(dxd_device_create_descriptor_set(device, 0x9999, good, 1, &tmp_set) ==
        DXD_ERR_INVALID_ARGUMENT);

  /* Correct sets. */
  uint64_t set_buf = 0, set_empty = 0;
  const dxd_descriptor_binding filled[2] = {
      {0, DXD_BINDING_BUFFER, storage},
      {1, DXD_BINDING_TEXTURE, tex},
  };
  CHECK(dxd_device_create_descriptor_set(device, layout_buf, filled, 2,
                                         &set_buf) == DXD_OK);
  CHECK(dxd_device_create_descriptor_set(device, layout_empty, NULL, 0,
                                         &set_empty) == DXD_OK);

  /* Binding a set whose layout differs from the drawing pipeline's layout
   * fails at submission time and does not consume a timeline value. */
  uint64_t pbuf = 0;
  CHECK(dxd_device_create_graphics_pipeline(device, layout_buf, vs, 0, &pbuf) ==
        DXD_OK);
  dxd_command_list *desclist = NULL;
  CHECK(dxd_cmdlist_create(&desclist) == DXD_OK);
  CHECK(dxd_cmdlist_set_pipeline(desclist, pbuf) == DXD_OK);
  CHECK(dxd_cmdlist_bind_descriptor_set(desclist, set_empty) == DXD_OK);
  CHECK(dxd_cmdlist_draw(desclist, 3, 1, 0, 0) == DXD_OK);
  CHECK(dxd_device_submit(device, desclist, &value) == DXD_ERR_INVALID_ARGUMENT);
  CHECK(strstr(dxd_last_error(), "layout") != NULL);

  /* A matching set records and submits fine. */
  dxd_command_list *ok_list = NULL;
  CHECK(dxd_cmdlist_create(&ok_list) == DXD_OK);
  CHECK(dxd_cmdlist_set_pipeline(ok_list, pbuf) == DXD_OK);
  CHECK(dxd_cmdlist_bind_descriptor_set(ok_list, set_buf) == DXD_OK);
  CHECK(dxd_cmdlist_draw(ok_list, 3, 1, 0, 0) == DXD_OK);
  CHECK(dxd_device_submit(device, ok_list, &value) == DXD_OK);
  CHECK(value == 5);

  CHECK(dxd_device_destroy_descriptor_set(device, set_buf) == DXD_OK);
  CHECK(dxd_device_destroy_descriptor_set(device, set_buf) ==
        DXD_ERR_INVALID_ARGUMENT);
  CHECK(dxd_device_destroy_descriptor_set(device, set_empty) == DXD_OK);
  CHECK(dxd_device_destroy_texture(device, tex) == DXD_OK);
  CHECK(dxd_device_destroy_texture(device, tex) == DXD_ERR_INVALID_ARGUMENT);

  dxd_cmdlist_destroy(list);
  dxd_cmdlist_destroy(texlist);
  /* ---- ABI v3: D3D12-style fences (dispatch -> signal -> wait -> value) ---- */
  {
    dxd_fence *fence = NULL;
    dxd_command_list *flist = NULL;
    uint64_t fvalue = 0, signal_value = 0;

    CHECK(dxd_fence_create(device, 0, &fence) == DXD_OK);
    CHECK(fence != NULL);
    /* An unsignaled fence is trivially complete at its initial value. */
    CHECK(dxd_fence_get_value(device, fence, &fvalue) == DXD_OK);
    CHECK(fvalue == 0);
    CHECK(dxd_fence_wait(device, fence) == DXD_OK);

    CHECK(dxd_cmdlist_create(&flist) == DXD_OK);
    CHECK(dxd_cmdlist_set_pipeline(flist, cpipeline) == DXD_OK);
    CHECK(dxd_cmdlist_dispatch(flist, 1, 1, 1) == DXD_OK);
    CHECK(dxd_fence_signal(device, flist, fence, &signal_value) == DXD_OK);
    CHECK(signal_value > 0);
    CHECK(dxd_fence_wait(device, fence) == DXD_OK);
    CHECK(dxd_fence_get_value(device, fence, &fvalue) == DXD_OK);
    CHECK(fvalue == signal_value);

    /* NULL-handle discipline. */
    CHECK(dxd_fence_get_value(device, NULL, &fvalue) == DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_fence_signal(device, flist, NULL, &signal_value) == DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_fence_wait(device, NULL) == DXD_ERR_INVALID_ARGUMENT);

    dxd_cmdlist_destroy(flist);
    dxd_fence_destroy(fence);
    dxd_fence_destroy(NULL);
  }

  /* Graphics command stream: render-target clear, input assembly, indexed
   * draw, primitive topology, reset. */
  {
    uint64_t rt = 0, rb = 0;
    const uint32_t rt_usage =
        DXD_TEXTURE_USAGE_COPY_SRC | DXD_TEXTURE_USAGE_COPY_DST |
        DXD_TEXTURE_USAGE_SHADER_READ | DXD_TEXTURE_USAGE_RENDER_TARGET;
    CHECK(dxd_device_create_texture(device, 2, 2, DXD_FORMAT_R8G8B8A8_UNORM,
                                    rt_usage, &rt) == DXD_OK);
    CHECK(dxd_device_create_buffer(device, 16, host_usage, &rb) == DXD_OK);

    dxd_command_list *glist = NULL;
    CHECK(dxd_cmdlist_create(&glist) == DXD_OK);
    CHECK(dxd_cmdlist_bind_render_targets(glist, &rt, 1) == DXD_OK);
    const float red[4] = {1.0f, 0.0f, 0.0f, 1.0f};
    CHECK(dxd_cmdlist_clear_render_target(glist, rt, red) == DXD_OK);
    CHECK(dxd_cmdlist_set_primitive_topology(glist, 4) == DXD_OK);
    CHECK(dxd_cmdlist_bind_vertex_buffer(glist, 0, src, 0, 4) == DXD_OK);
    CHECK(dxd_cmdlist_bind_index_buffer(glist, src, 0, DXD_INDEX_FORMAT_U16) ==
          DXD_OK);
    CHECK(dxd_cmdlist_set_pipeline(glist, gpipeline) == DXD_OK);
    CHECK(dxd_cmdlist_draw_indexed(glist, 3, 1, 0, 0, 0) == DXD_OK);
    CHECK(dxd_cmdlist_copy_texture_to_buffer(glist, rt, rb, 0) == DXD_OK);
    uint64_t gvalue = 0;
    CHECK(dxd_device_submit(device, glist, &gvalue) == DXD_OK);
    CHECK(gvalue > 0);
    uint8_t px[16] = {0};
    CHECK(dxd_device_read_buffer(device, rb, 0, px, 16) == DXD_OK);
    for (int i = 0; i < 4; ++i) {
      CHECK(px[i * 4 + 0] == 255 && px[i * 4 + 1] == 0 &&
            px[i * 4 + 2] == 0 && px[i * 4 + 3] == 255);
    }

    /* Reset discards the previous recording; clear green + DrawInstanced. */
    CHECK(dxd_cmdlist_reset(glist) == DXD_OK);
    CHECK(dxd_cmdlist_bind_render_targets(glist, &rt, 1) == DXD_OK);
    const float green[4] = {0.0f, 1.0f, 0.0f, 1.0f};
    CHECK(dxd_cmdlist_clear_render_target(glist, rt, green) == DXD_OK);
    CHECK(dxd_cmdlist_set_pipeline(glist, gpipeline) == DXD_OK);
    CHECK(dxd_cmdlist_draw(glist, 3, 1, 0, 0) == DXD_OK);
    CHECK(dxd_cmdlist_copy_texture_to_buffer(glist, rt, rb, 0) == DXD_OK);
    CHECK(dxd_device_submit(device, glist, &gvalue) == DXD_OK);
    CHECK(dxd_device_read_buffer(device, rb, 0, px, 16) == DXD_OK);
    for (int i = 0; i < 4; ++i) {
      CHECK(px[i * 4 + 0] == 0 && px[i * 4 + 1] == 255 &&
            px[i * 4 + 2] == 0 && px[i * 4 + 3] == 255);
    }

    /* Argument validation. */
    CHECK(dxd_cmdlist_bind_vertex_buffer(glist, 0, src, 0, 0) ==
          DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_cmdlist_bind_vertex_buffer(glist, 32, src, 0, 4) ==
          DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_cmdlist_set_primitive_topology(glist, 0) ==
          DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_cmdlist_bind_render_targets(glist, NULL, 1) ==
          DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_cmdlist_clear_render_target(glist, rt, NULL) ==
          DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_cmdlist_bind_index_buffer(glist, src, 0, 99) ==
          DXD_ERR_INVALID_ARGUMENT);

    /* Submit-time validation: indexed draw without an index buffer. */
    CHECK(dxd_cmdlist_reset(glist) == DXD_OK);
    CHECK(dxd_cmdlist_set_pipeline(glist, gpipeline) == DXD_OK);
    CHECK(dxd_cmdlist_draw_indexed(glist, 3, 1, 0, 0, 0) == DXD_OK);
    CHECK(dxd_device_submit(device, glist, &gvalue) == DXD_ERR_INVALID_ARGUMENT);
    CHECK(strstr(dxd_last_error(), "index buffer") != NULL);

    /* A texture without render_target usage cannot be bound or cleared. */
    CHECK(dxd_cmdlist_reset(glist) == DXD_OK);
    CHECK(dxd_cmdlist_bind_render_targets(glist, &tex, 1) == DXD_OK);
    CHECK(dxd_device_submit(device, glist, &gvalue) == DXD_ERR_INVALID_ARGUMENT);
    CHECK(dxd_cmdlist_reset(glist) == DXD_OK);
    CHECK(dxd_cmdlist_clear_render_target(glist, tex, red) == DXD_OK);
    CHECK(dxd_device_submit(device, glist, &gvalue) == DXD_ERR_INVALID_ARGUMENT);

    /* ABI v3.4: full graphics pipeline lowering state + viewport/scissor
     * commands through the C ABI. */
    {
      dxd_graphics_pipeline_desc gd;
      memset(&gd, 0, sizeof(gd));
      gd.layout = layout_empty;
      gd.vertex_shader = vs;
      gd.pixel_shader = ps;
      gd.topology_type = DXD_TOPOLOGY_TYPE_TRIANGLE;
      gd.sample_count = 1;
      gd.fill_mode = DXD_FILL_SOLID;
      gd.cull_mode = DXD_CULL_NONE;
      gd.depth_clip = 1;
      gd.num_render_targets = 1;
      gd.render_target_formats[0] = DXD_FORMAT_R8G8B8A8_UNORM;
      gd.render_target_write_mask[0] = 0xF;
      gd.depth_format = -1;
      gd.depth_compare = DXD_COMPARE_LESS;
      gd.num_input_elements = 1;
      gd.input_elements[0].slot = 0;
      gd.input_elements[0].offset = 0;
      gd.input_elements[0].format = DXD_VERTEX_FORMAT_FLOAT32X3;
      gd.input_elements[0].classification = DXD_INPUT_PER_VERTEX;
      gd.input_elements[0].instance_step_rate = 0;

      uint64_t gfx2 = 0;
      CHECK(dxd_device_create_graphics_pipeline2(device, &gd, &gfx2) == DXD_OK);
      CHECK(gfx2 != 0);

      uint64_t rt2 = 0, float_rt = 0;
      const uint32_t rt_usage2 =
          DXD_TEXTURE_USAGE_COPY_SRC | DXD_TEXTURE_USAGE_COPY_DST |
          DXD_TEXTURE_USAGE_SHADER_READ | DXD_TEXTURE_USAGE_RENDER_TARGET;
      CHECK(dxd_device_create_texture(device, 2, 2, DXD_FORMAT_R8G8B8A8_UNORM,
                                      rt_usage2, &rt2) == DXD_OK);
      CHECK(dxd_device_create_texture(device, 2, 2,
                                      DXD_FORMAT_R32G32B32A32_FLOAT, rt_usage2,
                                      &float_rt) == DXD_OK);
      CHECK(dxd_cmdlist_reset(glist) == DXD_OK);
      const dxd_viewport vp = {0.0f, 0.0f, 2.0f, 2.0f, 0.0f, 1.0f};
      const dxd_rect rc = {0, 0, 2, 2};
      CHECK(dxd_cmdlist_set_viewports(glist, &vp, 1) == DXD_OK);
      CHECK(dxd_cmdlist_set_scissor_rects(glist, &rc, 1) == DXD_OK);
      CHECK(dxd_cmdlist_bind_render_targets(glist, &rt2, 1) == DXD_OK);
      CHECK(dxd_cmdlist_clear_render_target(glist, rt2, red) == DXD_OK);
      CHECK(dxd_cmdlist_set_pipeline(glist, gfx2) == DXD_OK);
      CHECK(dxd_cmdlist_draw(glist, 3, 1, 0, 0) == DXD_OK);
      CHECK(dxd_cmdlist_copy_texture_to_buffer(glist, rt2, rb, 0) == DXD_OK);
      uint64_t v2 = 0;
      CHECK(dxd_device_submit(device, glist, &v2) == DXD_OK);
      CHECK(dxd_device_read_buffer(device, rb, 0, px, 16) == DXD_OK);
      for (int i = 0; i < 4; ++i) {
        CHECK(px[i * 4 + 0] == 255 && px[i * 4 + 1] == 0 &&
              px[i * 4 + 2] == 0 && px[i * 4 + 3] == 255);
      }

      /* Output format mismatch against the PSO is rejected at submit. */
      CHECK(dxd_cmdlist_reset(glist) == DXD_OK);
      CHECK(dxd_cmdlist_bind_render_targets(glist, &float_rt, 1) == DXD_OK);
      CHECK(dxd_cmdlist_set_pipeline(glist, gfx2) == DXD_OK);
      CHECK(dxd_cmdlist_draw(glist, 3, 1, 0, 0) == DXD_OK);
      CHECK(dxd_device_submit(device, glist, &v2) == DXD_ERR_INVALID_ARGUMENT);
      CHECK(strstr(dxd_last_error(), "format") != NULL);

      /* Clearing the viewport/scissor lists is legal. */
      CHECK(dxd_cmdlist_set_viewports(glist, NULL, 0) == DXD_OK);
      CHECK(dxd_cmdlist_set_scissor_rects(glist, NULL, 0) == DXD_OK);
      CHECK(dxd_cmdlist_set_viewports(glist, NULL, 1) == DXD_ERR_INVALID_ARGUMENT);
      CHECK(dxd_cmdlist_set_scissor_rects(glist, NULL, 1) ==
            DXD_ERR_INVALID_ARGUMENT);
      const dxd_viewport bad_vp = {0.0f, 0.0f, -1.0f, 1.0f, 0.0f, 1.0f};
      CHECK(dxd_cmdlist_set_viewports(glist, &bad_vp, 1) ==
            DXD_ERR_INVALID_ARGUMENT);
      const dxd_viewport nan_vp = {NAN, 0.0f, 1.0f, 1.0f, 0.0f, 1.0f};
      CHECK(dxd_cmdlist_set_viewports(glist, &nan_vp, 1) ==
            DXD_ERR_INVALID_ARGUMENT);
      const dxd_rect bad_rc = {2, 0, 1, 2};
      CHECK(dxd_cmdlist_set_scissor_rects(glist, &bad_rc, 1) ==
            DXD_ERR_INVALID_ARGUMENT);
      dxd_viewport many_vp[17];
      for (int i = 0; i < 17; ++i) {
        many_vp[i] = vp;
      }
      CHECK(dxd_cmdlist_set_viewports(glist, many_vp, 17) ==
            DXD_ERR_INVALID_ARGUMENT);

      /* Pipeline description validation. */
      uint64_t bad_id = 0;
      CHECK(dxd_device_create_graphics_pipeline2(device, NULL, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      CHECK(dxd_device_create_graphics_pipeline2(device, &gd, NULL) ==
            DXD_ERR_INVALID_ARGUMENT);
      dxd_graphics_pipeline_desc bad = gd;
      bad.sample_count = 3;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.num_render_targets = 9;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.num_input_elements = 17;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.render_target_formats[0] = 99;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.render_target_write_mask[0] = 0x10;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.depth_enable = 1;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.input_elements[0].classification = 5;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.topology_type = 9;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &bad_id) ==
            DXD_ERR_INVALID_ARGUMENT);
      bad = gd;
      bad.pixel_shader = 0;
      bad.depth_format = DXD_FORMAT_D32_FLOAT;
      bad.depth_enable = 1;
      bad.depth_write = 1;
      bad.depth_compare = DXD_COMPARE_ALWAYS;
      uint64_t depth_pso = 0;
      CHECK(dxd_device_create_graphics_pipeline2(device, &bad, &depth_pso) ==
            DXD_OK);
      CHECK(dxd_device_destroy_pipeline(device, depth_pso) == DXD_OK);
      CHECK(dxd_device_destroy_pipeline(device, gfx2) == DXD_OK);
      CHECK(dxd_device_destroy_texture(device, rt2) == DXD_OK);
      CHECK(dxd_device_destroy_texture(device, float_rt) == DXD_OK);
    }

    dxd_cmdlist_destroy(glist);
    dxd_device_destroy_buffer(device, rb);
    dxd_device_destroy_texture(device, rt);
  }

  dxd_cmdlist_destroy(desclist);
  dxd_cmdlist_destroy(ok_list);
  dxd_device_destroy_buffer(device, src);
  dxd_device_destroy_buffer(device, dst);
  dxd_device_destroy_buffer(device, tex_src);
  dxd_device_destroy_buffer(device, tex_dst);
  dxd_device_destroy_buffer(device, storage);
  dxd_device_destroy_shader(device, cs);
  dxd_device_destroy_shader(device, vs);
  dxd_device_destroy_shader(device, ps);
  dxd_device_destroy_pipeline(device, cpipeline);
  dxd_device_destroy_pipeline(device, gpipeline);
  dxd_device_destroy_pipeline(device, pbuf);
  dxd_device_destroy_descriptor_set_layout(device, layout_buf);
  dxd_device_destroy_descriptor_set_layout(device, layout_empty);
  dxd_device_destroy(device);
  dxd_device_destroy(NULL);

  if (failures == 0) {
    printf("C ABI smoke test: PASS\n");
    return 0;
  }
  fprintf(stderr, "C ABI smoke test: %d failure(s)\n", failures);
  return 1;
}
