#define VERTEX_HEAP_OFFSET 0x4700

#include "window.h"
#include "native_replay.h"
#include <agx/agx.h>
#include <mach/mach.h>
#include <agx/agx_swapchain.h>
#include <agx/agx_driver_programs.h>
#include <agx/agx_shader.h>

#define RENDER_W 512
#define RENDER_H 512

typedef struct
{
  float position[4];
  float color[4];
} vertex;

/* ---- AGX_SUBMIT_SCAN: does the kext's TRAP4 path advance a
 * userspace-visible ring index? Enumerate every writable region, snapshot,
 * run N empty-job TRAP4 submits (each fence-waited), snapshot again, and
 * report every u32/u64 word whose delta lands in 1..N. A hit at delta==N is
 * a producer/consumer index; zero hits means the TRAP4 ring (if any) is
 * kernel-internal. Pattern shared with backends/agx/ringscan. ---- */

typedef struct
{
  vm_address_t base;
  size_t       size;
  int          share_mode;
  bool         is_new; /* not present before agx_create_device */
  uint8_t*     snap_before;
  uint8_t*     snap_after;
} ScanRegion;

static ScanRegion g_scan[8192];
static size_t     g_scan_count = 0;

/* Probe (b): writable-region bases recorded BEFORE the kext connection, so
 * the scan can mark which shared regions the kext mapped at connect time. */
static vm_address_t g_pre_bases[16384];
static size_t       g_pre_count = 0;

/* Probe (1): the submit request carries command_buffer_shmem_id /
 * segment_list_shmem_id — the kext's own tracking structures, if they live
 * in user-visible memory, should reference these ids. The 8-byte cmd-header
 * signature (u32 0xf, u32 0xac) marks a copied command buffer. */
static uint32_t g_cmd_mem_index = 0;
static uint32_t g_seg_list_index = 0;

static void collect_bases(bool into_pre)
{
  mach_vm_address_t addr = 0;
  for (;;)
  {
    mach_vm_address_t          a = addr;
    mach_vm_size_t             size = 0;
    vm_region_submap_info_data_64_t info;
    mach_msg_type_number_t     info_count = VM_REGION_SUBMAP_INFO_COUNT_64;
    mach_msg_type_number_t     depth = 0;
    mach_port_t                object = MACH_PORT_NULL;
    kern_return_t kr = vm_region_recurse_64(mach_task_self(), &a, &size, &depth,
                                            (vm_region_info_t)&info, &info_count);
    if (kr != KERN_SUCCESS)
    {
      break;
    }
    addr = a + size;
    if (object != MACH_PORT_NULL)
    {
      mach_port_deallocate(mach_task_self(), object);
    }
    if (addr == 0 || a == 0 || size == 0 || size > (16u * 1024u * 1024u))
    {
      continue;
    }
    const vm_prot_t prot = info.protection & info.max_protection;
    if ((prot & VM_PROT_WRITE) == 0)
    {
      continue;
    }
    if (into_pre && g_pre_count < sizeof(g_pre_bases) / sizeof(g_pre_bases[0]))
    {
      g_pre_bases[g_pre_count++] = a;
    }
  }
}

static bool base_is_new(vm_address_t base)
{
  for (size_t i = 0; i < g_pre_count; ++i)
  {
    if (g_pre_bases[i] == base)
    {
      return false;
    }
  }
  return true;
}

static void scan_snapshot(bool after)
{
  for (size_t i = 0; i < g_scan_count; ++i)
  {
    ScanRegion* r = &g_scan[i];
    uint8_t**   slot = after ? &r->snap_after : &r->snap_before;
    free(*slot);
    *slot = NULL;
    uint8_t*    buf = (uint8_t*)malloc(r->size);
    if (!buf)
    {
      continue;
    }
    mach_vm_size_t got = 0;
    if (vm_read_overwrite(mach_task_self(), r->base, r->size, (vm_address_t)buf, &got) !=
            KERN_SUCCESS ||
        got != r->size)
    {
      free(buf);
      continue;
    }
    *slot = buf;
  }
}

static void scan_enumerate(void)
{
  mach_vm_address_t addr = 0;
  size_t            seen = 0, writable = 0;
  for (;;)
  {
    mach_vm_address_t          a = addr;
    mach_vm_size_t             size = 0;
    vm_region_submap_info_data_64_t info;
    mach_msg_type_number_t     info_count = VM_REGION_SUBMAP_INFO_COUNT_64;
    mach_msg_type_number_t     depth = 0;
    mach_port_t                object = MACH_PORT_NULL;
    kern_return_t kr = vm_region_recurse_64(mach_task_self(), &a, &size, &depth,
                                            (vm_region_info_t)&info, &info_count);
    if (kr != KERN_SUCCESS)
    {
      break;
    }
    seen++;
    addr = a + size;
    if (object != MACH_PORT_NULL)
    {
      mach_port_deallocate(mach_task_self(), object);
    }
    if (addr == 0 || a == 0 || size == 0 || size > (16u * 1024u * 1024u))
    {
      continue;
    }
    const vm_prot_t prot = info.protection & info.max_protection;
    if ((prot & VM_PROT_WRITE) == 0)
    {
      continue;
    }
    writable++;
    if (g_scan_count >= sizeof(g_scan) / sizeof(g_scan[0]))
    {
      continue;
    }
    g_scan[g_scan_count].base = a;
    g_scan[g_scan_count].size = size;
    g_scan[g_scan_count].share_mode = info.share_mode;
    g_scan[g_scan_count].is_new = base_is_new(a);
    g_scan[g_scan_count].snap_before = NULL;
    g_scan[g_scan_count].snap_after = NULL;
    g_scan_count++;
  }
  fprintf(stderr, "submit-scan: regions seen=%zu writable=%zu captured=%zu\n", seen,
          writable, g_scan_count);
  /* Probe (b): name the kext connection-time mappings. */
  size_t new_shared = 0;
  for (size_t i = 0; i < g_scan_count; ++i)
  {
    if (g_scan[i].is_new && g_scan[i].share_mode == 2)
    {
      fprintf(stderr, "submit-scan NEW-SHARED region=%#lx size=%#zx%s\n",
              (unsigned long)g_scan[i].base, g_scan[i].size,
              g_scan[i].size == 0x80000    ? "  (512K)"
              : g_scan[i].size == 0x400000 ? "  (4M)"
                                           : "");
      new_shared++;
    }
  }
  fprintf(stderr, "submit-scan: %zu new shared region(s) since pre-connect\n", new_shared);
}

/* Search a snapshot for u32 values matching the submission shmem ids and
 * for the cmd-header signature; report offsets. */
static void scan_search_ids(const uint8_t* snap, size_t size, vm_address_t base,
                            uint32_t submits, const char* what)
{
  size_t found = 0;
  for (size_t off = 0; off + 8 <= size; off += 4)
  {
    uint32_t v = 0;
    memcpy(&v, snap + off, 4);
    if ((g_cmd_mem_index != 0 && v == g_cmd_mem_index) ||
        (g_seg_list_index != 0 && v == g_seg_list_index))
    {
      fprintf(stderr, "  id-hit %s +%#zx: u32=%u (cmd_mem=%u seg=%u)%s\n", what, off, v,
              g_cmd_mem_index, g_seg_list_index,
              v == g_cmd_mem_index ? " <== cmd_memory id" : " <== segment_list id");
      if (getenv("AGX_SUBMIT_CTX") != NULL && (found == 0 || size == 0x80000))
      {
        /* dump ±64 B around the first hit as u32 rows to read the record
         * structure (submit-request arrays repeat {cmd_id, seg_id, ...}) */
        const size_t cstart = off >= 64 ? off - 64 : 0;
        const size_t cend = off + 72 < size ? off + 72 : size;
        for (size_t c = cstart; c + 4 <= cend; c += 4)
        {
          uint32_t w = 0;
          memcpy(&w, snap + c, 4);
          fprintf(stderr, "    ctx +%#06zx%s: %08x\n", c, c == off ? " *" : " ", w);
        }
      }
      found++;
    }
    /* cmd-header signature: u32 0xf followed by u32 0xac */
    uint32_t v2 = 0;
    memcpy(&v2, snap + off + 4, 4);
    if (v == 0xf && v2 == 0xac)
    {
      fprintf(stderr, "  hdr-hit %s +%#zx: cmd-header signature (0xf,0xac)\n", what, off);
      found++;
    }
    if (found > 40)
    {
      fprintf(stderr, "  ... search cap (%s)\n", what);
      return;
    }
  }
  fprintf(stderr, "  search %s: %zu hit(s)\n", what, found);
}

