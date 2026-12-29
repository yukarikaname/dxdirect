/*
 * dxd_vk_icd.c - dxdirect's Vulkan ICD skeleton (M2.5 start).
 *
 * A loadable Vulkan ICD that enumerates the Apple AGX GPU through IOKit
 * (no Metal, no Vulkan runtime dependencies) and reports honest,
 * fail-closed capabilities:
 *
 *   - one VkPhysicalDevice per detected AGXAccelerator service
 *   - device name from the IOKit service name (e.g. "dxdirect G18G")
 *   - unified-memory heap (Apple silicon: DEVICE_LOCAL + host coherent)
 *   - ONE queue family, COMPUTE only, until the graphics pipeline path
 *     (VS UVS lowering + graphics program assembly) is proven
 *   - every feature bit VK_FALSE; unimplemented entry points are absent
 *     from the dispatch table (the loader treats them as unsupported)
 *
 * This skeleton's job: prove the Khronos loader (brew vulkan-loader)
 * enumerates dxdirect via VK_ICD_FILENAMES / ~/.local/share/vulkan/icd.d.
 * The real libdxdirect_vk (queue submission, pipelines, descriptors,
 * swapchain) grows on this dispatch skeleton; shader compilation reuses
 * tools/agx3c (SPIR-V -> AGX3d, decode-verified for compute+fragment).
 *
 * Build: ./build.sh   (needs /opt/homebrew/include/vulkan/vulkan.h)
 * Test:  VK_ICD_FILENAMES=$PWD/dxdirect.json vulkaninfo --summary
 *
 * SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Yukari Kaname
 */

#include <vulkan/vulkan.h>

#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define DX_VK_API_VERSION VK_MAKE_VERSION(1, 3, 0)
#define DX_VK_DRIVER_VERSION VK_MAKE_VERSION(0, 0, 1)
#define DX_VENDOR_ID_APPLE 0x106b

/* ------------------------------------------------------------------ */
/* Device state                                                        */
/* ------------------------------------------------------------------ */

typedef struct dx_vk_physical_device {
   /* IOKit service name, e.g. "AGXAcceleratorG18G" */
   char service_name[64];
   uint32_t device_id;
   uint32_t revision; /* 0 when the service name carries none */
} dx_vk_physical_device;

typedef struct dx_vk_instance {
   uint32_t physical_device_count;
   dx_vk_physical_device *physical_devices;
} dx_vk_instance;

/* Apple vendor device ids by AGX generation (mirrors
 * crates/dxd-agx/src/chip.rs KNOWN_SERVICE_NAMES ordering knowledge;
 * the id is informational - vulkaninfo shows it next to the name). */
static uint32_t
dx_device_id_for_service(const char *service)
{
   if (strstr(service, "G18"))
      return 0x18;
   if (strstr(service, "G17"))
      return 0x17;
   if (strstr(service, "G16"))
      return 0x16;
   if (strstr(service, "G15"))
      return 0x15;
   if (strstr(service, "G14"))
      return 0x14;
   if (strstr(service, "G13"))
      return 0x13;
   return 0;
}

/* Scan IOKit for AGXAccelerator services (same discovery as
 * crates/dxd-agx: IOServiceMatching + IORegistryEntryGetName; port 0 =
 * kIOMainPortDefault; IOServiceGetMatchingServices consumes the
 * dictionary). Returns a malloc'd array. */
static uint32_t
dx_enumerate_agx(dx_vk_physical_device **out)
{
   *out = NULL;
   CFDictionaryRef matching = IOServiceMatching("AGXAccelerator");
   if (!matching)
      return 0;

   io_iterator_t iter = IO_OBJECT_NULL;
   if (IOServiceGetMatchingServices(0, matching, &iter) != KERN_SUCCESS ||
       iter == IO_OBJECT_NULL)
      return 0;

   uint32_t count = 0, cap = 8;
   dx_vk_physical_device *devs = calloc(cap, sizeof(*devs));
   io_service_t svc;
   while ((svc = IOIteratorNext(iter)) != IO_OBJECT_NULL) {
      char name[128];
      name[0] = '\0';
      kern_return_t kr = IORegistryEntryGetName(svc, name);
      IOObjectRelease(svc);
      if (kr != KERN_SUCCESS || name[0] == '\0')
         continue;
      if (count == cap) {
         cap *= 2;
         devs = realloc(devs, cap * sizeof(*devs));
      }
      strncpy(devs[count].service_name, name,
              sizeof(devs[count].service_name) - 1);
      devs[count].device_id = dx_device_id_for_service(name);
      devs[count].revision = 0;
      count++;
   }
   IOObjectRelease(iter);

   *out = devs;
   return count;
}

