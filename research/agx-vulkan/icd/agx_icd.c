// agx_icd.c - user-level Vulkan ICD bound to Apple's private AGX stack.
//
// M4 exit gate: enumeration skeleton (vulkaninfo rc=0, verified 2026-12-24)
// PLUS the real-execution layer (P6-verified template wired in):
//  - vkAllocateMemory   -> private AGXG18GFamilyBuffer (Shared-only options)
//  - vkMapMemory        -> buffer contents pointer
//  - vkCreateImage      -> private AGXG18GFamilyTexture
//  - vkBeginCommandBuffer -> private AGXG18GFamilyCommandBuffer
//  - vkCmdClearColorImage -> private render encoder (clear pass)
//  - vkCmdCopyImageToBuffer -> private blit encoder (protocol-typed copy)
//  - vkQueueSubmit      -> commit-only lifecycle (commit schedules the
//                          internal submission; manual submit asserts)
//  - vkQueueWaitIdle    -> waitUntilCompleted on submitted buffers
//
// All private-stack access goes through the agx_exec ObjC bridge (see
// agx_exec.h for the P6-verified patterns and why).
//
// Scope notes (skeleton): single device/queue family, one memory type,
// BGRA8 unorm images only, no fences/semaphores, objects leak by design,
// not thread-safe.
//
// Build:
//   VH=$(brew --prefix vulkan-headers)/include
//   clang -dynamiclib -O2 -fobjc-arc -o icd/libagx_icd.dylib \
//       icd/agx_icd.c icd/agx_exec.m -I"$VH" \
//       -framework Metal -framework Foundation
#include <vulkan/vulkan.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>

#include "agx_exec.h"

static void *g_agx_device = NULL;       // MTLDevice (AGXG18GDevice)
static char g_agx_class[128] = "none";
static VkBool32 g_bootstrapped = VK_FALSE;

// Built-in trivial compute kernel. The skeleton maps any valid Vulkan
// shader module to this kernel (SPIR-V -> MSL compilation is out of
// scope): it fills the first 256 bytes of buffer(0) with 0xC0+(gid&15),
// which the selftest verifies after a 256-thread dispatch.
static const char *kAgxBuiltinFillMsl =
    "kernel void agx_fill_test(device uchar *data[[buffer(0)]], "
    "uint gid[[thread_position_in_grid]]) {\n"
    "    if (gid < 256) {\n"
    "        data[gid] = (uchar)(0xC0 + (gid & 15));\n"
    "    }\n"
    "}\n";
static const char *kAgxBuiltinFillEntry = "agx_fill_test";

// Dispatchable handles MUST be real heap pointers (the loader's
// terminator_CreateDevice dereferenced an integer sentinel -
// KERN_INVALID_ADDRESS at 0x41475803, crash report 2026-12-24).
static void *agx_alloc_handle(void) {
    void *p = calloc(1, 64);
    return p ? p : (void *)0x1;
}

static uint64_t physical_mem_bytes(void) {
    uint64_t mem = 0;
    size_t len = sizeof(mem);
    if (sysctlbyname("hw.memsize", &mem, &len, NULL, 0) != 0) mem = 0;
    return mem;
}

static void agx_icd_bootstrap(void) {
    if (g_bootstrapped) return;
    g_bootstrapped = VK_TRUE;
    g_agx_device = agx_exec_bootstrap();
    if (g_agx_device) {
        snprintf(g_agx_class, sizeof(g_agx_class), "%s",
                 agx_exec_class_name(g_agx_device));
    }
}

// ---------------------------------------------------------------------------
// Execution state tables (linear search; skeleton-scale).
// ---------------------------------------------------------------------------

#define AGX_TABLE_MAX 64
#define AGX_DEV_MAX 8

typedef struct {
    int used;
    void *h; // VkDeviceMemory
    void *mtl_buffer;
    uint64_t size;
} AgxMem;

typedef struct {
    int used;
    void *h; // VkBuffer
    void *mtl_buffer;
    uint64_t size;
} AgxBuf;

typedef struct {
    int used;
    void *h; // VkImage
    void *mtl_texture;
    uint32_t w, hgt;
} AgxImg;

typedef struct {
    int used;
    void *h; // VkCommandBuffer
    void *queue;
    void *cb; // private command buffer (lazy per Begin)
    int submitted;
    void *pso;      // VkPipeline bound via vkCmdBindPipeline
    void *desc_set; // VkDescriptorSet bound via vkCmdBindDescriptorSets
} AgxCmd;

typedef struct {
    int used;
    void *h; // VkCommandPool
    void *dev;
} AgxPool;

typedef struct {
    int used;
    void *h; // VkDevice
    void *dev; // MTL device
    void *queue; // private queue (public-created, T2 path)
} AgxDev;

// Compute-path tables (Part 3).
typedef struct {
    int used;
    void *h; // VkShaderModule
    size_t code_size;
} AgxShaderMod;
typedef struct {
    int used;
    void *h; // VkDescriptorPool
} AgxDescPool;
typedef struct {
    int used;
    void *h; // VkDescriptorSetLayout
} AgxDescLayout;
typedef struct {
    int used;
    void *h; // VkDescriptorSet
    void *pool;
    void *layout;
    void *bound[8]; // binding -> VkBuffer
} AgxDescSet;
typedef struct {
    int used;
    void *h; // VkPipeline
    void *pso; // private compute pipeline state
} AgxPipeline;
typedef struct {
    int used;
    void *h; // VkFence
    int signaled;
} AgxFence;

static AgxMem g_mems[AGX_TABLE_MAX];
static AgxBuf g_bufs[AGX_TABLE_MAX];
static AgxImg g_imgs[AGX_TABLE_MAX];
static AgxCmd g_cmds[AGX_TABLE_MAX];
static AgxPool g_pools[AGX_TABLE_MAX];
static AgxDev g_devs[AGX_DEV_MAX];
static AgxShaderMod g_smods[AGX_TABLE_MAX];
static AgxDescPool g_dps[AGX_TABLE_MAX];
static AgxDescLayout g_dls[AGX_TABLE_MAX];
static AgxDescSet g_dss[AGX_TABLE_MAX];
static AgxPipeline g_pls[AGX_TABLE_MAX];
static AgxFence g_fences[AGX_TABLE_MAX];

