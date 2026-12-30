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
   (void)physicalDevice;
   if (!pFormatProperties)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* v0 admits exactly the template engine's surface: 2D optimal 8-bit
    * UNORM color attachments (BGRA8/RGBA8), single-sample. Anything else
    * fails closed. */
   int ok8 = (format == VK_FORMAT_B8G8R8A8_UNORM ||
              format == VK_FORMAT_R8G8B8A8_UNORM);
   if (!ok8 || type != VK_IMAGE_TYPE_2D || tiling != VK_IMAGE_TILING_OPTIMAL ||
       !(usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT) || flags != 0)
      return VK_ERROR_FEATURE_NOT_PRESENT;
   memset(pFormatProperties, 0, sizeof(*pFormatProperties));
   pFormatProperties->maxExtent = (VkExtent3D){4096, 4096, 1};
   pFormatProperties->maxMipLevels = 1;
   pFormatProperties->maxArrayLayers = 1;
   pFormatProperties->sampleCounts = VK_SAMPLE_COUNT_1_BIT;
   return VK_SUCCESS;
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
   /* COMPUTE | GRAPHICS: the template-engine graphics path (v0) shares
    * the one queue family; unproven capabilities fail closed per object. */
   pQueueFamilies->queueFlags = VK_QUEUE_COMPUTE_BIT | VK_QUEUE_GRAPHICS_BIT;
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
   if (!pFormatProperties)
      return;
   memset(pFormatProperties, 0, sizeof(*pFormatProperties));
   /* v0: the two 8-bit UNORM color formats the template engine renders
    * (BGRA8 = the captured view's format, RGBA8 = the authored swap).
    * Optimal tiling only; buffer textures/linear not v0. */
   if (format == VK_FORMAT_B8G8R8A8_UNORM ||
       format == VK_FORMAT_R8G8B8A8_UNORM) {
      pFormatProperties->optimalTilingFeatures =
         VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT |
         VK_FORMAT_FEATURE_TRANSFER_SRC_BIT |
         VK_FORMAT_FEATURE_TRANSFER_DST_BIT |
         VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
      pFormatProperties->linearTilingFeatures = 0;
      pFormatProperties->bufferFeatures = 0;
   }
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

/* ------------------------------------------------------------------ */
/* libdxd template-engine ABI (the replay graphics path): the         */
/* RenderTemplate carrier map behind dxd_template_* (dxd-ffi).        */
/* DXD_TRI_CAP overrides the baked-in capture path.                   */
/* ------------------------------------------------------------------ */

/* Defined in the compute-ABI section below. */
static void dx_resolve_path(char *out, size_t out_sz, const char *env,
                            const char *rel);

#ifndef DXD_TRI_CAP_DEFAULT
#define DXD_TRI_CAP_DEFAULT "../../backends/agx/refs/tri_m6.cap"
#endif

typedef struct dx_vk_template {
   int (*open)(const char *, void **);
   int (*author)(void *, uint32_t, uint32_t, const float *, int32_t,
                 const uint8_t *, size_t, const uint8_t *, size_t,
                 const float *);
   int (*render_view)(void *, uint8_t *, size_t);
   void (*close)(void *);
   int loaded;
} dx_vk_template;

static dx_vk_template g_template = {0};

/* Process-wide template session. NOTE: the Khronos loader hands
 * vkGetDeviceQueue a WRAPPED VkDevice (dispatch magic at [handle]), so
 * the device struct cannot host per-device engine state; this ICD
 * enumerates exactly one physical device, so one session is correct. */
static void *g_template_session = NULL;

