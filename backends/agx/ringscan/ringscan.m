/* ringscan — self-trace RE probe for the AGX submission ring (NOTES strategy #3).
 *
 * agx-re's cmdstream docs: modern Metal submits via a shared-memory ring whose
 * producer index advances a fixed stride per submit (0x58 B/submit on
 * M4/macOS 26), plus completion records at the same cadence; the doorbell is
 * a store into a firmware-shared page whose location is an open item even
 * there. This probe does the discovery from inside a process that DOES submit:
 *
 *   1. record every writable VM region base BEFORE Metal init,
 *   2. create an MTLDevice + queue + buffers (IOGPU/Metal allocations land as
 *      new regions — the candidate set),
 *   3. run THREE commit rounds with DIFFERENT commit counts (8, 3, 8) and
 *      snapshot after each,
 *   4. a word whose deltas scale with the commit counts — delta/8 == delta/3
 *      == delta/8 (integer, nonzero) — is a per-submit counter: the stride is
 *      delta/commits. Constant-delta words (same delta in both 8-rounds) are
 *      reported separately (per-round/per-frame counters).
 *   5. for every hit: context dump (AGX_RING_CONTEXT), the region's GPU-VA
 *      density (u64s in [2^40, 2^48) — ring/record tables are dense in GPU
 *      VAs), and the mapping's username when the kernel exposes one.
 *
 * Pure RE tooling — not part of the dxdirect runtime. Build: sh build.sh
 */

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <mach/mach.h>
#import <stdio.h>
#import <stdlib.h>
#import <string.h>

#define RING_STEP_M4 0x58u /* agx-re documented stride on M4/macOS 26 */

typedef struct
{
  vm_address_t base;
  size_t       size;
  uint8_t**    snaps; /* one per round */
} Region;

typedef struct
{
  Region* items;
  size_t  count;
  size_t  capacity;
} RegionList;

static RegionList g_pre;  /* bases only (snaps NULL) */
static RegionList g_post; /* candidates with snapshots */
static size_t     g_snapshot_bytes = 0;
static size_t     g_budget_skipped = 0;
static size_t     g_budget_bytes = 0;

/* Snapshot slots: 0 = baseline (pre-round), 1 = after round A, 2 = after
 * round B. Two rounds with DIFFERENT commit counts make a word's deltas
 * prove proportionality (stride = delta/commits) instead of matching one
 * guessed constant. */
#define SNAP_SLOTS 3
static const uint32_t kRoundA = 8;
static const uint32_t kRoundB = 3;

static RegionList* list_grow(RegionList* l, size_t need)
{
  if (need <= l->capacity)
  {
    return l;
  }
  size_t cap = l->capacity ? l->capacity : 1024;
  while (cap < need)
  {
    cap *= 2;
  }
  l->items = (Region*)realloc(l->items, cap * sizeof(Region));
  if (!l->items)
  {
    fprintf(stderr, "ringscan: out of memory growing region list\n");
    exit(1);
  }
  l->capacity = cap;
  return l;
}

static uint8_t* snapshot_region(vm_address_t base, size_t size)
{
  uint8_t* buf = (uint8_t*)malloc(size);
  if (!buf)
  {
    return NULL;
  }
  mach_vm_size_t got = 0;
  if (vm_read_overwrite(mach_task_self(), base, size, (vm_address_t)buf, &got) != KERN_SUCCESS ||
      got != size)
  {
    free(buf);
    return NULL;
  }
  return buf;
}

static bool base_in(const vm_address_t* bases, size_t count, vm_address_t b)
{
  for (size_t i = 0; i < count; ++i)
  {
    if (bases[i] == b)
    {
      return true;
    }
  }
  return false;
}

/* Enumerate writable regions. When `exclude` is set, only regions whose base
 * is NOT in the exclude list are appended to `out` (with a snapshot). Always
 * appends bases to g_pre when collecting. */