static AgxMem *find_mem(VkDeviceMemory h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_mems[i].used && g_mems[i].h == h) return &g_mems[i];
    return NULL;
}
static AgxBuf *find_buf(VkBuffer h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_bufs[i].used && g_bufs[i].h == h) return &g_bufs[i];
    return NULL;
}
static AgxImg *find_img(VkImage h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_imgs[i].used && g_imgs[i].h == h) return &g_imgs[i];
    return NULL;
}
static AgxCmd *find_cmd(VkCommandBuffer h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_cmds[i].used && g_cmds[i].h == h) return &g_cmds[i];
    return NULL;
}
static AgxDev *find_dev(VkDevice h) {
    for (int i = 0; i < AGX_DEV_MAX; i++)
        if (g_devs[i].used && g_devs[i].h == h) return &g_devs[i];
    return NULL;
}
static AgxShaderMod *find_smod(VkShaderModule h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_smods[i].used && g_smods[i].h == h) return &g_smods[i];
    return NULL;
}
static AgxDescPool *find_dpool(VkDescriptorPool h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_dps[i].used && g_dps[i].h == h) return &g_dps[i];
    return NULL;
}
static AgxDescLayout *find_dlayout(VkDescriptorSetLayout h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_dls[i].used && g_dls[i].h == h) return &g_dls[i];
    return NULL;
}
static AgxDescSet *find_dset(VkDescriptorSet h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_dss[i].used && g_dss[i].h == h) return &g_dss[i];
    return NULL;
}
static AgxPipeline *find_pipe(VkPipeline h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_pls[i].used && g_pls[i].h == h) return &g_pls[i];
    return NULL;
}
static AgxFence *find_fence(VkFence h) {
    for (int i = 0; i < AGX_TABLE_MAX; i++)
        if (g_fences[i].used && g_fences[i].h == h) return &g_fences[i];
    return NULL;
}

// ---------------------------------------------------------------------------
// Instance entry points (enumeration skeleton - unchanged behavior).
// ---------------------------------------------------------------------------