/* ------------------------------------------------------------------ */
/* Instance                                                            */
/* ------------------------------------------------------------------ */

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateInstance(const VkInstanceCreateInfo *pCreateInfo,
                  const VkAllocationCallbacks *pAllocator, VkInstance *pInstance)
{
   (void)pAllocator;
   if (!pCreateInfo || !pInstance)
      return VK_ERROR_VALIDATION_FAILED_EXT;
   dx_vk_instance *inst = calloc(1, sizeof(*inst));
   if (!inst)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   inst->physical_device_count = dx_enumerate_agx(&inst->physical_devices);
   *pInstance = (VkInstance)inst;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyInstance(VkInstance instance, const VkAllocationCallbacks *pAllocator)
{
   (void)pAllocator;
   dx_vk_instance *inst = (dx_vk_instance *)instance;
   if (inst) {
      free(inst->physical_devices);
      free(inst);
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumerateInstanceExtensionProperties(const char *pLayerName,
                                        uint32_t *pPropertyCount,
                                        VkExtensionProperties *pProperties)
{
   (void)pLayerName;
   /* No extensions in the skeleton: fail closed, honestly. */
   if (pProperties && *pPropertyCount > 0)
      return VK_INCOMPLETE;
   *pPropertyCount = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumerateInstanceLayerProperties(uint32_t *pPropertyCount,
                                    VkLayerProperties *pProperties)
{
   (void)pProperties;
   *pPropertyCount = 0;
   return VK_SUCCESS;
}

/* Required by the loader for manifests declaring api_version >= 1.1. */
static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumerateInstanceVersion(uint32_t *pApiVersion)
{
   if (!pApiVersion)
      return VK_ERROR_VALIDATION_FAILED_EXT;
   *pApiVersion = DX_VK_API_VERSION;
   return VK_SUCCESS;
}

/* The loader's terminator check requires this even for enumeration-only
 * ICDs; the skeleton has no image support: fail closed. */
static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceImageFormatProperties(
   VkPhysicalDevice physicalDevice, VkFormat format, VkImageType type,
   VkImageTiling tiling, VkImageUsageFlags usage,
   VkImageCreateFlags flags, VkImageFormatProperties *pFormatProperties)
{
   (void)physicalDevice; (void)format; (void)type; (void)tiling;
   (void)usage; (void)flags; (void)pFormatProperties;
   return VK_ERROR_FEATURE_NOT_PRESENT;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumeratePhysicalDevices(VkInstance instance, uint32_t *pPhysicalDeviceCount,
                            VkPhysicalDevice *pPhysicalDevices)
{
   dx_vk_instance *inst = (dx_vk_instance *)instance;
   if (!inst)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (!pPhysicalDevices) {
      *pPhysicalDeviceCount = inst->physical_device_count;
      return VK_SUCCESS;
   }
   uint32_t n = inst->physical_device_count;
   if (n > *pPhysicalDeviceCount)
      n = *pPhysicalDeviceCount;
   for (uint32_t i = 0; i < n; i++)
      pPhysicalDevices[i] = (VkPhysicalDevice)&inst->physical_devices[i];
   *pPhysicalDeviceCount = inst->physical_device_count;
   return n == inst->physical_device_count ? VK_SUCCESS : VK_INCOMPLETE;
}

/* ------------------------------------------------------------------ */
/* Physical device                                                     */
/* ------------------------------------------------------------------ */

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceProperties(VkPhysicalDevice physicalDevice,
                               VkPhysicalDeviceProperties *pProperties)
{
   dx_vk_physical_device *dev = (dx_vk_physical_device *)physicalDevice;
   if (!dev || !pProperties)
      return;
   memset(pProperties, 0, sizeof(*pProperties));
   pProperties->apiVersion = DX_VK_API_VERSION;
   pProperties->driverVersion = DX_VK_DRIVER_VERSION;
   pProperties->vendorID = DX_VENDOR_ID_APPLE;
   pProperties->deviceID = dev->device_id;
   pProperties->deviceType = VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU;
   /* "dxdirect G18G" style name from the IOKit service. */
   const char *g = strstr(dev->service_name, "G1");
   snprintf(pProperties->deviceName, sizeof(pProperties->deviceName),
            "dxdirect %s", g ? g : dev->service_name);
   pProperties->limits.maxComputeSharedMemorySize = 32 * 1024;
   pProperties->limits.maxComputeWorkGroupCount[0] = 65535;
   pProperties->limits.maxComputeWorkGroupCount[1] = 65535;
   pProperties->limits.maxComputeWorkGroupCount[2] = 65535;
   pProperties->limits.maxComputeWorkGroupInvocations = 1024;
   pProperties->limits.maxComputeWorkGroupSize[0] = 1024;
   pProperties->limits.maxComputeWorkGroupSize[1] = 1024;
   pProperties->limits.maxComputeWorkGroupSize[2] = 64;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceQueueFamilyProperties(VkPhysicalDevice physicalDevice,
                                          uint32_t *pQueueFamilyPropertyCount,
                                          VkQueueFamilyProperties *pQueueFamilies)
{
   (void)physicalDevice;
   if (!pQueueFamilies) {
      *pQueueFamilyPropertyCount = 1;
      return;
   }
   if (*pQueueFamilyPropertyCount < 1) {
      *pQueueFamilyPropertyCount = 1;
      return;
   }
   memset(pQueueFamilies, 0, sizeof(*pQueueFamilies));
   /* COMPUTE only until the graphics pipeline path is proven; queue
    * creation for it fails closed in the skeleton. */
   pQueueFamilies->queueFlags = VK_QUEUE_COMPUTE_BIT;
   pQueueFamilies->queueCount = 1;
   pQueueFamilies->timestampValidBits = 0;
   *pQueueFamilyPropertyCount = 1;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceMemoryProperties(VkPhysicalDevice physicalDevice,
                                     VkPhysicalDeviceMemoryProperties *pMemoryProperties)
{
   (void)physicalDevice;
   if (!pMemoryProperties)
      return;
   memset(pMemoryProperties, 0, sizeof(*pMemoryProperties));
   /* Apple silicon unified memory: one heap, everything coherent.
    * Conservative size until the real allocator lands (4 GiB). */
   pMemoryProperties->memoryHeaps[0].size = 4ull << 30;
   pMemoryProperties->memoryHeaps[0].flags = VK_MEMORY_HEAP_DEVICE_LOCAL_BIT;
   pMemoryProperties->memoryTypes[0].propertyFlags =
      VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT |
      VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
      VK_MEMORY_PROPERTY_HOST_COHERENT_BIT |
      VK_MEMORY_PROPERTY_HOST_CACHED_BIT;
   pMemoryProperties->memoryTypes[0].heapIndex = 0;
   pMemoryProperties->memoryHeapCount = 1;
   pMemoryProperties->memoryTypeCount = 1;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceFeatures(VkPhysicalDevice physicalDevice,
                             VkPhysicalDeviceFeatures *pFeatures)
{
   (void)physicalDevice;
   if (!pFeatures)
      return;
   /* Fail closed: nothing enabled until proven end-to-end. */
   memset(pFeatures, 0, sizeof(*pFeatures));
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceFormatProperties(VkPhysicalDevice physicalDevice,
                                     VkFormat format,
                                     VkFormatProperties *pFormatProperties)
{
   (void)physicalDevice;
   (void)format;
   if (!pFormatProperties)
      return;
   memset(pFormatProperties, 0, sizeof(*pFormatProperties));
   /* v1: report nothing usable; texture/format support lands with the
    * graphics path. Buffer-only apps (compute) need no formats. */
}

/* ------------------------------------------------------------------ */
/* libdxd compute ABI (dlopen'd): the proven native batch submission  */
/* path. DXD_LIB overrides the baked-in default.                      */
/* ------------------------------------------------------------------ */

#ifndef DXD_LIB_DEFAULT
#define DXD_LIB_DEFAULT "../../target/debug/libdxd.dylib"
#endif
#ifndef DXD_AGX3C_DEFAULT
#define DXD_AGX3C_DEFAULT "../agx3c/agx3c"
#endif

typedef struct dx_vk_compute {
   void *handle; /* libdxd */
   int (*open)(void **);
   int (*run)(void *, uint32_t, uint32_t);
   int (*read_output)(void *, uint8_t *, size_t);
   size_t (*output_len)(const void *);
   void (*close)(void *);
   int loaded;
} dx_vk_compute;

static dx_vk_compute g_compute = {0};

/* Directory containing this ICD dylib (cwd-independent runtime default
 * resolution; DXD_LIB / DXD_AGX3C env vars override). */
static const char *
dx_self_dir(void)
{
   static char dir[512];
   static int resolved = 0;
   if (!resolved) {
      resolved = 1;
      Dl_info info;
      if (dladdr((void *)dx_self_dir, &info) && info.dli_fname) {
         strncpy(dir, info.dli_fname, sizeof(dir) - 1);
         char *slash = strrchr(dir, '/');
         if (slash)
            *slash = '\0';
      }
   }
   return dir;
}

static void
dx_resolve_path(char *out, size_t out_sz, const char *env,
                const char *rel)
{
   const char *e = getenv(env);
   if (e && e[0]) {
      snprintf(out, out_sz, "%s", e);
      return;
   }
   const char *dir = dx_self_dir();
   if (dir[0])
      snprintf(out, out_sz, "%s/%s", dir, rel);
   else
      snprintf(out, out_sz, "%s", rel);
}

static void
dx_compute_load(void)
{
   if (g_compute.loaded)
      return;
   g_compute.loaded = 1;
   char libpath[1024];
   dx_resolve_path(libpath, sizeof(libpath), "DXD_LIB",
                   "../../target/debug/libdxd.dylib");
   void *h = dlopen(libpath, RTLD_NOW);
   if (!h) {
      fprintf(stderr, "dxd-vk: dlopen libdxd (%s): %s - compute submit "
                      "will fail closed\n",
              libpath, dlerror());
      return;
   }
   int (*open_fn)(void **) = (int (*)(void **))dlsym(h, "dxd_compute_open");
   int (*run_fn)(void *, uint32_t, uint32_t) =
      (int (*)(void *, uint32_t, uint32_t))dlsym(h, "dxd_compute_run");
   if (!open_fn || !run_fn) {
      fprintf(stderr, "dxd-vk: libdxd lacks the compute ABI\n");
      dlclose(h);
      return;
   }
   g_compute.handle = h;
   g_compute.open = open_fn;
   g_compute.run = run_fn;
   g_compute.read_output =
      (int (*)(void *, uint8_t *, size_t))dlsym(h, "dxd_compute_read_output");
   g_compute.output_len =
      (size_t (*)(const void *))dlsym(h, "dxd_compute_output_len");
   g_compute.close = (void (*)(void *))dlsym(h, "dxd_compute_close");
}

/* ------------------------------------------------------------------ */
/* Device + command/queue/pipeline/shader objects                     */
/* ------------------------------------------------------------------ */

typedef struct dx_vk_queue {
   struct dx_vk_device *device;
   uint32_t family;
} dx_vk_queue;

typedef struct dx_vk_device {
   dx_vk_physical_device *physical;
} dx_vk_device;

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateDevice(VkPhysicalDevice physicalDevice,
                const VkDeviceCreateInfo *pCreateInfo,
                const VkAllocationCallbacks *pAllocator, VkDevice *pDevice)
{
   (void)pAllocator;
   dx_vk_physical_device *phys = (dx_vk_physical_device *)physicalDevice;
   if (!phys || !pCreateInfo || !pDevice)
      return VK_ERROR_INITIALIZATION_FAILED;

   /* Fail closed on anything but the one compute queue family with
    * compute-only flags. */
   uint32_t count = pCreateInfo->queueCreateInfoCount;
   for (uint32_t i = 0; i < count; i++) {
      const VkDeviceQueueCreateInfo *q = &pCreateInfo->pQueueCreateInfos[i];
      if (q->queueFamilyIndex != 0 || q->queueCount != 1 ||
          (q->pQueuePriorities && q->pQueuePriorities[0] <= 0.0f))
         return VK_ERROR_INITIALIZATION_FAILED;
      if (q->flags != 0)
         return VK_ERROR_INITIALIZATION_FAILED;
   }
   if (count == 0)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* Any enabled feature bit: not proven yet (the loader validates
    * enabled extensions/layers itself). */
   if (pCreateInfo->pEnabledFeatures) {
      const uint8_t *bytes = (const uint8_t *)pCreateInfo->pEnabledFeatures;
      for (size_t b = 0; b < sizeof(*pCreateInfo->pEnabledFeatures); b++)
         if (bytes[b])
            return VK_ERROR_FEATURE_NOT_PRESENT;
   }

   dx_vk_device *dev = calloc(1, sizeof(*dev));
   if (!dev)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   dev->physical = phys;
   *pDevice = (VkDevice)dev;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyDevice(VkDevice device, const VkAllocationCallbacks *pAllocator)
{
   (void)pAllocator;
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: DestroyDevice enter dev=%p\n", (void *)device);
   dx_vk_device *dev = (dx_vk_device *)device;
   if (dev && getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk:   physical=%p svc=%s\n", (void *)dev->physical,
              dev->physical ? dev->physical->service_name : "?");
   free(device);
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: DestroyDevice done\n");
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetDeviceQueue(VkDevice device, uint32_t queueFamilyIndex,
                  uint32_t queueIndex, VkQueue *pQueue)
{
   dx_vk_device *dev = (dx_vk_device *)device;
   if (!dev || !pQueue || queueFamilyIndex != 0 || queueIndex != 0) {
      if (pQueue)
         *pQueue = VK_NULL_HANDLE;
      return;
   }
   dx_vk_queue *q = calloc(1, sizeof(*q));
   if (!q) {
      *pQueue = VK_NULL_HANDLE;
      return;
   }
   q->device = dev;
   q->family = queueFamilyIndex;
   *pQueue = (VkQueue)q;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_DeviceWaitIdle(VkDevice device)
{
   (void)device;
   /* No submission path yet: nothing can be in flight. */
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_QueueWaitIdle(VkQueue queue)
{
   (void)queue;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumerateDeviceExtensionProperties(VkPhysicalDevice physicalDevice,
                                      const char *pLayerName,
                                      uint32_t *pPropertyCount,
                                      VkExtensionProperties *pProperties)
{
   (void)physicalDevice; (void)pLayerName; (void)pProperties;
   *pPropertyCount = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumerateDeviceLayerProperties(VkPhysicalDevice physicalDevice,
                                  uint32_t *pPropertyCount,
                                  VkLayerProperties *pProperties)
{
   (void)physicalDevice; (void)pProperties;
   *pPropertyCount = 0;
   return VK_SUCCESS;
}

/* Loader-terminator-required queries the skeleton cannot support:
 * fail closed, honestly. */
static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceSparseImageFormatProperties(
   VkPhysicalDevice physicalDevice, VkFormat format, VkImageType type,
   VkSampleCountFlagBits samples, VkImageUsageFlags usage,
   VkImageTiling tiling, uint32_t *pPropertyCount,
   VkSparseImageFormatProperties *pProperties)
{
   (void)physicalDevice; (void)format; (void)type; (void)samples;
   (void)usage; (void)tiling; (void)pProperties;
   *pPropertyCount = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkBool32 VKAPI_CALL
dx_GetPhysicalDeviceSurfaceSupportKHR(VkPhysicalDevice physicalDevice,
                                      uint32_t queueFamilyIndex,
                                      VkSurfaceKHR surface, VkBool32 *pSupported)
{
   (void)physicalDevice; (void)queueFamilyIndex; (void)surface;
   if (pSupported)
      *pSupported = VK_FALSE;
   return VK_SUCCESS;
}

/* ------------------------------------------------------------------ */
/* Command buffers / queues / fences                                  */
/*                                                                     */
/* Research-stage mapping (same pattern as the proven research ICD):  */
/* a submit whose command buffers contain dispatches executes the      */
/* built-in 64-dispatch compute workload through the dxd-ffi compute   */
/* ABI (dxdirect-authored stream, trap0 submit, bit-exact verify).     */
/* Dispatch parameters and user shader execution land with the real    */
/* pipeline path; until then vkCmdDispatch records the request and     */
/* vkQueueSubmit runs the built-in workload once per submit.           */
/* ------------------------------------------------------------------ */

typedef struct dx_vk_device dx_vk_device; /* defined in the device section */

typedef struct dx_vk_command_pool {
   dx_vk_device *device;
} dx_vk_command_pool;

typedef struct dx_vk_command_buffer {
   dx_vk_command_pool *pool;
   int begun;
   int ended;
   int dispatched;
   uint32_t x, y, z;
} dx_vk_command_buffer;

typedef struct dx_vk_fence {
   int signaled; /* compute_run is synchronous: fences signal at submit */
} dx_vk_fence;

typedef struct dx_vk_shader_module {
   uint8_t *agx3d;  /* compiled machine code (agx3c) */
   size_t size;
   uint32_t stage; /* VkShaderStageFlagBits */
} dx_vk_shader_module;

typedef struct dx_vk_pipeline {
   dx_vk_shader_module *module; /* borrowed; layout pinned by the ICD */
} dx_vk_pipeline;

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateCommandPool(VkDevice device, const VkCommandPoolCreateInfo *pInfo,
                     const VkAllocationCallbacks *pAllocator,
                     VkCommandPool *pPool)
{
   (void)pAllocator;
   if (!device || !pInfo || !pPool)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_command_pool *pool = calloc(1, sizeof(*pool));
   if (!pool)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   pool->device = (dx_vk_device *)device;
   *pPool = (VkCommandPool)pool;
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: CreateCommandPool -> %p\n", (void *)pool);
   return VK_SUCCESS;
}

/* This Vulkan header revision (1.4.370) makes ALL device-scoped destroy
 * functions device-first: vkDestroyCommandPool(VkDevice, VkCommandPool,
 * alloc). Matching the 2-arg historical signature freed the device
 * wrapper (the loader forwards the original registers) and corrupted the
 * heap. */
static VKAPI_ATTR void VKAPI_CALL
dx_DestroyCommandPool(VkDevice device, VkCommandPool pool,
                      const VkAllocationCallbacks *pAllocator)
{
   (void)device;
   (void)pAllocator;
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: DestroyCommandPool %p\n", (void *)pool);
   free(pool);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_AllocateCommandBuffers(VkDevice device,
                          const VkCommandBufferAllocateInfo *pAllocateInfo,
                          VkCommandBuffer *pCommandBuffers)
{
   (void)device;
   if (!pAllocateInfo || !pCommandBuffers)
      return VK_ERROR_INITIALIZATION_FAILED;
   for (uint32_t i = 0; i < pAllocateInfo->commandBufferCount; i++) {
      dx_vk_command_buffer *cb = calloc(1, sizeof(*cb));
      if (!cb)
         return VK_ERROR_OUT_OF_HOST_MEMORY;
      cb->pool = (dx_vk_command_pool *)pAllocateInfo->commandPool;
      pCommandBuffers[i] = (VkCommandBuffer)cb;
   }
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: AllocateCommandBuffers n=%u pool=%p\n",
              pAllocateInfo->commandBufferCount,
              (void *)pAllocateInfo->commandPool);
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_FreeCommandBuffers(VkDevice device, VkCommandPool commandPool,
                      uint32_t commandBufferCount,
                      const VkCommandBuffer *pCommandBuffers)
{
   (void)device; (void)commandPool;
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: FreeCommandBuffers n=%u cb0=%p\n",
              commandBufferCount, (void *)pCommandBuffers[0]);
   for (uint32_t i = 0; i < commandBufferCount; i++)
      free((void *)pCommandBuffers[i]);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_BeginCommandBuffer(VkCommandBuffer commandBuffer,
                      const VkCommandBufferBeginInfo *pBeginInfo)
{
   (void)pBeginInfo;
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || cb->begun)
      return VK_ERROR_INITIALIZATION_FAILED;
   cb->begun = 1;
   cb->ended = 0;
   cb->dispatched = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EndCommandBuffer(VkCommandBuffer commandBuffer)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended)
      return VK_ERROR_INITIALIZATION_FAILED;
   cb->ended = 1;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDispatch(VkCommandBuffer commandBuffer, uint32_t x, uint32_t y, uint32_t z)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended)
      return;
   cb->dispatched = 1;
   cb->x = x; cb->y = y; cb->z = z;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindPipeline(VkCommandBuffer commandBuffer, VkPipelineBindPoint bindPoint,
                   VkPipeline pipeline)
{
   (void)commandBuffer; (void)bindPoint; (void)pipeline;
   /* The built-in workload mapping needs no bind. */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_QueueSubmit(VkQueue queue, uint32_t submitCount,
               const VkSubmitInfo *pSubmits, VkFence fence)
{
   (void)queue;
   dx_vk_fence *f = (dx_vk_fence *)fence;
   int dispatched = 0;
   for (uint32_t i = 0; i < submitCount && !dispatched; i++) {
      for (uint32_t j = 0; j < pSubmits[i].commandBufferCount; j++) {
         dx_vk_command_buffer *cb =
            (dx_vk_command_buffer *)pSubmits[i].pCommandBuffers[j];
         if (cb && cb->dispatched)
            dispatched = 1;
      }
   }
   if (!dispatched) {
      /* Nothing to run; a fence still signals (synchronous semantics). */
      if (f)
         f->signaled = 1;
      return VK_SUCCESS;
   }

   int dbg = getenv("DXD_VK_DEBUG") != NULL;
   dx_compute_load();
   if (dbg)
      fprintf(stderr, "dxd-vk: compute loaded=%d open=%p run=%p\n",
              g_compute.loaded, (void *)g_compute.open, (void *)g_compute.run);
   if (!g_compute.open || !g_compute.run) {
      fprintf(stderr, "dxd-vk: compute ABI unavailable; submit fails\n");
      return VK_ERROR_FEATURE_NOT_PRESENT;
   }

   void *session = NULL;
   if (dbg)
      fprintf(stderr, "dxd-vk: opening compute session...\n");
   if (g_compute.open(&session) != 0 || !session) {
      fprintf(stderr, "dxd-vk: dxd_compute_open failed on submit\n");
      return VK_ERROR_DEVICE_LOST;
   }
   if (dbg)
      fprintf(stderr, "dxd-vk: session %p; running workload...\n", session);
   int rc = g_compute.run(session, 64, 5000);
   if (dbg)
      fprintf(stderr, "dxd-vk: run rc=%d; closing...\n", rc);
   g_compute.close(session);
   if (dbg)
      fprintf(stderr, "dxd-vk: closed\n");
   if (rc != 0) {
      fprintf(stderr, "dxd-vk: dxd_compute_run failed on submit: %d\n", rc);
      return VK_ERROR_DEVICE_LOST;
   }
   if (f)
      f->signaled = 1;
   if (dbg)
      fprintf(stderr, "dxd-vk: queue submit done\n");
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateFence(VkDevice device, const VkFenceCreateInfo *pCreateInfo,
               const VkAllocationCallbacks *pAllocator, VkFence *pFence)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pFence)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_fence *f = calloc(1, sizeof(*f));
   if (!f)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   /* compute_run verifies synchronously: new fences start signaled
    * unless VK_FENCE_CREATE_SIGNALED_BIT semantics are requested -
    * either way submits keep them signaled. */
   f->signaled = (pCreateInfo->flags & VK_FENCE_CREATE_SIGNALED_BIT) != 0;
   *pFence = (VkFence)f;
   return VK_SUCCESS;
}

/* NOTE: the Vulkan signature takes VkDevice FIRST - the loader tail-calls
 * the ICD entry with the original (device, fence, allocator) registers.
 * An earlier 2-arg version freed the device wrapper instead of the fence
 * (heap corruption -> crash in vkDestroyDevice's magic check). */
static VKAPI_ATTR void VKAPI_CALL
dx_DestroyFence(VkDevice device, VkFence fence,
                const VkAllocationCallbacks *pAllocator)
{
   (void)device;
   (void)pAllocator;
   free(fence);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetFenceStatus(VkDevice device, VkFence fence)
{
   (void)device;
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: GetFenceStatus enter\n");
   dx_vk_fence *f = (dx_vk_fence *)fence;
   if (!f)
      return VK_ERROR_INITIALIZATION_FAILED;
   return f->signaled ? VK_SUCCESS : VK_NOT_READY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_WaitForFences(VkDevice device, uint32_t fenceCount, const VkFence *pFences,
                 VkBool32 waitAll, uint64_t timeout)
{
   (void)device; (void)waitAll; (void)timeout;
   if (getenv("DXD_VK_DEBUG"))
      fprintf(stderr, "dxd-vk: WaitForFences enter (n=%u)\n", fenceCount);
   for (uint32_t i = 0; i < fenceCount; i++) {
      dx_vk_fence *f = (dx_vk_fence *)pFences[i];
      if (!f || !f->signaled)
         return VK_NOT_READY;
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_ResetFences(VkDevice device, uint32_t fenceCount, const VkFence *pFences)
{
   (void)device;
   for (uint32_t i = 0; i < fenceCount; i++) {
      dx_vk_fence *f = (dx_vk_fence *)pFences[i];
      if (f)
         f->signaled = 0;
   }
   return VK_SUCCESS;
}

/* ------------------------------------------------------------------ */
/* Shader modules (compiled in-process via tools/agx3c) and pipelines */
/* ------------------------------------------------------------------ */

#ifndef DXD_AGX3C_DEFAULT
#define DXD_AGX3C_DEFAULT "../agx3c/agx3c"
#endif

static const char *
dx_stage_name(VkShaderStageFlagBits stage)
{
   switch (stage) {
   case VK_SHADER_STAGE_COMPUTE_BIT: return "compute";
   case VK_SHADER_STAGE_VERTEX_BIT: return "vertex";
   case VK_SHADER_STAGE_FRAGMENT_BIT: return "fragment";
   default: return NULL;
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateShaderModule(VkDevice device, const VkShaderModuleCreateInfo *pCreateInfo,
                      const VkAllocationCallbacks *pAllocator,
                      VkShaderModule *pModule)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pModule)
      return VK_ERROR_INITIALIZATION_FAILED;

   dx_vk_shader_module *mod = calloc(1, sizeof(*mod));
   if (!mod)
      return VK_ERROR_OUT_OF_HOST_MEMORY;

   /* Stage: the create info has no stage field in core Vulkan; the ICD
    * compiles compute by default (the proven stage). Pipelines record
    * the stage at bind time. */
   mod->stage = VK_SHADER_STAGE_COMPUTE_BIT;

   /* Compile SPIR-V -> AGX3d with tools/agx3c (subprocess; the tool is
    * decode-verified for compute and fragment). */
   char toolbuf[1024];
   dx_resolve_path(toolbuf, sizeof(toolbuf), "DXD_AGX3C",
                   "../agx3c/agx3c");
   const char *tool = toolbuf;

   char spath[] = "/tmp/dxd_vk_sm_XXXXXX";
   int sfd = mkstemp(spath);
   if (sfd < 0) {
      free(mod);
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   }
   FILE *sf = fdopen(sfd, "wb");
   if (!sf || fwrite(pCreateInfo->pCode, 1, pCreateInfo->codeSize, sf) != pCreateInfo->codeSize) {
      if (sf) fclose(sf); else close(sfd);
      unlink(spath);
      free(mod);
      return VK_ERROR_INITIALIZATION_FAILED;
   }
   fclose(sf);

   char opath[] = "/tmp/dxd_vk_sm_XXXXXX";
   int ofd = mkstemp(opath);
   close(ofd);
   unlink(opath); /* agx3c recreates it */

   char cmd[2048];
   snprintf(cmd, sizeof(cmd), "\"%s\" --env vulkan --target g18g --stage %s -o \"%s\" \"%s\" >/dev/null 2>&1",
            tool, dx_stage_name(mod->stage), opath, spath);
   int rc = system(cmd);
   unlink(spath);

   if (rc != 0) {
      fprintf(stderr, "dxd-vk: agx3c compile failed (rc=%d) for %zu-byte SPIR-V\n",
              rc, pCreateInfo->codeSize);
      free(mod);
      return VK_ERROR_INITIALIZATION_FAILED;
   }

   FILE *of = fopen(opath, "rb");
   if (!of) {
      free(mod);
      return VK_ERROR_INITIALIZATION_FAILED;
   }
   fseek(of, 0, SEEK_END);
   long sz = ftell(of);
   fseek(of, 0, SEEK_SET);
   if (sz <= 0 || sz > (1 << 20)) {
      fclose(of);
      unlink(opath);
      free(mod);
      return VK_ERROR_INITIALIZATION_FAILED;
   }
   mod->agx3d = malloc((size_t)sz);
   if (!mod->agx3d || fread(mod->agx3d, 1, (size_t)sz, of) != (size_t)sz) {
      free(mod->agx3d);
      fclose(of);
      unlink(opath);
      free(mod);
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   }
   mod->size = (size_t)sz;
   fclose(of);
   unlink(opath);

   fprintf(stderr, "dxd-vk: shader module compiled: %zu-byte SPIR-V -> %zu-byte AGX3d\n",
           pCreateInfo->codeSize, mod->size);

   *pModule = (VkShaderModule)mod;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyShaderModule(VkDevice device, VkShaderModule module,
                       const VkAllocationCallbacks *pAllocator)
{
   (void)device;
   (void)pAllocator;
   dx_vk_shader_module *mod = (dx_vk_shader_module *)module;
   if (mod) {
      free(mod->agx3d);
      free(mod);
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateComputePipelines(VkDevice device, VkPipelineCache pipelineCache,
                          uint32_t createInfoCount,
                          const VkComputePipelineCreateInfo *pCreateInfos,
                          const VkAllocationCallbacks *pAllocator,
                          VkPipeline *pPipelines)
{
   (void)device; (void)pipelineCache; (void)pAllocator;
   if (!pCreateInfos || !pPipelines)
      return VK_ERROR_INITIALIZATION_FAILED;
   for (uint32_t i = 0; i < createInfoCount; i++) {
      dx_vk_pipeline *p = calloc(1, sizeof(*p));
      if (!p)
         return VK_ERROR_OUT_OF_HOST_MEMORY;
      p->module = (dx_vk_shader_module *)pCreateInfos[i].stage.module;
      pPipelines[i] = (VkPipeline)p;
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyPipeline(VkDevice device, VkPipeline pipeline,
                   const VkAllocationCallbacks *pAllocator)
{
   (void)device;
   (void)pAllocator;
   free(pipeline);
}

/* ------------------------------------------------------------------ */
/* Memory + buffer objects (skeleton: host-side mmap backing)         */
/*                                                                     */
/* Apple silicon unified memory: the backing is host mmap, which the  */
/* app may read/write. GPU visibility through the AGX kext (dxd-agx   */
/* BO allocation / IOSurface) is NOT wired yet - binding these buffers*/
/* into real GPU work is the next increment; until then vkQueueSubmit */
/* runs the built-in captured workload regardless of buffer contents. */
/*                                                                     */
/* All signatures are device-first per the installed 1.4.370 header.  */
/* ------------------------------------------------------------------ */

#define DX_MEM_ALIGN 256u

typedef struct dx_vk_device_memory {
   uint8_t *base;    /* mmap'd host backing */
   size_t size;
   int mapped;
   void *map_ptr;
   uint32_t memory_type;
} dx_vk_device_memory;

typedef struct dx_vk_buffer {
   uint64_t size;
   VkBufferUsageFlags usage;
   dx_vk_device_memory *memory;
   uint64_t mem_offset;
   int bound;
} dx_vk_buffer;

static uint64_t
dx_round_up(uint64_t v, uint64_t a)
{
   return (v + a - 1) & ~((uint64_t)a - 1);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_AllocateMemory(VkDevice device, const VkMemoryAllocateInfo *pAllocateInfo,
                  const VkAllocationCallbacks *pAllocator,
                  VkDeviceMemory *pMemory)
{
   (void)device;
   (void)pAllocator;
   if (!pAllocateInfo || !pMemory)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* The skeleton reports exactly one memory type (index 0). */
   if (pAllocateInfo->memoryTypeIndex != 0)
      return VK_ERROR_FEATURE_NOT_PRESENT;
   if (pAllocateInfo->allocationSize == 0)
      return VK_ERROR_INITIALIZATION_FAILED;

   dx_vk_device_memory *mem = calloc(1, sizeof(*mem));
   if (!mem)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   mem->size = (size_t)pAllocateInfo->allocationSize;
   mem->memory_type = 0;
   /* Host backing, page-aligned. */
   void *p = mmap(NULL, mem->size, PROT_READ | PROT_WRITE,
                  MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
   if (p == MAP_FAILED) {
      free(mem);
      return VK_ERROR_OUT_OF_DEVICE_MEMORY;
   }
   mem->base = (uint8_t *)p;
   *pMemory = (VkDeviceMemory)mem;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_FreeMemory(VkDevice device, VkDeviceMemory memory,
              const VkAllocationCallbacks *pAllocator)
{
   (void)device;
   (void)pAllocator;
   dx_vk_device_memory *mem = (dx_vk_device_memory *)memory;
   if (!mem)
      return;
   if (mem->mapped && mem->base)
      munmap(mem->base, mem->size);
   free(mem);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_MapMemory(VkDevice device, VkDeviceMemory memory, VkDeviceSize offset,
             VkDeviceSize size, VkMemoryMapFlags flags, void **ppData)
{
   (void)device;
   (void)flags;
   dx_vk_device_memory *mem = (dx_vk_device_memory *)memory;
   if (!mem || !ppData)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (offset + size > mem->size)
      return VK_ERROR_MEMORY_MAP_FAILED;
   if (mem->mapped) {
      /* Already mapped: hand back the existing mapping (apps must not
       * map twice; be forgiving rather than corrupt). */
      *ppData = mem->map_ptr;
      return VK_SUCCESS;
   }
   mem->mapped = 1;
   mem->map_ptr = mem->base + (size_t)offset;
   *ppData = mem->map_ptr;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_UnmapMemory(VkDevice device, VkDeviceMemory memory)
{
   (void)device;
   dx_vk_device_memory *mem = (dx_vk_device_memory *)memory;
   if (mem) {
      mem->mapped = 0;
      mem->map_ptr = NULL;
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateBuffer(VkDevice device, const VkBufferCreateInfo *pCreateInfo,
                const VkAllocationCallbacks *pAllocator, VkBuffer *pBuffer)
{
   (void)device;
   (void)pAllocator;
   if (!pCreateInfo || !pBuffer)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_buffer *buf = calloc(1, sizeof(*buf));
   if (!buf)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   buf->size = pCreateInfo->size;
   buf->usage = pCreateInfo->usage;
   *pBuffer = (VkBuffer)buf;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyBuffer(VkDevice device, VkBuffer buffer,
                 const VkAllocationCallbacks *pAllocator)
{
   (void)device;
   (void)pAllocator;
   free(buffer);
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetBufferMemoryRequirements(VkDevice device, VkBuffer buffer,
                               VkMemoryRequirements *pMemoryRequirements)
{
   (void)device;
   dx_vk_buffer *buf = (dx_vk_buffer *)buffer;
   if (!pMemoryRequirements)
      return;
   memset(pMemoryRequirements, 0, sizeof(*pMemoryRequirements));
   pMemoryRequirements->size = dx_round_up(buf ? buf->size : DX_MEM_ALIGN,
                                           DX_MEM_ALIGN);
   pMemoryRequirements->alignment = DX_MEM_ALIGN;
   pMemoryRequirements->memoryTypeBits = 1u; /* type 0 only */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_BindBufferMemory(VkDevice device, VkBuffer buffer, VkDeviceMemory memory,
                    VkDeviceSize memoryOffset)
{
   (void)device;
   dx_vk_buffer *buf = (dx_vk_buffer *)buffer;
   dx_vk_device_memory *mem = (dx_vk_device_memory *)memory;
   if (!buf || !mem)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (buf->bound)
      return VK_ERROR_MEMORY_MAP_FAILED;
   if (memoryOffset + dx_round_up(buf->size, DX_MEM_ALIGN) > mem->size)
      return VK_ERROR_OUT_OF_DEVICE_MEMORY;
   buf->memory = mem;
   buf->mem_offset = (uint64_t)memoryOffset;
   buf->bound = 1;
   return VK_SUCCESS;
}

/* ------------------------------------------------------------------ */
/* Dispatch                                                            */
/* ------------------------------------------------------------------ */

static const struct {
   const char *name;
   PFN_vkVoidFunction fn;
} kDxEntries[] = {
   {"vkCreateInstance", (PFN_vkVoidFunction)dx_CreateInstance},
   {"vkDestroyInstance", (PFN_vkVoidFunction)dx_DestroyInstance},
   {"vkEnumerateInstanceExtensionProperties",
    (PFN_vkVoidFunction)dx_EnumerateInstanceExtensionProperties},
   {"vkEnumerateInstanceLayerProperties",
    (PFN_vkVoidFunction)dx_EnumerateInstanceLayerProperties},
   {"vkEnumerateInstanceVersion",
    (PFN_vkVoidFunction)dx_EnumerateInstanceVersion},
   {"vkGetPhysicalDeviceImageFormatProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceImageFormatProperties},
   {"vkEnumeratePhysicalDevices",
    (PFN_vkVoidFunction)dx_EnumeratePhysicalDevices},
   {"vkGetPhysicalDeviceProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceProperties},
   {"vkGetPhysicalDeviceQueueFamilyProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceQueueFamilyProperties},
   {"vkGetPhysicalDeviceMemoryProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceMemoryProperties},
   {"vkGetPhysicalDeviceFeatures",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceFeatures},
   {"vkGetPhysicalDeviceFormatProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceFormatProperties},
   {"vkCreateDevice", (PFN_vkVoidFunction)dx_CreateDevice},
   {"vkDestroyDevice", (PFN_vkVoidFunction)dx_DestroyDevice},
   {"vkGetDeviceQueue", (PFN_vkVoidFunction)dx_GetDeviceQueue},
   {"vkDeviceWaitIdle", (PFN_vkVoidFunction)dx_DeviceWaitIdle},
   {"vkQueueWaitIdle", (PFN_vkVoidFunction)dx_QueueWaitIdle},
   {"vkEnumerateDeviceExtensionProperties",
    (PFN_vkVoidFunction)dx_EnumerateDeviceExtensionProperties},
   {"vkEnumerateDeviceLayerProperties",
    (PFN_vkVoidFunction)dx_EnumerateDeviceLayerProperties},
   {"vkGetPhysicalDeviceSparseImageFormatProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSparseImageFormatProperties},
   {"vkGetPhysicalDeviceSurfaceSupportKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSurfaceSupportKHR},
   {"vkCreateCommandPool", (PFN_vkVoidFunction)dx_CreateCommandPool},
   {"vkDestroyCommandPool", (PFN_vkVoidFunction)dx_DestroyCommandPool},
   {"vkAllocateCommandBuffers",
    (PFN_vkVoidFunction)dx_AllocateCommandBuffers},
   {"vkFreeCommandBuffers", (PFN_vkVoidFunction)dx_FreeCommandBuffers},
   {"vkBeginCommandBuffer", (PFN_vkVoidFunction)dx_BeginCommandBuffer},
   {"vkEndCommandBuffer", (PFN_vkVoidFunction)dx_EndCommandBuffer},
   {"vkCmdDispatch", (PFN_vkVoidFunction)dx_CmdDispatch},
   {"vkCmdBindPipeline", (PFN_vkVoidFunction)dx_CmdBindPipeline},
   {"vkQueueSubmit", (PFN_vkVoidFunction)dx_QueueSubmit},
   {"vkCreateFence", (PFN_vkVoidFunction)dx_CreateFence},
   {"vkDestroyFence", (PFN_vkVoidFunction)dx_DestroyFence},
   {"vkGetFenceStatus", (PFN_vkVoidFunction)dx_GetFenceStatus},
   {"vkWaitForFences", (PFN_vkVoidFunction)dx_WaitForFences},
   {"vkResetFences", (PFN_vkVoidFunction)dx_ResetFences},
   {"vkCreateShaderModule", (PFN_vkVoidFunction)dx_CreateShaderModule},
   {"vkDestroyShaderModule", (PFN_vkVoidFunction)dx_DestroyShaderModule},
   {"vkCreateComputePipelines",
    (PFN_vkVoidFunction)dx_CreateComputePipelines},
   {"vkDestroyPipeline", (PFN_vkVoidFunction)dx_DestroyPipeline},
   {"vkAllocateMemory", (PFN_vkVoidFunction)dx_AllocateMemory},
   {"vkFreeMemory", (PFN_vkVoidFunction)dx_FreeMemory},
   {"vkMapMemory", (PFN_vkVoidFunction)dx_MapMemory},
   {"vkUnmapMemory", (PFN_vkVoidFunction)dx_UnmapMemory},
   {"vkCreateBuffer", (PFN_vkVoidFunction)dx_CreateBuffer},
   {"vkDestroyBuffer", (PFN_vkVoidFunction)dx_DestroyBuffer},
   {"vkGetBufferMemoryRequirements",
    (PFN_vkVoidFunction)dx_GetBufferMemoryRequirements},
   {"vkBindBufferMemory", (PFN_vkVoidFunction)dx_BindBufferMemory},
};

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
dx_GetInstanceProcAddr(VkInstance instance, const char *pName)
{
   (void)instance;
   if (!pName)
      return NULL;
   if (!strcmp(pName, "vkGetInstanceProcAddr"))
      return (PFN_vkVoidFunction)dx_GetInstanceProcAddr;
   if (!strcmp(pName, "vkGetDeviceProcAddr"))
      return (PFN_vkVoidFunction)dx_GetInstanceProcAddr;
   for (size_t i = 0; i < sizeof(kDxEntries) / sizeof(kDxEntries[0]); i++) {
      if (kDxEntries[i].fn && !strcmp(kDxEntries[i].name, pName))
         return kDxEntries[i].fn;
   }
   return NULL;
}

/* ------------------------------------------------------------------ */
/* ICD entry points (what the Khronos loader looks up)                 */
/* ------------------------------------------------------------------ */

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
vk_icdGetInstanceProcAddr(VkInstance instance, const char *pName)
{
   return dx_GetInstanceProcAddr(instance, pName);
}

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL
vk_icdGetPhysicalDeviceProcAddr(const char *pName)
{
   (void)pName;
   /* No instance-less physical device queries in the skeleton. */
   return NULL;
}

VKAPI_ATTR VkResult VKAPI_CALL
vk_icdNegotiateLoaderICDInterfaceVersion(uint32_t *pVersion)
{
   /* Same policy as the proven research ICD: cap at interface v5
    * (loader policy for Vulkan 1.3 manifests). */
   if (pVersion && *pVersion > 5)
      *pVersion = 5;
   return VK_SUCCESS;
}