static void scan_regions(RegionList* out, const vm_address_t* exclude, size_t exclude_count,
                         bool collect_bases, bool take_snapshots)
{
  mach_vm_address_t addr = 0;
  size_t            seen = 0, writable = 0, oversized = 0;
  const size_t      kMaxSize = 16u * 1024u * 1024u;

  for (;;)
  {
    mach_vm_address_t          a = addr;
    mach_vm_size_t             size = 0;
    vm_region_submap_info_data_64_t info;
    mach_msg_type_number_t     info_count = VM_REGION_SUBMAP_INFO_COUNT_64;
    mach_msg_type_number_t     depth = 0; /* in/out — NOT the info count */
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
    if (addr == 0 || a == 0)
    {
      continue;
    }
    const vm_prot_t prot = info.protection & info.max_protection;
    if ((prot & VM_PROT_WRITE) == 0)
    {
      continue;
    }
    writable++;
    if (size == 0 || size > kMaxSize)
    {
      oversized++;
      continue;
    }
    if (exclude && base_in(exclude, exclude_count, a))
    {
      continue;
    }
    if (collect_bases)
    {
      list_grow(&g_pre, g_pre.count + 1);
      g_pre.items[g_pre.count++].base = a;
      continue;
    }
    /* Memory budget: 3 full snapshots per region would blow past 10GB on a
     * 67k-region Metal process. The ring is a small control structure, so
     * cap the total snapshot bytes (AGX_RING_BUDGET_MB, default 2048) and
     * record overspill regions WITHOUT snapshots (base/size only — they are
     * reported in the summary but skipped by the delta scan). */
    if (g_budget_bytes == 0)
    {
      const char* mb = getenv("AGX_RING_BUDGET_MB");
      g_budget_bytes = (mb ? (size_t)strtoull(mb, NULL, 0) : 2048ull) * 1024ull * 1024ull;
    }
    list_grow(out, out->count + 1);
    Region* r = &out->items[out->count];
    r->base = a;
    r->size = size;
    r->snaps = NULL;
    if (take_snapshots)
    {
      if (g_budget_bytes && g_snapshot_bytes + size * SNAP_SLOTS > g_budget_bytes)
      {
        g_budget_skipped++;
      }
      else
      {
        r->snaps = (uint8_t**)calloc(SNAP_SLOTS, sizeof(uint8_t*));
        for (int i = 0; i < SNAP_SLOTS; ++i)
        {
          r->snaps[i] = snapshot_region(a, size);
        }
        g_snapshot_bytes += size * SNAP_SLOTS;
      }
    }
    out->count++;
  }
  fprintf(stderr, "ringscan: snapshot budget used %.1f MB / %zu MB, %zu region(s) skipped\n",
          (double)g_snapshot_bytes / (1024 * 1024), g_budget_bytes >> 20, g_budget_skipped);
  fprintf(stderr, "ringscan: scan seen=%zu writable=%zu oversized(>%zuMB) kept=%zu\n", seen,
          writable, kMaxSize >> 20, out ? out->count : 0);
}

static void resnap_all(RegionList* l, int round)
{
  for (size_t i = 0; i < l->count; ++i)
  {
    Region* r = &l->items[i];
    if (!r->snaps)
    {
      continue;
    }
    free(r->snaps[round]);
    r->snaps[round] = snapshot_region(r->base, r->size);
  }
}

/* Count u64s landing in the GPU VA space [2^40, 2^48) in a snapshot. */
static size_t gpu_va_density(const uint8_t* snap, size_t size)
{
  size_t n = 0;
  for (size_t off = 0; off + 8 <= size; off += 8)
  {
    uint64_t v = 0;
    memcpy(&v, snap + off, 8);
    if (v >= (1ull << 40) && v < (1ull << 48))
    {
      n++;
    }
  }
  return n;
}

static void dump_context(Region* r, int round, size_t off)
{
  const uint8_t* s = r->snaps[round];
  if (!s)
  {
    return;
  }
  const size_t cstart = off >= 64 ? off - 64 : 0;
  for (size_t c = cstart; c + 16 <= off + 72 && c + 16 <= r->size; c += 16)
  {
    fprintf(stderr, "  ctx[%d] %#05zx:", round, c);
    for (size_t k = 0; k < 16; ++k)
    {
      fprintf(stderr, " %02x", s[c + k]);
    }
    fprintf(stderr, "\n");
  }
}

