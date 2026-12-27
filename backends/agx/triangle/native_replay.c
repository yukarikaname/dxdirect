/* dxdirect-native replay of the captured AGX add-compute — see native_replay.h.
 *
 * Port of the applegpu standalone replay's mechanics (VA learning + patching
 * + trap0 submit) onto dxdirect's own IOKit path. Data: native_ops_data.c
 * (generated from m6_add.cap by gen_native_ops.py). */

#include "native_replay.h"
#include "native_ops_data.h"

#include <IOKit/IOKitLib.h>
#include <mach/mach_time.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define NATIVE_CLIENT_TYPE 0x100005 /* the user client Metal opens */

/* ---- VA map (captured -> live), port of the replay's AddrMap ---- */

typedef struct
{
  uint64_t old;
  uint64_t new;
} NativePair;

static NativePair g_exact[512];
static size_t     g_n_exact;
static NativePair g_range[512];
static uint64_t   g_range_size[512];
static size_t     g_n_range;

static uint64_t native_remap(uint64_t v)
{
  for (size_t i = 0; i < g_n_exact; ++i)
  {
    if (g_exact[i].old == v)
    {
      return g_exact[i].new;
    }
  }
  for (size_t i = 0; i < g_n_range; ++i)
  {
    if (g_range[i].old <= v && v < g_range[i].old + g_range_size[i])
    {
      return g_range[i].new + (v - g_range[i].old);
    }
  }
  return v;
}

static bool native_add(uint64_t old, uint64_t new)
{
  if (!old || !new)
  {
    return false;
  }
  for (size_t i = 0; i < g_n_exact; ++i)
  {
    if (g_exact[i].old == old)
    {
      return false;
    }
  }
  if (g_n_exact >= 512)
  {
    return false;
  }
  g_exact[g_n_exact++] = (NativePair){old, new};
  return true;
}

static bool native_add_range(uint64_t old, uint64_t new, uint64_t size)
{
  if (!old || !new || !size)
  {
    return false;
  }
  bool learned = native_add(old, new);
  for (size_t i = 0; i < g_n_range; ++i)
  {
    if (g_range[i].old == old && g_range[i].new == new && g_range_size[i] == size)
    {
      return learned;
    }
  }
  if (g_n_range >= 512)
  {
    return learned;
  }
  g_range[g_n_range] = (NativePair){old, new};
  g_range_size[g_n_range] = size;
  g_n_range++;
  return true;
}

/* Remap every 4-aligned u64 in the buffer (the replay's patch_u64_buf). */
static void native_patch(uint8_t *buf, size_t len)
{
  for (size_t off = 0; off + 8 <= len; off += 4)
  {
    uint64_t v = 0;
    memcpy(&v, buf + off, 8);
    uint64_t r = native_remap(v);
    if (r != v)
    {
      memcpy(buf + off, &r, 8);
    }
  }
}

/* ---- dxdirect-authored CDM patches (AGX_NATIVE_CDM_PATCH="off:val,...") ----
 *
 * The captured command resource is identified by its CDM signature
 * (+0x0c == 0x40000001, +0x28 == 0x60000160) and the listed u32 patches are
 * applied to the record before it is written — dxdirect authoring the launch
 * words of a stream it executes. */

typedef struct
{
  uint32_t off;
  uint32_t val;
} CdmPatch;

static CdmPatch  g_cdm_patches[16];
static size_t    g_n_cdm_patches = 0;

static void cdm_patches_load(void)
{
  const char *env = getenv("AGX_NATIVE_CDM_PATCH");
  if (env == NULL)
  {
    return;
  }
  const char *p = env;
  while (*p && g_n_cdm_patches < 16)
  {
    unsigned off = 0, val = 0;
    char *end = NULL;
    off = (unsigned)strtoul(p, &end, 0);
    if (end == p || *end != ':')
    {
      break;
    }
    p = end + 1;
    val = (unsigned)strtoul(p, &end, 0);
    if (end == p)
    {
      break;
    }
    p = end;
    g_cdm_patches[g_n_cdm_patches++] = (CdmPatch){off, val};
    if (*p == ',')
    {
      p++;
    }
  }
  if (g_n_cdm_patches)
  {
    fprintf(stderr, "native-replay: %zu CDM patch(es):", (size_t)g_n_cdm_patches);
    for (size_t i = 0; i < g_n_cdm_patches; ++i)
    {
      fprintf(stderr, " +%#x=%#x", g_cdm_patches[i].off, g_cdm_patches[i].val);
    }
    fprintf(stderr, "\n");
  }
}