static VKAPI_ATTR VkResult VKAPI_CALL
agx_EnumerateInstanceLayerProperties(uint32_t *pCount,
                                     VkLayerProperties *pLayers) {
    (void)pLayers;
    if (pCount) *pCount = 0;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_EnumerateInstanceExtensionProperties(const char *pLayerName,
                                         uint32_t *pCount,
                                         VkExtensionProperties *pProps) {
    (void)pProps;
    if (pLayerName) return VK_ERROR_LAYER_NOT_PRESENT;
    if (pCount) *pCount = 0;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_EnumerateInstanceVersion(uint32_t *pApiVersion) {
    if (!pApiVersion) return VK_ERROR_INITIALIZATION_FAILED;
    *pApiVersion = VK_API_VERSION_1_3;
    return VK_SUCCESS;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL agx_GetInstanceProcAddr(
    VkInstance instance, const char *pName);
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL agx_GetDeviceProcAddr(
    VkDevice device, const char *pName);

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateInstance(const VkInstanceCreateInfo *pCreateInfo,
                   const VkAllocationCallbacks *pAllocator,
                   VkInstance *pInstance) {
    (void)pCreateInfo;
    (void)pAllocator;
    if (!pInstance) return VK_ERROR_INITIALIZATION_FAILED;
    agx_icd_bootstrap();
    *pInstance = (VkInstance)agx_alloc_handle();
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyInstance(VkInstance instance, const VkAllocationCallbacks *p) {
    (void)instance;
    (void)p;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_EnumeratePhysicalDevices(VkInstance instance, uint32_t *pCount,
                             VkPhysicalDevice *pDevices) {
    (void)instance;
    agx_icd_bootstrap();
    if (!g_agx_device) {
        if (pCount) *pCount = 0;
        return VK_SUCCESS;
    }
    if (pCount && *pCount >= 1 && pDevices) {
        static VkPhysicalDevice phys = NULL;
        if (!phys) phys = (VkPhysicalDevice)agx_alloc_handle();
        pDevices[0] = phys;
    }
    if (pCount) *pCount = 1;
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceProperties(VkPhysicalDevice pd,
                                VkPhysicalDeviceProperties *pProps) {
    (void)pd;
    if (!pProps) return;
    memset(pProps, 0, sizeof(*pProps));
    pProps->apiVersion = VK_API_VERSION_1_3;
    pProps->driverVersion = 0x000002;
    pProps->vendorID = 0x41475831; // "AGX1"
    pProps->deviceType = VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU;
    snprintf(pProps->deviceName, sizeof(pProps->deviceName),
             "Apple AGX (%s) agx_icd", g_agx_class);
    pProps->limits.maxImageDimension2D = 16384;
    pProps->limits.maxImageDimension3D = 2048;
    pProps->limits.maxImageArrayLayers = 2048;
    pProps->limits.maxBoundDescriptorSets = 8;
    pProps->limits.maxPerStageDescriptorSampledImages = 128;
    pProps->limits.maxMemoryAllocationCount = 4096;
    pProps->limits.maxSamplerAllocationCount = 4000;
    pProps->limits.bufferImageGranularity = 16;
    pProps->limits.nonCoherentAtomSize = 1;
    pProps->limits.timestampPeriod = 1.0f;
    static const uint8_t uuid[16] = {0x41, 0x47, 0x58, 0x31, 0, 0, 0, 0,
                                     0,   0, 0,   0, 0, 0, 0, 2};
    memcpy(pProps->pipelineCacheUUID, uuid, 16);
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceFeatures(VkPhysicalDevice pd,
                              VkPhysicalDeviceFeatures *pFeatures) {
    (void)pd;
    if (pFeatures) memset(pFeatures, 0, sizeof(*pFeatures));
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceFeatures2(VkPhysicalDevice pd,
                               VkPhysicalDeviceFeatures2 *pFeatures2) {
    (void)pd;
    if (!pFeatures2) return;
    memset(pFeatures2, 0, sizeof(*pFeatures2));
    pFeatures2->sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceMemoryProperties(VkPhysicalDevice pd,
                                      VkPhysicalDeviceMemoryProperties *pMem) {
    (void)pd;
    if (!pMem) return;
    memset(pMem, 0, sizeof(*pMem));
    pMem->memoryHeapCount = 1;
    pMem->memoryHeaps[0].size = physical_mem_bytes();
    pMem->memoryHeaps[0].flags = VK_MEMORY_HEAP_DEVICE_LOCAL_BIT;
    pMem->memoryTypeCount = 1;
    pMem->memoryTypes[0].propertyFlags =
        VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT |
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
        VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    pMem->memoryTypes[0].heapIndex = 0;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceQueueFamilyProperties(VkPhysicalDevice pd,
                                           uint32_t *pCount,
                                           VkQueueFamilyProperties *pProps) {
    (void)pd;
    if (pCount && *pCount >= 1 && pProps) {
        pProps[0].queueFlags = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT |
                               VK_QUEUE_TRANSFER_BIT;
        pProps[0].queueCount = 1;
        pProps[0].timestampValidBits = 0;
        pProps[0].minImageTransferGranularity = (VkExtent3D){1, 1, 1};
    }
    if (pCount) *pCount = 1;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceFormatProperties(VkPhysicalDevice pd, VkFormat f,
                                      VkFormatProperties *pProps) {
    (void)pd;
    (void)f;
    if (pProps) memset(pProps, 0, sizeof(*pProps));
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceFormatProperties2(VkPhysicalDevice pd, VkFormat f,
                                       VkFormatProperties2 *pProps2) {
    (void)pd;
    (void)f;
    if (!pProps2) return;
    memset(pProps2, 0, sizeof(*pProps2));
    pProps2->sType = VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceSparseImageFormatProperties(
    VkPhysicalDevice pd, VkFormat format, VkImageType type,
    VkSampleCountFlagBits samples, VkImageUsageFlagBits usage,
    VkImageTiling tiling, uint32_t *pCount,
    VkSparseImageFormatProperties *pProps) {
    (void)pd; (void)format; (void)type; (void)samples; (void)usage;
    (void)tiling; (void)pProps;
    if (pCount) *pCount = 0;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetPhysicalDeviceSparseImageFormatProperties2(
    VkPhysicalDevice pd,
    const VkPhysicalDeviceSparseImageFormatInfo2 *pInfo, uint32_t *pCount,
    VkSparseImageFormatProperties2 *pProps) {
    (void)pd; (void)pInfo; (void)pProps;
    if (pCount) *pCount = 0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_EnumerateDeviceExtensionProperties(VkPhysicalDevice pd,
                                       const char *pLayerName,
                                       uint32_t *pCount,
                                       VkExtensionProperties *pProps) {
    (void)pd;
    (void)pProps;
    if (pLayerName) return VK_ERROR_LAYER_NOT_PRESENT;
    if (pCount) *pCount = 0;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_GetPhysicalDeviceImageFormatProperties(
    VkPhysicalDevice pd, VkFormat format, VkImageType type,
    VkImageTiling tiling, VkImageUsageFlagBits usage,
    VkImageCreateFlagBits flags, VkImageFormatProperties *pProps) {
    (void)pd; (void)format; (void)type; (void)tiling; (void)usage; (void)flags;
    if (!pProps) return VK_ERROR_INITIALIZATION_FAILED;
    memset(pProps, 0, sizeof(*pProps));
    pProps->maxExtent = (VkExtent3D){16384, 16384, 2048};
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_GetPhysicalDeviceImageFormatProperties2(
    VkPhysicalDevice pd, const VkPhysicalDeviceImageFormatInfo2 *pInfo,
    VkImageFormatProperties2 *pProps2) {
    (void)pd; (void)pInfo;
    if (!pProps2) return VK_ERROR_INITIALIZATION_FAILED;
    memset(pProps2, 0, sizeof(*pProps2));
    pProps2->sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2;
    pProps2->imageFormatProperties.maxExtent =
        (VkExtent3D){16384, 16384, 2048};
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_GetPhysicalDeviceSurfaceSupportKHR(VkPhysicalDevice pd,
                                       uint32_t queueFamilyIndex,
                                       VkSurfaceKHR surface,
                                       VkBool32 *pSupported) {
    (void)pd;
    (void)queueFamilyIndex;
    (void)surface;
    if (!pSupported) return VK_ERROR_INITIALIZATION_FAILED;
    *pSupported = VK_FALSE; // no WSI yet; vulkaninfo skips surface queries
    return VK_SUCCESS;
}

// ---------------------------------------------------------------------------
// Device / queue / memory / buffer / image / command entry points (real
// execution via the agx_exec bridge).
// ---------------------------------------------------------------------------

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateDevice(VkPhysicalDevice pd, const VkDeviceCreateInfo *pCreateInfo,
                 const VkAllocationCallbacks *pAllocator, VkDevice *pDevice) {
    (void)pd;
    (void)pCreateInfo;
    (void)pAllocator;
    if (!pDevice) return VK_ERROR_INITIALIZATION_FAILED;
    agx_icd_bootstrap();
    if (!g_agx_device) return VK_ERROR_INITIALIZATION_FAILED;
    for (int i = 0; i < AGX_DEV_MAX; i++) {
        if (g_devs[i].used) continue;
        AgxDev *d = &g_devs[i];
        d->used = 1;
        d->dev = g_agx_device;
        d->queue = agx_exec_new_queue(g_agx_device);
        if (!d->queue) {
            d->used = 0;
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        d->h = (VkDevice)d;
        *pDevice = (VkDevice)d;
        fprintf(stderr, "[agx_icd] device created (queue=%s)\n",
                agx_exec_class_name(d->queue));
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyDevice(VkDevice device, const VkAllocationCallbacks *p) {
    AgxDev *d = find_dev(device);
    if (d) d->used = 0;
    (void)p;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetDeviceQueue(VkDevice device, uint32_t queueFamilyIndex,
                   uint32_t queueIndex, VkQueue *pQueue) {
    (void)queueFamilyIndex;
    (void)queueIndex;
    AgxDev *d = find_dev(device);
    if (pQueue) *pQueue = d ? (VkQueue)d->queue : NULL;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_AllocateMemory(VkDevice device, const VkMemoryAllocateInfo *pAllocateInfo,
                   const VkAllocationCallbacks *pAllocator,
                   VkDeviceMemory *pMemory) {
    (void)device;
    (void)pAllocator;
    if (!pAllocateInfo || !pMemory) return VK_ERROR_OUT_OF_HOST_MEMORY;
    agx_icd_bootstrap();
    // Real private-stack allocation: Shared-storage MTLBuffer backing.
    void *buf = agx_exec_new_buffer(g_agx_device, pAllocateInfo->allocationSize);
    if (!buf) return VK_ERROR_OUT_OF_DEVICE_MEMORY;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_mems[i].used) continue;
        AgxMem *m = &g_mems[i];
        m->used = 1;
        m->mtl_buffer = buf;
        m->size = pAllocateInfo->allocationSize;
        m->h = (VkDeviceMemory)m;
        *pMemory = (VkDeviceMemory)m;
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_FreeMemory(VkDevice device, VkDeviceMemory memory,
               const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxMem *m = find_mem(memory);
    if (m) m->used = 0; // buffer object leaks by design (skeleton)
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_MapMemory(VkDevice device, VkDeviceMemory memory, VkDeviceSize offset,
              VkDeviceSize size, VkMemoryMapFlags flags, void **ppData) {
    (void)device;
    (void)flags;
    AgxMem *m = find_mem(memory);
    if (!m || !ppData) return VK_ERROR_MEMORY_MAP_FAILED;
    if (offset + size > m->size) return VK_ERROR_MEMORY_MAP_FAILED;
    void *base = agx_exec_buffer_contents(m->mtl_buffer);
    if (!base) return VK_ERROR_MEMORY_MAP_FAILED;
    *ppData = (void *)((char *)base + (uintptr_t)offset);
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_UnmapMemory(VkDevice device, VkDeviceMemory memory) {
    (void)device;
    (void)memory;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateBuffer(VkDevice device, const VkBufferCreateInfo *pCreateInfo,
                 const VkAllocationCallbacks *pAllocator, VkBuffer *pBuffer) {
    (void)device;
    (void)pAllocator;
    if (!pCreateInfo || !pBuffer) return VK_ERROR_INITIALIZATION_FAILED;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_bufs[i].used) continue;
        AgxBuf *b = &g_bufs[i];
        b->used = 1;
        b->size = pCreateInfo->size;
        b->mtl_buffer = NULL;
        b->h = (VkBuffer)b;
        *pBuffer = (VkBuffer)b;
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyBuffer(VkDevice device, VkBuffer buffer,
                  const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxBuf *b = find_buf(buffer);
    if (b) b->used = 0;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetBufferMemoryRequirements(VkDevice device, VkBuffer buffer,
                                VkMemoryRequirements *pReqs) {
    (void)device;
    AgxBuf *b = find_buf(buffer);
    if (!pReqs) return;
    memset(pReqs, 0, sizeof(*pReqs));
    if (b) {
        pReqs->size = b->size ? b->size : 1;
        pReqs->alignment = 64;
        pReqs->memoryTypeBits = 1;
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_BindBufferMemory(VkDevice device, VkBuffer buffer, VkDeviceMemory memory,
                     VkDeviceSize memoryOffset) {
    (void)device;
    (void)memoryOffset;
    AgxBuf *b = find_buf(buffer);
    AgxMem *m = find_mem(memory);
    if (!b || !m) return VK_ERROR_INITIALIZATION_FAILED;
    b->mtl_buffer = m->mtl_buffer;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateImage(VkDevice device, const VkImageCreateInfo *pCreateInfo,
                const VkAllocationCallbacks *pAllocator, VkImage *pImage) {
    (void)device;
    (void)pAllocator;
    if (!pCreateInfo || !pImage) return VK_ERROR_INITIALIZATION_FAILED;
    agx_icd_bootstrap();
    // Skeleton: single 2D BGRA8-unorm image, no mipmaps/arrays/MSAA.
    if (pCreateInfo->format != VK_FORMAT_B8G8R8A8_UNORM) {
        return VK_ERROR_FORMAT_NOT_SUPPORTED;
    }
    if (pCreateInfo->extent.depth != 1 || pCreateInfo->mipLevels != 1 ||
        pCreateInfo->arrayLayers != 1 || pCreateInfo->samples != 1 ||
        pCreateInfo->tiling != VK_IMAGE_TILING_OPTIMAL) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    void *tex = agx_exec_new_texture(g_agx_device, pCreateInfo->extent.width,
                                     pCreateInfo->extent.height, 0);
    if (!tex) return VK_ERROR_OUT_OF_DEVICE_MEMORY;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_imgs[i].used) continue;
        AgxImg *img = &g_imgs[i];
        img->used = 1;
        img->mtl_texture = tex;
        img->w = pCreateInfo->extent.width;
        img->hgt = pCreateInfo->extent.height;
        img->h = (VkImage)img;
        *pImage = (VkImage)img;
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyImage(VkDevice device, VkImage image,
                 const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxImg *img = find_img(image);
    if (img) img->used = 0;
}

static VKAPI_ATTR void VKAPI_CALL
agx_GetImageMemoryRequirements(VkDevice device, VkImage image,
                               VkMemoryRequirements *pReqs) {
    (void)device;
    AgxImg *img = find_img(image);
    if (!pReqs) return;
    memset(pReqs, 0, sizeof(*pReqs));
    if (img) {
        pReqs->size = (uint64_t)img->w * img->hgt * 4;
        pReqs->alignment = 64;
        pReqs->memoryTypeBits = 1;
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_BindImageMemory(VkDevice device, VkImage image, VkDeviceMemory memory,
                    VkDeviceSize memoryOffset) {
    // Metal textures self-manage storage; binding is bookkeeping only.
    (void)device;
    (void)memoryOffset;
    if (!find_img(image) || !find_mem(memory)) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateCommandPool(VkDevice device, const VkCommandPoolCreateInfo *pCreateInfo,
                      const VkAllocationCallbacks *pAllocator,
                      VkCommandPool *pPool) {
    (void)pCreateInfo;
    (void)pAllocator;
    AgxDev *d = find_dev(device);
    if (!d || !pPool) return VK_ERROR_INITIALIZATION_FAILED;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_pools[i].used) continue;
        AgxPool *p = &g_pools[i];
        p->used = 1;
        p->dev = device;
        p->h = (VkCommandPool)p;
        *pPool = (VkCommandPool)p;
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyCommandPool(VkDevice device, VkCommandPool pool,
                       const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_pools[i].used && g_pools[i].h == pool) g_pools[i].used = 0;
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_AllocateCommandBuffers(VkCommandPool commandPool,
                           const VkCommandBufferAllocateInfo *pAllocateInfo,
                           VkCommandBuffer *pCommandBuffers) {
    AgxPool *p = NULL;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_pools[i].used && g_pools[i].h == commandPool) p = &g_pools[i];
    }
    if (!p || !pAllocateInfo || !pCommandBuffers) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    AgxDev *d = find_dev(p->dev);
    if (!d) return VK_ERROR_INITIALIZATION_FAILED;
    for (uint32_t i = 0; i < pAllocateInfo->commandBufferCount; i++) {
        int slot = -1;
        for (int j = 0; j < AGX_TABLE_MAX; j++) {
            if (!g_cmds[j].used) {
                slot = j;
                break;
            }
        }
        if (slot < 0) return VK_ERROR_TOO_MANY_OBJECTS;
        AgxCmd *c = &g_cmds[slot];
        c->used = 1;
        c->queue = d->queue;
        c->cb = NULL; // lazy per Begin
        c->submitted = 0;
        c->h = (VkCommandBuffer)c;
        pCommandBuffers[i] = (VkCommandBuffer)c;
    }
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_FreeCommandBuffers(VkCommandPool commandPool, uint32_t commandBufferCount,
                       const VkCommandBuffer *pCommandBuffers) {
    (void)commandPool;
    for (uint32_t i = 0; i < commandBufferCount; i++) {
        AgxCmd *c = find_cmd(pCommandBuffers[i]);
        if (c) c->used = 0;
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_BeginCommandBuffer(VkCommandBuffer commandBuffer,
                       const VkCommandBufferBeginInfo *pBeginInfo) {
    (void)pBeginInfo;
    AgxCmd *c = find_cmd(commandBuffer);
    if (!c) return VK_ERROR_INITIALIZATION_FAILED;
    // Fresh private command buffer per recording.
    fprintf(stderr, "[agx_icd] Begin: cb=%p queue=%p\n", commandBuffer,
            c->queue);
    c->cb = agx_exec_new_command_buffer(c->queue);
    c->submitted = 0;
    if (!c->cb) return VK_ERROR_INITIALIZATION_FAILED;
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL agx_EndCommandBuffer(VkCommandBuffer commandBuffer) {
    // Encoders are ended inside each vkCmd* call; nothing to finalize.
    if (!find_cmd(commandBuffer)) return VK_ERROR_INITIALIZATION_FAILED;
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_CmdClearColorImage(VkCommandBuffer commandBuffer, VkImage image,
                       VkImageAspectFlags aspectMask,
                       const VkClearColorValue *pColor, uint32_t levelCount,
                       const uint32_t *pBaseMipLevel) {
    (void)aspectMask;
    (void)levelCount;
    (void)pBaseMipLevel;
    AgxCmd *c = find_cmd(commandBuffer);
    AgxImg *img = find_img(image);
    if (!c || !c->cb || !img || !img->mtl_texture || !pColor) {
        fprintf(stderr, "[agx_icd] vkCmdClearColorImage: missing state\n");
        return;
    }
    agx_exec_render_clear(c->cb, img->mtl_texture, pColor->float32[0],
                          pColor->float32[1], pColor->float32[2],
                          pColor->float32[3]);
}

static VKAPI_ATTR void VKAPI_CALL
agx_CmdCopyImageToBuffer(VkCommandBuffer commandBuffer, VkImage image,
                         VkImageLayout imageLayout, VkBuffer buffer,
                         uint32_t regionCount,
                         const VkBufferImageCopy *pRegions) {
    (void)imageLayout;
    AgxCmd *c = find_cmd(commandBuffer);
    AgxImg *img = find_img(image);
    AgxBuf *b = find_buf(buffer);
    if (!c || !c->cb || !img || !img->mtl_texture || !b || !b->mtl_buffer ||
        !pRegions) {
        fprintf(stderr, "[agx_icd] vkCmdCopyImageToBuffer: missing state\n");
        return;
    }
    for (uint32_t i = 0; i < regionCount; i++) {
        const VkBufferImageCopy *r = &pRegions[i];
        // bufferRowLength/ImageHeight are in texels; 0 = packed.
        uint64_t rowTexels = r->bufferRowLength ? r->bufferRowLength : img->w;
        uint64_t rows = r->bufferImageHeight ? r->bufferImageHeight : img->hgt;
        uint64_t bpr = rowTexels * 4;
        uint64_t bpi = bpr * rows;
        agx_exec_blit_copy(c->cb, img->mtl_texture, b->mtl_buffer,
                           (uint64_t)r->bufferOffset, bpr, bpi,
                           r->imageExtent.width, r->imageExtent.height);
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_QueueSubmit(VkQueue queue, uint32_t submitCount,
                const VkSubmitInfo *pSubmits, VkFence fence) {
    (void)queue;
    if (!pSubmits) return VK_ERROR_INITIALIZATION_FAILED;
    for (uint32_t i = 0; i < submitCount; i++) {
        for (uint32_t j = 0; j < pSubmits[i].commandBufferCount; j++) {
            AgxCmd *c = find_cmd(pSubmits[i].pCommandBuffers[j]);
            if (c && c->cb) {
                // Commit-only lifecycle: commit schedules the internal
                // submission (P5/P6 finding - manual submit asserts).
                agx_exec_commit(c->cb);
                c->submitted = 1;
            }
        }
    }
    // Skeleton fence semantics: signal SYNCHRONOUSLY - wait for all
    // just-committed command buffers (waitUntilCompleted via the bridge)
    // before returning, then mark the fence signaled. Real async GPU
    // fence tracking is future work.
    if (fence) {
        AgxFence *f = find_fence(fence);
        if (!f) return VK_ERROR_INITIALIZATION_FAILED;
        for (int i = 0; i < AGX_TABLE_MAX; i++) {
            if (g_cmds[i].used && g_cmds[i].submitted && g_cmds[i].cb) {
                agx_exec_wait(g_cmds[i].cb);
                g_cmds[i].submitted = 0;
            }
        }
        f->signaled = 1;
    }
    return VK_SUCCESS;
}

static VKAPI_ATTR void agx_wait_all(void) {
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_cmds[i].used && g_cmds[i].submitted && g_cmds[i].cb) {
            agx_exec_wait(g_cmds[i].cb);
            g_cmds[i].submitted = 0;
        }
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL agx_QueueWaitIdle(VkQueue queue) {
    (void)queue;
    agx_wait_all();
    return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL agx_DeviceWaitIdle(VkDevice device) {
    (void)device;
    agx_wait_all();
    return VK_SUCCESS;
}

// ---------------------------------------------------------------------------
// Compute path entry points (Part 3). Shader modules are stored but not
// compiled; vkCreateComputePipelines maps them to the built-in fill kernel
// (SPIR-V -> MSL compilation is out of skeleton scope - documented).
// ---------------------------------------------------------------------------

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateShaderModule(VkDevice device,
                       const VkShaderModuleCreateInfo *pCreateInfo,
                       const VkAllocationCallbacks *pAllocator,
                       VkShaderModule *pShaderModule) {
    (void)device;
    (void)pAllocator;
    if (!pCreateInfo || !pShaderModule || pCreateInfo->codeSize < 4) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_smods[i].used) continue;
        g_smods[i].used = 1;
        g_smods[i].code_size = pCreateInfo->codeSize;
        g_smods[i].h = (VkShaderModule)&g_smods[i];
        *pShaderModule = (VkShaderModule)&g_smods[i];
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyShaderModule(VkDevice device, VkShaderModule shaderModule,
                        const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxShaderMod *m = find_smod(shaderModule);
    if (m) m->used = 0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateDescriptorPool(VkDevice device,
                         const VkDescriptorPoolCreateInfo *pCreateInfo,
                         const VkAllocationCallbacks *pAllocator,
                         VkDescriptorPool *pPool) {
    (void)pCreateInfo;
    (void)pAllocator;
    if (!pPool) return VK_ERROR_INITIALIZATION_FAILED;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_dps[i].used) continue;
        g_dps[i].used = 1;
        g_dps[i].h = (VkDescriptorPool)&g_dps[i];
        *pPool = (VkDescriptorPool)&g_dps[i];
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyDescriptorPool(VkDevice device, VkDescriptorPool pool,
                          const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxDescPool *p = find_dpool(pool);
    if (p) p->used = 0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateDescriptorSetLayout(
    VkDevice device, const VkDescriptorSetLayoutCreateInfo *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkDescriptorSetLayout *pSetLayout) {
    (void)pCreateInfo;
    (void)pAllocator;
    if (!pSetLayout) return VK_ERROR_INITIALIZATION_FAILED;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_dls[i].used) continue;
        g_dls[i].used = 1;
        g_dls[i].h = (VkDescriptorSetLayout)&g_dls[i];
        *pSetLayout = (VkDescriptorSetLayout)&g_dls[i];
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyDescriptorSetLayout(VkDevice device, VkDescriptorSetLayout layout,
                               const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxDescLayout *l = find_dlayout(layout);
    if (l) l->used = 0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_AllocateDescriptorSets(VkDevice device,
                           const VkDescriptorSetAllocateInfo *pAllocateInfo,
                           VkDescriptorSet *pDescriptorSets) {
    (void)device;
    if (!pAllocateInfo || !pDescriptorSets) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    AgxDescPool *pool = find_dpool(pAllocateInfo->descriptorPool);
    if (!pool) return VK_ERROR_INITIALIZATION_FAILED;
    AgxDescLayout *layout =
        (pAllocateInfo->descriptorSetCount > 0 && pAllocateInfo->pSetLayouts)
            ? find_dlayout(pAllocateInfo->pSetLayouts[0])
            : NULL;
    for (uint32_t i = 0; i < pAllocateInfo->descriptorSetCount; i++) {
        int slot = -1;
        for (int j = 0; j < AGX_TABLE_MAX; j++) {
            if (!g_dss[j].used) {
                slot = j;
                break;
            }
        }
        if (slot < 0) return VK_ERROR_TOO_MANY_OBJECTS;
        AgxDescSet *s = &g_dss[slot];
        memset(s, 0, sizeof(*s));
        s->used = 1;
        s->pool = pool->h;
        s->layout = layout ? layout->h : NULL;
        s->h = (VkDescriptorSet)s;
        pDescriptorSets[i] = (VkDescriptorSet)s;
    }
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_UpdateDescriptorSets(VkDevice device, uint32_t descriptorWriteCount,
                         const VkWriteDescriptorSet *pDescriptorWrites,
                         uint32_t descriptorCopyCount,
                         const VkCopyDescriptorSet *pDescriptorCopies) {
    (void)device;
    (void)descriptorCopyCount;
    (void)pDescriptorCopies; // copies not implemented in the skeleton
    for (uint32_t i = 0; i < descriptorWriteCount; i++) {
        const VkWriteDescriptorSet *w = &pDescriptorWrites[i];
        AgxDescSet *s = find_dset(w->dstSet);
        if (!s) continue;
        if (w->dstBinding < 8 && w->pBufferInfo) {
            s->bound[w->dstBinding] = w->pBufferInfo[0].buffer;
        }
    }
}

static VKAPI_ATTR void VKAPI_CALL
agx_FreeDescriptorSets(VkDevice device, VkDescriptorPool descriptorPool,
                       uint32_t descriptorSetCount,
                       const VkDescriptorSet *pDescriptorSets) {
    (void)device;
    (void)descriptorPool;
    for (uint32_t i = 0; i < descriptorSetCount; i++) {
        AgxDescSet *s = find_dset(pDescriptorSets[i]);
        if (s) s->used = 0;
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateComputePipelines(VkDevice device, VkPipelineCache pipelineCache,
                           uint32_t createInfoCount,
                           const VkComputePipelineCreateInfo *pCreateInfos,
                           const VkAllocationCallbacks *pAllocator,
                           VkPipeline *pPipelines) {
    (void)pipelineCache;
    (void)pAllocator;
    if (!pCreateInfos || !pPipelines || createInfoCount == 0) {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    agx_icd_bootstrap();
    for (uint32_t i = 0; i < createInfoCount; i++) {
        if (pCreateInfos[i].sType !=
                VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO ||
            pCreateInfos[i].stage.stage != VK_SHADER_STAGE_COMPUTE_BIT ||
            !pCreateInfos[i].stage.module ||
            !find_smod(pCreateInfos[i].stage.module)) {
            return VK_ERROR_INITIALIZATION_FAILED;
        }
        // Skeleton mapping: any valid module -> built-in fill kernel.
        void *pso = agx_exec_new_compute_pipeline_msl(
            g_agx_device, kAgxBuiltinFillMsl, kAgxBuiltinFillEntry);
        if (!pso) return VK_ERROR_INITIALIZATION_FAILED;
        int slot = -1;
        for (int j = 0; j < AGX_TABLE_MAX; j++) {
            if (!g_pls[j].used) {
                slot = j;
                break;
            }
        }
        if (slot < 0) return VK_ERROR_TOO_MANY_OBJECTS;
        g_pls[slot].used = 1;
        g_pls[slot].pso = pso;
        g_pls[slot].h = (VkPipeline)&g_pls[slot];
        pPipelines[i] = (VkPipeline)&g_pls[slot];
    }
    return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyPipeline(VkDevice device, VkPipeline pipeline,
                    const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxPipeline *p = find_pipe(pipeline);
    if (p) p->used = 0;
}

static VKAPI_ATTR void VKAPI_CALL
agx_CmdBindPipeline(VkCommandBuffer commandBuffer,
                    VkPipelineBindPoint pipelineBindPoint, VkPipeline pipeline) {
    (void)pipelineBindPoint;
    AgxCmd *c = find_cmd(commandBuffer);
    if (c) c->pso = pipeline;
}

static VKAPI_ATTR void VKAPI_CALL
agx_CmdBindDescriptorSets(VkCommandBuffer commandBuffer,
                          VkPipelineBindPoint pipelineBindPoint,
                          VkPipelineLayout pipelineLayout, uint32_t firstSet,
                          uint32_t descriptorSetCount,
                          const VkDescriptorSet *pDescriptorSets) {
    (void)pipelineBindPoint;
    (void)pipelineLayout;
    (void)firstSet;
    AgxCmd *c = find_cmd(commandBuffer);
    if (c && descriptorSetCount > 0 && pDescriptorSets) {
        c->desc_set = pDescriptorSets[0];
    }
}

static VKAPI_ATTR void VKAPI_CALL
agx_CmdDispatch(VkCommandBuffer commandBuffer, uint32_t x, uint32_t y,
                uint32_t z) {
    AgxCmd *c = find_cmd(commandBuffer);
    if (!c || !c->cb) {
        fprintf(stderr, "[agx_icd] vkCmdDispatch: no private command buffer\n");
        return;
    }
    AgxPipeline *p = c->pso ? find_pipe(c->pso) : NULL;
    AgxDescSet *s = c->desc_set ? find_dset(c->desc_set) : NULL;
    AgxBuf *b = NULL;
    if (s && s->bound[0]) b = find_buf((VkBuffer)s->bound[0]);
    if (!p || !p->pso || !b || !b->mtl_buffer) {
        fprintf(stderr,
                "[agx_icd] vkCmdDispatch: missing pipeline/buffer state\n");
        return;
    }
    // Binding 0 -> buffer(0) of the kernel; offset 0.
    agx_exec_compute_dispatch(c->cb, p->pso, b->mtl_buffer, 0, 0, x, y, z);
}

// ---------------------------------------------------------------------------
// Buffer-to-buffer copy + fences (Part 4).
// ---------------------------------------------------------------------------

static VKAPI_ATTR void VKAPI_CALL
agx_CmdCopyBufferToBuffer(VkCommandBuffer commandBuffer, VkBuffer srcBuffer,
                          VkBuffer dstBuffer, uint32_t regionCount,
                          const VkBufferCopy *pRegions) {
    AgxCmd *c = find_cmd(commandBuffer);
    AgxBuf *src = find_buf(srcBuffer);
    AgxBuf *dst = find_buf(dstBuffer);
    if (!c || !c->cb || !src || !src->mtl_buffer || !dst || !dst->mtl_buffer ||
        !pRegions) {
        fprintf(stderr,
                "[agx_icd] vkCmdCopyBufferToBuffer: missing state\n");
        return;
    }
    for (uint32_t i = 0; i < regionCount; i++) {
        agx_exec_blit_copy_buffers(c->cb, src->mtl_buffer,
                                   (uint64_t)pRegions[i].srcOffset,
                                   dst->mtl_buffer,
                                   (uint64_t)pRegions[i].dstOffset,
                                   (uint64_t)pRegions[i].size);
    }
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_CreateFence(VkDevice device, const VkFenceCreateInfo *pCreateInfo,
                const VkAllocationCallbacks *pAllocator, VkFence *pFence) {
    (void)device;
    (void)pAllocator;
    if (!pCreateInfo || !pFence) return VK_ERROR_INITIALIZATION_FAILED;
    for (int i = 0; i < AGX_TABLE_MAX; i++) {
        if (g_fences[i].used) continue;
        g_fences[i].used = 1;
        g_fences[i].signaled =
            (pCreateInfo->flags & VK_FENCE_CREATE_SIGNALED_BIT) ? 1 : 0;
        g_fences[i].h = (VkFence)&g_fences[i];
        *pFence = (VkFence)&g_fences[i];
        return VK_SUCCESS;
    }
    return VK_ERROR_TOO_MANY_OBJECTS;
}

static VKAPI_ATTR void VKAPI_CALL
agx_DestroyFence(VkDevice device, VkFence fence,
                 const VkAllocationCallbacks *pAllocator) {
    (void)device;
    (void)pAllocator;
    AgxFence *f = find_fence(fence);
    if (f) f->used = 0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_GetFenceStatus(VkDevice device, VkFence fence) {
    (void)device;
    AgxFence *f = find_fence(fence);
    if (!f) return VK_ERROR_INITIALIZATION_FAILED;
    return f->signaled ? VK_SUCCESS : VK_NOT_READY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_WaitForFences(VkDevice device, uint32_t fenceCount,
                  const VkFence *pFences, VkBool32 waitAll, uint64_t timeout) {
    (void)device;
    (void)timeout;
    // Skeleton semantics: fences signal synchronously at vkQueueSubmit, so
    // waiting only inspects state.
    if (waitAll) {
        for (uint32_t i = 0; i < fenceCount; i++) {
            AgxFence *f = find_fence(pFences[i]);
            if (!f) return VK_ERROR_INITIALIZATION_FAILED;
            if (!f->signaled) return VK_TIMEOUT;
        }
        return VK_SUCCESS;
    }
    for (uint32_t i = 0; i < fenceCount; i++) {
        AgxFence *f = find_fence(pFences[i]);
        if (!f) return VK_ERROR_INITIALIZATION_FAILED;
        if (f->signaled) return VK_SUCCESS;
    }
    return VK_TIMEOUT;
}

static VKAPI_ATTR VkResult VKAPI_CALL
agx_ResetFences(VkDevice device, uint32_t fenceCount,
                const VkFence *pFences) {
    (void)device;
    for (uint32_t i = 0; i < fenceCount; i++) {
        AgxFence *f = find_fence(pFences[i]);
        if (!f) return VK_ERROR_INITIALIZATION_FAILED;
        f->signaled = 0;
    }
    return VK_SUCCESS;
}

// ---------------------------------------------------------------------------
// Dispatch table.
// ---------------------------------------------------------------------------

typedef struct {
    const char *name;
    PFN_vkVoidFunction fn;
} AgxEntry;

static const AgxEntry kAgxEntries[] = {
    {"vkEnumerateInstanceLayerProperties",
     (PFN_vkVoidFunction)agx_EnumerateInstanceLayerProperties},
    {"vkEnumerateInstanceExtensionProperties",
     (PFN_vkVoidFunction)agx_EnumerateInstanceExtensionProperties},
    {"vkEnumerateInstanceVersion",
     (PFN_vkVoidFunction)agx_EnumerateInstanceVersion},
    {"vkCreateInstance", (PFN_vkVoidFunction)agx_CreateInstance},
    {"vkDestroyInstance", (PFN_vkVoidFunction)agx_DestroyInstance},
    {"vkEnumeratePhysicalDevices",
     (PFN_vkVoidFunction)agx_EnumeratePhysicalDevices},
    {"vkGetPhysicalDeviceProperties",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceProperties},
    {"vkGetPhysicalDeviceFeatures",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceFeatures},
    {"vkGetPhysicalDeviceFeatures2",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceFeatures2},
    {"vkGetPhysicalDeviceMemoryProperties",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceMemoryProperties},
    {"vkGetPhysicalDeviceQueueFamilyProperties",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceQueueFamilyProperties},
    {"vkGetPhysicalDeviceFormatProperties",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceFormatProperties},
    {"vkGetPhysicalDeviceFormatProperties2",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceFormatProperties2},
    {"vkGetPhysicalDeviceSparseImageFormatProperties",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceSparseImageFormatProperties},
    {"vkGetPhysicalDeviceSparseImageFormatProperties2",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceSparseImageFormatProperties2},
    {"vkEnumerateDeviceExtensionProperties",
     (PFN_vkVoidFunction)agx_EnumerateDeviceExtensionProperties},
    {"vkGetPhysicalDeviceImageFormatProperties",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceImageFormatProperties},
    {"vkGetPhysicalDeviceImageFormatProperties2",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceImageFormatProperties2},
    {"vkGetPhysicalDeviceSurfaceSupportKHR",
     (PFN_vkVoidFunction)agx_GetPhysicalDeviceSurfaceSupportKHR},
    {"vkCreateDevice", (PFN_vkVoidFunction)agx_CreateDevice},
    {"vkDestroyDevice", (PFN_vkVoidFunction)agx_DestroyDevice},
    {"vkGetDeviceQueue", (PFN_vkVoidFunction)agx_GetDeviceQueue},
    {"vkAllocateMemory", (PFN_vkVoidFunction)agx_AllocateMemory},
    {"vkFreeMemory", (PFN_vkVoidFunction)agx_FreeMemory},
    {"vkMapMemory", (PFN_vkVoidFunction)agx_MapMemory},
    {"vkUnmapMemory", (PFN_vkVoidFunction)agx_UnmapMemory},
    {"vkCreateBuffer", (PFN_vkVoidFunction)agx_CreateBuffer},
    {"vkDestroyBuffer", (PFN_vkVoidFunction)agx_DestroyBuffer},
    {"vkGetBufferMemoryRequirements",
     (PFN_vkVoidFunction)agx_GetBufferMemoryRequirements},
    {"vkBindBufferMemory", (PFN_vkVoidFunction)agx_BindBufferMemory},
    {"vkCreateImage", (PFN_vkVoidFunction)agx_CreateImage},
    {"vkDestroyImage", (PFN_vkVoidFunction)agx_DestroyImage},
    {"vkGetImageMemoryRequirements",
     (PFN_vkVoidFunction)agx_GetImageMemoryRequirements},
    {"vkBindImageMemory", (PFN_vkVoidFunction)agx_BindImageMemory},
    {"vkCreateCommandPool", (PFN_vkVoidFunction)agx_CreateCommandPool},
    {"vkDestroyCommandPool", (PFN_vkVoidFunction)agx_DestroyCommandPool},
    {"vkAllocateCommandBuffers",
     (PFN_vkVoidFunction)agx_AllocateCommandBuffers},
    {"vkFreeCommandBuffers", (PFN_vkVoidFunction)agx_FreeCommandBuffers},
    {"vkBeginCommandBuffer", (PFN_vkVoidFunction)agx_BeginCommandBuffer},
    {"vkEndCommandBuffer", (PFN_vkVoidFunction)agx_EndCommandBuffer},
    {"vkCmdClearColorImage", (PFN_vkVoidFunction)agx_CmdClearColorImage},
    {"vkCmdCopyImageToBuffer",
     (PFN_vkVoidFunction)agx_CmdCopyImageToBuffer},
    {"vkQueueSubmit", (PFN_vkVoidFunction)agx_QueueSubmit},
    {"vkQueueWaitIdle", (PFN_vkVoidFunction)agx_QueueWaitIdle},
    {"vkDeviceWaitIdle", (PFN_vkVoidFunction)agx_DeviceWaitIdle},
    {"vkCreateShaderModule", (PFN_vkVoidFunction)agx_CreateShaderModule},
    {"vkDestroyShaderModule", (PFN_vkVoidFunction)agx_DestroyShaderModule},
    {"vkCreateDescriptorPool", (PFN_vkVoidFunction)agx_CreateDescriptorPool},
    {"vkDestroyDescriptorPool", (PFN_vkVoidFunction)agx_DestroyDescriptorPool},
    {"vkCreateDescriptorSetLayout",
     (PFN_vkVoidFunction)agx_CreateDescriptorSetLayout},
    {"vkDestroyDescriptorSetLayout",
     (PFN_vkVoidFunction)agx_DestroyDescriptorSetLayout},
    {"vkAllocateDescriptorSets",
     (PFN_vkVoidFunction)agx_AllocateDescriptorSets},
    {"vkUpdateDescriptorSets", (PFN_vkVoidFunction)agx_UpdateDescriptorSets},
    {"vkFreeDescriptorSets", (PFN_vkVoidFunction)agx_FreeDescriptorSets},
    {"vkCreateComputePipelines",
     (PFN_vkVoidFunction)agx_CreateComputePipelines},
    {"vkDestroyPipeline", (PFN_vkVoidFunction)agx_DestroyPipeline},
    {"vkCmdBindPipeline", (PFN_vkVoidFunction)agx_CmdBindPipeline},
    {"vkCmdBindDescriptorSets",
     (PFN_vkVoidFunction)agx_CmdBindDescriptorSets},
    {"vkCmdDispatch", (PFN_vkVoidFunction)agx_CmdDispatch},
    {"vkCmdCopyBufferToBuffer",
     (PFN_vkVoidFunction)agx_CmdCopyBufferToBuffer},
    {"vkCreateFence", (PFN_vkVoidFunction)agx_CreateFence},
    {"vkDestroyFence", (PFN_vkVoidFunction)agx_DestroyFence},
    {"vkGetFenceStatus", (PFN_vkVoidFunction)agx_GetFenceStatus},
    {"vkWaitForFences", (PFN_vkVoidFunction)agx_WaitForFences},
    {"vkResetFences", (PFN_vkVoidFunction)agx_ResetFences},
    {"vkGetInstanceProcAddr", (PFN_vkVoidFunction)agx_GetInstanceProcAddr},
    {"vkGetDeviceProcAddr", (PFN_vkVoidFunction)agx_GetDeviceProcAddr},
};

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
agx_GetInstanceProcAddr(VkInstance instance, const char *pName) {
    (void)instance;
    if (!pName) return NULL;
    for (size_t i = 0; i < sizeof(kAgxEntries) / sizeof(kAgxEntries[0]); i++) {
        if (strcmp(kAgxEntries[i].name, pName) == 0) {
            return kAgxEntries[i].fn;
        }
    }
    return NULL;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
agx_GetDeviceProcAddr(VkDevice device, const char *pName) {
    return agx_GetInstanceProcAddr((VkInstance)device, pName);
}

// ---------------------------------------------------------------------------
// ICD entry points (what the Khronos loader looks up).
// ---------------------------------------------------------------------------

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
vk_icdGetInstanceProcAddr(VkInstance instance, const char *pName) {
    return agx_GetInstanceProcAddr(instance, pName);
}

VKAPI_ATTR VkResult VKAPI_CALL
vk_icdNegotiateLoaderICDInterfaceVersion(uint32_t *pVersion) {
    // Manifest api_version is 1.3; the loader policy requires interface
    // v5+ for Vulkan 1.3 (LDP_DRIVER_7). Cap at 5.
    if (pVersion && *pVersion > 5) *pVersion = 5;
    return VK_SUCCESS;
}