/* The mapping's backing object: vm_region_recurse_64 hands back an object
 * port; for IOKit-shared memory it is an IOAddressSpace/IOMemoryMap object.
 * We can't name it from userspace without task internals, but the object's
 * existence + share mode already separate IOKit mappings from malloc heap. */
static void dump_object(Region* r)
{
  mach_vm_address_t          a = r->base;
  mach_vm_size_t             size = 0;
  vm_region_submap_info_data_64_t info;
  mach_msg_type_number_t     info_count = VM_REGION_SUBMAP_INFO_COUNT_64;
  mach_msg_type_number_t     depth = 0;
  mach_port_t                object = MACH_PORT_NULL;
  kern_return_t kr = vm_region_recurse_64(mach_task_self(), &a, &size, &depth,
                                          (vm_region_info_t)&info, &info_count);
  if (kr == KERN_SUCCESS)
  {
    fprintf(stderr, "  object=%#x share_mode=%d is_submap=%d offset=%llu ref_count=%u\n", object,
            info.share_mode, info.is_submap, (unsigned long long)info.offset, info.ref_count);
    if (object != MACH_PORT_NULL)
    {
      mach_port_deallocate(mach_task_self(), object);
    }
  }
}

/* u64 stride hits whose value carries bits above 2^48 (tagged/encoded —
 * not a plain user VA): candidates for the ring/RBT record tables. */
typedef struct
{
  size_t region;
  size_t off;
  bool   tagged; /* value had bits >= 2^48 */
  uint64_t stride;
} RecordHit;

static RecordHit g_record_hits[64];
static size_t    g_record_hit_count = 0;

/* v5: rank shared candidate regions by how many u64 words they changed
 * across the commit rounds, and map the changed words. The ring buffer
 * itself must light up here: it is shared memory the kext/firmware
 * consumes, and every commit writes a slot. */
static void scan_changed_regions(RegionList* l, size_t top)
{
  typedef struct
  {
    size_t idx;
    size_t changed;
  } Changed;
  Changed list[512];
  size_t  n = 0;

  for (size_t i = 0; i < l->count && n < 512; ++i)
  {
    Region* r = &l->items[i];
    if (!r->snaps || !r->snaps[0] || !r->snaps[2])
    {
      continue;
    }
    size_t changed = 0;
    for (size_t off = 0; off + 8 <= r->size; off += 8)
    {
      uint64_t a = 0, b = 0;
      memcpy(&a, r->snaps[0] + off, 8);
      memcpy(&b, r->snaps[2] + off, 8);
      if (a != b)
      {
        changed++;
      }
    }
    if (changed > 0)
    {
      list[n++] = (Changed){i, changed};
    }
  }
  for (size_t i = 1; i < n; ++i)
  {
    Changed key = list[i];
    size_t j = i;
    while (j > 0 && list[j - 1].changed < key.changed)
    {
      list[j] = list[j - 1];
      j--;
    }
    list[j] = key;
  }

  fprintf(stderr, "v5: %zu region(s) changed across the commit rounds\n", n);
  for (size_t k = 0; k < n && k < top; ++k)
  {
    Region* r = &l->items[list[k].idx];
    fprintf(stderr, "v5 CHANGED #%zu region=%#lx size=%#zx changed_words=%zu\n", k,
            (unsigned long)r->base, r->size, list[k].changed);
    size_t shown = 0;
    for (size_t off = 0; off + 8 <= r->size && shown < 64; off += 8)
    {
      uint64_t a = 0, b = 0;
      memcpy(&a, r->snaps[0] + off, 8);
      memcpy(&b, r->snaps[2] + off, 8);
      if (a != b)
      {
        fprintf(stderr, "  +%#06zx: %016llx -> %016llx\n", off,
                (unsigned long long)a, (unsigned long long)b);
        shown++;
      }
    }
  }
}