static void scan_diff(uint32_t submits)
{
  size_t hits = 0;
  for (size_t i = 0; i < g_scan_count; ++i)
  {
    ScanRegion* r = &g_scan[i];
    if (!r->snap_before || !r->snap_after)
    {
      continue;
    }
    for (size_t off = 0; off + 8 <= r->size; off += 4)
    {
      uint64_t va = 0, vb = 0;
      memcpy(&va, r->snap_before + off, 8);
      memcpy(&vb, r->snap_after + off, 8);
      uint64_t d64 = vb - va;
      if (d64 >= 1 && d64 <= submits)
      {
        const bool per_submit = d64 == submits;
        fprintf(stderr, "submit-scan HIT-u64 region=%#lx+%#zx delta=%llu: %llu -> %llu%s\n",
                (unsigned long)r->base, off, (unsigned long long)d64,
                (unsigned long long)va, (unsigned long long)vb,
                per_submit ? "  <== per-submit" : "");
        if (per_submit)
        {
          /* context ±12 words + region object identity: distinguishes a ring
           * page (neighbour counters, fixed tags) from harness stack locals */
          const size_t cstart = off >= 96 ? off - 96 : 0;
          for (size_t c = cstart; c + 8 <= off + 104 && c + 8 <= r->size; c += 8)
          {
            uint64_t w = 0;
            memcpy(&w, r->snap_after + c, 8);
            fprintf(stderr, "  ctx +%#06zx%s: %016llx\n", c, c == off ? " *" : " ",
                    (unsigned long long)w);
          }
          mach_vm_address_t          ra = r->base;
          mach_vm_size_t             rsz = 0;
          vm_region_submap_info_data_64_t rinfo;
          mach_msg_type_number_t     rcount = VM_REGION_SUBMAP_INFO_COUNT_64;
          mach_msg_type_number_t     rdepth = 0;
          mach_port_t                robject = MACH_PORT_NULL;
          if (vm_region_recurse_64(mach_task_self(), &ra, &rsz, &rdepth,
                                   (vm_region_info_t)&rinfo, &rcount) == KERN_SUCCESS)
          {
            fprintf(stderr, "  region: size=%#zx object=%#x share=%d submap=%d offset=%llu\n",
                    (size_t)rsz, robject, rinfo.share_mode, rinfo.is_submap,
                    (unsigned long long)rinfo.offset);
            if (robject != MACH_PORT_NULL)
            {
              mach_port_deallocate(mach_task_self(), robject);
            }
          }
          /* probe (1): the hit region itself may track submissions by id */
          scan_search_ids(r->snap_after, r->size, r->base, submits, "hit-region");

          /* Probe (a): the record shape is {hdr, ptr@-0x18, ptr@-0x10,
           * 0x10017, count, -1}; dump what the two ptrs point at and search
           * the first 4 KiB for the submit count / small counters. */
          if (rinfo.share_mode == 2 && off >= 0x18)
          {
            uint64_t ptrs[2] = {0, 0};
            memcpy(&ptrs[0], r->snap_after + off - 0x18, 8);
            memcpy(&ptrs[1], r->snap_after + off - 0x10, 8);
            for (int pi = 0; pi < 2; ++pi)
            {
              const uint64_t target = ptrs[pi];
              if (target < 0x10000)
              {
                continue;
              }
              uint8_t head[128] = {0};
              mach_vm_size_t got = 0;
              if (vm_read_overwrite(mach_task_self(), (vm_address_t)target, sizeof(head),
                                    (vm_address_t)head, &got) != KERN_SUCCESS ||
                  got != sizeof(head))
              {
                fprintf(stderr, "  ptr[%d]=%#lx: unreadable\n", pi,
                        (unsigned long)target);
                continue;
              }
              fprintf(stderr, "  ptr[%d]=%#lx head:\n", pi, (unsigned long)target);
              for (size_t w = 0; w < sizeof(head); w += 16)
              {
                fprintf(stderr, "    +%#04zx:", w);
                for (size_t k = 0; k < 16; ++k)
                {
                  fprintf(stderr, " %02x", head[w + k]);
                }
                fprintf(stderr, "\n");
              }
              /* probe (1): search the target's first 64 KiB for the
               * submission shmem ids + cmd-header signature */
              uint8_t tbuf[65536] = {0};
              if (vm_read_overwrite(mach_task_self(), (vm_address_t)target,
                                    sizeof(tbuf) > r->size ? r->size : sizeof(tbuf),
                                    (vm_address_t)tbuf, &got) == KERN_SUCCESS)
              {
                scan_search_ids(tbuf, got, target, submits, "ptr-target");
              }
              /* search the first 4 KiB of the target for == submits */
              uint8_t page[4096] = {0};
              if (vm_read_overwrite(mach_task_self(), (vm_address_t)target, sizeof(page),
                                    (vm_address_t)page, &got) == KERN_SUCCESS &&
                  got == sizeof(page))
              {
                for (size_t w = 0; w + 8 <= sizeof(page); w += 4)
                {
                  uint64_t v = 0;
                  memcpy(&v, page + w, 8);
                  if (v == submits || v == submits - 1 || v == 1)
                  {
                    fprintf(stderr, "    target+%#05zx: %llu%s\n", w,
                            (unsigned long long)v, v == submits ? "  <== count" : "");
                  }
                }
              }
            }
          }
        }
        hits++;
        continue;
      }
      uint32_t ua = 0, ub = 0;
      memcpy(&ua, r->snap_before + off, 4);
      memcpy(&ub, r->snap_after + off, 4);
      uint32_t d32 = ub - ua;
      if (d32 >= 1 && d32 <= submits)
      {
        fprintf(stderr, "submit-scan HIT-u32 region=%#lx+%#zx delta=%u: %u -> %u%s\n",
                (unsigned long)r->base, off, d32, ua, ub,
                d32 == submits ? "  <== per-submit" : "");
        hits++;
      }
      if (hits > 400)
      {
        fprintf(stderr, "submit-scan: hit cap\n");
        return;
      }
    }
  }
  fprintf(stderr, "submit-scan: %zu hit(s) for delta 1..%u\n", hits, submits);
}

static const vertex k_triangle[] = {
  {{0.0f, 0.8f, 0.0f, 1.0f}, {1.0f, 0.0f, 0.0f, 1.0f}},
  {{-0.8f, -0.8f, 0.0f, 1.0f}, {0.0f, 1.0f, 0.0f, 1.0f}},
  {{0.8f, -0.8f, 0.0f, 1.0f}, {0.0f, 0.0f, 1.0f, 1.0f}},
};

#define DYNAMIC_STATE_OFFSET 0x100
#define DYNAMIC_STATE_BYTES  0x100

#define VERTEX_COUNT ((uint32_t)(sizeof(k_triangle) / sizeof(k_triangle[0])))

static void
fragment_store_masked(Agx_Shader_Builder* builder)
{
  agx_shader_store_surface(builder, 4, AGX_SHADER_CHANNEL_WIDTH_8, 0);
}