/* Binding-table patches: AGX_NATIVE_BIND_SET="slot:rid,..." rewrites the
 * rid low-word of the (size<<32)|rid u64 entries. The table base is found
 * by signature: the first u64 whose low u32 is AGX_NATIVE_BIND_SIG_LO
 * (default 0x30000 = buffer slot 0's captured rid) and high u32 0x100.
 * Proven mechanism: bindings are rid-based (rids deterministic per fresh
 * connection), which is why captured streams contain no VAs at all. */

typedef struct
{
  uint32_t slot;
  uint32_t rid;
} BindPatch;

static BindPatch g_bind_patches[8];
static size_t    g_n_bind_patches = 0;
static uint32_t  g_bind_sig_lo = 0x30000u;

static void bind_patches_load(void)
{
  const char *sig = getenv("AGX_NATIVE_BIND_SIG_LO");
  if (sig)
  {
    g_bind_sig_lo = (uint32_t)strtoul(sig, NULL, 0);
  }
  const char *env = getenv("AGX_NATIVE_BIND_SET");
  if (env == NULL)
  {
    return;
  }
  const char *p = env;
  while (*p && g_n_bind_patches < 8)
  {
    unsigned slot = 0, rid = 0;
    char *end = NULL;
    slot = (unsigned)strtoul(p, &end, 0);
    if (end == p || *end != ':')
    {
      break;
    }
    p = end + 1;
    rid = (unsigned)strtoul(p, &end, 0);
    if (end == p || rid > 0xFFFFFFFFu)
    {
      break;
    }
    p = end;
    g_bind_patches[g_n_bind_patches++] = (BindPatch){slot, rid};
    if (*p == ',')
    {
      p++;
    }
  }
  if (g_n_bind_patches)
  {
    fprintf(stderr, "native-replay: %zu binding patch(es):", (size_t)g_n_bind_patches);
    for (size_t i = 0; i < g_n_bind_patches; ++i)
    {
      fprintf(stderr, " slot%u->rid %#x", g_bind_patches[i].slot, g_bind_patches[i].rid);
    }
    fprintf(stderr, "\n");
  }
}

/* Returns true when the resource contains the binding table; patches the
 * listed slots in place (size word preserved). */
static bool bind_patch_resource(uint8_t *data, size_t size)
{
  if (g_n_bind_patches == 0)
  {
    return false;
  }
  for (size_t off = 0; off + 8 <= size; off += 4)
  {
    uint64_t v = 0;
    memcpy(&v, data + off, 8);
    uint32_t lo = (uint32_t)v, hi = (uint32_t)(v >> 32);
    if (lo != g_bind_sig_lo || hi != 0x100u)
    {
      continue;
    }
    /* signature found at off == slot 0's entry; apply patches relative */
    bool found_all = true;
    for (size_t i = 0; i < g_n_bind_patches; ++i)
    {
      size_t at = off + (size_t)g_bind_patches[i].slot * 8;
      if (at + 8 > size)
      {
        found_all = false;
        break;
      }
      uint64_t cur = 0;
      memcpy(&cur, data + at, 8);
      uint64_t next = (cur & 0xFFFFFFFF00000000ull) | g_bind_patches[i].rid;
      memcpy(data + at, &next, 8);
      fprintf(stderr, "native-replay: bind slot %u: %#llx -> %#llx\n",
              g_bind_patches[i].slot, (unsigned long long)cur, (unsigned long long)next);
    }
    return found_all;
  }
  return false;
}

/* Live address of the binding table's slot-0 entry (recorded during the
 * memory restore phase; the own-resource phase rewrites it in place). */
static uint64_t g_bind_live = 0;

static void bind_table_record(uint64_t target, const uint8_t *data, size_t size)
{
  for (size_t off = 0; off + 8 <= size; off += 4)
  {
    uint64_t v = 0;
    memcpy(&v, data + off, 8);
    uint32_t lo = (uint32_t)v, hi = (uint32_t)(v >> 32);
    if (lo == g_bind_sig_lo && hi == 0x100u)
    {
      g_bind_live = target + off;
      return;
    }
  }
}