static void scan(RegionList* l)
{
  size_t stride_hits = 0;

  for (size_t i = 0; i < l->count; ++i)
  {
    Region* r = &l->items[i];
    if (!r->snaps || !r->snaps[0] || !r->snaps[1] || !r->snaps[2])
    {
      continue;
    }
    const uint64_t cA = kRoundA, cB = kRoundB;

    for (size_t off = 0; off + 8 <= r->size; off += 4)
    {
      const uint8_t *a = r->snaps[0] + off, *b = r->snaps[1] + off, *c = r->snaps[2] + off;

      uint64_t va = 0, vb = 0, vc = 0;
      memcpy(&va, a, 8);
      memcpy(&vb, b, 8);
      memcpy(&vc, c, 8);
      uint64_t dA = vb - va; /* delta over kRoundA commits */
      uint64_t dB = vc - vb; /* delta over kRoundB commits */

      /* Stride test: deltas proportional to the commit counts (8 vs 3). */
      bool stride = dA != 0 && dA * cB == dB * cA && dA < (1ull << 24);
      if (stride)
      {
        uint64_t stride_per = dA / cA;
        fprintf(stderr,
                "STRIDE-u64 %s region=%#lx+%#zx stride=0x%llx/commit: %llu -> %llu -> %llu\n",
                stride_per == RING_STEP_M4 ? "[M4-STEP-0x58]" : "", (unsigned long)r->base, off,
                (unsigned long long)stride_per, (unsigned long long)va, (unsigned long long)vb,
                (unsigned long long)vc);
        if (getenv("AGX_RING_CONTEXT"))
        {
          dump_context(r, 2, off);
          dump_object(r);
          fprintf(stderr, "  gpu-va density: %zu / %zu u64 slots\n",
                  gpu_va_density(r->snaps[2], r->size), r->size / 8);
        }
        if (g_record_hit_count < 256)
        {
          g_record_hits[g_record_hit_count++] =
              (RecordHit){i, off, (va >> 48) != 0, dA / cA};
        }
        stride_hits++;
        continue;
      }

      uint32_t ua = 0, ub = 0, uc = 0;
      memcpy(&ua, a, 4);
      memcpy(&ub, b, 4);
      memcpy(&uc, c, 4);
      uint64_t eA = ub - ua, eB = uc - ub;
      bool estride = eA != 0 && eA * cB == eB * cA && eA < (1u << 22);
      if (estride)
      {
        fprintf(stderr, "STRIDE-u32 region=%#lx+%#zx stride=0x%llx/commit: %u -> %u -> %u\n",
                (unsigned long)r->base, off, (unsigned long long)(eA / cA), ua, ub, uc);
        if (getenv("AGX_RING_CONTEXT"))
        {
          dump_context(r, 2, off);
        }
        stride_hits++;
      }

      if (stride_hits > 600)
      {
        fprintf(stderr, "... hit cap reached\n");
        return;
      }
    }
  }
  fprintf(stderr, "scan done: %zu stride hit(s)\n", stride_hits);
}

/* Workload shapes for the record-table diff: the ring/RBT grammar should
 * expose payload size and workload class in some field — running the same
 * scan machinery over different shapes and diffing the dumps localizes it. */
typedef enum
{
  kWorkBlit = 0,    /* 256 B blit copy   */
  kWorkLarge = 1,   /* 64 KiB blit copy  */
  kWorkCompute = 2, /* trivial dispatch  */
  kWorkCount = 3
} Workload;

static const char *kWorkNames[kWorkCount] = {"blit256", "blit64k", "compute"};

static id <MTLComputePipelineState> g_compute_pso = nil;

static void do_commits_workload(int n, Workload work);

/* Dump 0x40-byte records around a hit: `before` records before, `after`
 * after, from one snapshot; each record printed as 8 u64s. */
static void dump_records(Region* r, int snap, size_t off, int before, int after,
                         const char* label)
{
  const uint8_t* s = r->snaps[snap];
  if (!s)
  {
    return;
  }
  fprintf(stderr, "--- %s records around +%#zx (snap %d) ---\n", label, off, snap);
  for (int k = -before; k <= after; ++k)
  {
    const long start = (long)off + (long)k * 0x40;
    if (start < 0 || (size_t)start + 0x40 > r->size)
    {
      continue;
    }
    fprintf(stderr, "rec%+03d:", k);
    for (int w = 0; w < 8; ++w)
    {
      uint64_t v = 0;
      memcpy(&v, s + start + (size_t)w * 8, 8);
      fprintf(stderr, " %016llx", (unsigned long long)v);
    }
    fprintf(stderr, "\n");
  }
}