int
main(void)
{
  if (getenv("AGX_SUBMIT_SCAN") != NULL)
  {
    collect_bases(true);
    fprintf(stderr, "submit-scan: %zu pre-connect writable region bases recorded\n",
            g_pre_count);
  }

  Agx_Device device;
  if (!agx_create_device(&device))
  {
    fprintf(stderr, "no AGX device\n");
    return 1;
  }

  agx_usc_profile_init(device);

  Agx_Command_Queue_Desc queue_desc;
  agx_command_queue_desc_init(&queue_desc);
  /* AGX_QUEUE_TAIL_27=1: the macOS 27.3 queue-create tail words from the
   * applegpu m6_add.cap capture are (0x408, 0x40c) = (1, 0); the legacy RE
   * values we send are (0, 0x0E) — which match NEITHER the 26 capture
   * (0xffffffff, 1) nor the 27 one. A misconfigured queue could explain the
   * TRAP4 render-pass firmware timeouts, the dropped copy records, and the
   * native submits that complete without executing. A/B switch. */
  if (getenv("AGX_QUEUE_TAIL_27") != NULL)
  {
    queue_desc.unknown_inert_0x08 = 1;
    queue_desc.unknown_policed_0x0c = 0;
    fprintf(stderr, "queue: macOS 27.3 tail words (1, 0)\n");
  }
  Agx_Command_Queue queue = agx_create_command_queue(device, &queue_desc);
  if (queue.id == 0)
  {
    fprintf(stderr, "demo_hello_triangle: %s\n", agx_refusal());
    return 1;
  }

  Agx_Bo shader_pool;
  if (!agx_shader_pool_create(device, 0x10000, &shader_pool))
  {
    fprintf(stderr, "the shader pool could not be allocated\n");
    return 1;
  }

  uint8_t                 fragment_program[512];
  uint8_t                 vertex_program[256];
  Agx_Shader_Instruction  shader_storage[48];
  Agx_Shader_Builder      shader_builder;
  Agx_Shader_Instruction* instruction;
  size_t                  fragment_program_size;
  size_t                  vertex_program_size;

  agx_shader_builder_init(&shader_builder, shader_storage, 48);
  agx_shader_varying_read(&shader_builder, 0, 1, AGX_SHADER_VARYING_FORM_INTERPOLATED);
  agx_shader_varying_read(&shader_builder, 1, 2, AGX_SHADER_VARYING_FORM_INTERPOLATED);
  agx_shader_varying_read(&shader_builder, 2, 3, AGX_SHADER_VARYING_FORM_INTERPOLATED);

  agx_shader_move_immediate(&shader_builder, 3, 0x3f800000u);
  agx_shader_convert_to_surface(
    &shader_builder, 0, true, AGX_SHADER_CONVERT_FORM_PAIR, 0, 1, AGX_SHADER_NUMERIC_FORMAT_UNORM8
  );
  agx_shader_convert_to_surface(
    &shader_builder, 1, false, AGX_SHADER_CONVERT_FORM_PAIR, 2, 3, AGX_SHADER_NUMERIC_FORMAT_UNORM8
  );
  {
    Agx_Shader_Instruction* w = agx_shader_wait_for_store(&shader_builder, true);

    if (w)
    {
      w->raw_bits = AGX_SHADER_WAIT_OPERAND_SECOND;
    }
  }
  agx_shader_store_surface(&shader_builder, 4, AGX_SHADER_CHANNEL_WIDTH_8, 0);
  {
    Agx_Shader_Instruction* w = agx_shader_wait_for_store(&shader_builder, false);

    if (w)
    {
      w->raw_bits = AGX_SHADER_WAIT_OPERAND_THIRD;
    }
  }
  agx_shader_stop(&shader_builder);
  fragment_program_size = (size_t)agx_shader_encode(&shader_builder, fragment_program, (uint32_t)sizeof(fragment_program));

  const bool fragment_writes_coverage_mask = agx_shader_writes_coverage_mask(&shader_builder);

  agx_shader_builder_init(&shader_builder, shader_storage, 48);
  agx_shader_get_special(&shader_builder, 0, AGX_SHADER_SPECIAL_VERTEX_INDEX)->long_form = false;
  agx_shader_scale_index(
    &shader_builder, 4, 0, (uint32_t)sizeof(vertex), AGX_SHADER_INDEX_FORM_FULL, AGX_SHADER_INDEX_SOURCE_FORM_DISCARD, true, false
  );

  agx_shader_load(&shader_builder, 0, 0, 4, 4, 0, 5, AGX_SHADER_LOAD_FORM_ORDINARY, 1);
  instruction = agx_shader_load(&shader_builder, 4, 0, 4, 3, 16, 0, AGX_SHADER_LOAD_FORM_ORDINARY, 1);
  instruction->base_discard = true;
  agx_shader_output_move(&shader_builder, 0, 0, true);
  agx_shader_output_move(&shader_builder, 1, 1, false);
  agx_shader_output_move(&shader_builder, 2, 2, false);
  agx_shader_output_move(&shader_builder, 3, 3, false);
  agx_shader_output_move(&shader_builder, 4, 4, false)->long_form = false;
  agx_shader_output_move(&shader_builder, 5, 5, false);
  agx_shader_output_move(&shader_builder, 6, 6, false);
  agx_shader_vertex_export(&shader_builder, 0, 0, 2);
  agx_shader_vertex_export(&shader_builder, 1, 1, 4);
  agx_shader_vertex_export(&shader_builder, 2, 2, 8);
  agx_shader_vertex_export(&shader_builder, 3, 3, 0);
  agx_shader_vertex_export(&shader_builder, 4, 4, 1);
  agx_shader_vertex_export(&shader_builder, 5, 5, 0);
  agx_shader_vertex_export(&shader_builder, 6, 6, 0);
  agx_shader_stop(&shader_builder);
  vertex_program_size = (size_t)agx_shader_encode(&shader_builder, vertex_program, (uint32_t)sizeof(vertex_program));

  if (fragment_program_size == 0 || vertex_program_size == 0)
  {
    fprintf(stderr, "the shader builder produced nothing\n");
    return 1;
  }

  uint8_t           varying_linkage[64] = {0};
  Agx_Varying_Group k_groups[1] = {{0}};
  uint32_t          varying_linkage_size = 0;

  agx_varying_group_init(&k_groups[0], 3);
  varying_linkage_size = agx_varying_linkage_build(k_groups, 1, varying_linkage, (uint32_t)sizeof(varying_linkage));

  if (varying_linkage_size == 0)
  {
    fprintf(stderr, "the varying linkage table did not build\n");
    return 1;
  }

  const size_t k_vertex_shader_offset = 0x3c0;
  const size_t k_varying_linkage_offset = (k_vertex_shader_offset + fragment_program_size + 0x7f) & ~(size_t)0x7f;
  const size_t k_fragment_shader_offset = (k_varying_linkage_offset + varying_linkage_size + 0x7f) & ~(size_t)0x7f;

  Agx_Pool_Layout pool_layout;
  agx_pool_layout_init(&pool_layout, &shader_pool, (uint32_t)(k_fragment_shader_offset + vertex_program_size));

  const size_t k_driver_vertex_shader_offset = 0x3c0;
  const size_t k_driver_varying_linkage_offset = 0x480;
  const size_t k_driver_fragment_shader_offset = 0x540;

  if (shader_pool.cpu)
  {
    uint8_t* pool = (uint8_t*)shader_pool.cpu;

    if (!agx_pool_append_driver_programs(&pool_layout) || !agx_pool_append_end_of_tile_program(&pool_layout))
    {
      fprintf(stderr, "demo_hello_triangle: the driver's programs did not fit the pool\n");
      return 1;
    }

    fprintf(
      stderr,
      "demo_hello_triangle: pool layout: vertex stage entry 0x%05x, state loader 0x%05x\n",
      pool_layout.vertex_stage_entry,
      pool_layout.state_loader
    );
    memset(pool + k_driver_vertex_shader_offset, 0, fragment_program_size);
    memset(pool + k_driver_varying_linkage_offset, 0, varying_linkage_size);
    memset(pool + k_driver_fragment_shader_offset, 0, vertex_program_size);

    memcpy(pool + k_vertex_shader_offset, fragment_program, fragment_program_size);
    memcpy(pool + k_varying_linkage_offset, varying_linkage, varying_linkage_size);
    memcpy(pool + k_fragment_shader_offset, vertex_program, vertex_program_size);
  }

  Agx_Bo_Desc descriptors_desc;
  agx_bo_desc_init(&descriptors_desc);
  agx_bo_desc_set_size(&descriptors_desc, 0x20000);
  Agx_Bo descriptors = agx_bo_alloc(device, &descriptors_desc);

  const uint32_t varying_components = 3;

  Agx_Bo_Desc pipeline_low_desc;
  agx_bo_desc_init(&pipeline_low_desc);
  agx_bo_desc_set_space(&pipeline_low_desc, AGX_BO_SPACE_USC);
  agx_bo_desc_set_size(&pipeline_low_desc, 0x10000);
  Agx_Bo pipeline_low = agx_bo_alloc(device, &pipeline_low_desc);

  agx_driver_state_write(&pipeline_low, varying_components);

  Window window;
  if (!window_open(&window, RENDER_W, RENDER_H, "IOKit Triangle"))
  {
    fprintf(stderr, "could not open a window\n");
    return 1;
  }

  Agx_Bo background_object_program;
  if (!agx_background_object_program_create(device, &background_object_program))
  {
    fprintf(stderr, "the background object program could not be allocated\n");
    return 1;
  }

  Agx_Bo_Desc vertex_heap_desc;
  agx_bo_desc_init(&vertex_heap_desc);
  agx_bo_desc_set_suballocation(&vertex_heap_desc, &descriptors, VERTEX_HEAP_OFFSET);
  Agx_Bo vertex_heap = agx_bo_alloc(device, &vertex_heap_desc);

  Agx_Bo_Desc encoder_desc;
  agx_bo_desc_init(&encoder_desc);
  agx_bo_desc_set_space(&encoder_desc, AGX_BO_SPACE_USC);
  agx_bo_desc_set_size(&encoder_desc, 0x8000);
  Agx_Bo encoder = agx_bo_alloc(device, &encoder_desc);

  Agx_Bo_Desc pool_program_arguments_desc;
  agx_bo_desc_init(&pool_program_arguments_desc);
  agx_bo_desc_set_size(&pool_program_arguments_desc, 0x8000);
  Agx_Bo pool_program_arguments = agx_bo_alloc(device, &pool_program_arguments_desc);

  if (pool_program_arguments.cpu)
  {

    agx_pool_arguments_set_geometry(pool_program_arguments.cpu, vertex_heap.gpu_va);
  }

  float clear_color[4] = {0.05f, 0.05f, 0.08f, 1.0f};

  Agx_Bo_Desc driver_program_arguments_desc;
  agx_bo_desc_init(&driver_program_arguments_desc);
  agx_bo_desc_set_size(&driver_program_arguments_desc, 0x8000);
  Agx_Bo driver_program_arguments = agx_bo_alloc(device, &driver_program_arguments_desc);

  agx_driver_arguments_init(&driver_program_arguments);

  Agx_Bo_Desc pipeline_programs_desc;
  agx_bo_desc_init(&pipeline_programs_desc);
  agx_bo_desc_set_space(&pipeline_programs_desc, AGX_BO_SPACE_CMDBUF);
  agx_bo_desc_set_size(&pipeline_programs_desc, 0x8000);
  Agx_Bo pipeline_programs = agx_bo_alloc(device, &pipeline_programs_desc);

  Agx_Bo_Desc argument_table_desc;
  agx_bo_desc_init(&argument_table_desc);
  agx_bo_desc_set_space(&argument_table_desc, AGX_BO_SPACE_CMDBUF);
  agx_bo_desc_set_size(&argument_table_desc, 0x8000);
  Agx_Bo argument_table = agx_bo_alloc(device, &argument_table_desc);

  if (argument_table.cpu)
  {
  }

  Agx_Bo_Desc pipeline_state_desc;
  agx_bo_desc_init(&pipeline_state_desc);
  agx_bo_desc_set_space(&pipeline_state_desc, AGX_BO_SPACE_USC);
  agx_bo_desc_set_size(&pipeline_state_desc, 0x8000);
  Agx_Bo pipeline_state = agx_bo_alloc(device, &pipeline_state_desc);

  Agx_Pipeline_Desc pipeline;
  agx_pipeline_desc_init(&pipeline);
  agx_pipeline_desc_set_varying_components(&pipeline, varying_components);

  agx_pipeline_desc_set_varying_groups(&pipeline, 1);

  agx_pipeline_desc_set_shader_code(&pipeline, &shader_pool, (uint32_t)k_varying_linkage_offset);

  agx_pipeline_desc_set_pass_type(&pipeline, AGX_PASS_TYPE_OPAQUE);
  if (pipeline_state.cpu)
  {
    agx_pipeline_state_write(&pipeline, pipeline_state.cpu);
  }

  Agx_Bo_Desc copy_operands_desc;
  agx_bo_desc_init(&copy_operands_desc);
  agx_bo_desc_set_space(&copy_operands_desc, AGX_BO_SPACE_CMDBUF);
  agx_bo_desc_set_size(&copy_operands_desc, 0x9480);
  Agx_Bo copy_operands = agx_bo_alloc(device, &copy_operands_desc);

  if (pipeline_programs.cpu)
  {
    uint32_t vertex_caller_bytes = agx_pipeline_vertex_call_program_place(
      (uint8_t*)pipeline_programs.cpu,
      (uint32_t)pipeline_programs.size,
      AGX_CALLER_SHAPE_MINIMAL,
      copy_operands.gpu_va + AGX_BUFFER_COPY_OPERAND_SLOT,
      agx_pool_arguments_vertex_uniforms(pool_program_arguments.gpu_va),
      agx_driver_arguments_vertex_table(driver_program_arguments.gpu_va),
      shader_pool.gpu_va,
      pool_layout.vertex_stage_entry,
      pool_layout.state_loader
    );
    if (vertex_caller_bytes == 0)
    {
      fprintf(stderr, "demo_hello_triangle: the pipeline's vertex caller did not place\n");
      exit(1);
    }
    if (agx_pipeline_fragment_call_program_place(
          (uint8_t*)pipeline_programs.cpu,
          AGX_PIPELINE_PROGRAMS_FRAGMENT_CALLER_OFFSET,
          (uint32_t)pipeline_programs.size,
          vertex_caller_bytes,
          AGX_CALLER_SHAPE_MINIMAL,
          agx_pool_arguments_fragment_block(pool_program_arguments.gpu_va),
          agx_driver_arguments_fragment_table(driver_program_arguments.gpu_va),
          shader_pool.gpu_va,
          (uint32_t)k_fragment_shader_offset,
          varying_components
        ) == 0)
    {
      fprintf(stderr, "demo_hello_triangle: the pipeline's fragment caller did not place\n");
      exit(1);
    }
  }

  Agx_Tile_Programs tile_programs;
  if (!agx_tile_programs_create(
        device,
        &driver_program_arguments,
        &background_object_program,
        &shader_pool,
        pool_layout.end_of_tile_second_program + AGX_END_OF_TILE_ENTRY_CLEAR,
        &driver_program_arguments,
        &tile_programs
      ))
  {
    fprintf(stderr, "no tile programs\n");
    return 1;
  }

  agx_tile_programs_write_register_release(&tile_programs);
  if (agx_tile_programs_build_vertex_shader_caller(
        &tile_programs,
        agx_driver_arguments_vertex_shader_block(driver_program_arguments.gpu_va),
        (uint32_t)k_vertex_shader_offset,
        fragment_writes_coverage_mask,
        0u
      ) == 0)
  {
    fprintf(stderr, "demo_hello_triangle: the tile heap's vertex-shader caller did not build\n");
    exit(1);
  }
  agx_tile_programs_set_vertex_shader(&tile_programs, (uint32_t)k_vertex_shader_offset);

  Agx_Swapchain  swapchain;
  uint32_t width = window.width;
  uint32_t height = window.height;
  /* AGX_FORCE_SIZE=N: shrink the pass (RT BO stays window-sized; the pass
   * covers a prefix). Tests whether the stall scales with tile count. */
  const char* forced_size = getenv("AGX_FORCE_SIZE");
  if (forced_size != NULL)
  {
    uint32_t s = (uint32_t)strtoul(forced_size, NULL, 0);
    if (s != 0) { width = s; height = s; }
  }

  if (!agx_swapchain_create(&swapchain, window.layer, window.width, window.height, 2, AGX_SWAPCHAIN_FORMAT_BGRA8_UNORM))
  {
    fprintf(stderr, "could not create a swapchain\n");
    return 1;
  }

  /* AGX_RT_BO=1: render into a CPU-visible image BO instead of the imported
   * IOSurface, to isolate whether the GPU renders at all on G18/macOS 27 or
   * whether the IOSurface import/transaction path is what broke. */
  const bool rt_bo_mode = getenv("AGX_RT_BO") != NULL;
  Agx_Bo render_target_buffer[2];
  for (uint32_t i = 0; i < swapchain.image_count; ++i)
  {
    if (rt_bo_mode)
    {
      Agx_Bo_Desc bo_desc;
      agx_bo_desc_init(&bo_desc);
      agx_bo_desc_set_image(&bo_desc, width, height, 4);
      agx_bo_desc_set_cpu_visible(&bo_desc, true);
      render_target_buffer[i] = agx_bo_alloc(device, &bo_desc);
      fprintf(stderr, "rt-bo %u: index=%u gpu_va=%016llx cpu=%p size=%zu\n", i,
              render_target_buffer[i].index,
              (unsigned long long)render_target_buffer[i].gpu_va,
              render_target_buffer[i].cpu, render_target_buffer[i].size);
    }
    else
    {
      /* Register the surface with IOSurfaceRoot first; on macOS 27 the AGX
       * mapping may require the lookup before the BO import. */
      agx_surface_lookup(device, swapchain.images[i]);
      render_target_buffer[i] = agx_alloc_iosurface(device, IOSurfaceGetID(swapchain.images[i]), width, height);
    }
  }

  Agx_Bo render_target = render_target_buffer[0];

  Agx_Bo_Desc resource_group_req = {
    .request_kind = AGX_BO_REQUEST_KIND_RESOURCE_GROUP,
    .sub_cpu = 0x80,
  };
  Agx_Bo resource_group_object = agx_bo_alloc(device, &resource_group_req);

  /* AGX_SUBMIT_SCAN: burn 40 dummy shmem allocations so cmd_memory /
   * segment_list get distinctive ids (~42/41) — the submit-scan id search
   * is meaningless while they are 1/2 (coincidental small integers
   * everywhere). Leaked deliberately; the probe exits anyway. */
  if (getenv("AGX_SUBMIT_SCAN") != NULL)
  {
    for (uint32_t d = 0; d < 40; ++d)
    {
      Agx_Bo dummy = agx_alloc_shmem(device, 0x1000, false);
      (void)dummy;
    }
    fprintf(stderr, "submit-scan: burned 40 dummy shmem allocations\n");
  }

  Agx_Bo segment_list = agx_alloc_shmem(device, 0x4000, false);
  Agx_Bo cmd_memory = agx_alloc_shmem(device, 0x4000, true);

  const struct
  {
    Agx_Bo*  program;
    size_t   offset;
    Agx_Bo*  target;
    uint32_t shift;
    uint64_t delta;
  } instruction_immediates[] = {

    {&tile_programs.heap, 0x646, &argument_table, 13, 0},

    {&pipeline_state, 0x015, &tile_programs.heap, 14, 0},
  };

  for (uint32_t i = 0; i < sizeof(instruction_immediates) / sizeof(instruction_immediates[0]); ++i)
  {
    uint8_t* at = (uint8_t*)instruction_immediates[i].program->cpu + instruction_immediates[i].offset;

    uint64_t address = instruction_immediates[i].target->gpu_va + instruction_immediates[i].delta;
    uint16_t v = (uint16_t)(address >> instruction_immediates[i].shift);
    memcpy(at, &v, sizeof(v));
  }

  uint32_t resources[] = {
    (uint32_t)vertex_heap.index,
    (uint32_t)render_target_buffer[0].index,
    (uint32_t)render_target_buffer[1].index,
  };

  uint64_t resource_group = resource_group_object.index;

  if (getenv("AGX_NO_RESGROUP") == NULL)
  {
    agx_resource_group_update(device, resource_group, resources, (uint32_t)(sizeof(resources) / sizeof(resources[0])));
    agx_queue_set_resource_groups(queue, resource_group);
  }

  fprintf(stderr, "%zu resource(s) resident\n", sizeof(resources) / sizeof(resources[0]));

  /* VA window audit: the 16-bit immediates encode (gpu_va >> 13) & 0xffff,
   * which is only consistent if every BO lives inside one 512MB-aligned
   * window (2^13 * 2^16 = 2^29). Print the majors to check. */
  fprintf(stderr,
          "va: vertex_heap=%012llx rt0=%012llx rt1=%012llx shader_pool=%012llx\n"
          "va: tile_heap=%012llx arg_table=%012llx pipe_state=%012llx pipe_programs=%012llx\n"
          "va: descriptors=%012llx driver_args=%012llx pool_args=%012llx encoder=%012llx\n",
          (unsigned long long)vertex_heap.gpu_va,
          (unsigned long long)render_target_buffer[0].gpu_va,
          (unsigned long long)render_target_buffer[1].gpu_va,
          (unsigned long long)shader_pool.gpu_va,
          (unsigned long long)tile_programs.heap.gpu_va,
          (unsigned long long)argument_table.gpu_va,
          (unsigned long long)pipeline_state.gpu_va,
          (unsigned long long)pipeline_programs.gpu_va,
          (unsigned long long)descriptors.gpu_va,
          (unsigned long long)driver_program_arguments.gpu_va,
          (unsigned long long)pool_program_arguments.gpu_va,
          (unsigned long long)encoder.gpu_va);

  vertex* vertices = (vertex*)((uint8_t*)descriptors.cpu + VERTEX_HEAP_OFFSET);

  Agx_Fence fence;
  if (!agx_create_fence(device, &fence))
  {
    fprintf(stderr, "could not create a fence\n");
    return 1;
  }
  uint64_t fence_value = 0;

  /* AGX_COPY_PROBE=1: hand-built copy job — the 816-byte copy record with
   * caller-built ops programs/operands/geometry BOs (the piece NOTES marked
   * as the missing RE input). Probes whether the kext executes non-empty,
   * non-render-pass work on G18: a status=0 note plus a bit-exact readback
   * would be the first real data movement on this stack; a fault signature
   * (status=3 ~16ms then poisoning) would indict the copy path too. */
  if (getenv("AGX_COPY_PROBE") != NULL)
  {
    /* AGX_COPY_BYTES: does completion duration scale with the transfer? A
     * constant ~100-200ns regardless of size means the kext parses the copy
     * record and runs nothing (empty-job class); scaling means real work. */
    uint64_t copy_bytes = 256;
    const char* copy_bytes_env = getenv("AGX_COPY_BYTES");
    if (copy_bytes_env != NULL)
    {
      copy_bytes = strtoull(copy_bytes_env, NULL, 0);
      if (copy_bytes == 0 || (copy_bytes % 16) != 0)
      {
        fprintf(stderr, "copy-probe: AGX_COPY_BYTES must be a nonzero multiple of 16\n");
        return 1;
      }
    }

    Agx_Bo_Desc buf_desc;
    agx_bo_desc_init(&buf_desc);
    agx_bo_desc_set_size(&buf_desc, copy_bytes + 0x1000);
    agx_bo_desc_set_cpu_visible(&buf_desc, true);
    Agx_Bo copy_src = agx_bo_alloc(device, &buf_desc);
    Agx_Bo copy_dst = agx_bo_alloc(device, &buf_desc);

    agx_bo_desc_init(&buf_desc);
    agx_bo_desc_set_size(&buf_desc, 0x2000);
    agx_bo_desc_set_space(&buf_desc, AGX_BO_SPACE_CMDBUF);
    Agx_Bo copy_programs = agx_bo_alloc(device, &buf_desc);
    Agx_Bo copy_operands = agx_bo_alloc(device, &buf_desc); /* >= 0x14A0: operand slots at +0x1480.. */
    Agx_Bo copy_geometry = agx_bo_alloc(device, &buf_desc);
    Agx_Bo copy_descs = agx_bo_alloc(device, &buf_desc);

    fprintf(stderr, "copy-probe: src=%u/%012llx dst=%u/%012llx programs=%u operands=%u geometry=%u descs=%u\n",
            copy_src.index, (unsigned long long)copy_src.gpu_va,
            copy_dst.index, (unsigned long long)copy_dst.gpu_va,
            copy_programs.index, copy_operands.index, copy_geometry.index, copy_descs.index);

    if (!copy_src.cpu || !copy_dst.cpu || !copy_programs.cpu || !copy_operands.cpu ||
        !copy_geometry.cpu || !copy_descs.cpu)
    {
      fprintf(stderr, "copy-probe: a BO lacks a CPU mapping; aborting\n");
      return 1;
    }

    uint32_t* src_words = (uint32_t*)copy_src.cpu;
    for (uint64_t at = 0; at < copy_bytes; at += 4)
    {
      src_words[at / 4] = 0xC0FFEE00u + (uint32_t)(at / 4);
    }
    memset(copy_dst.cpu, 0x00, copy_dst.size);

    /* Residency: the copy record's pointers must stay inside this
     * submission's resource group (EXP-0116: cross-set jumps fault). */
    uint32_t copy_resources[] = {
      (uint32_t)vertex_heap.index,
      (uint32_t)render_target_buffer[0].index,
      (uint32_t)render_target_buffer[1].index,
      (uint32_t)descriptors.index,
      (uint32_t)copy_src.index,
      (uint32_t)copy_dst.index,
      (uint32_t)copy_programs.index,
      (uint32_t)copy_operands.index,
      (uint32_t)copy_geometry.index,
      (uint32_t)copy_descs.index,
    };
    agx_resource_group_update(device, resource_group, copy_resources,
                              (uint32_t)(sizeof(copy_resources) / sizeof(copy_resources[0])));
    agx_queue_set_resource_groups(queue, resource_group);

    Agx_Copy_Desc cdesc;
    memset(&cdesc, 0, sizeof(cdesc));
    cdesc.geometry = copy_geometry.gpu_va;
    cdesc.geometry_cpu = copy_geometry.cpu;
    cdesc.operands = copy_operands.gpu_va;
    cdesc.operands_cpu = copy_operands.cpu;
    cdesc.programs = copy_programs.gpu_va;
    cdesc.programs_cpu = copy_programs.cpu;
    cdesc.descriptors = copy_descs.gpu_va;

    Agx_Cmd cmd;
    Agx_Bo no_stream;
    memset(&no_stream, 0, sizeof(no_stream));
    agx_cmd_begin(&cmd, &cmd_memory, &no_stream, &segment_list);

    if (!agx_cmd_begin_copy_encoder(&cmd, &cdesc))
    {
      fprintf(stderr, "copy-probe: begin_copy_encoder failed\n");
      return 1;
    }
    agx_cmd_copy_buffer(&cmd, copy_src.gpu_va, copy_dst.gpu_va, copy_bytes);
    agx_cmd_end_copy_encoder(&cmd);

    /* AGX_COPY_DUP=2: submit the same command buffer twice in one call —
     * exercises the multi-CB IOConnectCallMethod transport (0x1d slow path)
     * to see whether it works at all on this kext. */
    uint32_t submit_count = 1;
    const char* dup_env = getenv("AGX_COPY_DUP");
    if (dup_env != NULL)
    {
      submit_count = (uint32_t)strtoul(dup_env, NULL, 0);
    }
    if (!agx_queue_submit(queue, &cmd, submit_count))
    {
      fprintf(stderr, "copy-probe: submit failed (count=%u)\n", submit_count);
      return 1;
    }
    agx_queue_signal_fence(queue, fence, ++fence_value);
    bool ok = agx_queue_wait_fence(queue, fence, fence_value);
    Agx_Notification notes[8];
    uint32_t drained = agx_drain_notifications(queue, notes, 8);
    for (uint32_t i = 0; i < drained; ++i)
    {
      fprintf(stderr, "copy-probe note[%u]: status=%llu dur=%lldns\n", i,
              (unsigned long long)notes[i].status,
              (long long)(notes[i].end_ns >= notes[i].start_ns
                          ? (long long)(notes[i].end_ns - notes[i].start_ns) : 0));
    }
    fprintf(stderr, "copy-probe: wait_fence=%s drained=%u bytes=%llu\n", ok ? "ok" : "FAILED",
            drained, (unsigned long long)copy_bytes);

    if (getenv("AGX_COPY_DUMP") != NULL)
    {
      const struct { const char* name; const void* cpu; size_t len; } dumps[] = {
        {"geometry", copy_geometry.cpu, 0x80},
        {"programs", copy_programs.cpu, 0x200},
        {"operands", (const uint8_t*)copy_operands.cpu + 0x1200, 0x40},
        {"operands+1480", (const uint8_t*)copy_operands.cpu + 0x1480, 0x20},
      };
      for (uint32_t d = 0; d < sizeof(dumps) / sizeof(dumps[0]); ++d)
      {
        fprintf(stderr, "copy-dump %s:\n", dumps[d].name);
        for (size_t at = 0; at < dumps[d].len; at += 16)
        {
          fprintf(stderr, "  +%04zx:", at);
          for (size_t k = 0; k < 16; ++k)
          {
            fprintf(stderr, " %02x", ((const uint8_t*)dumps[d].cpu)[at + k]);
          }
          fprintf(stderr, "\n");
        }
      }
    }

    /* Readback: did the GPU actually move the bytes? */
    const uint32_t* dst_words = (const uint32_t*)copy_dst.cpu;
    uint64_t mismatches = 0;
    uint64_t first_mismatch_at = 0;
    bool any_nonzero = false;
    for (uint64_t at = 0; at < copy_bytes; at += 4)
    {
      if (dst_words[at / 4] != 0)
      {
        any_nonzero = true;
      }
      if (dst_words[at / 4] != src_words[at / 4])
      {
        if (mismatches == 0)
        {
          first_mismatch_at = at;
        }
        mismatches++;
      }
    }
    fprintf(stderr, "copy-probe readback: %s (mismatches=%llu first=%llu any_written=%s)\n",
            (mismatches == 0 && any_nonzero) ? "BIT-EXACT" : "MISMATCH",
            (unsigned long long)mismatches, (unsigned long long)first_mismatch_at,
            any_nonzero ? "yes" : "no");

    return (mismatches == 0 && any_nonzero) ? 0 : 1;
  }

  /* AGX_SUBMIT_SCAN=1: ring-index probe for the TRAP4 path — snapshot every
   * writable region, run N empty-job submits (fence-waited each), diff for
   * deltas in 1..N. See the helpers above. */
  if (getenv("AGX_SUBMIT_SCAN") != NULL)
  {
    uint32_t submits = 16;
    const char* n_env = getenv("AGX_SUBMIT_N");
    if (n_env != NULL)
    {
      const uint32_t n = (uint32_t)strtoul(n_env, NULL, 0);
      if (n == 0 || n > 4096)
      {
        fprintf(stderr, "submit-scan: AGX_SUBMIT_N must be 1..4096\n");
        return 1;
      }
      submits = n;
    }
    g_cmd_mem_index = cmd_memory.index;
    g_seg_list_index = segment_list.index;
    fprintf(stderr,
            "submit-scan: submits=%u cmd_memory.index=%u segment_list.index=%u "
            "&fence_value=%p (harness counter to exclude)\n",
            submits, g_cmd_mem_index, g_seg_list_index, (void*)&fence_value);
    scan_enumerate();
    scan_snapshot(false);

    for (uint32_t s = 0; s < submits; ++s)
    {
      Agx_Cmd cmd;
      agx_cmd_begin(&cmd, &cmd_memory, &encoder, &segment_list);
      agx_cmd_set_driver_arguments(&cmd, &driver_program_arguments);
      agx_cmd_set_dynamic_state(&cmd, &pipeline_state, DYNAMIC_STATE_OFFSET,
                                DYNAMIC_STATE_BYTES);
      if (!agx_queue_submit(queue, &cmd, 1))
      {
        fprintf(stderr, "submit-scan: submit %u failed\n", s);
        return 1;
      }
      agx_queue_signal_fence(queue, fence, ++fence_value);
      if (!agx_queue_wait_fence(queue, fence, fence_value))
      {
        fprintf(stderr, "submit-scan: wait %u failed\n", s);
        return 1;
      }
    }
    fprintf(stderr, "submit-scan: %u empty-job submits done\n", submits);
    scan_snapshot(true);
    scan_diff(submits);
    return 0;
  }

  /* AGX_NATIVE_PROBE=1: synthesize the captured native TRAP0 submit —
   * snap {2,1,0,&desc0,&desc1} + p4=+0x84, descriptors with our own queue
   * id, a registered BO's gpu_va at +0x20/+0x28, {2, size>>4} at +0x08,
   * handle/ptrs zero (the replay proved the kext tolerates those). First
   * test: empty job — expect rc=0 and benign notifications; escalate to
   * command content once the envelope is accepted. */
  if (getenv("AGX_NATIVE_PROBE") != NULL)
  {
    fprintf(stderr, "native-probe: queue.id=%u\n", (unsigned)queue.id);

    Agx_Bo_Desc native_desc;
    agx_bo_desc_init(&native_desc);
    agx_bo_desc_set_size(&native_desc, 0x1000);
    agx_bo_desc_set_space(&native_desc, AGX_BO_SPACE_CMDBUF);
    Agx_Bo native_bo = agx_bo_alloc(device, &native_desc);
    fprintf(stderr, "native-probe: content BO index=%u gpu_va=%012llx cpu=%p\n",
            native_bo.index, (unsigned long long)native_bo.gpu_va, native_bo.cpu);
    if (!native_bo.cpu || native_bo.gpu_va == 0)
    {
      fprintf(stderr, "native-probe: BO unusable; aborting\n");
      return 1;
    }
    memset(native_bo.cpu, 0, native_bo.size);

    Agx_Native_Descriptors descs;
    memset(&descs, 0, sizeof(descs));
    const uint32_t type_word = 2;
    const uint32_t size_word = (uint32_t)(native_bo.size >> 4);
    memcpy(descs.block0 + 0x08, &type_word, 4);
    memcpy(descs.block0 + 0x0c, &size_word, 4);
    memcpy(descs.block1 + 0x08, &type_word, 4);
    memcpy(descs.block1 + 0x0c, &size_word, 4);
    const uint64_t content_va = native_bo.gpu_va;
    memcpy(descs.block0 + 0x20, &content_va, 8);
    memcpy(descs.block1 + 0x20, &content_va, 8);
    /* +0x28 (block1-only second VA): left zero for the first attempt */

    bool ok = agx_queue_submit_native(queue, &descs);
    fprintf(stderr, "native-probe: submit_native=%s\n", ok ? "rc=0" : "FAILED");

    /* the native path carries no completion token — give the kext a moment,
     * then drain notifications and check whether anything touched the BO */
    usleep(200000);
    Agx_Notification notes[8];
    uint32_t drained = agx_drain_notifications(queue, notes, 8);
    for (uint32_t i = 0; i < drained; ++i)
    {
      fprintf(stderr, "native-probe note[%u]: status=%llu dur=%lldns\n", i,
              (unsigned long long)notes[i].status,
              (long long)(notes[i].end_ns >= notes[i].start_ns
                          ? (long long)(notes[i].end_ns - notes[i].start_ns) : 0));
    }
    fprintf(stderr, "native-probe: drained=%u\n", drained);

    const uint8_t* bytes = (const uint8_t*)native_bo.cpu;
    uint64_t nonzero = 0;
    for (uint64_t i = 0; i < native_bo.size; ++i)
    {
      if (bytes[i]) nonzero++;
    }
    fprintf(stderr, "native-probe: content BO nonzero bytes=%llu\n",
            (unsigned long long)nonzero);
    return ok ? 0 : 1;
  }

  /* AGX_NATIVE_COPY=1: escalate the native probe — build a full copy job
   * (kext-format records) into a REGISTERED BO with a GPU VA, point the
   * descriptor's +0x20 at it, submit natively, and check whether the dst
   * bytes finally move. Hypothesis under test: the kext reads the
   * descriptor's GPU VA as the command record stream for record_type=2. */
  if (getenv("AGX_NATIVE_COPY") != NULL)
  {
    const uint64_t copy_bytes = 256;
    fprintf(stderr, "native-copy: queue.id=%u\n", (unsigned)queue.id);

    Agx_Bo_Desc buf_desc;
    agx_bo_desc_init(&buf_desc);
    agx_bo_desc_set_size(&buf_desc, copy_bytes + 0x1000);
    agx_bo_desc_set_cpu_visible(&buf_desc, true);
    Agx_Bo ncopy_src = agx_bo_alloc(device, &buf_desc);
    Agx_Bo ncopy_dst = agx_bo_alloc(device, &buf_desc);

    /* AGX_NATIVE_SHMEM=1: the command stream lives in the cmd MEMORY shmem
     * (the sel-0x0e allocation the queue already knows) instead of a BO —
     * the replay's two sel-0x0e calls match our cmd_memory/segment_list
     * pattern exactly, suggesting the kext reads the stream from the queue's
     * shmem, not from the descriptor GPU VA. */
    Agx_Bo ncmd_mem;
    if (getenv("AGX_NATIVE_SHMEM") != NULL)
    {
      ncmd_mem = cmd_memory; /* shmem: index/cpu/size, gpu_va unused */
      fprintf(stderr, "native-copy: stream in cmd shmem (index=%u)\n",
              (unsigned)ncmd_mem.index);
    }
    else
    {
      agx_bo_desc_init(&buf_desc);
      agx_bo_desc_set_size(&buf_desc, 0x4000);
      agx_bo_desc_set_space(&buf_desc, AGX_BO_SPACE_CMDBUF);
      ncmd_mem = agx_bo_alloc(device, &buf_desc);
    }
    agx_bo_desc_set_size(&buf_desc, 0x2000);
    Agx_Bo ncopy_programs = agx_bo_alloc(device, &buf_desc);
    Agx_Bo ncopy_operands = agx_bo_alloc(device, &buf_desc);
    Agx_Bo ncopy_geometry = agx_bo_alloc(device, &buf_desc);
    Agx_Bo ncopy_descs = agx_bo_alloc(device, &buf_desc);

    if (!ncopy_src.cpu || !ncopy_dst.cpu || !ncmd_mem.cpu || !ncopy_programs.cpu ||
        !ncopy_operands.cpu || !ncopy_geometry.cpu || !ncopy_descs.cpu)
    {
      fprintf(stderr, "native-copy: a BO is unusable; aborting\n");
      return 1;
    }
    fprintf(stderr, "native-copy: cmd_mem=%u gpu_va=%012llx\n", ncmd_mem.index,
            (unsigned long long)ncmd_mem.gpu_va);

    uint32_t* src_words = (uint32_t*)ncopy_src.cpu;
    for (uint64_t at = 0; at < copy_bytes; at += 4)
    {
      src_words[at / 4] = 0xDA7A0000u + (uint32_t)(at / 4);
    }
    memset(ncopy_dst.cpu, 0x00, ncopy_dst.size);

    /* residency: everything the record references */
    uint32_t native_resources[] = {
      (uint32_t)ncopy_src.index, (uint32_t)ncopy_dst.index,
      (uint32_t)ncmd_mem.index,  (uint32_t)ncopy_programs.index,
      (uint32_t)ncopy_operands.index, (uint32_t)ncopy_geometry.index,
      (uint32_t)ncopy_descs.index,
    };
    agx_resource_group_update(device, resource_group, native_resources,
                              (uint32_t)(sizeof(native_resources) / sizeof(native_resources[0])));
    agx_queue_set_resource_groups(queue, resource_group);

    Agx_Copy_Desc cdesc;
    memset(&cdesc, 0, sizeof(cdesc));
    cdesc.geometry = ncopy_geometry.gpu_va;
    cdesc.geometry_cpu = ncopy_geometry.cpu;
    cdesc.operands = ncopy_operands.gpu_va;
    cdesc.operands_cpu = ncopy_operands.cpu;
    cdesc.programs = ncopy_programs.gpu_va;
    cdesc.programs_cpu = ncopy_programs.cpu;
    cdesc.descriptors = ncopy_descs.gpu_va;

    Agx_Cmd cmd;
    Agx_Bo no_stream;
    memset(&no_stream, 0, sizeof(no_stream));
    agx_cmd_begin(&cmd, &ncmd_mem, &no_stream, &segment_list);
    if (!agx_cmd_begin_copy_encoder(&cmd, &cdesc))
    {
      fprintf(stderr, "native-copy: begin_copy_encoder failed\n");
      return 1;
    }
    agx_cmd_copy_buffer(&cmd, ncopy_src.gpu_va, ncopy_dst.gpu_va, copy_bytes);
    agx_cmd_end_copy_encoder(&cmd);
    agx_cmd_end(&cmd);

    Agx_Native_Descriptors descs;
    memset(&descs, 0, sizeof(descs));
    const uint32_t type_word = 2;
    const uint32_t size_word = (uint32_t)(ncmd_mem.size >> 4);
    memcpy(descs.block0 + 0x08, &type_word, 4);
    memcpy(descs.block0 + 0x0c, &size_word, 4);
    memcpy(descs.block1 + 0x08, &type_word, 4);
    memcpy(descs.block1 + 0x0c, &size_word, 4);
    uint64_t stream_va = getenv("AGX_NATIVE_SHMEM") != NULL ? 0u : ncmd_mem.gpu_va;
    memcpy(descs.block0 + 0x20, &stream_va, 8);
    memcpy(descs.block1 + 0x20, &stream_va, 8);

    bool ok = agx_queue_submit_native(queue, &descs);
    fprintf(stderr, "native-copy: submit_native=%s\n", ok ? "rc=0" : "FAILED");

    usleep(500000);
    Agx_Notification notes[8];
    uint32_t drained = agx_drain_notifications(queue, notes, 8);
    for (uint32_t i = 0; i < drained; ++i)
    {
      fprintf(stderr, "native-copy note[%u]: status=%llu dur=%lldns\n", i,
              (unsigned long long)notes[i].status,
              (long long)(notes[i].end_ns >= notes[i].start_ns
                          ? (long long)(notes[i].end_ns - notes[i].start_ns) : 0));
    }

    const uint32_t* dst_words = (const uint32_t*)ncopy_dst.cpu;
    uint64_t mismatches = 0;
    bool any_nonzero = false;
    for (uint64_t at = 0; at < copy_bytes; at += 4)
    {
      if (dst_words[at / 4] != 0) any_nonzero = true;
      if (dst_words[at / 4] != src_words[at / 4]) mismatches++;
    }
    fprintf(stderr,
            "native-copy readback: %s (mismatches=%llu any_written=%s)\n",
            (mismatches == 0 && any_nonzero) ? "BIT-EXACT — NATIVE COPY EXECUTED" : "MISMATCH",
            (unsigned long long)mismatches, any_nonzero ? "yes" : "no");
    return (mismatches == 0 && any_nonzero) ? 0 : 1;
  }

  /* AGX_NATIVE_FULL=1: dxdirect's own native replay — full captured
   * add-compute op sequence (sel-0x09 resources with VA learning +
   * patching, queue setup, trap0 native submit) on a FRESH user-client
   * connection, verifying the GPU output (11,22,33,44) without Metal.
   * Data: native_ops_data.c (generated from m6_add.cap). */
  if (getenv("AGX_NATIVE_FULL") != NULL)
  {
    bool pass = native_replay_add("AGXAcceleratorG18G", 5000);
    fprintf(stderr, "native-full: %s\n", pass ? "PASS" : "FAIL");
    return pass ? 0 : 1;
  }

  /* Pre-fill the swapchain images with a sentinel from the CPU so the
   * readback after frame 0 can prove both directions of coherence:
   * CPU writes visible to the GPU, GPU writes visible to the CPU. */
  for (uint32_t i = 0; i < swapchain.image_count; ++i)
  {
    if (rt_bo_mode)
    {
      uint8_t* cpu = (uint8_t*)render_target_buffer[i].cpu;
      if (cpu)
      {
        memset(cpu, 0xEE, render_target_buffer[i].size);
      }
      continue;
    }
    IOSurfaceRef img = swapchain.images[i];
    IOSurfaceLock(img, 0, NULL);
    uint32_t* px = (uint32_t*)IOSurfaceGetBaseAddress(img);
    for (size_t p = 0; p < (size_t)width * height; ++p)
    {
      px[p] = 0xDEADBEEFu;
    }
    IOSurfaceUnlock(img, 0, NULL);
  }

  uint64_t frame = 0;

  while (window_poll(&window))
  {
    uint32_t image_index = 0;
    agx_swapchain_acquire(&swapchain, &image_index);

    render_target = render_target_buffer[image_index];

    Agx_Cmd cmd;
    agx_cmd_begin(&cmd, &cmd_memory, &encoder, &segment_list);
    agx_cmd_set_driver_arguments(&cmd, &driver_program_arguments);
    agx_cmd_set_dynamic_state(&cmd, &pipeline_state, DYNAMIC_STATE_OFFSET, DYNAMIC_STATE_BYTES);

    /* AGX_EMPTY_JOB=1: submit the state pushes with NO render pass — isolates
     * queue-level failure from render-pass-execution failure. */
    if (getenv("AGX_EMPTY_JOB") != NULL)
    {
      if (!agx_queue_submit(queue, &cmd, 1))
      {
        fprintf(stderr, "empty job: submit failed on frame %llu\n", (unsigned long long)frame);
        break;
      }
      agx_queue_signal_fence(queue, fence, ++fence_value);
      bool ok = agx_queue_wait_fence(queue, fence, fence_value);
      Agx_Notification notes[8];
      uint32_t drained = agx_drain_notifications(queue, notes, 8);
      for (uint32_t i = 0; i < drained; ++i)
        fprintf(stderr, "empty job frame %llu note[%u]: status=%llu dur=%lldns\n",
                (unsigned long long)frame, i, (unsigned long long)notes[i].status,
                (long long)(notes[i].end_ns >= notes[i].start_ns
                            ? (long long)(notes[i].end_ns - notes[i].start_ns) : 0));
      fprintf(stderr, "empty job frame %llu: wait_fence=%s\n",
              (unsigned long long)frame, ok ? "ok" : "FAILED");
      frame++;
      if (frame >= 4) break;
      continue;
    }

    Agx_Render_Pass_Desc pass;
    agx_render_pass_desc_init(&pass);
    /* AGX_NO_ATTACHMENT=1: a pass with zero attachments — if this completes,
     * the stall is in RT/attachment handling; if it still stalls, the stall is
     * in pass setup itself. */
    pass.attachment_count = getenv("AGX_NO_ATTACHMENT") != NULL ? 0u : 1u;
    pass.width = width;
    pass.height = height;
    agx_render_pass_desc_set_tile_programs(&pass, tile_programs);
    /* AGX_KEEP_TILE_HEAP=1: keep the heap pointer set_tile_programs chose
     * (tile_programs.heap — where the programs actually live) instead of
     * overwriting it with the never-written argument_table BO. Tests whether
     * the G18 firmware actually reads tile programs from tile_program_heap. */
    if (getenv("AGX_KEEP_TILE_HEAP") == NULL)
      pass.tile_program_heap = argument_table.gpu_va;
    /* AGX_NO_UNIFORMS=1: point the uniform slice at VA 0 — if the stall is a
     * uniform-fetch fault, the failure mode/duration should change. */
    pass.uniform_slice = getenv("AGX_NO_UNIFORMS") != NULL ? 0u : descriptors.gpu_va;
    memcpy(pass.clear_color, clear_color, sizeof(clear_color));

    if (!agx_cmd_begin_render_pass(&cmd, &pass))
    {
      fprintf(stderr, "no room in the command buffer for the render encoder\n");
      break;
    }

    if (pass.attachment_count)
      agx_cmd_set_render_target(&cmd, 0, &render_target, width, height, AGX_IMAGE_CHANNELS_R8G8B8A8);

    /* AGX_CLEAR_ONLY=1: bisect the no-write failure — run the pass with just
     * the clear (tile program fetch, RT binding, tile store) and no vertex
     * pipeline or draw. */
    if (getenv("AGX_CLEAR_ONLY") == NULL)
    {
      agx_cmd_bind_vertex_pipeline(&cmd, AGX_VERTEX_PIPELINE_DRIVER, pipeline_programs.gpu_va, varying_components);

      agx_cmd_push_driver_state(&cmd, &pipeline_low);
      agx_cmd_set_pipeline_state(&cmd, &pipeline_state, 0);

      agx_cmd_set_viewport(&cmd, 0, (Agx_Viewport_Desc) {0.0f, 0.0f, (float)width, (float)height, 0.0f, 1.0f});
      agx_cmd_set_scissor_rect(&cmd, 0, (Agx_Scissor_Desc) {0, 0, width, height});

      agx_cmd_set_cull_mode(&cmd, AGX_CULL_MODE_NONE);

      agx_cmd_set_pass_type(&cmd, AGX_PASS_TYPE_OPAQUE);

      agx_cmd_draw(&cmd, AGX_PRIMITIVE_TRIANGLES, VERTEX_COUNT, 1, 0);
    }

    agx_cmd_end_render_pass(&cmd);

    agx_cmd_end(&cmd);

    Agx_Segment_List_Builder residency;
    agx_cmd_residency_begin(&cmd, &residency);

    agx_segment_list_record(&residency, cmd.record_offset[0], cmd.record_size[0]);
    agx_segment_list_add(&residency, &encoder, AGX_RESIDENCY_CLASS_DRIVER_A);
    agx_segment_list_add(&residency, &pool_program_arguments, AGX_RESIDENCY_CLASS_DRIVER_A);
    agx_segment_list_add(&residency, &driver_program_arguments, AGX_RESIDENCY_CLASS_DRIVER_B);
    agx_segment_list_add(&residency, &pipeline_programs, AGX_RESIDENCY_CLASS_DRIVER_A);
    agx_segment_list_add(&residency, &tile_programs.heap, AGX_RESIDENCY_CLASS_DRIVER_B);
    agx_segment_list_add(&residency, &argument_table, AGX_RESIDENCY_CLASS_DRIVER_B);
    agx_segment_list_add(&residency, &pipeline_state, AGX_RESIDENCY_CLASS_SHADER_HEAP);
    agx_segment_list_add(&residency, &shader_pool, AGX_RESIDENCY_CLASS_APP);
    agx_segment_list_add(&residency, &background_object_program, AGX_RESIDENCY_CLASS_APP);

    agx_segment_list_add(&residency, &render_target, AGX_RESIDENCY_CLASS_RENDER_TARGET);
    agx_segment_list_add(&residency, &pipeline_low, AGX_RESIDENCY_CLASS_APP);
    /* AGX_MORE_RESIDENCY: the pass record references the uniform slice
     * (descriptors) and the draw path references vertex_heap, but neither was
     * in the segment list. If an unmapped fetch is the stall, adding them
     * changes the failure. */
    if (getenv("AGX_MORE_RESIDENCY") != NULL)
    {
      agx_segment_list_add(&residency, &descriptors, AGX_RESIDENCY_CLASS_APP);
      agx_segment_list_add(&residency, &vertex_heap, AGX_RESIDENCY_CLASS_APP);
    }

    if (agx_segment_list_finish(&residency) == 0)
    {
      fprintf(stderr, "residency lists did not fit\n");
      break;
    }

    Agx_Image color;
    agx_image_init(&color);
    agx_image_set_image(&color, render_target.gpu_va, width, height);
    agx_image_set_layout(&color, AGX_IMAGE_LAYOUT_INTERCHANGE);
    agx_image_set_extended(&color, true);
    agx_image_set_compression(&color, render_target.gpu_va + AGX_DRAWABLE_METADATA_BYTES(width, height));

    agx_image_set_grid(&color, AGX_IMAGE_GRID_TEXEL);
    agx_image_set_swizzle(&color, AGX_CHANNEL_B, AGX_CHANNEL_G, AGX_CHANNEL_R, AGX_CHANNEL_A);
    agx_image_set_tiles_per_row(&color, AGX_TILES_X(width));
    agx_argument_table_set_image(&driver_program_arguments, &color);

    agx_image_set_grid(&color, AGX_IMAGE_GRID_SAMPLE);
    agx_image_set_swizzle(&color, AGX_CHANNEL_R, AGX_CHANNEL_G, AGX_CHANNEL_B, AGX_CHANNEL_A);
    agx_image_set_tiles_per_row(&color, 4 * AGX_TILES_X(width) - 3);

    agx_driver_arguments_set_render_target(&driver_program_arguments, 0, 0, &color);
    agx_driver_arguments_set_render_target(&driver_program_arguments, 1, 0, &color);

    for (uint32_t v = 0; v < VERTEX_COUNT; ++v)
    {
      vertices[v] = k_triangle[v];
    }

    if (!agx_queue_submit(queue, &cmd, 1))
    {
      fprintf(stderr, "submit failed on frame %u\n", frame);
      break;
    }
    agx_queue_signal_fence(queue, fence, ++fence_value);

    /* On macOS 27 / G18 the queue-side WAIT_EVENT (AGX connection, trap 5)
     * retires correctly while the IOSurface shared-event WAIT_SIGNALED_VALUE
     * times out, so completion is gated on the queue-side wait. */
    if (!agx_queue_wait_fence(queue, fence, fence_value))
    {
      Agx_Notification notes[16];
      uint32_t drained = agx_drain_notifications(queue, notes, 16);
      fprintf(stderr, "frame %u: queue wait failed, %u notification(s), retired=%llu submitted=%llu\n",
              frame, drained,
              (unsigned long long)agx_queue_retired(queue),
              (unsigned long long)agx_queue_submitted(queue));
      for (uint32_t i = 0; i < drained; ++i)
      {
        fprintf(stderr, "  note[%u]: start=%llu end=%llu status=%llu\n", i,
                (unsigned long long)notes[i].start_ns,
                (unsigned long long)notes[i].end_ns,
                (unsigned long long)notes[i].status);
      }
      frame++;
      continue;
    }

    if (getenv("AGX_NO_PRESENT") == NULL)
    {
      agx_swapchain_present(&swapchain);
    }

    if (rt_bo_mode)
    {
      /* Print retirement notifications to watch the GPU status transition. */
      Agx_Notification notes[8];
      uint32_t drained = agx_drain_notifications(queue, notes, 8);
      for (uint32_t i = 0; i < drained; ++i)
      {
        fprintf(stderr, "frame %llu note[%u]: status=%llu dur=%lldns\n",
                (unsigned long long)frame, i,
                (unsigned long long)notes[i].status,
                (long long)(notes[i].end_ns >= notes[i].start_ns
                             ? (long long)(notes[i].end_ns - notes[i].start_ns) : 0));
      }
      /* BO mode: scan the CPU-visible render target directly. */
      uint8_t* cpu = (uint8_t*)render_target_buffer[image_index].cpu;
      if (!cpu)
      {
        fprintf(stderr, "readback: FAIL - render target BO has no CPU mapping\n");
        break;
      }
      size_t bytes = render_target_buffer[image_index].size;
      size_t non_sentinel = 0;
      size_t first_off = (size_t)-1;
      for (size_t i = 0; i + 4 <= bytes; i += 4)
      {
        uint32_t v;
        memcpy(&v, cpu + i, 4);
        if (v != 0xEEEEEEEEu)
        {
          non_sentinel++;
          if (first_off == (size_t)-1)
          {
            first_off = i;
          }
        }
      }
      fprintf(stderr, "readback(bo): %zu/%zu dwords differ from sentinel, first at %zu\n",
              non_sentinel, bytes / 4, first_off == (size_t)-1 ? (size_t)0 : first_off);
      if (non_sentinel > 0)
      {
        size_t shown = 0;
        for (size_t i = 0; i + 16 <= bytes && shown < 8; i += 4)
        {
          uint32_t v;
          memcpy(&v, cpu + i, 4);
          if (v != 0xEEEEEEEEu)
          {
            fprintf(stderr, "  bo[%zu] = %08x\n", i, v);
            shown++;
          }
        }
        fprintf(stderr, "readback(bo): PASS - GPU wrote to the render target\n");
      }
      else
      {
        fprintf(stderr, "readback(bo): FAIL - GPU never wrote the render target\n");
      }
      frame++;
      continue;
    }

    if (frame == 0)
    {
      /* Verify the GPU actually wrote pixels: the surface was prefilled with
       * a sentinel from the CPU before the loop; scan for colors other than
       * the clear color (BGRA8, 0.05/0.05/0.08/1.0). */
      IOSurfaceRef image = swapchain.images[image_index];
      /* Complete the GPU->CPU surface transaction so the CPU sees GPU writes
       * (without this the surface stays GPU-owned and reads are stale). */
      agx_surface_append_transaction(image, fence, fence_value, true);
      fprintf(stderr, "readback: surface %u in_use=%d\n",
              (unsigned)IOSurfaceGetID(image), (int)IOSurfaceIsInUse(image));
      fflush(stderr);
      usleep(50000);
      IOSurfaceLock(image, 0, NULL);
      const uint32_t* px = (const uint32_t*)IOSurfaceGetBaseAddress(image);
      size_t count = (size_t)width * height;
      size_t non_clear = 0;
      size_t exact_clear = 0;
      size_t zeros = 0;
      size_t sentinels = 0;
      for (size_t i = 0; i < count; ++i)
      {
        uint32_t v = px[i];
        if (v == 0u)
        {
          zeros++;
          continue;
        }
        if (v == 0xDEADBEEFu)
        {
          sentinels++;
          continue;
        }
        /* Clear color 0.05,0.05,0.08,1.0 -> BGRA bytes 14 0D 0D FF -> 0xFF0D0D14.
         * Tolerate small rounding differences per channel. */
        uint32_t b = v & 0xFFu, g = (v >> 8) & 0xFFu, r = (v >> 16) & 0xFFu;
        if (v == 0xFF0D0D14u)
        {
          exact_clear++;
        }
        if ((b <= 0x18) && (g <= 0x18) && (r <= 0x18))
        {
          continue;
        }
        if (non_clear == 0 || non_clear % 40000 == 0)
        {
          fprintf(stderr, "pixel[%zu] = %08x\n", i, v);
        }
        non_clear++;
      }
      IOSurfaceUnlock(image, kIOSurfaceLockReadOnly, NULL);
      fprintf(stderr, "readback: %zu/%zu pixels differ from clear color "
                      "(exact_clear=%zu zeros=%zu sentinel=%zu)\n",
              non_clear, count, exact_clear, zeros, sentinels);
      if (non_clear == 0)
      {
        fprintf(stderr, "readback: FAIL - surface only contains the clear color\n");
      }
      else
      {
        fprintf(stderr, "readback: PASS - triangle was rasterized\n");
      }
    }

    frame++;
  }

  agx_destroy_command_queue(device, &queue);
  agx_destroy_device(device);
  agx_swapchain_destroy(&swapchain);
  window_close(&window);
  return 0;
}