static void
dx_template_load(void)
{
   if (g_template.loaded)
      return;
   g_template.loaded = 1;
   char libpath[1024];
   dx_resolve_path(libpath, sizeof(libpath), "DXD_LIB",
                   "../../target/debug/libdxd.dylib");
   void *h = dlopen(libpath, RTLD_NOW);
   if (!h) {
      fprintf(stderr,
              "dxd-vk: dlopen libdxd for template ABI (%s): %s - graphics "
              "submit will fail closed\n",
              libpath, dlerror());
      return;
   }
   g_template.open = (int (*)(const char *, void **))dlsym(h, "dxd_template_open");
   g_template.author = (int (*)(void *, uint32_t, uint32_t, const float *,
                                int32_t, const uint8_t *, size_t,
                                const uint8_t *, size_t, const float *))
      dlsym(h, "dxd_template_author");
   g_template.render_view =
      (int (*)(void *, uint8_t *, size_t))dlsym(h, "dxd_template_render_view");
   g_template.close = (void (*)(void *))dlsym(h, "dxd_template_close");
   if (!g_template.open || !g_template.author || !g_template.render_view ||
       !g_template.close) {
      fprintf(stderr, "dxd-vk: template ABI incomplete in libdxd\n");
   }
}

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
   if (rel[0] == '/') {
      snprintf(out, out_sz, "%s", rel);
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

/* Memory/buffer objects (defined early: the graphics submit path in
 * QueueSubmit reads buffer backings). Apple silicon unified memory: the
 * backing is host mmap; GPU visibility through the AGX kext lands with
 * the real allocator. All signatures device-first per 1.4.370. */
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

typedef struct dx_vk_command_pool {
   dx_vk_device *device;
} dx_vk_command_pool;

/* Forward typedefs (C11 allows the redundant typedef at definition). */
typedef struct dx_vk_render_pass dx_vk_render_pass;
typedef struct dx_vk_framebuffer dx_vk_framebuffer;
typedef struct dx_vk_graphics_pipeline dx_vk_graphics_pipeline;
typedef struct dx_vk_device_memory dx_vk_device_memory;

#define DX_PIPE_COMPUTE 0u
#define DX_PIPE_GRAPHICS 1u

typedef struct dx_vk_command_buffer {
   dx_vk_command_pool *pool;
   int begun;
   int ended;
   int dispatched;
   uint32_t x, y, z;
   /* Graphics recording (v0: one render pass, one triangle draw). */
   dx_vk_render_pass *pass;
   dx_vk_framebuffer *framebuffer;
   dx_vk_graphics_pipeline *pipeline;
   VkViewport viewport;
   VkRect2D scissor;
   float clear_color[4];
   int has_clear;
   int pass_active; /* between Begin/EndRenderPass (draws require it) */
   uint64_t vertex_buffer; /* VkBuffer handle at slot 0 */
   uint64_t vertex_offset;
   uint32_t vertex_count;
   int drawn;
   int draw_invalid; /* a draw violated the v0 shape; submit fails closed */
} dx_vk_command_buffer;

typedef struct dx_vk_fence {
   int signaled; /* compute_run is synchronous: fences signal at submit */
} dx_vk_fence;

typedef struct dx_vk_shader_module {
   uint8_t *spirv;     /* source SPIR-V copy (compiled lazily per stage) */
   size_t spirv_size;
   uint8_t *agx3d;     /* compiled machine code (agx3c), compute path */
   size_t size;
   uint32_t stage;     /* VkShaderStageFlagBits */
} dx_vk_shader_module;

typedef struct dx_vk_pipeline {
   uint32_t kind; /* DX_PIPE_COMPUTE / DX_PIPE_GRAPHICS */
   dx_vk_shader_module *module; /* borrowed; layout pinned by the ICD */
} dx_vk_pipeline;

/* ------------------------------------------------------------------ */
/* Graphics objects (v0: template-engine backed; creation works now, */
/* the submit engine lands with the graphics wiring increment)       */
/* ------------------------------------------------------------------ */

typedef struct dx_vk_image {
   uint32_t width, height;
   uint32_t format; /* VkFormat */
   VkImageType type;
   VkImageTiling tiling;
   VkImageUsageFlags usage;
   VkSampleCountFlagBits samples;
   dx_vk_device_memory *memory;
   uint64_t mem_offset;
   int bound;
} dx_vk_image;

typedef struct dx_vk_image_view {
   dx_vk_image *image;
   uint32_t format; /* VkFormat; v0 must equal the image format */
   uint32_t base_array_layer, layer_count;
} dx_vk_image_view;

typedef struct dx_vk_render_pass_attachment {
   uint32_t format; /* VkFormat */
   VkAttachmentLoadOp load_op;
   VkAttachmentStoreOp store_op;
   VkSampleCountFlagBits samples;
} dx_vk_render_pass_attachment;

typedef struct dx_vk_render_pass {
   uint32_t attachment_count;
   dx_vk_render_pass_attachment attachments[1]; /* v0: one color attachment */
} dx_vk_render_pass;

typedef struct dx_vk_framebuffer {
   dx_vk_render_pass *render_pass;
   uint32_t width, height;
   uint32_t attachment_count;
   dx_vk_image_view *views[1]; /* v0: one attachment */
} dx_vk_framebuffer;

typedef struct dx_vk_pipeline_layout {
   int dummy; /* v0: the template engine binds no descriptor sets */
} dx_vk_pipeline_layout;

typedef struct dx_vk_graphics_pipeline {
   uint32_t kind; /* DX_PIPE_GRAPHICS */
   dx_vk_shader_module *vs_module, *fs_module;
   uint8_t *vs_agx3d;
   size_t vs_size;
   uint8_t *fs_agx3d;
   size_t fs_size;
   /* v0 fixed state: triangle list, no blend, no depth/stencil, no
    * tessellation; viewport/scissor/clear come from the command buffer. */
} dx_vk_graphics_pipeline;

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
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended)
      return;
   if (bindPoint == VK_PIPELINE_BIND_POINT_GRAPHICS)
      cb->pipeline = (dx_vk_graphics_pipeline *)pipeline;
   /* COMPUTE bind: the built-in workload mapping needs no record. */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_QueueSubmit(VkQueue queue, uint32_t submitCount,
               const VkSubmitInfo *pSubmits, VkFence fence)
{
   (void)queue;
   dx_vk_fence *f = (dx_vk_fence *)fence;

   /* Graphics path: replay the authored pass through the template engine
    * (v0: exactly one recorded 3-vertex triangle draw). The engine is the
    * GPU-proven replay path (NOTES 2026-12-30 carrier map): author the
    * capture template with the recorded clear/format/extent/shaders/
    * geometry, render once, copy the resolved view into the framebuffer
    * image's bound host memory. */
   {
      dx_vk_command_buffer *dcb = NULL;
      for (uint32_t i = 0; i < submitCount && !dcb; i++) {
         for (uint32_t j = 0; j < pSubmits[i].commandBufferCount && !dcb; j++) {
            dx_vk_command_buffer *cb =
               (dx_vk_command_buffer *)pSubmits[i].pCommandBuffers[j];
            if (cb && (cb->drawn || cb->draw_invalid))
               dcb = cb;
         }
      }
      if (dcb) {
         int dbg = getenv("DXD_VK_DEBUG") != NULL;
         if (dcb->draw_invalid || !dcb->framebuffer ||
             !dcb->pipeline || !dcb->pass) {
            fprintf(stderr, "dxd-vk: graphics submit: incomplete recording\n");
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         dx_vk_framebuffer *fb = dcb->framebuffer;
         dx_vk_image_view *view = fb->views[0];
         dx_vk_image *img = view ? view->image : NULL;
         if (dbg) fprintf(stderr,
                          "dxd-vk: submit[trace] fb=%p img=%p pipeline=%p\n",
                          (void *)fb, (void *)img, (void *)dcb->pipeline);
         if (!img || !img->bound || !img->memory || !img->memory->base) {
            fprintf(stderr, "dxd-vk: graphics submit: image not bound\n");
            return VK_ERROR_MEMORY_MAP_FAILED;
         }
         size_t bytes = (size_t)fb->width * (size_t)fb->height * 4u;
         if (bytes == 0 || bytes > 65536) {
            fprintf(stderr, "dxd-vk: graphics submit: extent %ux%u unsupported\n",
                    fb->width, fb->height);
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         /* Vertex data: 24 bytes from the bound vertex buffer's host
          * backing (mapped or raw base — same memory). */
         float verts[6] = {-1.f, -1.f, 3.f, -1.f, -1.f, 3.f};
         dx_vk_buffer *vb =
            (dx_vk_buffer *)(uintptr_t)dcb->vertex_buffer;
         if (vb && vb->bound && vb->memory && vb->memory->base) {
            uint8_t *src = vb->memory->base + vb->mem_offset +
                           dcb->vertex_offset;
            if (dcb->vertex_offset + 24 <= vb->size)
               memcpy(verts, src, sizeof(verts));
            else {
               fprintf(stderr, "dxd-vk: graphics submit: vertex buffer too small\n");
               return VK_ERROR_INITIALIZATION_FAILED;
            }
         } else {
            fprintf(stderr, "dxd-vk: graphics submit: no vertex buffer bound\n");
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         dx_template_load();
         if (dbg) fprintf(stderr, "dxd-vk: submit[trace] template loaded "
                          "open=%p author=%p render=%p\n",
                          (void *)g_template.open, (void *)g_template.author,
                          (void *)g_template.render_view);
         if (!g_template.open || !g_template.author ||
             !g_template.render_view) {
            fprintf(stderr, "dxd-vk: template ABI unavailable; submit fails\n");
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         if (!g_template_session) {
            char cap[1024];
            dx_resolve_path(cap, sizeof(cap), "DXD_TRI_CAP",
                            DXD_TRI_CAP_DEFAULT);
            void *ts = NULL;
            int orc = g_template.open(cap, &ts);
            if (orc != 0 || !ts) {
               fprintf(stderr, "dxd-vk: dxd_template_open(%s) rc=%d\n", cap, orc);
               return VK_ERROR_INITIALIZATION_FAILED;
            }
            g_template_session = ts;
            if (dbg) fprintf(stderr, "dxd-vk: submit[trace] template opened %p\n", ts);
         }
         float clear[4] = {dcb->clear_color[0], dcb->clear_color[1],
                           dcb->clear_color[2], dcb->clear_color[3]};
         dx_vk_graphics_pipeline *gp = dcb->pipeline;
         int arc = g_template.author(g_template_session, fb->width,
                                     fb->height, clear,
                                     (int32_t)dcb->pass->attachments[0].format,
                                     gp->vs_agx3d, gp->vs_size,
                                     gp->fs_agx3d, gp->fs_size, verts);
         if (dbg) fprintf(stderr, "dxd-vk: submit[trace] author done rc=%d\n", arc);
         if (arc != 0) {
            fprintf(stderr, "dxd-vk: template author failed rc=%d\n", arc);
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         uint8_t *viewbuf = calloc(1, bytes);
         if (!viewbuf)
            return VK_ERROR_OUT_OF_HOST_MEMORY;
         int rrc = g_template.render_view(g_template_session, viewbuf,
                                          bytes);
         if (dbg) fprintf(stderr, "dxd-vk: submit[trace] render_view rc=%d\n", rrc);
         if (rrc != 0) {
            fprintf(stderr, "dxd-vk: template render failed rc=%d\n", rrc);
            free(viewbuf);
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         if (img->mem_offset + bytes > img->memory->size) {
            fprintf(stderr, "dxd-vk: image memory too small for %zu bytes\n", bytes);
            free(viewbuf);
            return VK_ERROR_MEMORY_MAP_FAILED;
         }
         if (dbg) fprintf(stderr, "dxd-vk: submit[trace] copying %zu bytes to image\n", bytes);
         memcpy(img->memory->base + img->mem_offset, viewbuf, bytes);
         free(viewbuf);
         if (dbg) fprintf(stderr, "dxd-vk: submit[trace] done\n");
         if (getenv("DXD_VK_DEBUG"))
            fprintf(stderr, "dxd-vk: graphics submit rendered %ux%u into the image\n",
                    fb->width, fb->height);
         if (f)
            f->signaled = 1;
         return VK_SUCCESS;
      }
   }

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

/* Compile SPIR-V -> AGX3d through the tools/agx3c subprocess. `stage` is
 * the agx3c stage name ("compute"/"vertex"/"fragment"); `extra_args` may
 * add stage-specific flags (fragment: "--fs-epilog --no-promote" for the
 * template-engine replay path - NOTES 2026-12-30). Returns 0 and fills
 * *out and *out_size on success. */
static int
dx_agx3c_compile(const uint8_t *spirv, size_t spirv_size, const char *stage,
                 const char *extra_args, uint8_t **out, size_t *out_size)
{
   char toolbuf[1024];
   dx_resolve_path(toolbuf, sizeof(toolbuf), "DXD_AGX3C", "../agx3c/agx3c");
   const char *tool = toolbuf;

   char spath[] = "/tmp/dxd_vk_sm_XXXXXX";
   int sfd = mkstemp(spath);
   if (sfd < 0)
      return -1;
   FILE *sf = fdopen(sfd, "wb");
   if (!sf || fwrite(spirv, 1, spirv_size, sf) != spirv_size) {
      if (sf) fclose(sf); else close(sfd);
      unlink(spath);
      return -1;
   }
   fclose(sf);

   char opath[] = "/tmp/dxd_vk_sm_XXXXXX";
   int ofd = mkstemp(opath);
   close(ofd);
   unlink(opath); /* agx3c recreates it */

   char cmd[2048];
   snprintf(cmd, sizeof(cmd),
            "\"%s\" --env vulkan --target g18g --stage %s %s -o \"%s\" \"%s\" >/dev/null 2>&1",
            tool, stage, extra_args ? extra_args : "", opath, spath);
   int rc = system(cmd);
   unlink(spath);
   if (rc != 0) {
      fprintf(stderr, "dxd-vk: agx3c compile failed (rc=%d, stage %s) for %zu-byte SPIR-V\n",
              rc, stage, spirv_size);
      return -1;
   }

   FILE *of = fopen(opath, "rb");
   if (!of)
      return -1;
   fseek(of, 0, SEEK_END);
   long sz = ftell(of);
   fseek(of, 0, SEEK_SET);
   if (sz <= 0 || sz > (1 << 20)) {
      fclose(of);
      unlink(opath);
      return -1;
   }
   *out = malloc((size_t)sz);
   if (!*out || fread(*out, 1, (size_t)sz, of) != (size_t)sz) {
      free(*out);
      *out = NULL;
      fclose(of);
      unlink(opath);
      return -1;
   }
   *out_size = (size_t)sz;
   fclose(of);
   unlink(opath);
   return 0;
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

   /* Stage: the create info has no stage field in core Vulkan. The module
    * keeps its SPIR-V; pipelines compile it for their stages (compute at
    * CreateComputePipelines, vertex/fragment at CreateGraphicsPipelines)
    * - a module must not be compiled for a stage its SPIR-V is not. */
   mod->stage = 0;
   mod->spirv = malloc(pCreateInfo->codeSize);
   if (!mod->spirv) {
      free(mod);
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   }
   memcpy(mod->spirv, pCreateInfo->pCode, pCreateInfo->codeSize);
   mod->spirv_size = pCreateInfo->codeSize;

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
      free(mod->spirv);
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
      p->kind = DX_PIPE_COMPUTE;
      dx_vk_shader_module *mod =
         (dx_vk_shader_module *)pCreateInfos[i].stage.module;
      /* Compile the module for the compute stage (lazy: modules keep only
       * their SPIR-V until a pipeline claims their stage). */
      if (mod && !mod->agx3d && mod->spirv) {
         if (dx_agx3c_compile(mod->spirv, mod->spirv_size, "compute",
                              NULL, &mod->agx3d, &mod->size) != 0) {
            free(p);
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         fprintf(stderr, "dxd-vk: compute shader compiled: %zu-byte SPIR-V -> %zu-byte AGX3d\n",
                 mod->spirv_size, mod->size);
      }
      p->module = mod;
      pPipelines[i] = (VkPipeline)p;
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateGraphicsPipelines(VkDevice device, VkPipelineCache pipelineCache,
                           uint32_t createInfoCount,
                           const VkGraphicsPipelineCreateInfo *pCreateInfos,
                           const VkAllocationCallbacks *pAllocator,
                           VkPipeline *pPipelines)
{
   (void)device; (void)pipelineCache; (void)pAllocator;
   if (!pCreateInfos || !pPipelines)
      return VK_ERROR_INITIALIZATION_FAILED;

   for (uint32_t i = 0; i < createInfoCount; i++) {
      const VkGraphicsPipelineCreateInfo *ci = &pCreateInfos[i];
      /* v0 validation: triangle list, one subpass, no dynamic state beyond
       * viewport/scissor, vertex input optional (the template engine's
       * fullscreen triangle uses the captured binding shape). */
      if (ci->stageCount < 1 || ci->pStages == NULL)
         return VK_ERROR_INITIALIZATION_FAILED;
      dx_vk_shader_module *vs = NULL, *fs = NULL;
      for (uint32_t s = 0; s < ci->stageCount; s++) {
         if (ci->pStages[s].stage == VK_SHADER_STAGE_VERTEX_BIT)
            vs = (dx_vk_shader_module *)ci->pStages[s].module;
         else if (ci->pStages[s].stage == VK_SHADER_STAGE_FRAGMENT_BIT)
            fs = (dx_vk_shader_module *)ci->pStages[s].module;
         else
            return VK_ERROR_FEATURE_NOT_PRESENT; /* tess/geom/mesh: not v0 */
      }
      if (!vs)
         return VK_ERROR_INITIALIZATION_FAILED; /* vertex stage required */

      dx_vk_graphics_pipeline *p = calloc(1, sizeof(*p));
      if (!p)
         return VK_ERROR_OUT_OF_HOST_MEMORY;
      p->kind = DX_PIPE_GRAPHICS;
      p->vs_module = vs;
      p->fs_module = fs;

      /* Compile vertex stage (plain). */
      if (dx_agx3c_compile(vs->spirv, vs->spirv_size, "vertex", NULL,
                           &p->vs_agx3d, &p->vs_size) != 0) {
         free(p);
         return VK_ERROR_INITIALIZATION_FAILED;
      }
      fprintf(stderr, "dxd-vk: vertex shader compiled: %zu-byte SPIR-V -> %zu-byte AGX3d\n",
              vs->spirv_size, p->vs_size);
      /* Compile fragment stage with the template-engine flags: the epilog
       * part makes the FS paint (NOTES 2026-12-30), --no-promote because
       * the replay state has no slots for promoted constants. */
      if (fs) {
         if (dx_agx3c_compile(fs->spirv, fs->spirv_size, "fragment",
                              "--fs-epilog --no-promote",
                              &p->fs_agx3d, &p->fs_size) != 0) {
            free(p->vs_agx3d);
            free(p);
            return VK_ERROR_INITIALIZATION_FAILED;
         }
         fprintf(stderr, "dxd-vk: fragment shader compiled (epilog linked): %zu-byte SPIR-V -> %zu-byte AGX3d\n",
                 fs->spirv_size, p->fs_size);
      }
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
   dx_vk_pipeline *p = (dx_vk_pipeline *)pipeline;
   if (!p)
      return;
   if (p->kind == DX_PIPE_GRAPHICS) {
      dx_vk_graphics_pipeline *g = (dx_vk_graphics_pipeline *)p;
      free(g->vs_agx3d);
      free(g->fs_agx3d);
   }
   free(p);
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
/* Graphics objects + command recording (v0)                          */
/*                                                                     */
/* The object model is Vulkan-faithful; the shapes admitted are exactly */
/* the template engine's proven surface (NOTES 2026-12-30 carrier map): */
/* 2D single-sample 8-bit UNORM color attachments (BGRA8/RGBA8), one    */
/* render pass, one framebuffer, one triangle-list pipeline (VS        */
/* required, FS optional), one vertex buffer, clear-on-load. Anything   */
/* else fails closed. Submit-side replay wiring lands next increment;  */
/* recorded draws fail submit honestly until then.                     */
/* ------------------------------------------------------------------ */

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateImage(VkDevice device, const VkImageCreateInfo *pCreateInfo,
               const VkAllocationCallbacks *pAllocator, VkImage *pImage)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pImage)
      return VK_ERROR_INITIALIZATION_FAILED;
   int ok8 = (pCreateInfo->format == VK_FORMAT_B8G8R8A8_UNORM ||
              pCreateInfo->format == VK_FORMAT_R8G8B8A8_UNORM);
   if (!ok8 || pCreateInfo->imageType != VK_IMAGE_TYPE_2D ||
       pCreateInfo->tiling != VK_IMAGE_TILING_OPTIMAL ||
       pCreateInfo->samples != VK_SAMPLE_COUNT_1_BIT ||
       pCreateInfo->mipLevels != 1 || pCreateInfo->arrayLayers != 1 ||
       !(pCreateInfo->usage & VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT) ||
       pCreateInfo->extent.width == 0 || pCreateInfo->extent.width > 4096 ||
       pCreateInfo->extent.height == 0 || pCreateInfo->extent.height > 4096 ||
       pCreateInfo->extent.depth != 1)
      return VK_ERROR_FEATURE_NOT_PRESENT;

   dx_vk_image *img = calloc(1, sizeof(*img));
   if (!img)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   img->width = pCreateInfo->extent.width;
   img->height = pCreateInfo->extent.height;
   img->format = pCreateInfo->format;
   img->type = pCreateInfo->imageType;
   img->tiling = pCreateInfo->tiling;
   img->usage = pCreateInfo->usage;
   img->samples = pCreateInfo->samples;
   *pImage = (VkImage)img;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyImage(VkDevice device, VkImage image,
                const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(image);
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetImageMemoryRequirements(VkDevice device, VkImage image,
                              VkMemoryRequirements *pMemoryRequirements)
{
   (void)device;
   dx_vk_image *img = (dx_vk_image *)image;
   if (!pMemoryRequirements)
      return;
   memset(pMemoryRequirements, 0, sizeof(*pMemoryRequirements));
   uint64_t bytes = 0;
   if (img)
      bytes = (uint64_t)img->width * img->height * 4u; /* 8-bit UNORM */
   pMemoryRequirements->size = dx_round_up(bytes ? bytes : DX_MEM_ALIGN,
                                           DX_MEM_ALIGN);
   pMemoryRequirements->alignment = DX_MEM_ALIGN;
   pMemoryRequirements->memoryTypeBits = 1u;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_BindImageMemory(VkDevice device, VkImage image, VkDeviceMemory memory,
                   VkDeviceSize memoryOffset)
{
   (void)device;
   dx_vk_image *img = (dx_vk_image *)image;
   dx_vk_device_memory *mem = (dx_vk_device_memory *)memory;
   if (!img || !mem)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (img->bound)
      return VK_ERROR_MEMORY_MAP_FAILED;
   uint64_t need = dx_round_up((uint64_t)img->width * img->height * 4u,
                               DX_MEM_ALIGN);
   if (memoryOffset + need > mem->size)
      return VK_ERROR_OUT_OF_DEVICE_MEMORY;
   img->memory = mem;
   img->mem_offset = (uint64_t)memoryOffset;
   img->bound = 1;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetImageSubresourceLayout(VkDevice device, VkImage image,
                             const VkImageSubresource *pSubresource,
                             VkSubresourceLayout *pLayout)
{
   (void)device; (void)pSubresource;
   dx_vk_image *img = (dx_vk_image *)image;
   if (!pLayout)
      return;
   memset(pLayout, 0, sizeof(*pLayout));
   if (img) {
      pLayout->rowPitch = (VkDeviceSize)img->width * 4u;
      pLayout->size = (VkDeviceSize)img->width * img->height * 4u;
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateImageView(VkDevice device, const VkImageViewCreateInfo *pCreateInfo,
                   const VkAllocationCallbacks *pAllocator,
                   VkImageView *pView)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pView)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_image *img = (dx_vk_image *)pCreateInfo->image;
   if (!img || img->type != VK_IMAGE_TYPE_2D)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (pCreateInfo->format != img->format)
      return VK_ERROR_FEATURE_NOT_PRESENT; /* v0: view format == image format */
   if (pCreateInfo->subresourceRange.baseArrayLayer != 0 ||
       pCreateInfo->subresourceRange.layerCount != 1 ||
       pCreateInfo->subresourceRange.baseMipLevel != 0 ||
       pCreateInfo->subresourceRange.levelCount != 1)
      return VK_ERROR_FEATURE_NOT_PRESENT;
   dx_vk_image_view *view = calloc(1, sizeof(*view));
   if (!view)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   view->image = img;
   view->format = pCreateInfo->format;
   *pView = (VkImageView)view;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyImageView(VkDevice device, VkImageView view,
                    const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(view);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateRenderPass(VkDevice device, const VkRenderPassCreateInfo *pCreateInfo,
                    const VkAllocationCallbacks *pAllocator,
                    VkRenderPass *pRenderPass)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pRenderPass)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* v0: exactly one color attachment, single-sample, CLEAR/DONTCARE load,
    * STORE only. */
   if (pCreateInfo->attachmentCount != 1 || !pCreateInfo->pAttachments ||
       pCreateInfo->subpassCount != 1 || !pCreateInfo->pSubpasses)
      return VK_ERROR_FEATURE_NOT_PRESENT;
   const VkAttachmentDescription *att = &pCreateInfo->pAttachments[0];
   int ok8 = (att->format == VK_FORMAT_B8G8R8A8_UNORM ||
              att->format == VK_FORMAT_R8G8B8A8_UNORM);
   if (!ok8 || att->samples != VK_SAMPLE_COUNT_1_BIT ||
       (att->loadOp != VK_ATTACHMENT_LOAD_OP_CLEAR &&
        att->loadOp != VK_ATTACHMENT_LOAD_OP_DONT_CARE) ||
       att->storeOp != VK_ATTACHMENT_STORE_OP_STORE)
      return VK_ERROR_FEATURE_NOT_PRESENT;
   dx_vk_render_pass *rp = calloc(1, sizeof(*rp));
   if (!rp)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   rp->attachment_count = 1;
   rp->attachments[0].format = att->format;
   rp->attachments[0].load_op = att->loadOp;
   rp->attachments[0].store_op = att->storeOp;
   rp->attachments[0].samples = att->samples;
   *pRenderPass = (VkRenderPass)rp;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyRenderPass(VkDevice device, VkRenderPass renderPass,
                     const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(renderPass);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateFramebuffer(VkDevice device, const VkFramebufferCreateInfo *pCreateInfo,
                     const VkAllocationCallbacks *pAllocator,
                     VkFramebuffer *pFramebuffer)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pFramebuffer)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_render_pass *rp = (dx_vk_render_pass *)pCreateInfo->renderPass;
   if (!rp || pCreateInfo->attachmentCount != 1 || !pCreateInfo->pAttachments)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_image_view *view = (dx_vk_image_view *)pCreateInfo->pAttachments[0];
   if (!view || !view->image)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (view->format != rp->attachments[0].format)
      return VK_ERROR_FEATURE_NOT_PRESENT;
   if (pCreateInfo->width != view->image->width ||
       pCreateInfo->height != view->image->height ||
       pCreateInfo->width == 0 || pCreateInfo->height == 0 ||
       pCreateInfo->width > 4096 || pCreateInfo->height > 4096)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_framebuffer *fb = calloc(1, sizeof(*fb));
   if (!fb)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   fb->render_pass = rp;
   fb->width = pCreateInfo->width;
   fb->height = pCreateInfo->height;
   fb->attachment_count = 1;
   fb->views[0] = view;
   *pFramebuffer = (VkFramebuffer)fb;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyFramebuffer(VkDevice device, VkFramebuffer framebuffer,
                      const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(framebuffer);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreatePipelineLayout(VkDevice device,
                        const VkPipelineLayoutCreateInfo *pCreateInfo,
                        const VkAllocationCallbacks *pAllocator,
                        VkPipelineLayout *pLayout)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pLayout)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* v0: the template engine binds no descriptor sets; any layout handle
    * is accepted (set count recorded for honesty at draw time). */
   dx_vk_pipeline_layout *lay = calloc(1, sizeof(*lay));
   if (!lay)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   *pLayout = (VkPipelineLayout)lay;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyPipelineLayout(VkDevice device, VkPipelineLayout layout,
                         const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(layout);
}

/* The installed header (1.4.370) declares these void: match the
 * prototype exactly (the loader tail-calls with the caller's
 * expectations). Recording errors surface via draw_invalid at submit. */
static VKAPI_ATTR void VKAPI_CALL
dx_CmdBeginRenderPass(VkCommandBuffer commandBuffer,
                      const VkRenderPassBeginInfo *pBeginInfo,
                      VkSubpassContents contents)
{
   (void)contents;
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended || !pBeginInfo)
      return;
   dx_vk_render_pass *rp = (dx_vk_render_pass *)pBeginInfo->renderPass;
   dx_vk_framebuffer *fb = (dx_vk_framebuffer *)pBeginInfo->framebuffer;
   if (!rp || !fb || fb->render_pass != rp)
      return;
   cb->pass = rp;
   cb->framebuffer = fb;
   cb->pass_active = 1;
   cb->has_clear = 0;
   if (pBeginInfo->clearValueCount > 0 && pBeginInfo->pClearValues) {
      const float *c = pBeginInfo->pClearValues[0].color.float32;
      cb->clear_color[0] = c[0];
      cb->clear_color[1] = c[1];
      cb->clear_color[2] = c[2];
      cb->clear_color[3] = c[3];
      cb->has_clear = 1;
   }
   /* Default viewport/scissor = the render area. */
   cb->viewport.x = (float)pBeginInfo->renderArea.offset.x;
   cb->viewport.y = (float)pBeginInfo->renderArea.offset.y;
   cb->viewport.width = (float)pBeginInfo->renderArea.extent.width;
   cb->viewport.height = (float)pBeginInfo->renderArea.extent.height;
   cb->viewport.minDepth = 0.0f;
   cb->viewport.maxDepth = 1.0f;
   cb->scissor = pBeginInfo->renderArea;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdEndRenderPass(VkCommandBuffer commandBuffer)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended || !cb->pass)
      return;
   /* End of the RENDER PASS, not of the command buffer: deactivate the
    * pass (later draws fail closed) but keep the pass/framebuffer
    * records — submit reads the attachment format and extent from them. */
   cb->pass_active = 0;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindVertexBuffers(VkCommandBuffer commandBuffer, uint32_t firstBinding,
                        uint32_t bindingCount, const VkBuffer *pBuffers,
                        const VkDeviceSize *pOffsets)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended || !pBuffers)
      return;
   if (firstBinding != 0 || bindingCount != 1) {
      cb->draw_invalid = 1; /* v0: one vertex buffer at slot 0 */
      return;
   }
   cb->vertex_buffer = (uint64_t)(uintptr_t)pBuffers[0];
   cb->vertex_offset = pOffsets ? (uint64_t)pOffsets[0] : 0;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDraw(VkCommandBuffer commandBuffer, uint32_t vertexCount,
           uint32_t instanceCount, uint32_t firstVertex,
           uint32_t firstInstance)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended)
      return;
   if (!cb->pipeline || !cb->pass || !cb->framebuffer || !cb->pass_active) {
      cb->draw_invalid = 1;
      return;
   }
   /* v0 shape: exactly one 3-vertex triangle-list draw of the captured
    * fullscreen geometry slot; anything else is recorded as invalid and
    * submit fails closed. */
   if (vertexCount != 3 || instanceCount != 1 || firstVertex != 0 ||
       firstInstance != 0) {
      cb->draw_invalid = 1;
      return;
   }
   cb->vertex_count = vertexCount;
   cb->drawn = 1;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetViewport(VkCommandBuffer commandBuffer, uint32_t firstViewport,
                  uint32_t viewportCount, const VkViewport *pViewports)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended || firstViewport != 0 ||
       viewportCount != 1 || !pViewports)
      return;
   cb->viewport = pViewports[0];
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetScissor(VkCommandBuffer commandBuffer, uint32_t firstScissor,
                 uint32_t scissorCount, const VkRect2D *pScissors)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended || firstScissor != 0 ||
       scissorCount != 1 || !pScissors)
      return;
   cb->scissor = pScissors[0];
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
   {"vkCreateImage", (PFN_vkVoidFunction)dx_CreateImage},
   {"vkDestroyImage", (PFN_vkVoidFunction)dx_DestroyImage},
   {"vkGetImageMemoryRequirements",
    (PFN_vkVoidFunction)dx_GetImageMemoryRequirements},
   {"vkBindImageMemory", (PFN_vkVoidFunction)dx_BindImageMemory},
   {"vkGetImageSubresourceLayout",
    (PFN_vkVoidFunction)dx_GetImageSubresourceLayout},
   {"vkCreateImageView", (PFN_vkVoidFunction)dx_CreateImageView},
   {"vkDestroyImageView", (PFN_vkVoidFunction)dx_DestroyImageView},
   {"vkCreateRenderPass", (PFN_vkVoidFunction)dx_CreateRenderPass},
   {"vkDestroyRenderPass", (PFN_vkVoidFunction)dx_DestroyRenderPass},
   {"vkCreateFramebuffer", (PFN_vkVoidFunction)dx_CreateFramebuffer},
   {"vkDestroyFramebuffer", (PFN_vkVoidFunction)dx_DestroyFramebuffer},
   {"vkCreatePipelineLayout", (PFN_vkVoidFunction)dx_CreatePipelineLayout},
   {"vkDestroyPipelineLayout", (PFN_vkVoidFunction)dx_DestroyPipelineLayout},
   {"vkCreateGraphicsPipelines",
    (PFN_vkVoidFunction)dx_CreateGraphicsPipelines},
   {"vkCmdBeginRenderPass", (PFN_vkVoidFunction)dx_CmdBeginRenderPass},
   {"vkCmdEndRenderPass", (PFN_vkVoidFunction)dx_CmdEndRenderPass},
   {"vkCmdBindVertexBuffers", (PFN_vkVoidFunction)dx_CmdBindVertexBuffers},
   {"vkCmdDraw", (PFN_vkVoidFunction)dx_CmdDraw},
   {"vkCmdSetViewport", (PFN_vkVoidFunction)dx_CmdSetViewport},
   {"vkCmdSetScissor", (PFN_vkVoidFunction)dx_CmdSetScissor},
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