/* Dump ±span bytes around a word offset as u64 rows, from one snapshot. */
static void dump_words(Region* r, int snap, size_t off, size_t span, const char* label)
{
  const uint8_t* s = r->snaps[snap];
  if (!s)
  {
    return;
  }
  const size_t start = off >= span ? off - span : 0;
  const size_t end = off + span + 8 < r->size ? off + span + 8 : r->size;
  fprintf(stderr, "--- %s words %#zx..%#zx (region %#lx, snap %d) ---\n", label, start, end,
          (unsigned long)r->base, snap);
  for (size_t at = start + (start & 7); at + 8 <= end; at += 8)
  {
    uint64_t v = 0;
    memcpy(&v, s + at, 8);
    fprintf(stderr, "  +%#05zx%s: %016llx\n", at, at == off ? " *" : " ",
            (unsigned long long)v);
  }
}

/* Census: every u64 in the hit's region whose deltas match the same stride
 * ratio (producer/consumer pairs usually live on one page). */
static void census_stride(Region* r, size_t off, uint64_t stride_per_commit)
{
  const uint8_t *a = r->snaps[0], *b = r->snaps[1], *c = r->snaps[2];
  if (!a || !b || !c)
  {
    return;
  }
  const uint64_t dA = stride_per_commit * kRoundA;
  const uint64_t dB = stride_per_commit * kRoundB;
  fprintf(stderr, "--- census stride=0x%llx/commit around region %#lx ---\n",
          (unsigned long long)stride_per_commit, (unsigned long)r->base);
  size_t found = 0;
  for (size_t at = 0; at + 8 <= r->size; at += 4)
  {
    uint64_t va = 0, vb = 0, vc = 0;
    memcpy(&va, a + at, 8);
    memcpy(&vb, b + at, 8);
    memcpy(&vc, c + at, 8);
    if ((vb - va) == dA && (vc - vb) == dB)
    {
      fprintf(stderr, "  +%#06zx: %llu -> %llu -> %llu%s\n", at,
              (unsigned long long)va, (unsigned long long)vb, (unsigned long long)vc,
              at == off ? "  (hit)" : "");
      if (++found >= 32)
      {
        fprintf(stderr, "  ... census cap\n");
        return;
      }
    }
  }
  fprintf(stderr, "  census: %zu match(es)\n", found);
}

/* For every tagged-VA record hit: dump the table under the blit baseline
 * (snap_c), then run 8 commits of each alternative workload, re-snapshot,
 * and dump again — the field that changes with payload/workload is the
 * grammar clue. */
static void diff_record_tables(RegionList* l)
{
  for (size_t h = 0; h < g_record_hit_count; ++h)
  {
    if (!g_record_hits[h].tagged)
    {
      continue; /* counters get the words+census treatment instead */
    }
    Region* r = &l->items[g_record_hits[h].region];
    const size_t off = g_record_hits[h].off;
    dump_records(r, 2, off, 2, 6, "baseline blit256");

    for (Workload work = kWorkLarge; work < kWorkCount; ++work)
    {
      do_commits_workload(8, work);
      uint8_t* fresh = snapshot_region(r->base, r->size);
      if (!fresh)
      {
        continue;
      }
      free(r->snaps[2]);
      r->snaps[2] = fresh;
      dump_records(r, 2, off, 2, 6, kWorkNames[work]);

      /* restore the baseline snapshot for the next workload's diff */
      do_commits_workload(8, kWorkBlit);
      uint8_t* restored = snapshot_region(r->base, r->size);
      if (restored)
      {
        free(r->snaps[2]);
        r->snaps[2] = restored;
      }
    }
  }
}

static id <MTLDevice> g_device = nil;