/* ---- AGX_NATIVE_OWN_A: dxdirect-owned data path ----
 *
 * Kext policy fact (verified empirically): child creations under the same
 * parent slot reuse the existing rid — cloning a captured child-creation
 * call returns rid 0x30000 regardless of alloc_size, and the returned
 * OUT+16 VA is not CPU-writable. A "fresh rid on demand" therefore does not
 * exist for same-parent children; the rid is a (parent, slot-position)
 * identity.
 *
 * So dxdirect ownership is achieved at the data layer instead: write our
 * own buffer contents ({100,200,300,400} floats) directly into the live
 * mapping of the a/b/out region resource (restored from the capture
 * earlier — its target address is recorded during the memory phase) at
 * slot 0's offset. The binding (slot0 -> rid 0x30000 = region+0) and the
 * launch words (+0x10 threads) are already dxdirect-controlled, so the GPU
 * computes out[i] = own_a[i] + b[i] = {110,220,330,440}. */

static uint64_t g_region_live = 0;

static bool own_resource_phase(io_connect_t conn)
{
  (void)conn;
  if (g_region_live == 0)
  {
    fprintf(stderr, "native-own: region VA not recorded (restore missed?)\n");
    return false;
  }
  const float vals[4] = {100.0f, 200.0f, 300.0f, 400.0f};
  memcpy((void *)(uintptr_t)g_region_live, vals, sizeof(vals));
  fprintf(stderr, "native-own: wrote own data {100,200,300,400} to region %#llx (slot-0 buffer)\n",
          (unsigned long long)g_region_live);
  return true;
}

static bool cdm_is_command_resource(const uint8_t *data, size_t size)
{
  if (size < 0x30)
  {
    return false;
  }
  uint32_t w0c = 0, w28 = 0;
  memcpy(&w0c, data + 0x0c, 4);
  memcpy(&w28, data + 0x28, 4);
  return w0c == 0x40000001u && w28 == 0x60000160u;
}

/* ---- replay ---- */

static uint64_t now_ms(void)
{
  static mach_timebase_info_data_t tb = {0, 0};
  if (tb.denom == 0)
  {
    mach_timebase_info(&tb);
  }
  uint64_t ns = mach_absolute_time() * tb.numer / tb.denom;
  return ns / 1000000;
}