static void do_commits_workload(int n, Workload work)
{
  id <MTLCommandQueue> queue = [g_device newCommandQueue];

  if (work == kWorkCompute)
  {
    if (g_compute_pso == nil)
    {
      NSError *err = nil;
      id <MTLLibrary> lib = [g_device newLibraryWithSource:
              @"#include <metal_stdlib>\n"
              @"kernel void k(device float *b [[buffer(0)]]) { b[0] = 1.0f; }"
              options:nil error:&err];
      if (!lib || err)
      {
        fprintf(stderr, "ringscan: compute library failed: %s\n",
                err ? [[err localizedDescription] UTF8String] : "nil");
        return;
      }
      g_compute_pso = [g_device newComputePipelineStateWithFunction:[lib newFunctionWithName:@"k"]
                                                              error:&err];
      if (!g_compute_pso || err)
      {
        fprintf(stderr, "ringscan: compute pipeline failed: %s\n",
                err ? [[err localizedDescription] UTF8String] : "nil");
        return;
      }
    }
    id <MTLBuffer> out = [g_device newBufferWithLength:64 options:MTLResourceStorageModeShared];
    for (int i = 0; i < n; ++i)
    {
      id <MTLCommandBuffer> cb = [queue commandBuffer];
      id <MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
      [enc setComputePipelineState:g_compute_pso];
      [enc setBuffer:out offset:0 atIndex:0];
      [enc dispatchThreads:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
      [enc endEncoding];
      [cb commit];
      [cb waitUntilCompleted];
    }
    return;
  }

  const NSUInteger size = work == kWorkLarge ? 65536 : 256;
  id <MTLBuffer> src = [g_device newBufferWithLength:size options:MTLResourceStorageModeShared];
  id <MTLBuffer> dst = [g_device newBufferWithLength:size options:MTLResourceStorageModeShared];
  memset(src.contents, 0xAB, size);
  for (int i = 0; i < n; ++i)
  {
    id <MTLCommandBuffer> cb = [queue commandBuffer];
    id <MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
    [blit copyFromBuffer:src sourceOffset:0 toBuffer:dst destinationOffset:0 size:size];
    [blit endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
  }
}

static void do_commits(int n)
{
  do_commits_workload(n, kWorkBlit);
}

int main(void)
{
  @autoreleasepool
  {
    scan_regions(&g_pre, NULL, 0, true, false);
    fprintf(stderr, "ringscan: %zu pre-Metal writable region bases recorded\n", g_pre.count);

    g_device = MTLCreateSystemDefaultDevice();
    if (!g_device)
    {
      fprintf(stderr, "ringscan: no Metal device (headless GPU missing?)\n");
      return 1;
    }
    fprintf(stderr, "ringscan: device=%s\n", [[g_device name] UTF8String]);

    /* Warm the driver once so lazy allocations exist before the candidate set. */
    do_commits(1);

    /* Candidate set: regions new since before Metal init, snapshotted as round 0. */
    scan_regions(&g_post, g_pre.items, g_pre.count, false, true);
    fprintf(stderr, "ringscan: %zu candidate regions NEW since Metal init\n", g_post.count);

    do_commits((int)kRoundA);
    resnap_all(&g_post, 1);
    do_commits((int)kRoundB);
    resnap_all(&g_post, 2);

    scan(&g_post);

    if (getenv("AGX_RING_CHANGED") != NULL)
    {
      scan_changed_regions(&g_post, 12);
    }

    if (getenv("AGX_RING_DIFF") != NULL)
    {
      size_t tagged = 0;
      for (size_t i = 0; i < g_record_hit_count; ++i)
      {
        if (g_record_hits[i].tagged)
        {
          tagged++;
        }
      }
      if (tagged > 0)
      {
        fprintf(stderr, "\nringscan: %zu tagged-VA record hit(s); diffing tables\n", tagged);
        diff_record_tables(&g_post);
      }

      /* Non-tagged stride hits: raw context + same-stride census. These are
       * the producer/consumer index candidates (the record dump filters on
       * bits >= 2^48, which small counters never have). */
      for (size_t i = 0; i < g_record_hit_count; ++i)
      {
        const RecordHit* h = &g_record_hits[i];
        if (h->tagged)
        {
          continue;
        }
        Region* r = &g_post.items[h->region];
        char label[64];
        snprintf(label, sizeof(label), "counter hit +%#zx stride 0x%llx", h->off,
                 (unsigned long long)h->stride);
        dump_words(r, 0, h->off, 128, label);
        dump_words(r, 2, h->off, 128, "counter hit (post-rounds)");
        census_stride(r, h->off, h->stride);
      }
    }
    return 0;
  }
}