bool native_replay_add(const char *service_name, size_t timeout_ms)
{
  io_service_t service =
      IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching(service_name));
  if (service == 0)
  {
    fprintf(stderr, "native-replay: no service %s\n", service_name);
    return false;
  }
  io_connect_t conn = 0;
  kern_return_t kr = IOServiceOpen(service, mach_task_self(), NATIVE_CLIENT_TYPE, &conn);
  IOObjectRelease(service);
  if (kr != KERN_SUCCESS || conn == 0)
  {
    fprintf(stderr, "native-replay: IOServiceOpen(0x%x) failed 0x%x\n", NATIVE_CLIENT_TYPE, kr);
    return false;
  }
  cdm_patches_load();
  bind_patches_load();
  fprintf(stderr, "native-replay: conn=%#x steps=%zu\n", (unsigned)conn, NATIVE_STEPS_N);

  uint64_t queue_id = 1;
  uint64_t expected_target = 0;
  uint8_t  expected[64];
  size_t   expected_n = 0;
  bool     ok = true;

  for (size_t s = 0; s < NATIVE_STEPS_N && ok; ++s)
  {
    const NativeStep *step = &NATIVE_STEPS[s];
    if (getenv("AGX_NATIVE_TRACE"))
    {
      fprintf(stderr, "native-replay: step %zu kind='%c' idx=%u\n", s, step->kind,
              step->index);
    }

    if (step->kind == 'C')
    {
      const NativeCall *call = &NATIVE_CALLS[step->index];

      uint64_t scalars_in[4];
      memcpy(scalars_in, call->scalars, sizeof(scalars_in));

      uint8_t *sin = NULL;
      size_t   sin_len = 0;
      if (call->struct_in && call->struct_in_len)
      {
        sin_len = call->struct_in_len;
        sin = (uint8_t *)malloc(sin_len);
        memcpy(sin, call->struct_in, sin_len);
        native_patch(sin, sin_len);
      }

      uint8_t sout[128] = {0};
      size_t  sout_sz = call->struct_out_sz;

      if (call->struct_out_sz > sizeof(sout))
      {
        fprintf(stderr, "native-replay: struct_out_sz %zu too big\n", (size_t)call->struct_out_sz);
        free(sin);
        ok = false;
        break;
      }

      /* Mirror the Python replay exactly: every captured call uses
       * scalar_out_cnt=0, so scalars_out/count_out must be NULL — passing
       * a scalar-out buffer for a handler that declares none fails with
       * 0xe00002c2 (verified empirically). */
      kr = IOConnectCallMethod(conn, call->selector,
                               call->n_scalars ? scalars_in : NULL, call->n_scalars,
                               sin, sin ? (uint32_t)sin_len : 0,
                               NULL, NULL,
                               call->struct_out_sz ? sout : NULL,
                               call->struct_out_sz ? &sout_sz : NULL);
      free(sin);

      if (kr != (kern_return_t)call->expected_rc)
      {
        fprintf(stderr, "native-replay: call #%u sel=%#x rc=0x%x expected=0x%x\n",
                (unsigned)step->index, call->selector, (unsigned)kr, call->expected_rc);
        ok = false;
        break;
      }

      /* learn VA maps from 0x09 OUTs (gpu_va range + gpu_va2 exact) and
       * 0x0e shmem OUTs (map range), exactly like the Python replay. */
      if (call->selector == 0x09 && sout_sz >= 0x30 && call->cap8)
      {
        uint64_t live8 = 0, live16 = 0;
        memcpy(&live8, sout + 8, 8);
        memcpy(&live16, sout + 16, 8);
        native_add_range(call->cap8, live8, call->cap0x28);
        native_add(call->cap16, live16);
      }
      else if (call->selector == 0x0e && sout_sz >= 8 && call->cap0)
      {
        uint64_t live0 = 0;
        memcpy(&live0, sout + 0, 8);
        native_add_range(call->cap0, live0, call->capsz);
      }
      else if (call->selector == 0x10 && sout_sz >= 8 && call->cap0)
      {
        /* the notification queue's OUT+0 is another captured buffer VA that
         * resource contents key off; the Python replay learns it with a
         * hardcoded 0x4000 range (learn_shmem_maps(..., 0x4000)) — without
         * this, the 0x4000-byte shmem content restore writes to the stale
         * captured address and SIGBUSes. */
        uint64_t live0 = 0;
        memcpy(&live0, sout + 0, 8);
        native_add_range(call->cap0, live0, 0x4000);
      }
      else if (call->selector == 0x07 && sout_sz >= 8)
      {
        memcpy(&queue_id, sout + 0, 8);
      }
      continue;
    }

    if (step->kind == 'M')
    {
      const NativeMem *mem = &NATIVE_MEMS[step->index];
      uint8_t *data = (uint8_t *)malloc(mem->size);
      memcpy(data, mem->data, mem->size);
      native_patch(data, mem->size);

      if (mem->kind == 1 && g_n_cdm_patches && cdm_is_command_resource(data, mem->size))
      {
        for (size_t i = 0; i < g_n_cdm_patches; ++i)
        {
          if (g_cdm_patches[i].off + 4 <= mem->size)
          {
            memcpy(data + g_cdm_patches[i].off, &g_cdm_patches[i].val, 4);
          }
        }
        fprintf(stderr, "native-replay: CDM patches applied to resource %#llx\n",
                (unsigned long long)mem->address);
      }
      if (mem->kind == 1 && g_n_bind_patches)
      {
        bind_patch_resource(data, mem->size);
      }
      uint64_t target = native_remap(mem->address);
      if (mem->kind == 1)
      {
        bind_table_record(target, data, mem->size);
        /* the a/b/out region resource (captured 0x10b5a4000, 0x20000 B):
         * its live target is where dxdirect-owned data gets written */
        if (mem->address == 0x10b5a4000u)
        {
          g_region_live = target;
        }
      }
      if (getenv("AGX_NATIVE_TRACE"))
      {
        fprintf(stderr, "native-replay: mem kind=%u addr=%#llx -> target=%#llx size=%u\n",
                mem->kind, (unsigned long long)mem->address, (unsigned long long)target,
                mem->size);
      }
      if (mem->kind == 1) /* resource content */
      {
        memcpy((void *)(uintptr_t)target, data, mem->size);
      }
      else if (mem->kind == 3) /* expected output */
      {
        expected_target = target;
        expected_n = mem->size > sizeof(expected) ? sizeof(expected) : mem->size;
        memcpy(expected, data, expected_n);
      }
      free(data);
      continue;
    }

    if (step->kind == 'T')
    {
      if (getenv("AGX_NATIVE_OWN_A") != NULL && !own_resource_phase(conn))
      {
        ok = false;
        break;
      }
      /* snap {record_type, submit_flags, reserved=0, cb0, cb1} + 40B zero;
       * descriptors zeroed (proven decorative); p4 = snap + p4_offset. */
      uint8_t desc0[48] = {0};
      uint8_t desc1[48] = {0};
      void   *buf = NULL;
      if (posix_memalign(&buf, 16, 0x140) != 0)
      {
        ok = false;
        break;
      }
      memset(buf, 0, 0x140);
      uint8_t *snap = (uint8_t *)buf;
      uint32_t rtype = NATIVE_TRAP.record_type;
      uint32_t flags = NATIVE_TRAP.submit_flags;
      uint64_t reserved = 0;
      uint64_t cb0 = (uint64_t)(uintptr_t)desc0;
      uint64_t cb1 = (uint64_t)(uintptr_t)desc1;
      memcpy(snap + 0x00, &rtype, 4);
      memcpy(snap + 0x04, &flags, 4);
      memcpy(snap + 0x08, &reserved, 8);
      memcpy(snap + 0x10, &cb0, 8);
      memcpy(snap + 0x18, &cb1, 8);

      kr = IOConnectTrap4(conn, 0, queue_id, NATIVE_TRAP.p2, (uintptr_t)snap,
                          (uintptr_t)snap + NATIVE_TRAP.p4_offset);
      free(buf);
      if (kr != KERN_SUCCESS)
      {
        fprintf(stderr, "native-replay: trap0 rc=0x%x (queue=%llu)\n", (unsigned)kr,
                (unsigned long long)queue_id);
        ok = false;
        break;
      }
      fprintf(stderr, "native-replay: trap0 submitted (queue=%llu)\n",
              (unsigned long long)queue_id);
      continue;
    }
  }

  if (!ok)
  {
    IOServiceClose(conn);
    return false;
  }

  /* optional expected override: AGX_NATIVE_EXPECT_F4="110,220,330,440" */
  const char *expect_f4 = getenv("AGX_NATIVE_EXPECT_F4");
  if (expect_f4 != NULL)
  {
    float vals[4];
    if (sscanf(expect_f4, "%f,%f,%f,%f", &vals[0], &vals[1], &vals[2], &vals[3]) == 4)
    {
      memcpy(expected, vals, sizeof(vals));
      expected_n = sizeof(vals);
      fprintf(stderr, "native-replay: expected overridden to %s\n", expect_f4);
    }
  }

  /* poll the expected output at its remapped address */
  uint64_t deadline = now_ms() + (timeout_ms ? timeout_ms : 5000);
  bool     pass = false;
  uint8_t  actual[64] = {0};
  while (now_ms() < deadline)
  {
    memset(actual, 0, sizeof(actual));
    memcpy(actual, (const void *)(uintptr_t)expected_target, expected_n);
    if (memcmp(actual, expected, expected_n) == 0)
    {
      pass = true;
      break;
    }
    usleep(10000);
  }

  fprintf(stderr, "native-replay: %s output (expected", pass ? "PASS —" : "FAIL —");
  for (size_t i = 0; i < expected_n; ++i)
  {
    fprintf(stderr, " %02x", expected[i]);
  }
  fprintf(stderr, ", actual");
  for (size_t i = 0; i < expected_n; ++i)
  {
    fprintf(stderr, " %02x", actual[i]);
  }
  fprintf(stderr, ")\n");
  IOServiceClose(conn);
  return pass;
}