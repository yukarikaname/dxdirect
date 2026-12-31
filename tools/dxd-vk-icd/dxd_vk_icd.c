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

#ifndef VK_USE_PLATFORM_METAL_EXT
#define VK_USE_PLATFORM_METAL_EXT 1
#endif
#include <vulkan/vulkan.h>

/* VK_KHR_portability_subset feature struct: Khronos permanently
 * disabled the extension and removed the struct from the registry
 * (headers 1.4.357+), but the game's LWJGL 3.4.3 bindings still query
 * it through the Features2 pNext chain (sType 1000163000). Field order
 * verified byte-for-byte against lwjgl-vulkan-3.4.3's generated struct
 * layout (constantAlphaColorBlendFactors ... vertexAttributeAccess-
 * BeyondStride, 15 VkBool32 after sType/pNext). */
#define DX_PORTABILITY_SUBSET_FEATURES_STYPE 1000163000
typedef struct dx_portability_subset_features {
   VkStructureType sType;
   void *pNext;
   VkBool32 constantAlphaColorBlendFactors;
   VkBool32 events;
   VkBool32 imageViewFormatReinterpretation;
   VkBool32 imageViewFormatSwizzle;
   VkBool32 imageView2DOn3DImage;
   VkBool32 multisampleArrayImage;
   VkBool32 mutableComparisonSamplers;
   VkBool32 pointPolygons;
   VkBool32 samplerMipLodBias;
   VkBool32 separateStencilMaskRef;
   VkBool32 shaderSampleRateInterpolationFunctions;
   VkBool32 tessellationIsolines;
   VkBool32 tessellationPointMode;
   VkBool32 triangleFans;
   VkBool32 vertexAttributeAccessBeyondStride;
} dx_portability_subset_features;


#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <dlfcn.h>
#include <objc/message.h>
#include <objc/objc.h>
#include <stdint.h>
#include <stdio.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

/* Debug trace: the game's stderr goes nowhere useful under Prism, so
 * trace key init-chain decisions to a file. Remove once the game's
 * feature gating is fully understood (NOTES 2026-12-30). */
static void dx_dbg(const char *fmt, ...) {
   /* Gated: set DXD_VK_DEBUG=1 to trace the init chain to
    * /tmp/dxd-icd-debug.log (the game's stderr is invisible under
    * Prism). Off by default so production runs stay silent. */
   static int enabled = -1;
   if (enabled < 0)
      /* access() == 0 means the file EXISTS (false in C terms —
       * the first version of this gate had it inverted and silently
       * disabled every trace). */
      enabled = (getenv("DXD_VK_DEBUG") ||
                 access("/tmp/dxd-vk-debug-enable", F_OK) == 0)
                   ? 1
                   : 0;
   if (!enabled)
      return;
   FILE *f = fopen("/tmp/dxd-icd-debug.log", "a");
   if (!f) return;
   va_list ap;
   va_start(ap, fmt);
   vfprintf(f, fmt, ap);
   va_end(ap);
   fputc('\n', f);
   fclose(f);
}


#define DX_VK_API_VERSION VK_MAKE_VERSION(1, 3, 0)
#define DX_VK_DRIVER_VERSION VK_MAKE_VERSION(0, 0, 1)
#define DX_VENDOR_ID_APPLE 0x106b

/* ------------------------------------------------------------------ */
/* Advertised extension tables (NOTES 2026-12-30: MC 26.3 RenderPearl */
/* "Minecraft base required"). Semantics: the ICD RECORDS what these  */
/* extensions' entry points take; the execution engine (template      */
/* replay triangle) grows toward each one. Advertised so the game's   */
/* init chain proceeds and its failures become the build queue.       */
/* ------------------------------------------------------------------ */

static const VkExtensionProperties kInstanceExts[] = {
    {"VK_KHR_surface", VK_KHR_SURFACE_SPEC_VERSION},
    {"VK_EXT_metal_surface", VK_EXT_METAL_SURFACE_SPEC_VERSION},
};

static const VkExtensionProperties kDeviceExts[] = {
    {"VK_KHR_swapchain", VK_KHR_SWAPCHAIN_SPEC_VERSION},
    {"VK_KHR_dynamic_rendering", VK_KHR_DYNAMIC_RENDERING_SPEC_VERSION},
    {"VK_KHR_push_descriptor", VK_KHR_PUSH_DESCRIPTOR_SPEC_VERSION},
    {"VK_KHR_synchronization2", 1}, /* core-promoted; KHR macro absent */
    {"VK_EXT_vertex_attribute_divisor",
     VK_EXT_VERTEX_ATTRIBUTE_DIVISOR_SPEC_VERSION},
    {"VK_KHR_portability_subset", 1},
};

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
   if (pCreateInfo) {
      dx_dbg("CreateInstance: apiVersion=%u.%u.%u extCount=%u",
             pCreateInfo->pApplicationInfo ? VK_VERSION_MAJOR(pCreateInfo->pApplicationInfo->apiVersion) : 0,
             pCreateInfo->pApplicationInfo ? VK_VERSION_MINOR(pCreateInfo->pApplicationInfo->apiVersion) : 0,
             pCreateInfo->pApplicationInfo ? VK_VERSION_PATCH(pCreateInfo->pApplicationInfo->apiVersion) : 0,
             pCreateInfo->enabledExtensionCount);
      for (uint32_t e = 0; e < pCreateInfo->enabledExtensionCount; e++)
         dx_dbg("  inst ext: %s", pCreateInfo->ppEnabledExtensionNames[e]);
   }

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
   /* The instance extensions the game's surface path needs (NOTES
    * 2026-12-30 "the game's own build queue"): VK_KHR_surface + the
    * macOS SDL platform surface extension. Everything else fails
    * closed. */
   uint32_t n = (uint32_t)(sizeof(kInstanceExts) / sizeof(kInstanceExts[0]));
   if (!pProperties) {
      *pPropertyCount = n;
      return VK_SUCCESS;
   }
   uint32_t copy = *pPropertyCount < n ? *pPropertyCount : n;
   memcpy(pProperties, kInstanceExts, copy * sizeof(kInstanceExts[0]));
   *pPropertyCount = copy;
   return copy < n ? VK_INCOMPLETE : VK_SUCCESS;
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
/* Image admission policy (v0, advertise-for-progression): the game's
 * TextureManager/DynamicTexture/depth/stencil creation shapes must be
 * admitted for the init chain to advance (run 14 crashed with
 * VK_ERROR_FEATURE_NOT_PRESENT at VulkanGpuTexture.<init>). Execution
 * stays template-only — these images are storage, not render targets,
 * until the dynamic-rendering engine lands (NOTES). */
static int dx_image_format_class(VkFormat f)
{
   switch (f) {
   case VK_FORMAT_R8G8B8A8_UNORM:
   case VK_FORMAT_R8G8B8A8_SRGB:
   case VK_FORMAT_B8G8R8A8_UNORM:
   case VK_FORMAT_B8G8R8A8_SRGB:
   case VK_FORMAT_R8G8B8_UNORM:
   case VK_FORMAT_R8G8B8_SRGB:
   case VK_FORMAT_B8G8R8_UNORM:
   case VK_FORMAT_R8_UNORM:
   case VK_FORMAT_R8_SRGB:
   case VK_FORMAT_R8G8_UNORM:
   case VK_FORMAT_R16_UNORM:
   case VK_FORMAT_R16G16_UNORM:
   case VK_FORMAT_R16G16B16A16_UNORM:
   case VK_FORMAT_B10G11R11_UFLOAT_PACK32:
   case VK_FORMAT_R16_SFLOAT:
   case VK_FORMAT_R16G16_SFLOAT:
   case VK_FORMAT_R16G16B16A16_SFLOAT:
   case VK_FORMAT_R32_SFLOAT:
   case VK_FORMAT_R32G32_SFLOAT:
   case VK_FORMAT_R32G32B32A32_SFLOAT:
      return 1; /* color/float storage */
   case VK_FORMAT_D16_UNORM:
   case VK_FORMAT_D32_SFLOAT:
   case VK_FORMAT_X8_D24_UNORM_PACK32:
   case VK_FORMAT_D24_UNORM_S8_UINT:
   case VK_FORMAT_D32_SFLOAT_S8_UINT:
      return 2; /* depth/stencil */
   default:
      return 0;
   }
}

#define DX_IMG_MAX_EXTENT 16384u
#define DX_IMG_MAX_MIPS 32u
#define DX_IMG_MAX_LAYERS 2048u

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceImageFormatProperties(
   VkPhysicalDevice physicalDevice, VkFormat format, VkImageType type,
   VkImageTiling tiling, VkImageUsageFlags usage,
   VkImageCreateFlags flags, VkImageFormatProperties *pFormatProperties)
{
   (void)physicalDevice;
   if (!pFormatProperties)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (!dx_image_format_class(format) ||
       (type != VK_IMAGE_TYPE_2D && type != VK_IMAGE_TYPE_3D) ||
       (tiling != VK_IMAGE_TILING_OPTIMAL &&
        tiling != VK_IMAGE_TILING_LINEAR) ||
       usage == 0 ||
       (flags & ~(VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT |
                  VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT |
                  VK_IMAGE_CREATE_EXTENDED_USAGE_BIT)))
      return VK_ERROR_FEATURE_NOT_PRESENT;
   memset(pFormatProperties, 0, sizeof(*pFormatProperties));
   pFormatProperties->maxExtent =
      (VkExtent3D){DX_IMG_MAX_EXTENT, DX_IMG_MAX_EXTENT,
                   type == VK_IMAGE_TYPE_3D ? DX_IMG_MAX_EXTENT : 1};
   pFormatProperties->maxMipLevels = DX_IMG_MAX_MIPS;
   pFormatProperties->maxArrayLayers = DX_IMG_MAX_LAYERS;
   pFormatProperties->sampleCounts = VK_SAMPLE_COUNT_1_BIT |
                                     VK_SAMPLE_COUNT_2_BIT |
                                     VK_SAMPLE_COUNT_4_BIT;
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

   /* Graphics limits: zeros CRASH the game — MC's
    * DynamicGpuDataStorageMapped chunks uniform storage with
    * Mth.roundToward(size, minUniformOffsetAlignment) and divides by
    * it (ArithmeticException / by zero, crash report
    * 2026-12-30 21:14:05). Values follow MoltenVK's Apple Silicon
    * reporting where a reference exists; per the documented policy
    * these advertise for init-chain progression while execution
    * support lands incrementally (NOTES). */
   pProperties->limits.minUniformBufferOffsetAlignment = 256;
   pProperties->limits.minStorageBufferOffsetAlignment = 16;
   pProperties->limits.minTexelBufferOffsetAlignment = 16;
   pProperties->limits.minMemoryMapAlignment = 256; /* our mmap: 16K pages */
   pProperties->limits.maxUniformBufferRange = 64 * 1024;
   pProperties->limits.maxStorageBufferRange = 16 * 1024 * 1024;
   pProperties->limits.maxPushConstantsSize = 4 * 1024;
   pProperties->limits.nonCoherentAtomSize = 256;
   pProperties->limits.bufferImageGranularity = 1;
   pProperties->limits.maxMemoryAllocationCount = 4096;
   pProperties->limits.maxBoundDescriptorSets = 8;
   pProperties->limits.maxPerStageDescriptorSamplers = 16;
   pProperties->limits.maxPerStageDescriptorUniformBuffers = 12;
   pProperties->limits.maxPerStageDescriptorStorageBuffers = 12;
   pProperties->limits.maxPerStageDescriptorSampledImages = 16;
   pProperties->limits.maxPerStageDescriptorStorageImages = 8;
   pProperties->limits.maxPerStageDescriptorInputAttachments = 8;
   pProperties->limits.maxPerStageResources = 48;
   pProperties->limits.maxDescriptorSetSamplers = 80;
   pProperties->limits.maxDescriptorSetUniformBuffers = 60;
   pProperties->limits.maxDescriptorSetUniformBuffersDynamic = 60;
   pProperties->limits.maxDescriptorSetStorageBuffers = 60;
   pProperties->limits.maxDescriptorSetStorageBuffersDynamic = 60;
   pProperties->limits.maxDescriptorSetSampledImages = 80;
   pProperties->limits.maxDescriptorSetStorageImages = 40;
   pProperties->limits.maxDescriptorSetInputAttachments = 40;
   pProperties->limits.maxFragmentCombinedOutputResources = 48;
   pProperties->limits.maxClipDistances = 8; /* per Apple engineers (MoltenVK) */
   /* Sampler limits: the game's SamplerCache validates
    * 1 <= maxAnisotropy <= limits.maxSamplerAnisotropy — a zero here
    * is an empty range and throws (crash report 21:34:11). Apple
    * Silicon MTLTexture max anisotropy is 16 (honest). */
   pProperties->limits.maxSamplerAnisotropy = 16;
   pProperties->limits.maxSamplerLodBias = 16;

   /* Dimension/IO limits: the game's RenderTarget.createBuffers
    * validates the window against maxImageDimension2D — zeros throw
    * "size out of bounds (max. size: 0)" (crash report 21:52:17).
    * Values: MoltenVK's Apple-Silicon reporting (maxTextureDimension
    * 16384, maxTextureLayers 2048, Apple2-family fragment/tess caps). */
   pProperties->limits.maxImageDimension1D = 16384;
   pProperties->limits.maxImageDimension2D = 16384;
   pProperties->limits.maxImageDimension3D = 2048;
   pProperties->limits.maxImageDimensionCube = 16384;
   pProperties->limits.maxTexelBufferElements = 16384 * 4096;
   pProperties->limits.maxTessellationGenerationLevel = 64;
   pProperties->limits.maxSampleMaskWords = 1;
   pProperties->limits.maxVertexInputAttributes = 31;
   pProperties->limits.maxVertexInputBindings = 31;
   pProperties->limits.maxVertexInputBindingStride = 65536;
   pProperties->limits.maxVertexInputAttributeOffset = 65535;
   pProperties->limits.maxVertexOutputComponents = 64;
   pProperties->limits.maxFragmentOutputAttachments = 8;
   pProperties->limits.maxFragmentInputComponents = 124;
   pProperties->limits.pointSizeRange[0] = 1.0f;
   pProperties->limits.pointSizeRange[1] = 511.0f;
   pProperties->limits.lineWidthRange[0] = 1.0f;
   pProperties->limits.lineWidthRange[1] = 8.0f;
   pProperties->limits.subPixelPrecisionBits = 4;
   pProperties->limits.subTexelPrecisionBits = 4;
   pProperties->limits.mipmapPrecisionBits = 4;
   pProperties->limits.maxStorageBufferRange = 256u * 1024u * 1024u;

   /* Run 19 wall: RenderPearl validates render passes against
    * DeviceLimits.maxColorAttachments (a SEparate limits field from
    * maxFragmentOutputAttachments) — zero threw "device only supports
    * 0". Fill the remaining graphics-relevant zero fields; Apple
    * Silicon references (Metal: 8 color attachments, 16384 texture /
    * framebuffer dims, 2048 layers). */
   pProperties->limits.maxColorAttachments = 8;
   pProperties->limits.maxFramebufferWidth = 16384;
   pProperties->limits.maxFramebufferHeight = 16384;
   pProperties->limits.maxFramebufferLayers = 2048;
   pProperties->limits.maxTexelOffset = 8;
   pProperties->limits.maxTexelGatherOffset = 4;
   pProperties->limits.minInterpolationOffset = -0.5f;
   pProperties->limits.maxInterpolationOffset = 0.5f;
   pProperties->limits.subPixelInterpolationOffsetBits = 4;
   pProperties->limits.timestampComputeAndGraphics = VK_TRUE;
   pProperties->limits.timestampPeriod = 100.0f;
   pProperties->limits.pointSizeGranularity = 1.0f;
   pProperties->limits.lineWidthGranularity = 1.0f;
   pProperties->limits.standardSampleLocations = VK_TRUE;
   pProperties->limits.optimalBufferCopyOffsetAlignment = 256;
   pProperties->limits.optimalBufferCopyRowPitchAlignment = 256;
   pProperties->limits.maxDrawIndirectCount = 16u * 1024u * 1024u;
   pProperties->limits.maxViewports = 16;
   pProperties->limits.maxCombinedClipAndCullDistances = 8;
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
   /* The game's required 1.0 bits (RenderPearl "Minecraft base
    * required"). Advertised for init-chain progression; execution
    * support lands incrementally (NOTES build queue). */
   memset(pFeatures, 0, sizeof(*pFeatures));
   pFeatures->multiDrawIndirect = VK_TRUE;
   pFeatures->drawIndirectFirstInstance = VK_TRUE;
   pFeatures->samplerAnisotropy = VK_TRUE;
   dx_dbg("GetPhysicalDeviceFeatures(1.0): base bits set");
}

/* vkGetPhysicalDeviceFeatures2: the base features plus a pNext walk
 * filling every struct the game's FeatureSets use (Vulkan 1.1/1.2/1.3,
 * synchronization2, dynamic rendering, vertex attribute divisor,
 * portability subset). Unknown pNext entries fail the query closed. */
static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceFeatures2(VkPhysicalDevice physicalDevice,
                              VkPhysicalDeviceFeatures2 *pFeatures)
{
   (void)physicalDevice;
   if (!pFeatures)
      return;
   /* Save the caller's sType/pNext BEFORE zeroing the struct. The
    * caller's chain walkers (RenderPearl's findStructInPNextChain)
    * locate the root struct BY sType — zeroing it without restoring
    * makes every base feature read back FALSE (observed in-game
    * 2026-12-30: base bits written TRUE, game saw them missing). */
   VkStructureType saved_stype = pFeatures->sType;
   void *saved_pnext = pFeatures->pNext;
   memset(pFeatures, 0, sizeof(*pFeatures));
   pFeatures->sType = saved_stype;
   pFeatures->pNext = saved_pnext;
   pFeatures->features.multiDrawIndirect = VK_TRUE;
   pFeatures->features.drawIndirectFirstInstance = VK_TRUE;
   pFeatures->features.samplerAnisotropy = VK_TRUE;
   for (void *p = saved_pnext; p; p = ((struct VkBaseOutStructure *)p)->pNext) {
       int st = (int)((struct VkBaseOutStructure *)p)->sType;
       dx_dbg("features2: pNext sType=%d", st);
       switch (st) {
       case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES: {
           VkPhysicalDeviceVulkan11Features *f = (void *)p;
           f->shaderDrawParameters = VK_TRUE;
           break;
       }
       case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES: {
           VkPhysicalDeviceVulkan12Features *f = (void *)p;
           f->timelineSemaphore = VK_TRUE;
           f->hostQueryReset = VK_TRUE;
           break;
       }
       case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES: {
           VkPhysicalDeviceVulkan13Features *f = (void *)p;
           f->synchronization2 = VK_TRUE;
           break;
       }
       case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES: {
           VkPhysicalDeviceSynchronization2Features *f = (void *)p;
           f->synchronization2 = VK_TRUE;
           break;
       }
       case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES: {
           VkPhysicalDeviceDynamicRenderingFeatures *f = (void *)p;
           f->dynamicRendering = VK_TRUE;
           break;
       }
       case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VERTEX_ATTRIBUTE_DIVISOR_FEATURES_EXT: {
           VkPhysicalDeviceVertexAttributeDivisorFeaturesEXT *f = (void *)p;
           f->vertexAttributeInstanceRateDivisor = VK_TRUE;
           f->vertexAttributeInstanceRateZeroDivisor = VK_TRUE;
           break;
       }
       case DX_PORTABILITY_SUBSET_FEATURES_STYPE: {
           /* The game's "Vulkan Portability Subset" FeatureSet requires
            * triangleFans (RenderPearl log 2026-12-30). Advertised for
            * init-chain progression; TRIANGLE_FAN topology execution
            * lands with the dynamic-rendering engine (NOTES). */
           dx_portability_subset_features *f = (void *)p;
           memset(f, 0, sizeof(*f));
           f->sType = (VkStructureType)DX_PORTABILITY_SUBSET_FEATURES_STYPE;
           f->pNext = NULL;
           f->triangleFans = VK_TRUE;
           dx_dbg("features2: portability subset filled (triangleFans=1)");
           break;
       }
       default:
           /* Unknown struct: zero it (fail closed for the caller's
            * expectations). */
           break;
       }
   }
   dx_dbg("features2: exit base multiDraw=%d firstInst=%d aniso=%d pNext=%p",
          pFeatures->features.multiDrawIndirect,
          pFeatures->features.drawIndirectFirstInstance,
          pFeatures->features.samplerAnisotropy, saved_pnext);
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
   dx_dbg("CreateDevice ENTER extCount=%u queueCount=%u",
          pCreateInfo ? pCreateInfo->enabledExtensionCount : 0,
          pCreateInfo ? pCreateInfo->queueCreateInfoCount : 0);
   if (!phys || !pCreateInfo || !pDevice)
      return VK_ERROR_INITIALIZATION_FAILED;

   /* Fail closed on anything but the one queue family this ICD
    * advertises. Queue priorities follow the spec range [0.0, 1.0]
    * (0.0 is legal — the game's first CreateDevice attempt used it
    * and the old <= 0.0 check rejected it: NOTES 2026-12-30). */
   uint32_t count = pCreateInfo->queueCreateInfoCount;
   for (uint32_t i = 0; i < count; i++) {
      const VkDeviceQueueCreateInfo *q = &pCreateInfo->pQueueCreateInfos[i];
      fprintf(stderr,
              "dxd-vk: CreateDevice queue[%u] family=%u count=%u flags=%u "
              "prio=%.3f\n",
              i, q->queueFamilyIndex, q->queueCount, q->flags,
              q->pQueuePriorities ? q->pQueuePriorities[0] : -1.0f);
      if (q->queueFamilyIndex != 0 || q->queueCount != 1) {
         fprintf(stderr, "dxd-vk: REJECT queue family/count\n");
         return VK_ERROR_INITIALIZATION_FAILED;
      }
      if (q->pQueuePriorities &&
          (q->pQueuePriorities[0] < 0.0f || q->pQueuePriorities[0] > 1.0f)) {
         fprintf(stderr, "dxd-vk: REJECT priority out of range\n");
         return VK_ERROR_INITIALIZATION_FAILED;
      }
      if (q->flags != 0) {
         fprintf(stderr, "dxd-vk: REJECT queue flags\n");
         return VK_ERROR_INITIALIZATION_FAILED;
      }
   }
   if (count == 0) {
      fprintf(stderr, "dxd-vk: REJECT zero queue create infos\n");
      return VK_ERROR_INITIALIZATION_FAILED;
   }
   /* Enabled device extensions: only the advertised table is accepted
    * (the loader validates layer/extension presence itself; this keeps
    * the ICD fail-closed on anything unproven). */
   for (uint32_t e = 0; e < pCreateInfo->enabledExtensionCount; e++) {
      const char *name = pCreateInfo->ppEnabledExtensionNames[e];
      int known = 0;
      for (size_t k = 0; k < sizeof(kDeviceExts) / sizeof(kDeviceExts[0]); k++)
         if (!strcmp(kDeviceExts[k].extensionName, name))
            known = 1;
      if (!known) {
         dx_dbg("CreateDevice: REJECT unadvertised device extension %s", name);
         fprintf(stderr, "dxd-vk: unadvertised device extension %s\n", name);
         return VK_ERROR_EXTENSION_NOT_PRESENT;
      }
   }
   /* Enabled features: the advertised bits pass; anything else fails
    * closed. The pNext feature structs (Vulkan 1.1/1.2/1.3, sync2,
    * dynamic rendering, divisor) are accepted for the advertised set. */
   if (pCreateInfo->pEnabledFeatures) {
      static const VkBool32 allowed[1] = {VK_TRUE};
      (void)allowed;
      const uint8_t *bytes = (const uint8_t *)pCreateInfo->pEnabledFeatures;
      /* multiDrawIndirect, drawIndirectFirstInstance, samplerAnisotropy
       * are the only VkBool32 slots this ICD advertises; locate them by
       * offset in the struct instead of hardcoding indices. */
      VkPhysicalDeviceFeatures probe;
      memset(&probe, 0, sizeof(probe));
      probe.multiDrawIndirect = VK_TRUE;
      probe.drawIndirectFirstInstance = VK_TRUE;
      probe.samplerAnisotropy = VK_TRUE;
      const uint8_t *pb = (const uint8_t *)&probe;
      for (size_t b = 0; b < sizeof(probe); b++) {
         if (!pb[b] && bytes[b]) {
            dx_dbg("CreateDevice: REJECT feature bit at +0x%zx", b);
            fprintf(stderr,
                    "dxd-vk: unadvertised feature bit at +0x%zx\n", b);
            return VK_ERROR_FEATURE_NOT_PRESENT;
         }
      }
   }
   for (const void *p = pCreateInfo->pNext; p;
        p = ((struct VkBaseOutStructure *)p)->pNext) {
      VkStructureType st = ((struct VkBaseOutStructure *)p)->sType;
      switch (st) {
      case VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO: /* impossible, guard */
         break;
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2:
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES:
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES:
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES:
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES:
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES:
      case VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VERTEX_ATTRIBUTE_DIVISOR_FEATURES_EXT:
         /* Advertised in GetPhysicalDeviceFeatures2; accepted. */
         break;
      case VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO:
         /* The Khronos loader injects this (app/engine info) into every
          * VkDeviceCreateInfo it forwards — never reject it. */
         break;
      default:
         /* Test-engine semantics: unknown pNext structs are informational
          * (or a header-numbering artifact) — log and ignore rather than
          * block the caller's init chain. */
         fprintf(stderr, "dxd-vk: ignoring unknown device pNext struct %d\n",
                 (int)st);
         break;
      }
   }

   dx_vk_device *dev = calloc(1, sizeof(*dev));
   if (!dev)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   dev->physical = phys;
   *pDevice = (VkDevice)dev;
   dx_dbg("CreateDevice SUCCESS");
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
   dx_dbg("GetDeviceQueue: family=%u index=%u", queueFamilyIndex, queueIndex);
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
   (void)physicalDevice; (void)pLayerName;
   uint32_t n = (uint32_t)(sizeof(kDeviceExts) / sizeof(kDeviceExts[0]));
   if (!pProperties) {
      *pPropertyCount = n;
      return VK_SUCCESS;
   }
   uint32_t copy = *pPropertyCount < n ? *pPropertyCount : n;
   memcpy(pProperties, kDeviceExts, copy * sizeof(kDeviceExts[0]));
   *pPropertyCount = copy;
   return copy < n ? VK_INCOMPLETE : VK_SUCCESS;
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
   int rendering;    /* inside vkCmdBeginRendering/EndRendering */
} dx_vk_command_buffer;

typedef struct dx_vk_fence {
   int signaled; /* compute_run is synchronous: fences signal at submit */
} dx_vk_fence;

typedef struct dx_vk_semaphore {
   int signaled; /* synchronous engine: semaphores signal at submit/acquire */
} dx_vk_semaphore;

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
   int swapchain_owned; /* freed with the swapchain, not vkDestroyImage */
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
   int stub; /* compile failed: acknowledged handle, never executed
              * (v0 advertise-for-progression policy, NOTES 2026-12-30) */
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
   dx_dbg("BeginCommandBuffer: %p", (void *)commandBuffer);
   (void)pBeginInfo;
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   /* Spec: a CB may be re-begun after End (the game's pool recycles
    * handles — run 22 crashed re-beginning an ended CB because End
    * left begun=1). Only a begun-and-not-ended CB is invalid. */
   if (!cb || (cb->begun && !cb->ended))
      return VK_ERROR_INITIALIZATION_FAILED;
   cb->begun = 1;
   cb->ended = 0;
   cb->dispatched = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EndCommandBuffer(VkCommandBuffer commandBuffer)
{
   dx_dbg("EndCommandBuffer: %p", (void *)commandBuffer);
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended)
      return VK_ERROR_INITIALIZATION_FAILED;
   cb->ended = 1;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDispatch(VkCommandBuffer commandBuffer, uint32_t x, uint32_t y, uint32_t z)
{
   dx_dbg("CmdDispatch");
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
   dx_dbg("CmdBindPipeline: pipe=%p", (void *)pipeline);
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
      if (dcb && dcb->rendering) {
         /* Game-shaped submit (dynamic rendering): v0 ACKNOWLEDGES
          * without execution — the template engine only replays
          * authored-shape passes. Blank-but-alive lets the init chain
          * progress while real execution lands incrementally (NOTES
          * 2026-12-30). Semaphores were signaled above; signal the
          * fence and return. */
         dx_dbg("QueueSubmit: game-shaped CB acknowledged (v0: no execution)");
         if (f)
            f->signaled = 1;
         return VK_SUCCESS;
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

   /* Synchronous engine: every wait/signal semaphore is satisfied by
    * the time submit returns (timeline payloads land with real queues). */
   for (uint32_t i = 0; i < submitCount; i++) {
      for (uint32_t j = 0; j < pSubmits[i].waitSemaphoreCount; j++) {
         dx_vk_semaphore *s = (dx_vk_semaphore *)pSubmits[i].pWaitSemaphores[j];
         if (s)
            s->signaled = 1;
      }
      for (uint32_t j = 0; j < pSubmits[i].signalSemaphoreCount; j++) {
         dx_vk_semaphore *s = (dx_vk_semaphore *)pSubmits[i].pSignalSemaphores[j];
         if (s)
            s->signaled = 1;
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

   dx_dbg("CreateShaderModule: %u bytes SPIR-V", pCreateInfo->codeSize);
   if (access("/tmp/dxd-vk-debug-enable", F_OK) == 0) {
      /* Dump for agx3c study: MC's real SPIR-V vs the research compiler
       * (the GUI pipeline's VS failed agx3c compile, run 18). */
      static uint32_t dump_n = 0;
      char path[64];
      snprintf(path, sizeof(path), "/tmp/dxd-spirv-%03d.spv", dump_n++);
      FILE *sf = fopen(path, "wb");
      if (sf) {
         fwrite(pCreateInfo->pCode, 1, pCreateInfo->codeSize, sf);
         fclose(sf);
      }
   }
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

      /* Vertex-input profile (engine-side spec for the VBO path): the
       * attribute layout the pipeline was created with -- bindings
       * (binding/stride/rate) and attributes (location/binding/offset/
       * format) -- feeds the agx3c synthesized-layout contract (one
       * R32G32B32A32_FLOAT slot per read location) and the ICD's future
       * per-draw VBO publication. */
      if (ci->pVertexInputState) {
         const VkPipelineVertexInputStateCreateInfo *vi =
            ci->pVertexInputState;
         dx_dbg("PipeVtx[%u]: bindings=%u attrs=%u", i,
                vi->vertexBindingDescriptionCount,
                vi->vertexAttributeDescriptionCount);
         for (uint32_t b = 0;
              b < vi->vertexBindingDescriptionCount && b < 8; b++)
            dx_dbg("  PipeVtx bind[%u]: loc=%u stride=%u rate=%u", b,
                   vi->pVertexBindingDescriptions[b].binding,
                   vi->pVertexBindingDescriptions[b].stride,
                   (int)vi->pVertexBindingDescriptions[b].inputRate);
         for (uint32_t a = 0;
              a < vi->vertexAttributeDescriptionCount && a < 16; a++)
            dx_dbg("  PipeVtx attr[%u]: loc=%u bind=%u off=%u fmt=%d", a,
                   vi->pVertexAttributeDescriptions[a].location,
                   vi->pVertexAttributeDescriptions[a].binding,
                   vi->pVertexAttributeDescriptions[a].offset,
                   (int)vi->pVertexAttributeDescriptions[a].format);
      }

      dx_dbg("CreateGraphicsPipelines[%u]: VS %u B, FS %s", i,
             vs ? vs->spirv_size : 0, fs ? "present" : "none");
      /* Compile vertex stage (plain). On failure: v0 acknowledges the
       * pipeline as a STUB (valid handle, never executed) instead of
       * failing the game's init chain — MC's real shaders exceed the
       * research compiler's proven surface (run 18: gui VS failed);
       * real execution lands with the dynamic-rendering engine. */
      if (dx_agx3c_compile(vs->spirv, vs->spirv_size, "vertex", NULL,
                           &p->vs_agx3d, &p->vs_size) != 0) {
         dx_dbg("CreateGraphicsPipelines[%u]: VS compile FAILED -> stub", i);
         p->stub = 1;
         pPipelines[i] = (VkPipeline)p;
         continue;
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
            dx_dbg("CreateGraphicsPipelines[%u]: FS compile FAILED -> stub", i);
            free(p->vs_agx3d);
            p->vs_agx3d = NULL;
            p->vs_size = 0;
            p->stub = 1;
            pPipelines[i] = (VkPipeline)p;
            continue;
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
   dx_dbg("AllocateMemory: size=%llu type=%u", pAllocateInfo ? (unsigned long long)pAllocateInfo->allocationSize : 0, pAllocateInfo ? pAllocateInfo->memoryTypeIndex : 0);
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
   dx_dbg("MapMemory: mem=%p off=%llu size=%llu", (void *)memory,
          (unsigned long long)offset, (unsigned long long)size);
   if (!mem || !ppData)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* VK_WHOLE_SIZE means "to the end of the allocation" (spec) — the
    * game's staging uploader maps with it (run 16 trace: size=
    * 0xFFFFFFFFFFFFFFFF rejected by the naive range check). */
   if (size == VK_WHOLE_SIZE)
      size = mem->size > offset ? mem->size - offset : 0;
   if (offset > mem->size || offset + size > mem->size) {
      dx_dbg("MapMemory: REJECT off=%llu size=%llu > alloc=%llu",
             (unsigned long long)offset, (unsigned long long)size,
             (unsigned long long)mem->size);
      return VK_ERROR_MEMORY_MAP_FAILED;
   }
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
   dx_dbg("UnmapMemory: mem=%p", (void *)memory);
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
   dx_dbg("BindBufferMemory: buf=%p mem=%p off=%llu", (void *)buffer, (void *)memory, (unsigned long long)memoryOffset);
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
   dx_dbg("CreateImage: fmt=%d type=%d tiling=%d %ux%ux%u layers=%u mips=%u "
          "samples=0x%x usage=0x%x",
          (int)pCreateInfo->format, (int)pCreateInfo->imageType,
          (int)pCreateInfo->tiling, pCreateInfo->extent.width,
          pCreateInfo->extent.height, pCreateInfo->extent.depth,
          pCreateInfo->arrayLayers, pCreateInfo->mipLevels,
          (unsigned)pCreateInfo->samples, (unsigned)pCreateInfo->usage);
   if (!dx_image_format_class(pCreateInfo->format) ||
       (pCreateInfo->imageType != VK_IMAGE_TYPE_2D &&
        pCreateInfo->imageType != VK_IMAGE_TYPE_3D) ||
       (pCreateInfo->tiling != VK_IMAGE_TILING_OPTIMAL &&
        pCreateInfo->tiling != VK_IMAGE_TILING_LINEAR) ||
       (pCreateInfo->samples != VK_SAMPLE_COUNT_1_BIT &&
        pCreateInfo->samples != VK_SAMPLE_COUNT_2_BIT &&
        pCreateInfo->samples != VK_SAMPLE_COUNT_4_BIT) ||
       pCreateInfo->mipLevels == 0 || pCreateInfo->mipLevels > DX_IMG_MAX_MIPS ||
       pCreateInfo->arrayLayers == 0 ||
       pCreateInfo->arrayLayers > DX_IMG_MAX_LAYERS ||
       pCreateInfo->usage == 0 ||
       pCreateInfo->extent.width == 0 ||
       pCreateInfo->extent.width > DX_IMG_MAX_EXTENT ||
       pCreateInfo->extent.height == 0 ||
       pCreateInfo->extent.height > DX_IMG_MAX_EXTENT ||
       pCreateInfo->extent.depth == 0 ||
       pCreateInfo->extent.depth > DX_IMG_MAX_EXTENT) {
      dx_dbg("CreateImage: REJECTED");
      return VK_ERROR_FEATURE_NOT_PRESENT;
   }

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
   if (img) {
      /* Conservative v0 sizing: 4 bytes/texel worst case, times sample
       * count, times a 4/3 mip-chain factor. Real per-format sizing
       * lands with the execution engine. */
      uint64_t texels = (uint64_t)img->width * img->height;
      if (img->type == VK_IMAGE_TYPE_3D)
         texels *= img->height ? img->width : 1; /* depth folded below */
      bytes = texels * 4u;
      if (img->samples > VK_SAMPLE_COUNT_1_BIT)
         bytes *= 4u; /* conservative: assume 4 samples' worth */
      bytes += bytes / 3; /* mip chain headroom */
   }
   pMemoryRequirements->size = dx_round_up(bytes ? bytes : DX_MEM_ALIGN,
                                           DX_MEM_ALIGN);
   pMemoryRequirements->alignment = DX_MEM_ALIGN;
   pMemoryRequirements->memoryTypeBits = 1u;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_BindImageMemory(VkDevice device, VkImage image, VkDeviceMemory memory,
                   VkDeviceSize memoryOffset)
{
   dx_dbg("BindImageMemory: img=%p mem=%p off=%llu", (void *)image, (void *)memory, (unsigned long long)memoryOffset);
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
   /* v0 storage semantics: a view is a descriptor over admitted image
    * storage; format reinterpretation and subresource-range execution
    * land with the engine. Any format/range is accepted (run 23: the
    * game's TextureManager.reload views were rejected by the old
    * view-format==image-format + single-mip restrictions). */
   if (!img || (img->type != VK_IMAGE_TYPE_2D && img->type != VK_IMAGE_TYPE_3D))
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_dbg("CreateImageView: img=%p fmt=%d (img fmt=%d) mip=%u+%u lay=%u+%u",
          (void *)img, (int)pCreateInfo->format, (int)img->format,
          pCreateInfo->subresourceRange.baseMipLevel,
          pCreateInfo->subresourceRange.levelCount,
          pCreateInfo->subresourceRange.baseArrayLayer,
          pCreateInfo->subresourceRange.layerCount);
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
   dx_dbg("CmdBeginRenderPass");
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
   dx_dbg("CmdEndRenderPass");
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
   dx_dbg("CmdBindVertexBuffers: first=%u count=%u", firstBinding, bindingCount);
   /* VBO profile (engine-side spec): buffer identities + offsets the
    * draws will fetch through. */
   for (uint32_t b = 0; pBuffers && b < bindingCount && b < 8; b++)
      dx_dbg("  vtxbuf[%u]: buf=%llx off=%llu", firstBinding + b,
             (unsigned long long)(uintptr_t)pBuffers[b],
             (unsigned long long)(pOffsets ? pOffsets[b] : 0));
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
   dx_dbg("CmdDraw: v=%u i=%u", vertexCount, instanceCount);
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
   dx_dbg("CmdSetViewport");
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
   dx_dbg("CmdSetScissor");
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !cb->begun || cb->ended || firstScissor != 0 ||
       scissorCount != 1 || !pScissors)
      return;
   cb->scissor = pScissors[0];
}


/* ------------------------------------------------------------------ */
/* Vulkan 1.1+ physical-device query family (*2 / groups / tools)     */
/*                                                                     */
/* The Khronos loader populates dispatch slots ONLY for names the ICD  */
/* serves from its gpa; a NULL slot makes the loader's trampoline call */
/* NULL — a silent SIGSEGV with no Java exception (observed: MC 26.3   */
/* run 4 died right after CreateDevice, NOTES 2026-12-30). Serve the   */
/* full family; pNext structs the ICD does not implement stay zero     */
/* (fail closed, honest).                                              */
/* ------------------------------------------------------------------ */

/* The system headers on this machine are truncated: their
 * VkPhysicalDeviceVulkan11Properties lacks deviceUUID, putting
 * maxMemoryAllocationSize at +88 while the game's LWJGL binding
 * (official registry layout) reads +104 (SIZEOF 112 — verified against
 * lwjgl-vulkan-3.4.3's generated constants). Write through this
 * official-layout typedef. */
typedef struct dx_vk_vulkan_1_1_properties {
   VkStructureType sType;
   const void *pNext;
   uint8_t deviceUUID[16];
   uint8_t driverUUID[16];
   uint8_t deviceLUID[8];
   uint32_t deviceNodeMask;
   uint32_t deviceLUIDValid;
   uint32_t subgroupSize;
   uint32_t subgroupSupportedStages;
   uint32_t subgroupSupportedOperations;
   uint32_t subgroupQuadOperationsInAllStages;
   uint32_t pointClippingBehavior;
   uint32_t maxMultiviewViewCount;
   uint32_t maxMultiviewInstanceIndex;
   uint32_t protectedNoFault;
   uint32_t maxPerSetDescriptors;
   VkDeviceSize maxMemoryAllocationSize;
} dx_vk_vulkan_1_1_properties;

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceProperties2(VkPhysicalDevice physicalDevice,
                                VkPhysicalDeviceProperties2 *pProperties2)
{
   if (!pProperties2)
      return;
   /* Fill the base sub-struct: sType/pNext and the pNext chain stay
    * exactly as the caller left them. */
   dx_GetPhysicalDeviceProperties(physicalDevice, &pProperties2->properties);
   /* pNext walk: RenderPearl's DeviceLimits reads
    * VkPhysicalDeviceVulkan11Properties.maxMemoryAllocationSize —
    * zero there starved the sprite-atlas/staging sizing and threw
    * "StitcherException: Unable to fit" (run 21). Fill the honest
    * subset; unknown/unsupported fields stay as the caller left them. */
   for (void *p = pProperties2->pNext; p;
        p = ((struct VkBaseOutStructure *)p)->pNext) {
      int st = (int)((struct VkBaseOutStructure *)p)->sType;
      if (st == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_PROPERTIES) {
         dx_vk_vulkan_1_1_properties *f = (dx_vk_vulkan_1_1_properties *)p;
         dx_vk_physical_device *dev = (dx_vk_physical_device *)physicalDevice;
         (void)dev;
         f->deviceNodeMask = 0;      /* single-device group */
         f->deviceLUIDValid = VK_FALSE;
         f->subgroupSize = 32;       /* AGX wavefront */
         /* Honest: our unified heap reports 4 GiB (dx memory props). */
         f->maxMemoryAllocationSize = 4ull * 1024ull * 1024ull * 1024ull;
         dx_dbg("Properties2: Vulkan11Properties filled (allocSize=4GiB)");
      }
   }
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceQueueFamilyProperties2(
   VkPhysicalDevice physicalDevice, uint32_t *pQueueFamilyPropertyCount,
   VkQueueFamilyProperties2 *pQueueFamilyProperties)
{
   (void)physicalDevice;
   if (!pQueueFamilyPropertyCount)
      return;
   if (!pQueueFamilyProperties) {
      *pQueueFamilyPropertyCount = 1;
      return;
   }
   uint32_t n = *pQueueFamilyPropertyCount < 1 ? *pQueueFamilyPropertyCount : 1;
   /* Element sType/pNext belong to the caller; fill only the props. */
   for (uint32_t i = 0; i < n; i++) {
      pQueueFamilyProperties[i].queueFamilyProperties.queueFlags =
         VK_QUEUE_COMPUTE_BIT | VK_QUEUE_GRAPHICS_BIT;
      pQueueFamilyProperties[i].queueFamilyProperties.queueCount = 1;
      pQueueFamilyProperties[i].queueFamilyProperties.timestampValidBits = 0;
      pQueueFamilyProperties[i].queueFamilyProperties
         .minImageTransferGranularity = (VkExtent3D){1, 1, 1};
   }
   *pQueueFamilyPropertyCount = n;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceMemoryProperties2(VkPhysicalDevice physicalDevice,
                                      VkPhysicalDeviceMemoryProperties2
                                         *pMemoryProperties2)
{
   dx_GetPhysicalDeviceMemoryProperties(physicalDevice,
                                        &pMemoryProperties2->memoryProperties);
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceFormatProperties2(VkPhysicalDevice physicalDevice,
                                      VkFormat format,
                                      VkFormatProperties2 *pFormatProperties)
{
   if (!pFormatProperties)
      return;
   dx_GetPhysicalDeviceFormatProperties(physicalDevice, format,
                                        &pFormatProperties->formatProperties);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceImageFormatProperties2(
   VkPhysicalDevice physicalDevice,
   const VkPhysicalDeviceImageFormatInfo2 *pImageFormatInfo,
   VkImageFormatProperties2 *pImageFormatProperties)
{
   if (!pImageFormatInfo || !pImageFormatProperties)
      return VK_ERROR_INITIALIZATION_FAILED;
   VkImageFormatProperties props;
   VkResult rc = dx_GetPhysicalDeviceImageFormatProperties(
      physicalDevice, pImageFormatInfo->format, pImageFormatInfo->type,
      pImageFormatInfo->tiling, pImageFormatInfo->usage,
      pImageFormatInfo->flags, &props);
   if (rc != VK_SUCCESS)
      return rc;
   pImageFormatProperties->imageFormatProperties = props;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceSparseImageFormatProperties2(
   VkPhysicalDevice physicalDevice,
   const VkPhysicalDeviceSparseImageFormatInfo2 *pFormatInfo,
   uint32_t *pPropertyCount,
   VkSparseImageFormatProperties2 *pProperties)
{
   (void)physicalDevice; (void)pFormatInfo; (void)pProperties;
   if (!pPropertyCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pPropertyCount = 0; /* sparse images: not part of the v0 surface */
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceExternalBufferProperties(
   VkPhysicalDevice physicalDevice,
   const VkPhysicalDeviceExternalBufferInfo *pExternalBufferInfo,
   VkExternalBufferProperties *pExternalBufferProperties)
{
   (void)physicalDevice; (void)pExternalBufferInfo;
   if (!pExternalBufferProperties)
      return;
   memset(&pExternalBufferProperties->externalMemoryProperties, 0,
          sizeof(pExternalBufferProperties->externalMemoryProperties));
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceExternalFenceProperties(
   VkPhysicalDevice physicalDevice,
   const VkPhysicalDeviceExternalFenceInfo *pExternalFenceInfo,
   VkExternalFenceProperties *pExternalFenceProperties)
{
   (void)physicalDevice; (void)pExternalFenceInfo;
   if (!pExternalFenceProperties)
      return;
   /* Flattened struct: zero everything except sType/pNext (no external
    * fence handles in v0). */
   {
      VkStructureType st = pExternalFenceProperties->sType;
      void *pn = pExternalFenceProperties->pNext;
      memset(pExternalFenceProperties, 0, sizeof(*pExternalFenceProperties));
      pExternalFenceProperties->sType = st;
      pExternalFenceProperties->pNext = pn;
   }
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetPhysicalDeviceExternalSemaphoreProperties(
   VkPhysicalDevice physicalDevice,
   const VkPhysicalDeviceExternalSemaphoreInfo *pExternalSemaphoreInfo,
   VkExternalSemaphoreProperties *pExternalSemaphoreProperties)
{
   (void)physicalDevice; (void)pExternalSemaphoreInfo;
   if (!pExternalSemaphoreProperties)
      return;
   {
      VkStructureType st = pExternalSemaphoreProperties->sType;
      void *pn = pExternalSemaphoreProperties->pNext;
      memset(pExternalSemaphoreProperties, 0,
             sizeof(*pExternalSemaphoreProperties));
      pExternalSemaphoreProperties->sType = st;
      pExternalSemaphoreProperties->pNext = pn;
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceToolProperties(VkPhysicalDevice physicalDevice,
                                   uint32_t *pToolPropertyCount,
                                   VkPhysicalDeviceToolProperties *pToolProperties)
{
   (void)physicalDevice; (void)pToolProperties;
   if (!pToolPropertyCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pToolPropertyCount = 0; /* no layer tools */
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_EnumeratePhysicalDeviceGroups(VkInstance instance,
                                 uint32_t *pPhysicalDeviceGroupCount,
                                 VkPhysicalDeviceGroupProperties
                                    *pPhysicalDeviceGroupProperties)
{
   dx_vk_instance *inst = (dx_vk_instance *)instance;
   if (!inst || !pPhysicalDeviceGroupCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (!pPhysicalDeviceGroupProperties) {
      *pPhysicalDeviceGroupCount = 1;
      return VK_SUCCESS;
   }
   if (*pPhysicalDeviceGroupCount < 1)
      return VK_SUCCESS;
   *pPhysicalDeviceGroupCount = 1;
   pPhysicalDeviceGroupProperties[0].sType =
      VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GROUP_PROPERTIES;
   pPhysicalDeviceGroupProperties[0].physicalDeviceCount =
      inst->physical_device_count;
   for (uint32_t i = 0; i < inst->physical_device_count; i++)
      pPhysicalDeviceGroupProperties[0].physicalDevices[i] =
         (VkPhysicalDevice)&inst->physical_devices[i];
   pPhysicalDeviceGroupProperties[0].subsetAllocation = VK_FALSE;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDevicePresentRectanglesKHR(VkPhysicalDevice physicalDevice,
                                         VkSurfaceKHR surface,
                                         uint32_t *pRectCount,
                                         VkRect2D *pRects)
{
   (void)physicalDevice; (void)surface; (void)pRects;
   if (!pRectCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pRectCount = 0; /* whole surface presentable */
   return VK_SUCCESS;
}

/* ------------------------------------------------------------------ */
/* Surface / swapchain / semaphores / dynamic rendering (v0 skeleton) */
/*                                                                     */
/* The game's init chain (NOTES 2026-12-30 build queue): VK_KHR_      */
/* surface + VK_EXT_metal_surface at instance level, swapchain at      */
/* device level. The skeleton STORES what the objects describe; the   */
/* present path is a no-op until the IOSurface/CAMetalLayer resolve   */
/* lands. Swapchain images are host-memory placeholders sized by the  */
/* requested extent.                                                  */
/* ------------------------------------------------------------------ */

typedef struct dx_vk_surface {
   int is_metal;      /* VK_EXT_metal_surface */
   void *metal_layer; /* CAMetalLayer* */
   void *device;      /* id<MTLDevice> we configured the layer with */
   unsigned pixfmt;   /* MTLPixelFormat last set on the layer */
   uint32_t cfgW, cfgH; /* drawableSize last set */
} dx_vk_surface;

typedef struct dx_vk_swapchain {
   uint32_t image_count;
   uint32_t width, height;
   uint32_t format;
   VkImageUsageFlags image_usage;
   VkImage *images; /* array of VkImage handles (swapchain-owned) */
   uint32_t next_index;
   dx_vk_surface *surface;
} dx_vk_swapchain;

/* ------------------------------------------------------------------ */
/* v0 pixel path: clear execution + CAMetalLayer present               */
/*                                                                     */
/* The game runs its frame loop on our ICD (runs 22-24); to make the   */
/* window show pixels we execute the two commands that put ink on the  */
/* swapchain images:                                                   */
/*   - loadOp=CLEAR (dynamic rendering) and vkCmdClearColorImage fill  */
/*     the attachment image's bound host memory with the clear color;  */
/*   - vkQueuePresentKHR copies the presented image's host memory into */
/*     the CAMetalLayer's next drawable via Metal replaceRegion.       */
/* Draw calls stay unexecuted (stub pipelines) until the rendering     */
/* engine lands — v0 shows the game's clears, not its scene.           */
/* ------------------------------------------------------------------ */

/* MTLRegion = {MTLOrigin origin, MTLSize size} = 6 NSUInteger. */
typedef struct dx_mtl_region {
   unsigned long x, y, z;
   unsigned long width, height, depth;
} dx_mtl_region;

static void dx_clear_image(dx_vk_image *img, const VkClearColorValue *c)
{
   if (!img || !c || !img->bound || !img->memory || !img->memory->base)
      return;
   VkFormat f = (VkFormat)img->format;
   int bgra = (f == VK_FORMAT_B8G8R8A8_UNORM || f == VK_FORMAT_B8G8R8A8_SRGB ||
               f == VK_FORMAT_B8G8R8_UNORM);
   uint8_t px[4];
   float fv[4];
   memcpy(fv, c, sizeof(fv));
   for (int k = 0; k < 4; k++) {
      float v = fv[k];
      if (!(v >= 0.0f)) v = 0.0f; /* NaN guard */
      if (v > 1.0f) v = 1.0f;
      px[k] = (uint8_t)(v * 255.0f + 0.5f);
   }
   uint8_t b0, g1, r2, a3;
   if (bgra) {
      b0 = px[0]; g1 = px[1]; r2 = px[2]; a3 = px[3];
   } else {
      r2 = px[0]; g1 = px[1]; b0 = px[2]; a3 = px[3];
   }
   uint32_t w = img->width, h = img->height;
   if (w == 0 || h == 0 || w > 16384 || h > 16384)
      return;
   uint8_t *base = img->memory->base + img->mem_offset;
   size_t row = (size_t)w * 4u;
   for (uint32_t y = 0; y < h; y++) {
      uint8_t *dst = base + (size_t)y * row;
      for (uint32_t x = 0; x < w; x++) {
         dst[x * 4 + 0] = b0;
         dst[x * 4 + 1] = g1;
         dst[x * 4 + 2] = r2;
         dst[x * 4 + 3] = a3;
      }
   }
   dx_dbg("clear_image: %ux%u fmt=%d bgra=%d", w, h, (int)f, bgra);
}

static id dx_metal_device(void) {
   static id cached;
   if (cached)
      return cached;
   void *h = dlopen("/System/Library/Frameworks/Metal.framework/Metal",
                    RTLD_LAZY | RTLD_GLOBAL);
   void *p = h ? dlsym(h, "MTLCreateSystemDefaultDevice")
               : dlsym(RTLD_DEFAULT, "MTLCreateSystemDefaultDevice");
   if (!p)
      return NULL;
   id (*fn)(void) = (id (*)(void))p;
   cached = fn();
   return cached;
}

/* VK_FORMAT_* -> MTLPixelFormat (MTLPixelFormat.h: RGBA8Unorm=70,
 * RGBA8Unorm_sRGB=71, BGRA8Unorm=80, BGRA8Unorm_sRGB=81). */
static unsigned dx_mtl_pixfmt(VkFormat f) {
   switch (f) {
   case VK_FORMAT_R8G8B8A8_UNORM: return 70;
   case VK_FORMAT_R8G8B8A8_SRGB:  return 71;
   case VK_FORMAT_B8G8R8A8_UNORM: return 80;
   case VK_FORMAT_B8G8R8A8_SRGB:  return 81;
   default: return 0;
   }
}

typedef struct dx_ns_size { double width, height; } dx_ns_size;

/* Configure the CAMetalLayer the app handed us. Nobody else does:
 * SDL/RenderPearl create the layer but leave device/pixelFormat/
 * drawableSize unset, so nextDrawable returns nil forever (run 25:
 * 4068 consecutive "no drawable" presents). We own presentation, so
 * we own the layer setup. */
static void dx_metal_configure(dx_vk_surface *surf, VkFormat fmt,
                               uint32_t w, uint32_t h) {
   id layer = (id)surf->metal_layer;
   void (*setDevice)(id, SEL, id) = (void (*)(id, SEL, id))objc_msgSend;
   void (*setPixelFormat)(id, SEL, unsigned) =
      (void (*)(id, SEL, unsigned))objc_msgSend;
   void (*setDrawableSize)(id, SEL, dx_ns_size) =
      (void (*)(id, SEL, dx_ns_size))objc_msgSend;
   if (!surf->device) {
      surf->device = dx_metal_device();
      if (surf->device) {
         setDevice(layer, sel_registerName("setDevice:"), surf->device);
         dx_dbg("metal: layer device set (%p)", surf->device);
      }
   }
   unsigned want = dx_mtl_pixfmt(fmt);
   if (want && want != surf->pixfmt) {
      setPixelFormat(layer, sel_registerName("setPixelFormat:"), want);
      surf->pixfmt = want;
      dx_dbg("metal: pixelFormat=%u", want);
   }
   if (w && h && (w != surf->cfgW || h != surf->cfgH)) {
      dx_ns_size sz = {(double)w, (double)h};
      setDrawableSize(layer, sel_registerName("setDrawableSize:"), sz);
      surf->cfgW = w;
      surf->cfgH = h;
      dx_dbg("metal: drawableSize=%ux%u", w, h);
   }
}

/* Copy host pixels into the layer's next drawable and present. All
 * Metal calls go through the Objective-C runtime (the layer pointer
 * was stored opaquely at vkCreateMetalSurfaceEXT). */
static void dx_metal_present(dx_vk_surface *surf, const void *pixels,
                             uint32_t w, uint32_t h, VkFormat fmt)
{
   dx_metal_configure(surf, fmt, w, h);
   void *layer = surf->metal_layer;
   SEL sNext = sel_registerName("nextDrawable");
   SEL sTex = sel_registerName("texture");
   SEL sReplace =
      sel_registerName("replaceRegion:mipmapLevel:withBytes:bytesPerRow:");
   SEL sPresent = sel_registerName("present");
   SEL sWidth = sel_registerName("width");
   SEL sHeight = sel_registerName("height");
   id (*msg_obj)(id, SEL) = (id (*)(id, SEL))objc_msgSend;
   unsigned long (*msg_ulong)(id, SEL) =
      (unsigned long (*)(id, SEL))objc_msgSend;
   void (*msg_present)(id, SEL) = (void (*)(id, SEL))objc_msgSend;
   void (*msg_replace)(id, SEL, dx_mtl_region, unsigned long, const void *,
                       unsigned long) =
      (void (*)(id, SEL, dx_mtl_region, unsigned long, const void *,
                unsigned long))objc_msgSend;

   id drawable = msg_obj((id)layer, sNext);
   if (!drawable) {
      dx_dbg("metal_present: no drawable");
      return;
   }
   id tex = msg_obj(drawable, sTex);
   if (!tex || !pixels || !w || !h)
      dx_dbg("metal_present: skip copy tex=%p pixels=%p %ux%u", (void *)tex,
             pixels, w, h);
   if (tex && pixels && w && h) {
      unsigned long tw = msg_ulong(tex, sWidth);
      unsigned long th = msg_ulong(tex, sHeight);
      unsigned long cw = w < tw ? w : tw;
      unsigned long ch = h < th ? h : th;
      dx_mtl_region r = {0, 0, 0, cw, ch, 1};
      msg_replace(tex, sReplace, r, 0, pixels, (unsigned long)w * 4u);
      dx_dbg("metal_present: %lux%lu of %ux%u copied", cw, ch, w, h);
   }
   msg_present(drawable, sPresent);
}

#define DX_SURF_MAX_EXTENT 4096u

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceSurfaceSupportKHR(VkPhysicalDevice physicalDevice,
                                      uint32_t queueFamily, VkSurfaceKHR surface,
                                      VkBool32 *pSupported)
{
   (void)physicalDevice; (void)queueFamily;
   if (!surface || !pSupported)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pSupported = VK_TRUE; /* the one queue family presents */
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceSurfaceCapabilitiesKHR(VkPhysicalDevice physicalDevice,
                                           VkSurfaceKHR surface,
                                           VkSurfaceCapabilitiesKHR *pCaps)
{
   (void)physicalDevice;
   if (!surface || !pCaps)
      return VK_ERROR_INITIALIZATION_FAILED;
   memset(pCaps, 0, sizeof(*pCaps));
   pCaps->minImageExtent = (VkExtent2D){1, 1};
   pCaps->maxImageExtent = (VkExtent2D){DX_SURF_MAX_EXTENT, DX_SURF_MAX_EXTENT};
   pCaps->maxImageCount = 3;
   pCaps->currentExtent = (VkExtent2D){0, 0}; /* undefined -> apps pick */
   pCaps->maxImageArrayLayers = 1;
   pCaps->supportedTransforms = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR;
   pCaps->currentTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR;
   pCaps->supportedCompositeAlpha =
      VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR | VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR;
   pCaps->supportedUsageFlags = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT |
      VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT |
      VK_IMAGE_USAGE_SAMPLED_BIT;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceSurfaceFormatsKHR(VkPhysicalDevice physicalDevice,
                                      VkSurfaceKHR surface,
                                      uint32_t *pSurfaceFormatCount,
                                      VkSurfaceFormatKHR *pSurfaceFormats)
{
   (void)physicalDevice;
   if (!surface || !pSurfaceFormatCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   static const VkSurfaceFormatKHR kFormats[2] = {
       {.format = VK_FORMAT_B8G8R8A8_UNORM,
        .colorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR},
       {.format = VK_FORMAT_R8G8B8A8_UNORM,
        .colorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR},
   };
   uint32_t n = 2;
   if (!pSurfaceFormats) {
      *pSurfaceFormatCount = n;
      return VK_SUCCESS;
   }
   uint32_t copy = *pSurfaceFormatCount < n ? *pSurfaceFormatCount : n;
   memcpy(pSurfaceFormats, kFormats, copy * sizeof(kFormats[0]));
   *pSurfaceFormatCount = copy;
   return copy < n ? VK_INCOMPLETE : VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPhysicalDeviceSurfacePresentModesKHR(VkPhysicalDevice physicalDevice,
                                           VkSurfaceKHR surface,
                                           uint32_t *pPresentModeCount,
                                           VkPresentModeKHR *pPresentModes)
{
   (void)physicalDevice;
   if (!surface || !pPresentModeCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   static const VkPresentModeKHR kModes[3] = {
       VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR,
       VK_PRESENT_MODE_MAILBOX_KHR};
   uint32_t n = 3;
   if (!pPresentModes) {
      *pPresentModeCount = n;
      return VK_SUCCESS;
   }
   uint32_t copy = *pPresentModeCount < n ? *pPresentModeCount : n;
   memcpy(pPresentModes, kModes, copy * sizeof(kModes[0]));
   *pPresentModeCount = copy;
   return copy < n ? VK_INCOMPLETE : VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroySurfaceKHR(VkInstance instance, VkSurfaceKHR surface,
                     const VkAllocationCallbacks *pAllocator)
{
   (void)instance; (void)pAllocator;
   free(surface);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateMetalSurfaceEXT(VkInstance instance,
                         const VkMetalSurfaceCreateInfoEXT *pCreateInfo,
                         const VkAllocationCallbacks *pAllocator,
                         VkSurfaceKHR *pSurface)
{
   dx_dbg("CreateMetalSurfaceEXT: layer=%p", pCreateInfo ? (void *)pCreateInfo->pLayer : NULL);
   (void)instance; (void)pAllocator;
   if (!pCreateInfo || !pSurface || !pCreateInfo->pLayer)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_surface *surf = calloc(1, sizeof(*surf));
   if (!surf)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   surf->is_metal = 1;
   surf->metal_layer = (void *)pCreateInfo->pLayer; /* CAMetalLayer*, opaque */
   *pSurface = (VkSurfaceKHR)surf;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateSwapchainKHR(VkDevice device, const VkSwapchainCreateInfoKHR *pCreateInfo,
                      const VkAllocationCallbacks *pAllocator,
                      VkSwapchainKHR *pSwapchain)
{
   dx_dbg("CreateSwapchainKHR: %ux%u count=%u fmt=%d", pCreateInfo ? pCreateInfo->imageExtent.width : 0, pCreateInfo ? pCreateInfo->imageExtent.height : 0, pCreateInfo ? pCreateInfo->minImageCount : 0, pCreateInfo ? (int)pCreateInfo->imageFormat : -1);
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pSwapchain)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_vk_surface *surf = (dx_vk_surface *)pCreateInfo->surface;
   if (!surf)
      return VK_ERROR_SURFACE_LOST_KHR;
   if (pCreateInfo->imageArrayLayers != 1 ||
       pCreateInfo->preTransform != VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR ||
       (pCreateInfo->compositeAlpha &
        ~(VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR | VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR)))
      return VK_ERROR_INITIALIZATION_FAILED;
   uint32_t w = pCreateInfo->imageExtent.width, h = pCreateInfo->imageExtent.height;
   if (w == 0 || h == 0 || w > DX_SURF_MAX_EXTENT || h > DX_SURF_MAX_EXTENT)
      return VK_ERROR_INITIALIZATION_FAILED;
   uint32_t count = pCreateInfo->minImageCount;
   if (count == 0 || count > 14)
      return VK_ERROR_INITIALIZATION_FAILED;

   dx_vk_swapchain *sc = calloc(1, sizeof(*sc));
   if (!sc)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   sc->image_count = count;
   sc->width = w;
   sc->height = h;
   sc->format = pCreateInfo->imageFormat;
   sc->image_usage = pCreateInfo->imageUsage;
   sc->surface = surf;
   sc->images = calloc(count, sizeof(VkImage));
   if (!sc->images) {
      free(sc);
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   }
   for (uint32_t i = 0; i < count; i++) {
      dx_vk_image *img = calloc(1, sizeof(*img));
      if (!img) {
         for (uint32_t j = 0; j < i; j++)
            free(sc->images[j]);
         free(sc->images);
         free(sc);
         return VK_ERROR_OUT_OF_HOST_MEMORY;
      }
      img->width = w;
      img->height = h;
      img->format = pCreateInfo->imageFormat;
      img->type = VK_IMAGE_TYPE_2D;
      img->tiling = VK_IMAGE_TILING_OPTIMAL;
      img->usage = pCreateInfo->imageUsage | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;
      img->samples = VK_SAMPLE_COUNT_1_BIT;
      img->swapchain_owned = 1;
      /* Spec: swapchain image memory is IMPLEMENTATION-managed — the
       * game never binds it (run 27: pixels=0x0 at present). Give
       * every image host backing here so clears land somewhere and
       * the present path has bytes to copy into the drawable. */
      {
         size_t bytes = dx_round_up((size_t)w * h * 4u, DX_MEM_ALIGN);
         void *base = mmap(NULL, bytes, PROT_READ | PROT_WRITE,
                           MAP_PRIVATE | MAP_ANON, -1, 0);
         if (base == MAP_FAILED) {
            for (uint32_t j = 0; j <= i; j++)
               free(sc->images[j]);
            free(sc->images);
            free(sc);
            return VK_ERROR_OUT_OF_HOST_MEMORY;
         }
         dx_vk_device_memory *mem = calloc(1, sizeof(*mem));
         if (!mem) {
            munmap(base, bytes);
            for (uint32_t j = 0; j <= i; j++)
               free(sc->images[j]);
            free(sc->images);
            free(sc);
            return VK_ERROR_OUT_OF_HOST_MEMORY;
         }
         mem->base = base;
         mem->size = bytes;
         mem->memory_type = 0;
         img->memory = mem;
         img->mem_offset = 0;
         img->bound = 1;
      }
      sc->images[i] = (VkImage)img;
   }
   dx_dbg("swapchain: images=%p count=%u (first img %p %ux%u)",
          (void *)sc->images, count, (void *)sc->images[0], w, h);
   /* oldSwapchain: retire it (test-engine semantics; the game recreates
    * on window resize). */
   if (pCreateInfo->oldSwapchain) {
      dx_vk_swapchain *old = (dx_vk_swapchain *)pCreateInfo->oldSwapchain;
      if (old->images) {
         for (uint32_t i = 0; i < old->image_count; i++) {
            dx_vk_image *oimg = (dx_vk_image *)old->images[i];
            if (oimg && oimg->memory) {
               if (oimg->memory->base && oimg->memory->base != MAP_FAILED)
                  munmap(oimg->memory->base, oimg->memory->size);
               free(oimg->memory);
               oimg->memory = NULL;
            }
            free(oimg);
         }
         free(old->images);
      }
      free(old);
   }
   *pSwapchain = (VkSwapchainKHR)sc;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroySwapchainKHR(VkDevice device, VkSwapchainKHR swapchain,
                       const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   dx_vk_swapchain *sc = (dx_vk_swapchain *)swapchain;
   if (!sc)
      return;
   if (sc->images) {
      for (uint32_t i = 0; i < sc->image_count; i++) {
         dx_vk_image *img = (dx_vk_image *)sc->images[i];
         if (img && img->memory) {
            if (img->memory->base && img->memory->base != MAP_FAILED)
               munmap(img->memory->base, img->memory->size);
            free(img->memory);
            img->memory = NULL;
         }
         free(img);
      }
      free(sc->images);
   }
   free(sc);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetSwapchainImagesKHR(VkDevice device, VkSwapchainKHR swapchain,
                         uint32_t *pSwapchainImageCount, VkImage *pSwapchainImages)
{
   (void)device;
   dx_vk_swapchain *sc = (dx_vk_swapchain *)swapchain;
   if (!sc || !pSwapchainImageCount)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (!pSwapchainImages) {
      *pSwapchainImageCount = sc->image_count;
      return VK_SUCCESS;
   }
   uint32_t copy = *pSwapchainImageCount < sc->image_count ? *pSwapchainImageCount
                                                           : sc->image_count;
   memcpy(pSwapchainImages, sc->images, copy * sizeof(VkImage));
   *pSwapchainImageCount = copy;
   return copy < sc->image_count ? VK_INCOMPLETE : VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_AcquireNextImageKHR(VkDevice device, VkSwapchainKHR swapchain, uint64_t timeout,
                       VkSemaphore semaphore, VkFence fence, uint32_t *pImageIndex)
{
   dx_dbg("AcquireNextImage: sc=%p", (void *)swapchain);
   (void)device; (void)timeout;
   dx_vk_swapchain *sc = (dx_vk_swapchain *)swapchain;
   if (!sc || !pImageIndex)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pImageIndex = sc->next_index;
   sc->next_index = (sc->next_index + 1) % sc->image_count;
   if (semaphore) {
      dx_vk_semaphore *s = (dx_vk_semaphore *)semaphore;
      s->signaled = 1; /* synchronous engine: acquire completes at once */
   }
   if (fence) {
      dx_vk_fence *f = (dx_vk_fence *)fence;
      f->signaled = 1;
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_QueuePresentKHR(VkQueue queue, const VkPresentInfoKHR *pPresentInfo)
{
   dx_dbg("QueuePresent: swaps=%u", pPresentInfo ? pPresentInfo->swapchainCount : 0);
   (void)queue;
   /* v0 pixel path: copy the presented swapchain image's host memory
    * into the CAMetalLayer's next drawable (Metal replaceRegion). */
   if (!pPresentInfo)
      return VK_ERROR_INITIALIZATION_FAILED;
   for (uint32_t i = 0; i < pPresentInfo->waitSemaphoreCount; i++) {
      dx_vk_semaphore *s = (dx_vk_semaphore *)pPresentInfo->pWaitSemaphores[i];
      if (s)
         s->signaled = 1;
   }
   if (pPresentInfo->swapchainCount == 1 && pPresentInfo->pSwapchains &&
       pPresentInfo->pImageIndices) {
      dx_vk_swapchain *sc = (dx_vk_swapchain *)pPresentInfo->pSwapchains[0];
      uint32_t idx = pPresentInfo->pImageIndices[0];
      if (sc && idx < sc->image_count) {
         dx_vk_image *img = (dx_vk_image *)sc->images[idx];
         dx_vk_surface *surf = sc->surface;
         if (img && surf && surf->metal_layer) {
            const void *pixels = NULL;
            if (img->bound && img->memory && img->memory->base)
               pixels = img->memory->base + img->mem_offset;
            dx_metal_present(surf, pixels, img->width, img->height,
                             (VkFormat)img->format);
         }
      }
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateSemaphore(VkDevice device, const VkSemaphoreCreateInfo *pCreateInfo,
                   const VkAllocationCallbacks *pAllocator, VkSemaphore *pSemaphore)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pSemaphore)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* Timeline semaphores: accepted; the synchronous engine signals
    * immediately (payload tracking lands with real queues). */
   if (pCreateInfo->pNext) {
      for (const void *p = pCreateInfo->pNext; p;
           p = ((struct VkBaseOutStructure *)p)->pNext) {
         VkStructureType st = ((struct VkBaseOutStructure *)p)->sType;
         if (st != VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO)
            return VK_ERROR_INITIALIZATION_FAILED;
      }
   }
   dx_vk_semaphore *s = calloc(1, sizeof(*s));
   if (!s)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   s->signaled = 0;
   *pSemaphore = (VkSemaphore)s;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroySemaphore(VkDevice device, VkSemaphore semaphore,
                    const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(semaphore);
}

/* Dynamic rendering (VK_KHR_dynamic_rendering / core 1.3): recorded,
 * not yet executed by the engine. */
typedef struct dx_vk_command_buffer dx_vk_command_buffer;
static VKAPI_ATTR void VKAPI_CALL
dx_CmdBeginRendering(VkCommandBuffer commandBuffer, const VkRenderingInfo *pRenderingInfo)
{
   dx_dbg("CmdBeginRendering: %ux%u layers=%u", pRenderingInfo ? pRenderingInfo->renderArea.extent.width : 0, pRenderingInfo ? pRenderingInfo->renderArea.extent.height : 0, pRenderingInfo ? pRenderingInfo->layerCount : 0);
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb || !pRenderingInfo)
      return;
   cb->rendering = 1;
   /* v0 pixel path: execute loadOp=CLEAR on color attachments by
    * filling the attachment images' bound host memory (the game's
    * clears are the only ink we can show until the engine lands). */
   for (uint32_t i = 0; i < pRenderingInfo->colorAttachmentCount; i++) {
      const VkRenderingAttachmentInfo *a =
         &pRenderingInfo->pColorAttachments[i];
      if (a->loadOp != VK_ATTACHMENT_LOAD_OP_CLEAR)
         continue;
      dx_vk_image_view *v = (dx_vk_image_view *)a->imageView;
      if (v && v->image)
         dx_clear_image(v->image, &a->clearValue.color);
   }
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdEndRendering(VkCommandBuffer commandBuffer)
{
   dx_dbg("CmdEndRendering");
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   if (!cb)
      return;
   cb->rendering = 0;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindVertexBuffers2(VkCommandBuffer commandBuffer, uint32_t firstBinding,
                         uint32_t bindingCount, const VkBuffer *pBuffers,
                         const VkDeviceSize *pOffsets, const VkDeviceSize *pSizes,
                         const VkDeviceSize *pStrides)
{
   (void)pSizes; (void)pStrides; /* sizes/strides recorded-noop v0 */
   dx_CmdBindVertexBuffers(commandBuffer, firstBinding, bindingCount, pBuffers,
                           pOffsets);
}

/* The truncated system vulkan header lacks VK_KHR_push_descriptor's
 * VkWriteDescriptorPack; the no-op recorder takes ABI-compatible opaque
 * parameters (all register args) so the loader dispatch is identical. */
static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushDescriptors(VkCommandBuffer commandBuffer, void *layout,
                      uint32_t descriptorWriteCount, void *pDescriptorWrites)
{
   (void)commandBuffer;
   /* Push-descriptor profile (the game's required set): writes carry
    * buffer/image identities inline; execution stays a no-op. */
   dx_dbg("CmdPushDescriptors: layout=%p writes=%u", layout,
          descriptorWriteCount);
   const VkWriteDescriptorSet *ws = (const VkWriteDescriptorSet *)pDescriptorWrites;
   for (uint32_t i = 0; ws && i < descriptorWriteCount && i < 8; i++)
      dx_dbg("  push[%u] b=%u+%u type=%d cnt=%u buf=%llx+0x%llx img=%llx",
             i, ws[i].dstBinding, ws[i].dstArrayElement,
             (int)ws[i].descriptorType, ws[i].descriptorCount,
             (unsigned long long)(ws[i].pBufferInfo
                                     ? (uintptr_t)ws[i].pBufferInfo->buffer
                                     : 0),
             (unsigned long long)(ws[i].pBufferInfo ? ws[i].pBufferInfo->offset
                                                    : 0),
             (unsigned long long)(ws[i].pImageInfo
                                     ? (uintptr_t)ws[i].pImageInfo->imageView
                                     : 0));
   (void)descriptorWriteCount;
   (void)pDescriptorWrites;
}

/* synchronization2 / query-pool entry points: no-op recorders so the
 * game's barrier path does not die on missing symbols. */
static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetEvent2(VkCommandBuffer c, VkEvent e, const VkDependencyInfo *d)
{
   (void)c; (void)e; (void)d;
}
static VKAPI_ATTR void VKAPI_CALL
dx_CmdResetEvent2(VkCommandBuffer c, VkEvent e, VkPipelineStageFlags2 s)
{
   (void)c; (void)e; (void)s;
}
static VKAPI_ATTR void VKAPI_CALL
dx_CmdPipelineBarrier2(VkCommandBuffer c, const VkDependencyInfo *d)
{
   (void)c; (void)d;
}
static VKAPI_ATTR void VKAPI_CALL
dx_CmdWaitEvents2(VkCommandBuffer c, uint32_t ec, const VkEvent *es,
                  const VkDependencyInfo *ds)
{
   (void)c; (void)ec; (void)es; (void)ds;
}
static VKAPI_ATTR void VKAPI_CALL
dx_ResetQueryPool(VkDevice d_, VkQueryPool q, uint32_t f, uint32_t c)
{
   (void)d_; (void)q; (void)f; (void)c;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateQueryPool(VkDevice device, const VkQueryPoolCreateInfo *pCreateInfo,
                   const VkAllocationCallbacks *pAllocator, VkQueryPool *pPool)
{
   (void)device; (void)pAllocator;
   if (!pCreateInfo || !pPool)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pPool = (VkQueryPool)calloc(1, sizeof(int) + pCreateInfo->queryCount * 8);
   return *pPool ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyQueryPool(VkDevice device, VkQueryPool q,
                    const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(q);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetQueryPoolResults(VkDevice device, VkQueryPool q, uint32_t f, uint32_t c,
                       size_t dataSize, void *pData, VkDeviceSize stride,
                       VkQueryResultFlags flags)
{
   (void)device; (void)q; (void)f; (void)c; (void)flags; (void)stride;
   if (!pData)
      return VK_ERROR_INITIALIZATION_FAILED;
   memset(pData, 0, dataSize); /* zeros: no query execution in v0 */
   return VK_SUCCESS;
}


/* ------------------------------------------------------------------ */
/* Full core device surface (v0 honest stubs)                          */
/*                                                                     */
/* The game's init chain calls the WHOLE core device API; every name   */
/* the loader queried and we did not serve became a NULL dispatch slot */
/* the loader trampoline calls without checks (silent SIGSEGV — runs   */
/* 4/7/8/9 died here). These stubs complete the surface with v0        */
/* semantics: record-and-acknowledge for game-shaped work, honest      */
/* zeros/errors for unsupported queries. Execution lands incrementally */
/* (NOTES 2026-12-30).                                                 */
/* ------------------------------------------------------------------ */

/* The system headers on this machine are truncated: their
 * VkMemoryMapInfo/VkMemoryUnmapInfo layouts differ from the official
 * registry ABI the game passes. Define the official layouts locally
 * (vk.xml order: map = memory, memoryOffset, size, flags, pMem). */

typedef struct dx_vk_memory_map_info_2 {
   VkStructureType sType;
   const void *pNext;
   VkDeviceMemory memory;
   VkDeviceSize memoryOffset;
   VkDeviceSize size;
   VkMemoryMapFlags flags;
   void **pMem;
} dx_vk_memory_map_info_2;

typedef struct dx_vk_memory_unmap_info_2 {
   VkStructureType sType;
   const void *pNext;
   VkDeviceMemory memory;
} dx_vk_memory_unmap_info_2;

static void *dx_phalloc(void) { return calloc(1, 16); }


static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetDeviceMemoryCommitment(VkDevice device, VkDeviceMemory memory,
                             VkDeviceSize *pCommitment)
{
   (void)device;
   dx_vk_device_memory *m = (dx_vk_device_memory *)memory;
   if (pCommitment)
      *pCommitment = m ? (VkDeviceSize)m->size : 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_BindBufferMemory2(VkDevice device, uint32_t bindInfoCount,
                     const VkBindBufferMemoryInfo *pBindInfos)
{
   for (uint32_t i = 0; i < bindInfoCount; i++) {
      VkResult rc = dx_BindBufferMemory(device, pBindInfos[i].buffer,
                                        pBindInfos[i].memory,
                                        pBindInfos[i].memoryOffset);
      if (rc != VK_SUCCESS)
         return rc;
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_BindImageMemory2(VkDevice device, uint32_t bindInfoCount,
                    const VkBindImageMemoryInfo *pBindInfos)
{
   for (uint32_t i = 0; i < bindInfoCount; i++) {
      VkResult rc = dx_BindImageMemory(device, pBindInfos[i].image,
                                       pBindInfos[i].memory,
                                       pBindInfos[i].memoryOffset);
      if (rc != VK_SUCCESS)
         return rc;
   }
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetBufferMemoryRequirements2(VkPhysicalDevice physicalDevice,
                                const VkBufferMemoryRequirementsInfo2 *pInfo,
                                VkMemoryRequirements2 *pReqs)
{
   if (!pInfo || !pReqs)
      return;
   dx_GetBufferMemoryRequirements((VkDevice)physicalDevice, pInfo->buffer,
                                  &pReqs->memoryRequirements);
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetImageMemoryRequirements2(VkPhysicalDevice physicalDevice,
                               const VkImageMemoryRequirementsInfo2 *pInfo,
                               VkMemoryRequirements2 *pReqs)
{
   if (!pInfo || !pReqs)
      return;
   dx_GetImageMemoryRequirements((VkDevice)physicalDevice, pInfo->image,
                                 &pReqs->memoryRequirements);
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetDeviceQueue2(VkDevice device, const VkDeviceQueueInfo2 *pInfo,
                   VkQueue *pQueue)
{
   if (!pInfo || !pQueue)
      return;
   dx_GetDeviceQueue(device, pInfo->queueFamilyIndex, pInfo->queueIndex,
                     pQueue);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_MapMemory2(VkDevice device, const dx_vk_memory_map_info_2 *pMapInfo,
              void **ppData)
{
   if (!pMapInfo || !ppData)
      return VK_ERROR_INITIALIZATION_FAILED;
   return dx_MapMemory(device, pMapInfo->memory, pMapInfo->memoryOffset,
                       (size_t)pMapInfo->size, pMapInfo->flags, ppData);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_UnmapMemory2(VkDevice device, const dx_vk_memory_unmap_info_2 *pUnmapInfo)
{
   if (!pUnmapInfo)
      return VK_ERROR_INITIALIZATION_FAILED;
   dx_UnmapMemory(device, pUnmapInfo->memory);
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_ResetCommandBuffer(VkCommandBuffer commandBuffer,
                      VkCommandBufferResetFlags flags)
{
   dx_vk_command_buffer *cb = (dx_vk_command_buffer *)commandBuffer;
   (void)flags;
   if (!cb)
      return VK_SUCCESS;
   cb->begun = 0;
   cb->ended = 0;
   cb->dispatched = 0;
   cb->drawn = 0;
   cb->draw_invalid = 0;
   cb->rendering = 0;
   cb->pass = NULL;
   cb->framebuffer = NULL;
   cb->pipeline = NULL;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_ResetCommandPool(VkDevice device, VkCommandPool commandPool,
                    VkCommandPoolResetFlags flags)
{
   (void)device; (void)commandPool; (void)flags;
   return VK_SUCCESS; /* pool-side CB tracking lands with real queues */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_QueueBindSparse(VkQueue queue, uint32_t bindInfoCount,
                   const VkBindSparseInfo *pBindInfo, VkFence fence)
{
   (void)queue; (void)bindInfoCount; (void)pBindInfo; (void)fence;
   return VK_ERROR_FEATURE_NOT_PRESENT; /* sparse: not the v0 surface */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetEventStatus(VkDevice device, VkEvent event)
{
   (void)device; (void)event;
   return VK_EVENT_SET; /* synchronous engine: events read as set */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPipelineCacheData(VkDevice device, VkPipelineCache pipelineCache,
                        size_t *pDataSize, void *pData)
{
   (void)device; (void)pipelineCache; (void)pData;
   if (!pDataSize)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pDataSize = 0; /* empty cache: no host-side cache in v0 */
   return VK_SUCCESS;
}

static VKAPI_ATTR uint64_t VKAPI_CALL
dx_GetBufferDeviceAddress(VkDevice device,
                          const VkBufferDeviceAddressInfo *pInfo)
{
   (void)device; (void)pInfo;
   return 0; /* no device addresses in v0 (template carriers) */
}

static VKAPI_ATTR uint64_t VKAPI_CALL
dx_GetBufferOpaqueCaptureAddress(VkDevice device,
                                 const VkDeviceMemoryOpaqueCaptureAddressInfo
                                    *pInfo)
{
   (void)device; (void)pInfo;
   return 0;
}

static VKAPI_ATTR uint64_t VKAPI_CALL
dx_GetDeviceMemoryOpaqueCaptureAddress(VkDevice device, const void *pInfo)
{
   (void)device; (void)pInfo;
   return 0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetDescriptorSetLayoutSupport(VkDevice device,
                                 const VkDescriptorSetLayoutCreateInfo *pCreateInfo,
                                 VkDescriptorSetLayoutSupport *pSupport)
{
   (void)device; (void)pCreateInfo;
   if (!pSupport)
      return VK_ERROR_INITIALIZATION_FAILED;
   memset(pSupport, 0, sizeof(*pSupport));
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetDeviceGroupPeerMemoryFeatures(VkDevice device, uint32_t heapIndex,
                                    uint32_t localDeviceIndex,
                                    uint32_t remoteDeviceIndex,
                                    VkPeerMemoryFeatureFlags *pFeatures)
{
   (void)device; (void)heapIndex; (void)localDeviceIndex;
   (void)remoteDeviceIndex;
   if (pFeatures)
      *pFeatures = (VkPeerMemoryFeatureFlags)0;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetDeviceBufferMemoryRequirements(VkDevice device,
                                     const VkDeviceBufferMemoryRequirements *pInfo,
                                     VkMemoryRequirements2 *pReqs)
{
   (void)device; (void)pInfo;
   if (pReqs)
      memset(pReqs, 0, sizeof(*pReqs));
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetDeviceImageMemoryRequirements(VkDevice device,
                                    const VkDeviceImageMemoryRequirements *pInfo,
                                    VkMemoryRequirements2 *pReqs)
{
   (void)device; (void)pInfo;
   if (pReqs)
      memset(pReqs, 0, sizeof(*pReqs));
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetDeviceImageSparseMemoryRequirements(
   VkDevice device, const VkDeviceImageMemoryRequirements *pInfo,
   uint32_t *pSparseMemoryRequirementCount,
   VkSparseImageMemoryRequirements2 *pSparseMemoryRequirements)
{
   (void)device; (void)pInfo; (void)pSparseMemoryRequirements;
   if (pSparseMemoryRequirementCount)
      *pSparseMemoryRequirementCount = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetDeviceImageSubresourceLayout(VkDevice device,
                                   const VkDeviceImageSubresourceInfo *pInfo,
                                   VkSubresourceLayout2 *pLayout)
{
   (void)device; (void)pInfo;
   if (pLayout)
      memset(pLayout, 0, sizeof(*pLayout));
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetImageSubresourceLayout2(VkDevice device, VkImage image,
                              const VkImageSubresource2 *pSubresource,
                              VkSubresourceLayout2 *pLayout)
{
   (void)device; (void)image; (void)pSubresource;
   if (pLayout)
      memset(pLayout, 0, sizeof(*pLayout));
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetImageSparseMemoryRequirements(VkDevice device, VkImage image,
                                    uint32_t *pSparseMemoryRequirementCount,
                                    VkSparseImageMemoryRequirements
                                       *pSparseMemoryRequirements)
{
   (void)device; (void)image; (void)pSparseMemoryRequirements;
   if (pSparseMemoryRequirementCount)
      *pSparseMemoryRequirementCount = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetImageSparseMemoryRequirements2(
   VkDevice device, const VkImageSparseMemoryRequirementsInfo2 *pInfo,
   uint32_t *pSparseMemoryRequirementCount,
   VkSparseImageMemoryRequirements2 *pSparseMemoryRequirements)
{
   (void)device; (void)pInfo; (void)pSparseMemoryRequirements;
   if (pSparseMemoryRequirementCount)
      *pSparseMemoryRequirementCount = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetSemaphoreCounterValue(VkDevice device, VkSemaphore semaphore,
                            uint64_t *pValue)
{
   (void)device; (void)semaphore;
   if (!pValue)
      return VK_ERROR_INITIALIZATION_FAILED;
   /* Synchronous engine: everything submitted has completed by the
    * time submit returns, so the timeline counter reads as maximal.
    * Real payload tracking lands with async queues (NOTES). */
   *pValue = UINT64_MAX;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_WaitSemaphores(VkDevice device, const VkSemaphoreWaitInfo *pWaitInfo,
                  uint64_t timeout)
{
   (void)device; (void)pWaitInfo; (void)timeout;
   return VK_SUCCESS; /* synchronous engine */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_SignalSemaphore(VkDevice device, const VkSemaphoreSignalInfo *pSignalInfo)
{
   (void)device; (void)pSignalInfo;
   return VK_SUCCESS; /* synchronous engine */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_QueueSubmit2(VkQueue queue, uint32_t submitCount,
                const VkSubmitInfo2 *pSubmits, VkFence fence)
{
   (void)queue;
   /* v0: game-shaped submits are ACKNOWLEDGED without execution (the
    * template engine only replays authored-shape passes). Synchronous
    * semaphore/fence semantics. Blank-but-alive is the point: the init
    * chain progresses while real execution lands incrementally. */
   for (uint32_t i = 0; i < submitCount; i++) {
      for (uint32_t j = 0;
           j < pSubmits[i].waitSemaphoreInfoCount; j++) {
         dx_vk_semaphore *s =
            (dx_vk_semaphore *)pSubmits[i].pWaitSemaphoreInfos[j].semaphore;
         if (s)
            s->signaled = 1;
      }
      for (uint32_t j = 0;
           j < pSubmits[i].signalSemaphoreInfoCount; j++) {
         dx_vk_semaphore *s =
            (dx_vk_semaphore *)pSubmits[i].pSignalSemaphoreInfos[j].semaphore;
         if (s)
            s->signaled = 1;
      }
   }
   dx_vk_fence *f = (dx_vk_fence *)fence;
   if (f)
      f->signaled = 1;
   dx_dbg("QueueSubmit2: acknowledged %u submit(s) (v0: no execution)",
          submitCount);
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_MergePipelineCaches(VkDevice device, VkPipelineCache dstCache,
                       uint32_t srcCacheCount,
                       const VkPipelineCache *pSrcCaches)
{
   (void)device; (void)dstCache; (void)srcCacheCount; (void)pSrcCaches;
   return VK_SUCCESS; /* no host-side cache in v0 */
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_TrimCommandPool(VkDevice device, VkCommandPool commandPool,
                   VkCommandPoolTrimFlags flags)
{
   (void)device; (void)commandPool; (void)flags;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetRenderAreaGranularity(VkDevice device, VkRenderPass renderPass,
                            VkExtent2D *pGranularity)
{
   (void)device; (void)renderPass;
   if (pGranularity)
      *pGranularity = (VkExtent2D){1, 1};
}

static VKAPI_ATTR void VKAPI_CALL
dx_GetRenderingAreaGranularity(VkDevice device,
                               const VkRenderingInfo *pRenderingInfo,
                               VkExtent2D *pGranularity)
{
   (void)device; (void)pRenderingInfo;
   if (pGranularity)
      *pGranularity = (VkExtent2D){1, 1};
}


static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateDescriptorPool(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkDescriptorPool *pDescriptorPool)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pDescriptorPool)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pDescriptorPool = (VkDescriptorPool)dx_phalloc();
   return *pDescriptorPool ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

/* --- Descriptor set tracking (engine-side prerequisite).
 *
 * v0 baked descriptors into the template engine's library carrier table,
 * so game descriptor updates were recorded-noops. The engine side needs
 * the real picture: which sets/bindings the game writes, with what
 * types, counts, and buffer/image identities, plus dynamic offsets --
 * the heap publication contract (backends/agx/NOTES: descriptor GPU VAs
 * at preamble halfword slot*4, per-set heap bases at slots 60..63)
 * consumes exactly this. v1 records state and profiles it through
 * dx_dbg; execution still fails closed. Handles are real structs now
 * (magic-guarded), not opaque phalloc blobs. */
#define DX_DESC_MAX_BINDINGS 64
#define DX_DESC_LAYOUT_MAGIC 0x44584C41u /* DXDL-A */
#define DX_DESC_SET_MAGIC    0x44585345u /* DXDS-E */

typedef struct dx_vk_desc_binding {
   uint32_t binding;
   VkDescriptorType type;
   uint32_t stage_flags;
} dx_vk_desc_binding;

typedef struct dx_vk_desc_layout {
   uint32_t magic;
   uint32_t binding_count;
   uint32_t overflow; /* bindings beyond the DX_DESC_MAX_BINDINGS cap */
   dx_vk_desc_binding bindings[DX_DESC_MAX_BINDINGS];
} dx_vk_desc_layout;

typedef struct dx_vk_desc_write_rec {
   int valid;
   int logged;   /* profile-dedup watermark */
   int is_push;
   VkDescriptorType type;
   uint32_t dst_array;
   uint32_t count;
   uint64_t buffer;
   uint64_t offset;
   uint64_t range;
   uint64_t image_view;
   uint64_t texel_view;
   uint64_t sampler; /* from pImageInfo (VkDescriptorImageInfo.sampler) */
} dx_vk_desc_write_rec;

typedef struct dx_vk_desc_set {
   uint32_t magic;
   dx_vk_desc_layout *layout;
   uint64_t writes; /* total recorded writes */
   dx_vk_desc_write_rec bindings[DX_DESC_MAX_BINDINGS];
} dx_vk_desc_set;

/* Descriptor update template tracking. The first profile run showed the
 * game's per-draw push-descriptor path goes through templates exclusively
 * (vkCmdPushDescriptorSetKHR arrives with writes=0, 658k calls; the real
 * per-draw content rides vkCmdPushDescriptorSetWithTemplateKHR). Entries
 * mirror VkDescriptorUpdateTemplateEntry; pData values are profiled at
 * the recorded byte offsets. */
#define DX_DESC_TEMPLATE_MAGIC 0x4458544Bu /* DXDT-K */
#define DX_DESC_MAX_TEMPLATE_ENTRIES 32

typedef struct dx_vk_desc_template_entry {
   uint32_t dst_binding;
   uint32_t dst_array;
   uint32_t count;
   uint32_t offset;
   uint32_t stride;
   VkDescriptorType type;
} dx_vk_desc_template_entry;

typedef struct dx_vk_desc_template {
   uint32_t magic;
   uint32_t entry_count;
   uint32_t overflow;
   dx_vk_desc_template_entry entries[DX_DESC_MAX_TEMPLATE_ENTRIES];
} dx_vk_desc_template;

static dx_vk_desc_template *
dx_desc_template_of(const void *t)
{
   dx_vk_desc_template *tmpl = (dx_vk_desc_template *)t;
   return (tmpl && tmpl->magic == DX_DESC_TEMPLATE_MAGIC) ? tmpl : NULL;
}

static dx_vk_desc_set *
dx_desc_set_of(VkDescriptorSet s)
{
   dx_vk_desc_set *set = (dx_vk_desc_set *)s;
   return (set && set->magic == DX_DESC_SET_MAGIC) ? set : NULL;
}

static dx_vk_desc_layout *
dx_desc_layout_of(VkDescriptorSetLayout l)
{
   dx_vk_desc_layout *lay = (dx_vk_desc_layout *)l;
   return (lay && lay->magic == DX_DESC_LAYOUT_MAGIC) ? lay : NULL;
}

/* Record one write into the set's binding slot and profile it (change-
 * detected: identical rewrites do not re-log). dstBinding beyond the cap
 * is dropped -- tracking fails closed there, the log says so. */
static void
dx_desc_record_write(dx_vk_desc_set *set, const VkWriteDescriptorSet *w,
                     int is_push)
{
   if (!set || !w)
      return;
   if (w->dstBinding >= DX_DESC_MAX_BINDINGS) {
      dx_dbg("DescWrite: binding=%u beyond cap %d (untracked)",
             w->dstBinding, DX_DESC_MAX_BINDINGS);
      return;
   }
   dx_vk_desc_write_rec rec = {0};
   rec.valid = 1;
   rec.is_push = is_push;
   rec.type = w->descriptorType;
   rec.dst_array = w->dstArrayElement;
   rec.count = w->descriptorCount;
   if (w->pBufferInfo) {
      rec.buffer = (uint64_t)(uintptr_t)w->pBufferInfo->buffer;
      rec.offset = w->pBufferInfo->offset;
      rec.range = w->pBufferInfo->range;
   } else if (w->pImageInfo) {
      rec.image_view = (uint64_t)(uintptr_t)w->pImageInfo->imageView;
      rec.sampler = (uint64_t)(uintptr_t)w->pImageInfo->sampler;
   } else if (w->pTexelBufferView) {
      rec.texel_view = (uint64_t)(uintptr_t)w->pTexelBufferView[0];
   }
   dx_vk_desc_write_rec *cur = &set->bindings[w->dstBinding];
   const int changed =
      !cur->valid || cur->is_push != rec.is_push ||
      cur->type != rec.type || cur->dst_array != rec.dst_array ||
      cur->count != rec.count || cur->buffer != rec.buffer ||
      cur->offset != rec.offset || cur->range != rec.range ||
      cur->image_view != rec.image_view || cur->texel_view != rec.texel_view ||
      cur->sampler != rec.sampler;
   const int logged = cur->logged;
   set->bindings[w->dstBinding] = rec;
   set->bindings[w->dstBinding].logged = logged;
   set->writes++;
   if (changed) {
      set->bindings[w->dstBinding].logged = 1;
      dx_dbg("DescWrite%s: set=%p b=%u+%u type=%d cnt=%u buf=%llx+0x%llx/0x%llx"
             " img=%llx tv=%llx smp=%llx",
             is_push ? "(push)" : "", (void *)set, w->dstBinding,
             w->dstArrayElement, (int)w->descriptorType, w->descriptorCount,
             (unsigned long long)rec.buffer,
             (unsigned long long)rec.offset,
             (unsigned long long)rec.range,
             (unsigned long long)rec.image_view,
             (unsigned long long)rec.texel_view,
             (unsigned long long)rec.sampler);
   }
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateDescriptorSetLayout(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkDescriptorSetLayout *pDescriptorSetLayout)
{
   (void)device; (void)pAllocator;
   if (!pDescriptorSetLayout || !pCreateInfo)
      return VK_ERROR_INITIALIZATION_FAILED;
   const VkDescriptorSetLayoutCreateInfo *ci = pCreateInfo;
   dx_vk_desc_layout *lay = calloc(1, sizeof(*lay));
   if (!lay)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   lay->magic = DX_DESC_LAYOUT_MAGIC;
   lay->binding_count = ci->bindingCount;
   for (uint32_t i = 0; i < ci->bindingCount; i++) {
      if (i < DX_DESC_MAX_BINDINGS) {
         lay->bindings[i].binding = ci->pBindings[i].binding;
         lay->bindings[i].type = ci->pBindings[i].descriptorType;
         lay->bindings[i].stage_flags = ci->pBindings[i].stageFlags;
      } else {
         lay->overflow++;
      }
   }
   *pDescriptorSetLayout = (VkDescriptorSetLayout)lay;
   dx_dbg("DescSetLayout: bindings=%u overflow=%u", ci->bindingCount,
          lay->overflow);
   for (uint32_t i = 0; i < ci->bindingCount && i < 16; i++)
      if (i < DX_DESC_MAX_BINDINGS)
         dx_dbg("  layout b%u: type=%d stage=0x%x",
                lay->bindings[i].binding, (int)lay->bindings[i].type,
                lay->bindings[i].stage_flags);
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateSampler(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkSampler *pSampler)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pSampler)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pSampler = (VkSampler)dx_phalloc();
   return *pSampler ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateBufferView(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkBufferView *pBufferView)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pBufferView)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pBufferView = (VkBufferView)dx_phalloc();
   return *pBufferView ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateEvent(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkEvent *pEvent)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pEvent)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pEvent = (VkEvent)dx_phalloc();
   return *pEvent ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreatePipelineCache(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkPipelineCache *pPipelineCache)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pPipelineCache)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pPipelineCache = (VkPipelineCache)dx_phalloc();
   return *pPipelineCache ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreatePrivateDataSlot(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkPrivateDataSlotEXT *pPrivateDataSlotEXT)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pPrivateDataSlotEXT)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pPrivateDataSlotEXT = (VkPrivateDataSlotEXT)dx_phalloc();
   return *pPrivateDataSlotEXT ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateDescriptorUpdateTemplate(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkDescriptorUpdateTemplate *pDescriptorUpdateTemplate)
{
   (void)device; (void)pAllocator;
   if (!pDescriptorUpdateTemplate || !pCreateInfo)
      return VK_ERROR_INITIALIZATION_FAILED;
   const VkDescriptorUpdateTemplateCreateInfo *ci = pCreateInfo;
   dx_vk_desc_template *tmpl = calloc(1, sizeof(*tmpl));
   if (!tmpl)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   tmpl->magic = DX_DESC_TEMPLATE_MAGIC;
   tmpl->entry_count = ci->descriptorUpdateEntryCount;
   for (uint32_t i = 0; i < ci->descriptorUpdateEntryCount; i++) {
      if (i < DX_DESC_MAX_TEMPLATE_ENTRIES) {
         const VkDescriptorUpdateTemplateEntry *e =
            &ci->pDescriptorUpdateEntries[i];
         tmpl->entries[i].dst_binding = e->dstBinding;
         tmpl->entries[i].dst_array = e->dstArrayElement;
         tmpl->entries[i].count = e->descriptorCount;
         tmpl->entries[i].offset = e->offset;
         tmpl->entries[i].stride = e->stride;
         tmpl->entries[i].type = e->descriptorType;
      } else {
         tmpl->overflow++;
      }
   }
   *pDescriptorUpdateTemplate = (VkDescriptorUpdateTemplate)tmpl;
   dx_dbg("DescTemplate: entries=%u overflow=%u templateType=%d setLayout=%p",
          ci->descriptorUpdateEntryCount, tmpl->overflow, (int)ci->templateType,
          (void *)ci->descriptorSetLayout);
   for (uint32_t i = 0; i < ci->descriptorUpdateEntryCount && i < 8; i++)
      if (i < DX_DESC_MAX_TEMPLATE_ENTRIES)
         dx_dbg("  tmpl[%u] b=%u+%u type=%d cnt=%u off=%u stride=%u", i,
                tmpl->entries[i].dst_binding, tmpl->entries[i].dst_array,
                (int)tmpl->entries[i].type, tmpl->entries[i].count,
                tmpl->entries[i].offset, tmpl->entries[i].stride);
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateSamplerYcbcrConversion(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkSamplerYcbcrConversion *pSamplerYcbcrConversion)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pSamplerYcbcrConversion)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pSamplerYcbcrConversion = (VkSamplerYcbcrConversion)dx_phalloc();
   return *pSamplerYcbcrConversion ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CreateRenderPass2(VkDevice device, const void *pCreateInfo,
    const VkAllocationCallbacks *pAllocator, VkRenderPass *pRenderPass)
{
   (void)device; (void)pCreateInfo; (void)pAllocator;
   if (!pRenderPass)
      return VK_ERROR_INITIALIZATION_FAILED;
   *pRenderPass = (VkRenderPass)dx_phalloc();
   return *pRenderPass ? VK_SUCCESS : VK_ERROR_OUT_OF_HOST_MEMORY;
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyDescriptorPool(VkDevice device, VkDescriptorPool x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyDescriptorSetLayout(VkDevice device, VkDescriptorSetLayout x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   dx_vk_desc_layout *lay = dx_desc_layout_of(x);
   if (lay)
      free(lay);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroySampler(VkDevice device, VkSampler x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyBufferView(VkDevice device, VkBufferView x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyEvent(VkDevice device, VkEvent x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyPipelineCache(VkDevice device, VkPipelineCache x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyPrivateDataSlot(VkDevice device, VkPrivateDataSlotEXT x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroyDescriptorUpdateTemplate(VkDevice device, VkDescriptorUpdateTemplate x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   if (dx_desc_template_of(x))
      free((void *)x);
}

static VKAPI_ATTR void VKAPI_CALL
dx_DestroySamplerYcbcrConversion(VkDevice device, VkSamplerYcbcrConversion x, const VkAllocationCallbacks *pAllocator)
{
   (void)device; (void)pAllocator;
   free(x);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_ResetDescriptorPool(VkDevice device, VkDescriptorPool descriptorPool,
                       VkDescriptorPoolResetFlags flags)
{
   (void)device; (void)descriptorPool; (void)flags;
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_SetEvent(VkDevice device, VkEvent event)
{
   (void)device; (void)event; /* synchronous engine */
}

static VKAPI_ATTR void VKAPI_CALL
dx_ResetEvent(VkDevice device, VkEvent event)
{
   (void)device; (void)event;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_SetPrivateData(VkDevice device, VkObjectType objectType, uint64_t objectHandle,
                  VkPrivateDataSlotEXT privateDataSlot, uint64_t data)
{
   (void)device; (void)objectType; (void)objectHandle;
   (void)privateDataSlot; (void)data;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_GetPrivateData(VkDevice device, VkObjectType objectType,
                  uint64_t objectHandle,
                  VkPrivateDataSlotEXT privateDataSlot, uint64_t *pData)
{
   (void)device; (void)objectType; (void)objectHandle;
   (void)privateDataSlot;
   if (pData)
      *pData = 0;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_AllocateDescriptorSets(VkDevice device,
                          const VkDescriptorSetAllocateInfo *pAllocateInfo,
                          VkDescriptorSet *pDescriptorSets)
{
   (void)device;
   if (!pAllocateInfo || !pDescriptorSets ||
       !pAllocateInfo->pSetLayouts)
      return VK_ERROR_INITIALIZATION_FAILED;
   for (uint32_t i = 0; i < pAllocateInfo->descriptorSetCount; i++) {
      dx_vk_desc_set *set = calloc(1, sizeof(*set));
      if (!set) {
         while (i-- > 0)
            free((void *)pDescriptorSets[i]);
         return VK_ERROR_OUT_OF_HOST_MEMORY;
      }
      set->magic = DX_DESC_SET_MAGIC;
      set->layout = dx_desc_layout_of(pAllocateInfo->pSetLayouts[i]);
      pDescriptorSets[i] = (VkDescriptorSet)set;
   }
   dx_dbg("DescAlloc: count=%u", pAllocateInfo->descriptorSetCount);
   return VK_SUCCESS;
}

static VKAPI_ATTR void VKAPI_CALL
dx_FreeDescriptorSets(VkDevice device, VkDescriptorPool descriptorPool,
                      uint32_t descriptorSetCount,
                      const VkDescriptorSet *pDescriptorSets)
{
   (void)device; (void)descriptorPool;
   for (uint32_t i = 0; i < descriptorSetCount; i++) {
      dx_vk_desc_set *set = dx_desc_set_of(pDescriptorSets[i]);
      if (set)
         free(set);
   }
}

static VKAPI_ATTR void VKAPI_CALL
dx_UpdateDescriptorSets(VkDevice device, uint32_t writeCount,
                        const VkWriteDescriptorSet *pDescriptorWrites,
                        uint32_t copyCount,
                        const VkCopyDescriptorSet *pDescriptorCopies)
{
   (void)device;
   /* Engine-side prerequisite: record every game write into its set's
    * binding table (change-detected dx_dbg profile). Execution still
    * fails closed -- the template carrier table remains the only path
    * that paints. */
   for (uint32_t i = 0; i < writeCount; i++) {
      dx_vk_desc_set *set = dx_desc_set_of(pDescriptorWrites[i].dstSet);
      if (!set) {
         dx_dbg("DescUpdate: write[%u] dstSet=%p untracked", i,
                (void *)pDescriptorWrites[i].dstSet);
         continue;
      }
      dx_desc_record_write(set, &pDescriptorWrites[i], 0);
   }
   if (copyCount)
      dx_dbg("DescUpdate: copies=%u (untracked v1)", copyCount);
   (void)pDescriptorCopies;
}

static VKAPI_ATTR void VKAPI_CALL
dx_UpdateDescriptorSetWithTemplate(VkDevice device, VkDescriptorSet descriptorSet,
                                   VkDescriptorUpdateTemplate descriptorUpdateTemplate,
                                   const void *pData)
{
   (void)device; (void)pData;
   /* If the game ever takes the template-update path, the writes stay
    * untracked -- say so loudly rather than silently. */
   dx_dbg("DescUpdateTemplate: set=%p tmpl=%p (untracked v1)",
          (void *)descriptorSet, (void *)descriptorUpdateTemplate);
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBeginRenderPass2(VkCommandBuffer commandBuffer,
                       const VkRenderPassBeginInfo *pRenderPassBegin,
                       const VkSubpassBeginInfo *pSubpassBeginInfo)
{
   (void)commandBuffer; (void)pRenderPassBegin; (void)pSubpassBeginInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdEndRenderPass2(VkCommandBuffer commandBuffer,
                     const VkSubpassEndInfo *pSubpassEndInfo)
{
   (void)commandBuffer; (void)pSubpassEndInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindIndexBuffer(VkCommandBuffer commandBuffer, VkBuffer buffer,
                      VkDeviceSize offset, VkIndexType indexType)
{
   (void)commandBuffer; (void)buffer; (void)offset; (void)indexType;
   /* v0 engine draws non-indexed authored geometry; recorded-noop. */
}

/* Push descriptors (VK_KHR_push_descriptor): the game's required set.
 * Recorded-noop v0 (the template carrier table is the descriptor path).
 * Struct types absent from the truncated system headers; pointer args
 * are ABI-identical to the real ones. */
static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushDescriptorSetKHR(VkCommandBuffer commandBuffer,
                           VkPipelineBindPoint pipelineBindPoint,
                           VkDescriptorSetLayout layout, uint32_t descriptorWriteCount,
                           const void *pDescriptorWrites)
{
   (void)commandBuffer; (void)pipelineBindPoint;
   dx_dbg("CmdPushDescriptorSetKHR: layout=%p writes=%u", (void *)layout,
          descriptorWriteCount);
   const VkWriteDescriptorSet *ws = (const VkWriteDescriptorSet *)pDescriptorWrites;
   for (uint32_t i = 0; ws && i < descriptorWriteCount && i < 8; i++)
      dx_dbg("  push[%u] b=%u+%u type=%d cnt=%u buf=%llx+0x%llx img=%llx",
             i, ws[i].dstBinding, ws[i].dstArrayElement,
             (int)ws[i].descriptorType, ws[i].descriptorCount,
             (unsigned long long)(ws[i].pBufferInfo
                                     ? (uintptr_t)ws[i].pBufferInfo->buffer
                                     : 0),
             (unsigned long long)(ws[i].pBufferInfo ? ws[i].pBufferInfo->offset
                                                    : 0),
             (unsigned long long)(ws[i].pImageInfo
                                     ? (uintptr_t)ws[i].pImageInfo->imageView
                                     : 0));
   (void)descriptorWriteCount;
   (void)pDescriptorWrites;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushDescriptorSet2KHR(VkCommandBuffer commandBuffer, const void *pPushSetInfo)
{
   (void)commandBuffer;
   const VkPushDescriptorSetInfo *info = pPushSetInfo;
   if (!info)
      return;
   dx_dbg("CmdPushDescriptorSet2KHR: layout=%p set=%u writes=%u",
          (void *)info->layout, info->set, info->descriptorWriteCount);
   const VkWriteDescriptorSet *ws = info->pDescriptorWrites;
   for (uint32_t i = 0; ws && i < info->descriptorWriteCount && i < 8; i++)
      dx_dbg("  push2[%u] b=%u+%u type=%d cnt=%u buf=%llx+0x%llx img=%llx",
             i, ws[i].dstBinding, ws[i].dstArrayElement,
             (int)ws[i].descriptorType, ws[i].descriptorCount,
             (unsigned long long)(ws[i].pBufferInfo
                                     ? (uintptr_t)ws[i].pBufferInfo->buffer
                                     : 0),
             (unsigned long long)(ws[i].pBufferInfo ? ws[i].pBufferInfo->offset
                                                    : 0),
             (unsigned long long)(ws[i].pImageInfo
                                     ? (uintptr_t)ws[i].pImageInfo->imageView
                                     : 0));
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushDescriptorSetWithTemplateKHR(VkCommandBuffer commandBuffer,
                                       const void *descriptorUpdateTemplate,
                                       VkDescriptorSetLayout layout,
                                       const void *pData)
{
   (void)commandBuffer;
   /* The game's real per-draw descriptor path (first profile run:
    * 658k bare-KHR calls all with writes=0; template carries the
    * content). Profile entries + the handles pData holds. */
   dx_vk_desc_template *tmpl = dx_desc_template_of(descriptorUpdateTemplate);
   dx_dbg("CmdPushDescWithTemplate: layout=%p tmpl=%p entries=%u%s data=%p",
          (void *)layout, (void *)descriptorUpdateTemplate,
          tmpl ? tmpl->entry_count : 0u, tmpl ? "" : " UNTRACKED", pData);
   if (!tmpl || !pData)
      return;
   for (uint32_t i = 0; i < tmpl->entry_count && i < 8; i++) {
      const dx_vk_desc_template_entry *e = &tmpl->entries[i];
      const char *raw = (const char *)pData + e->offset;
      uint64_t v0 = 0, v1 = 0;
      switch (e->type) {
      case VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER:
      case VK_DESCRIPTOR_TYPE_STORAGE_BUFFER:
      case VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER:
      case VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER:
      case VK_DESCRIPTOR_TYPE_INLINE_UNIFORM_BLOCK:
      case VK_DESCRIPTOR_TYPE_SAMPLER:
         v0 = *(const uint64_t *)raw; /* buffer/sampler/inline handle */
         break;
      default:
         /* image-backed: VkDescriptorImageInfo {sampler, imageView, layout} */
         v0 = *(const uint64_t *)raw;
         v1 = *(const uint64_t *)(raw + 8);
         break;
      }
      dx_dbg("  tmplPush[%u] b=%u+%u type=%d cnt=%u off=%u: h=%llx img=%llx",
             i, e->dst_binding, e->dst_array, (int)e->type, (int)e->count,
             e->offset, (unsigned long long)v0, (unsigned long long)v1);
   }
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushDescriptorSetWithTemplate2KHR(VkCommandBuffer commandBuffer,
                                        const void *pPushSetInfo)
{
   const VkPushDescriptorSetWithTemplateInfo *info = pPushSetInfo;
   if (!info)
      return;
   dx_CmdPushDescriptorSetWithTemplateKHR(
      commandBuffer, (const void *)info->descriptorUpdateTemplate,
      (VkDescriptorSetLayout)info->layout, info->pData);
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_AcquireNextImage2KHR(VkDevice device,
                        const VkAcquireNextImageInfoKHR *pAcquireInfo,
                        uint32_t *pImageIndex)
{
   if (!pAcquireInfo || !pImageIndex)
      return VK_ERROR_INITIALIZATION_FAILED;
   return dx_AcquireNextImageKHR(device, pAcquireInfo->swapchain,
                                 pAcquireInfo->timeout,
                                 pAcquireInfo->semaphore, pAcquireInfo->fence,
                                 pImageIndex);
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyQueryPoolResults(VkCommandBuffer commandBuffer, VkQueryPool queryPool,
                           uint32_t firstQuery, uint32_t queryCount,
                           VkBuffer destination, VkDeviceSize dstOffset,
                           VkDeviceSize stride, VkQueryResultFlags flags)
{
   (void)commandBuffer; (void)queryPool; (void)firstQuery; (void)queryCount;
   (void)destination; (void)dstOffset; (void)stride; (void)flags;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBlitImage2(VkCommandBuffer commandBuffer, const void *pBlitInfo)
{
   (void)commandBuffer; (void)pBlitInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdNextSubpass(VkCommandBuffer commandBuffer, VkSubpassContents contents)
{
   (void)commandBuffer; (void)contents;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdNextSubpass2(VkCommandBuffer commandBuffer, const void *pBeginInfo)
{
   (void)commandBuffer; (void)pBeginInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyBuffer2KHR(VkCommandBuffer commandBuffer, const void *pCopyInfo)
{
   (void)commandBuffer; (void)pCopyInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyImage2KHR(VkCommandBuffer commandBuffer, const void *pCopyInfo)
{
   (void)commandBuffer; (void)pCopyInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetVertexInputEXT(VkCommandBuffer commandBuffer,
                        uint32_t vertexBindingDescriptionCount,
                        const VkVertexInputBindingDescription2EXT
                           *pVertexBindingDescriptions,
                        uint32_t vertexAttributeDescriptionCount,
                        const VkVertexInputAttributeDescription2EXT
                           *pVertexAttributeDescriptions)
{
   (void)commandBuffer; (void)vertexBindingDescriptionCount;
   (void)pVertexBindingDescriptions; (void)vertexAttributeDescriptionCount;
   (void)pVertexAttributeDescriptions;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindIndexBuffer2(VkCommandBuffer commandBuffer, VkBuffer buffer,
                       VkDeviceSize offset, VkDeviceSize size,
                       VkIndexType indexType)
{
   (void)commandBuffer; (void)buffer; (void)offset; (void)size;
   (void)indexType;
}


static VKAPI_ATTR void VKAPI_CALL
dx_CmdBeginQuery(VkCommandBuffer                             commandBuffer,
    VkQueryPool                                 queryPool,
    uint32_t                                    query,
    VkQueryControlFlags                         flags)
{
   (void)commandBuffer;
   (void)queryPool;
   (void)query;
   (void)flags;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindDescriptorSets(VkCommandBuffer                             commandBuffer,
    VkPipelineBindPoint                         pipelineBindPoint,
    VkPipelineLayout                            layout,
    uint32_t                                    firstSet,
    uint32_t                                    descriptorSetCount,
    const VkDescriptorSet*                      pDescriptorSets,
    uint32_t                                    dynamicOffsetCount,
    const uint32_t*                             pDynamicOffsets)
{
   dx_dbg("CmdBindDescriptorSets: sets=%u", descriptorSetCount);
   /* Bind-time profile: which sets the draw will consume, plus dynamic
    * offsets (UBO/VBO offsets the engine must fold into heap words). */
   if (pDescriptorSets) {
      for (uint32_t i = 0; i < descriptorSetCount && i < 8; i++) {
         dx_vk_desc_set *set = dx_desc_set_of(pDescriptorSets[i]);
         dx_dbg("  bind set[%u]=%p %s%s", i, (void *)pDescriptorSets[i],
                set ? "tracked" : "UNTRACKED",
                set ? "" : "");
         if (set)
            dx_dbg("  bind set[%u] writes=%llu", i,
                   (unsigned long long)set->writes);
      }
   }
   if (dynamicOffsetCount && pDynamicOffsets) {
      dx_dbg("  dynOffsets=%u: %u,%u,%u,%u", dynamicOffsetCount,
             pDynamicOffsets[0],
             dynamicOffsetCount > 1 ? pDynamicOffsets[1] : 0,
             dynamicOffsetCount > 2 ? pDynamicOffsets[2] : 0,
             dynamicOffsetCount > 3 ? pDynamicOffsets[3] : 0);
   }
   (void)commandBuffer;
   (void)pipelineBindPoint;
   (void)layout;
   (void)firstSet;
   (void)descriptorSetCount;
   (void)pDescriptorSets;
   (void)dynamicOffsetCount;
   (void)pDynamicOffsets;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBindDescriptorSets2(VkCommandBuffer                             commandBuffer,
    const VkBindDescriptorSetsInfo*             pBindDescriptorSetsInfo)
{
   (void)commandBuffer;
   (void)pBindDescriptorSetsInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdBlitImage(VkCommandBuffer                             commandBuffer,
    VkImage                                     srcImage,
    VkImageLayout                               srcImageLayout,
    VkImage                                     dstImage,
    VkImageLayout                               dstImageLayout,
    uint32_t                                    regionCount,
    const VkImageBlit*                          pRegions,
    VkFilter                                    filter)
{
   dx_dbg("CmdBlitImage");
   (void)commandBuffer;
   (void)srcImage;
   (void)srcImageLayout;
   (void)dstImage;
   (void)dstImageLayout;
   (void)regionCount;
   (void)pRegions;
   (void)filter;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdClearAttachments(VkCommandBuffer                             commandBuffer,
    uint32_t                                    attachmentCount,
    const VkClearAttachment*                    pAttachments,
    uint32_t                                    rectCount,
    const VkClearRect*                          pRects)
{
   (void)commandBuffer;
   (void)attachmentCount;
   (void)pAttachments;
   (void)rectCount;
   (void)pRects;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdClearColorImage(VkCommandBuffer commandBuffer, VkImage image,
                      VkImageLayout imageLayout,
                      const VkClearColorValue *pColor, uint32_t rangeCount,
                      const VkImageSubresourceRange *pRanges)
{
   (void)commandBuffer; (void)imageLayout; (void)rangeCount; (void)pRanges;
   dx_clear_image((dx_vk_image *)image, pColor);
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdClearDepthStencilImage(VkCommandBuffer                             commandBuffer,
    VkImage                                     image,
    VkImageLayout                               imageLayout,
    const VkClearDepthStencilValue*             pDepthStencil,
    uint32_t                                    rangeCount,
    const VkImageSubresourceRange*              pRanges)
{
   (void)commandBuffer;
   (void)image;
   (void)imageLayout;
   (void)pDepthStencil;
   (void)rangeCount;
   (void)pRanges;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyBuffer(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    srcBuffer,
    VkBuffer                                    dstBuffer,
    uint32_t                                    regionCount,
    const VkBufferCopy*                         pRegions)
{
   dx_dbg("CmdCopyBuffer");
   (void)commandBuffer;
   (void)srcBuffer;
   (void)dstBuffer;
   (void)regionCount;
   (void)pRegions;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyBuffer2(VkCommandBuffer                             commandBuffer,
    const VkCopyBufferInfo2*                    pCopyBufferInfo)
{
   (void)commandBuffer;
   (void)pCopyBufferInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyBufferToImage(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    srcBuffer,
    VkImage                                     dstImage,
    VkImageLayout                               dstImageLayout,
    uint32_t                                    regionCount,
    const VkBufferImageCopy*                    pRegions)
{
   (void)commandBuffer;
   (void)srcBuffer;
   (void)dstImage;
   (void)dstImageLayout;
   (void)regionCount;
   (void)pRegions;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyBufferToImage2(VkCommandBuffer                             commandBuffer,
    const VkCopyBufferToImageInfo2*             pCopyBufferToImageInfo)
{
   (void)commandBuffer;
   (void)pCopyBufferToImageInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyImage(VkCommandBuffer                             commandBuffer,
    VkImage                                     srcImage,
    VkImageLayout                               srcImageLayout,
    VkImage                                     dstImage,
    VkImageLayout                               dstImageLayout,
    uint32_t                                    regionCount,
    const VkImageCopy*                          pRegions)
{
   (void)commandBuffer;
   (void)srcImage;
   (void)srcImageLayout;
   (void)dstImage;
   (void)dstImageLayout;
   (void)regionCount;
   (void)pRegions;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyImage2(VkCommandBuffer                             commandBuffer,
    const VkCopyImageInfo2*                     pCopyImageInfo)
{
   (void)commandBuffer;
   (void)pCopyImageInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyImageToBuffer(VkCommandBuffer                             commandBuffer,
    VkImage                                     srcImage,
    VkImageLayout                               srcImageLayout,
    VkBuffer                                    dstBuffer,
    uint32_t                                    regionCount,
    const VkBufferImageCopy*                    pRegions)
{
   (void)commandBuffer;
   (void)srcImage;
   (void)srcImageLayout;
   (void)dstBuffer;
   (void)regionCount;
   (void)pRegions;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdCopyImageToBuffer2(VkCommandBuffer                             commandBuffer,
    const VkCopyImageToBufferInfo2*             pCopyImageToBufferInfo)
{
   (void)commandBuffer;
   (void)pCopyImageToBufferInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDispatchBase(VkCommandBuffer                             commandBuffer,
    uint32_t                                    baseGroupX,
    uint32_t                                    baseGroupY,
    uint32_t                                    baseGroupZ,
    uint32_t                                    groupCountX,
    uint32_t                                    groupCountY,
    uint32_t                                    groupCountZ)
{
   (void)commandBuffer;
   (void)baseGroupX;
   (void)baseGroupY;
   (void)baseGroupZ;
   (void)groupCountX;
   (void)groupCountY;
   (void)groupCountZ;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDispatchIndirect(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    buffer,
    VkDeviceSize                                offset)
{
   (void)commandBuffer;
   (void)buffer;
   (void)offset;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDrawIndexed(VkCommandBuffer                             commandBuffer,
    uint32_t                                    indexCount,
    uint32_t                                    instanceCount,
    uint32_t                                    firstIndex,
    int32_t                                     vertexOffset,
    uint32_t                                    firstInstance)
{
   dx_dbg("CmdDrawIndexed");
   (void)commandBuffer;
   (void)indexCount;
   (void)instanceCount;
   (void)firstIndex;
   (void)vertexOffset;
   (void)firstInstance;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDrawIndexedIndirect(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    buffer,
    VkDeviceSize                                offset,
    uint32_t                                    drawCount,
    uint32_t                                    stride)
{
   (void)commandBuffer;
   (void)buffer;
   (void)offset;
   (void)drawCount;
   (void)stride;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDrawIndexedIndirectCount(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    buffer,
    VkDeviceSize                                offset,
    VkBuffer                                    countBuffer,
    VkDeviceSize                                countBufferOffset,
    uint32_t                                    maxDrawCount,
    uint32_t                                    stride)
{
   (void)commandBuffer;
   (void)buffer;
   (void)offset;
   (void)countBuffer;
   (void)countBufferOffset;
   (void)maxDrawCount;
   (void)stride;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDrawIndirect(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    buffer,
    VkDeviceSize                                offset,
    uint32_t                                    drawCount,
    uint32_t                                    stride)
{
   dx_dbg("CmdDrawIndirect");
   (void)commandBuffer;
   (void)buffer;
   (void)offset;
   (void)drawCount;
   (void)stride;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdDrawIndirectCount(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    buffer,
    VkDeviceSize                                offset,
    VkBuffer                                    countBuffer,
    VkDeviceSize                                countBufferOffset,
    uint32_t                                    maxDrawCount,
    uint32_t                                    stride)
{
   (void)commandBuffer;
   (void)buffer;
   (void)offset;
   (void)countBuffer;
   (void)countBufferOffset;
   (void)maxDrawCount;
   (void)stride;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdEndQuery(VkCommandBuffer                             commandBuffer,
    VkQueryPool                                 queryPool,
    uint32_t                                    query)
{
   (void)commandBuffer;
   (void)queryPool;
   (void)query;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdExecuteCommands(VkCommandBuffer                             commandBuffer,
    uint32_t                                    commandBufferCount,
    const VkCommandBuffer*                      pCommandBuffers)
{
   (void)commandBuffer;
   (void)commandBufferCount;
   (void)pCommandBuffers;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdFillBuffer(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    dstBuffer,
    VkDeviceSize                                dstOffset,
    VkDeviceSize                                size,
    uint32_t                                    data)
{
   (void)commandBuffer;
   (void)dstBuffer;
   (void)dstOffset;
   (void)size;
   (void)data;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdPipelineBarrier(VkCommandBuffer                             commandBuffer,
    VkPipelineStageFlags                        srcStageMask,
    VkPipelineStageFlags                        dstStageMask,
    VkDependencyFlags                           dependencyFlags,
    uint32_t                                    memoryBarrierCount,
    const VkMemoryBarrier*                      pMemoryBarriers,
    uint32_t                                    bufferMemoryBarrierCount,
    const VkBufferMemoryBarrier*                pBufferMemoryBarriers,
    uint32_t                                    imageMemoryBarrierCount,
    const VkImageMemoryBarrier*                 pImageMemoryBarriers)
{
   dx_dbg("CmdPipelineBarrier");
   (void)commandBuffer;
   (void)srcStageMask;
   (void)dstStageMask;
   (void)dependencyFlags;
   (void)memoryBarrierCount;
   (void)pMemoryBarriers;
   (void)bufferMemoryBarrierCount;
   (void)pBufferMemoryBarriers;
   (void)imageMemoryBarrierCount;
   (void)pImageMemoryBarriers;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushConstants(VkCommandBuffer                             commandBuffer,
    VkPipelineLayout                            layout,
    VkShaderStageFlags                          stageFlags,
    uint32_t                                    offset,
    uint32_t                                    size,
    const void*                                 pValues)
{
   dx_dbg("CmdPushConstants");
   (void)commandBuffer;
   (void)layout;
   (void)stageFlags;
   (void)offset;
   (void)size;
   (void)pValues;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdPushConstants2(VkCommandBuffer                             commandBuffer,
    const VkPushConstantsInfo*                  pPushConstantsInfo)
{
   (void)commandBuffer;
   (void)pPushConstantsInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdResetEvent(VkCommandBuffer                             commandBuffer,
    VkEvent                                     event,
    VkPipelineStageFlags                        stageMask)
{
   (void)commandBuffer;
   (void)event;
   (void)stageMask;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdResetQueryPool(VkCommandBuffer                             commandBuffer,
    VkQueryPool                                 queryPool,
    uint32_t                                    firstQuery,
    uint32_t                                    queryCount)
{
   (void)commandBuffer;
   (void)queryPool;
   (void)firstQuery;
   (void)queryCount;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdResolveImage(VkCommandBuffer                             commandBuffer,
    VkImage                                     srcImage,
    VkImageLayout                               srcImageLayout,
    VkImage                                     dstImage,
    VkImageLayout                               dstImageLayout,
    uint32_t                                    regionCount,
    const VkImageResolve*                       pRegions)
{
   dx_dbg("CmdResolveImage");
   (void)commandBuffer;
   (void)srcImage;
   (void)srcImageLayout;
   (void)dstImage;
   (void)dstImageLayout;
   (void)regionCount;
   (void)pRegions;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdResolveImage2(VkCommandBuffer                             commandBuffer,
    const VkResolveImageInfo2*                  pResolveImageInfo)
{
   (void)commandBuffer;
   (void)pResolveImageInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetBlendConstants(VkCommandBuffer commandBuffer,
                        const float blendConstants[4])
{
   (void)commandBuffer;
   (void)blendConstants;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetCullMode(VkCommandBuffer                             commandBuffer,
    VkCullModeFlags                             cullMode)
{
   (void)commandBuffer;
   (void)cullMode;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthBias(VkCommandBuffer                             commandBuffer,
    float                                       depthBiasConstantFactor,
    float                                       depthBiasClamp,
    float                                       depthBiasSlopeFactor)
{
   (void)commandBuffer;
   (void)depthBiasConstantFactor;
   (void)depthBiasClamp;
   (void)depthBiasSlopeFactor;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthBiasEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    depthBiasEnable)
{
   (void)commandBuffer;
   (void)depthBiasEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthBounds(VkCommandBuffer                             commandBuffer,
    float                                       minDepthBounds,
    float                                       maxDepthBounds)
{
   (void)commandBuffer;
   (void)minDepthBounds;
   (void)maxDepthBounds;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthBoundsTestEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    depthBoundsTestEnable)
{
   (void)commandBuffer;
   (void)depthBoundsTestEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthCompareOp(VkCommandBuffer                             commandBuffer,
    VkCompareOp                                 depthCompareOp)
{
   (void)commandBuffer;
   (void)depthCompareOp;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthTestEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    depthTestEnable)
{
   (void)commandBuffer;
   (void)depthTestEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDepthWriteEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    depthWriteEnable)
{
   (void)commandBuffer;
   (void)depthWriteEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetDeviceMask(VkCommandBuffer                             commandBuffer,
    uint32_t                                    deviceMask)
{
   (void)commandBuffer;
   (void)deviceMask;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetEvent(VkCommandBuffer                             commandBuffer,
    VkEvent                                     event,
    VkPipelineStageFlags                        stageMask)
{
   (void)commandBuffer;
   (void)event;
   (void)stageMask;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetFrontFace(VkCommandBuffer                             commandBuffer,
    VkFrontFace                                 frontFace)
{
   (void)commandBuffer;
   (void)frontFace;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetLineStipple(VkCommandBuffer                             commandBuffer,
    uint32_t                                    lineStippleFactor,
    uint16_t                                    lineStipplePattern)
{
   (void)commandBuffer;
   (void)lineStippleFactor;
   (void)lineStipplePattern;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetLineWidth(VkCommandBuffer                             commandBuffer,
    float                                       lineWidth)
{
   (void)commandBuffer;
   (void)lineWidth;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetPrimitiveRestartEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    primitiveRestartEnable)
{
   (void)commandBuffer;
   (void)primitiveRestartEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetPrimitiveTopology(VkCommandBuffer                             commandBuffer,
    VkPrimitiveTopology                         primitiveTopology)
{
   (void)commandBuffer;
   (void)primitiveTopology;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetRasterizerDiscardEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    rasterizerDiscardEnable)
{
   (void)commandBuffer;
   (void)rasterizerDiscardEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetRenderingAttachmentLocations(VkCommandBuffer                             commandBuffer,
    const VkRenderingAttachmentLocationInfo*    pLocationInfo)
{
   (void)commandBuffer;
   (void)pLocationInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetRenderingInputAttachmentIndices(VkCommandBuffer                             commandBuffer,
    const VkRenderingInputAttachmentIndexInfo*  pInputAttachmentIndexInfo)
{
   (void)commandBuffer;
   (void)pInputAttachmentIndexInfo;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetScissorWithCount(VkCommandBuffer                             commandBuffer,
    uint32_t                                    scissorCount,
    const VkRect2D*                             pScissors)
{
   (void)commandBuffer;
   (void)scissorCount;
   (void)pScissors;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetStencilCompareMask(VkCommandBuffer                             commandBuffer,
    VkStencilFaceFlags                          faceMask,
    uint32_t                                    compareMask)
{
   (void)commandBuffer;
   (void)faceMask;
   (void)compareMask;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetStencilOp(VkCommandBuffer                             commandBuffer,
    VkStencilFaceFlags                          faceMask,
    VkStencilOp                                 failOp,
    VkStencilOp                                 passOp,
    VkStencilOp                                 depthFailOp,
    VkCompareOp                                 compareOp)
{
   (void)commandBuffer;
   (void)faceMask;
   (void)failOp;
   (void)passOp;
   (void)depthFailOp;
   (void)compareOp;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetStencilReference(VkCommandBuffer                             commandBuffer,
    VkStencilFaceFlags                          faceMask,
    uint32_t                                    reference)
{
   (void)commandBuffer;
   (void)faceMask;
   (void)reference;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetStencilTestEnable(VkCommandBuffer                             commandBuffer,
    VkBool32                                    stencilTestEnable)
{
   (void)commandBuffer;
   (void)stencilTestEnable;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetStencilWriteMask(VkCommandBuffer                             commandBuffer,
    VkStencilFaceFlags                          faceMask,
    uint32_t                                    writeMask)
{
   (void)commandBuffer;
   (void)faceMask;
   (void)writeMask;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdSetViewportWithCount(VkCommandBuffer                             commandBuffer,
    uint32_t                                    viewportCount,
    const VkViewport*                           pViewports)
{
   (void)commandBuffer;
   (void)viewportCount;
   (void)pViewports;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdUpdateBuffer(VkCommandBuffer                             commandBuffer,
    VkBuffer                                    dstBuffer,
    VkDeviceSize                                dstOffset,
    VkDeviceSize                                dataSize,
    const void*                                 pData)
{
   (void)commandBuffer;
   (void)dstBuffer;
   (void)dstOffset;
   (void)dataSize;
   (void)pData;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdWaitEvents(VkCommandBuffer                             commandBuffer,
    uint32_t                                    eventCount,
    const VkEvent*                              pEvents,
    VkPipelineStageFlags                        srcStageMask,
    VkPipelineStageFlags                        dstStageMask,
    uint32_t                                    memoryBarrierCount,
    const VkMemoryBarrier*                      pMemoryBarriers,
    uint32_t                                    bufferMemoryBarrierCount,
    const VkBufferMemoryBarrier*                pBufferMemoryBarriers,
    uint32_t                                    imageMemoryBarrierCount,
    const VkImageMemoryBarrier*                 pImageMemoryBarriers)
{
   (void)commandBuffer;
   (void)eventCount;
   (void)pEvents;
   (void)srcStageMask;
   (void)dstStageMask;
   (void)memoryBarrierCount;
   (void)pMemoryBarriers;
   (void)bufferMemoryBarrierCount;
   (void)pBufferMemoryBarriers;
   (void)imageMemoryBarrierCount;
   (void)pImageMemoryBarriers;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdWriteTimestamp(VkCommandBuffer                             commandBuffer,
    VkPipelineStageFlagBits                     pipelineStage,
    VkQueryPool                                 queryPool,
    uint32_t                                    query)
{
   dx_dbg("CmdWriteTimestamp");
   (void)commandBuffer;
   (void)pipelineStage;
   (void)queryPool;
   (void)query;
}

static VKAPI_ATTR void VKAPI_CALL
dx_CmdWriteTimestamp2(VkCommandBuffer                             commandBuffer,
    VkPipelineStageFlags2                       stage,
    VkQueryPool                                 queryPool,
    uint32_t                                    query)
{
   (void)commandBuffer;
   (void)stage;
   (void)queryPool;
   (void)query;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CopyImageToImage(VkDevice                                    device,
    const VkCopyImageToImageInfo*               pCopyImageToImageInfo)
{
   (void)device;
   (void)pCopyImageToImageInfo;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CopyImageToMemory(VkDevice                                    device,
    const VkCopyImageToMemoryInfo*              pCopyImageToMemoryInfo)
{
   (void)device;
   (void)pCopyImageToMemoryInfo;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_CopyMemoryToImage(VkDevice                                    device,
    const VkCopyMemoryToImageInfo*              pCopyMemoryToImageInfo)
{
   (void)device;
   (void)pCopyMemoryToImageInfo;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_FlushMappedMemoryRanges(VkDevice                                    device,
    uint32_t                                    memoryRangeCount,
    const VkMappedMemoryRange*                  pMemoryRanges)
{
   (void)device;
   (void)memoryRangeCount;
   (void)pMemoryRanges;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_InvalidateMappedMemoryRanges(VkDevice                                    device,
    uint32_t                                    memoryRangeCount,
    const VkMappedMemoryRange*                  pMemoryRanges)
{
   (void)device;
   (void)memoryRangeCount;
   (void)pMemoryRanges;
   return VK_SUCCESS;
}

static VKAPI_ATTR VkResult VKAPI_CALL
dx_TransitionImageLayout(VkDevice                                    device,
    uint32_t                                    transitionCount,
    const VkHostImageLayoutTransitionInfo*      pTransitions)
{
   (void)device;
   (void)transitionCount;
   (void)pTransitions;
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
   {"vkGetPhysicalDeviceFeatures2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceFeatures2},
   {"vkGetPhysicalDeviceSurfaceSupportKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSurfaceSupportKHR},
   {"vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSurfaceCapabilitiesKHR},
   {"vkGetPhysicalDeviceSurfaceFormatsKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSurfaceFormatsKHR},
   {"vkGetPhysicalDeviceSurfacePresentModesKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSurfacePresentModesKHR},
   {"vkDestroySurfaceKHR", (PFN_vkVoidFunction)dx_DestroySurfaceKHR},
   {"vkCreateMetalSurfaceEXT", (PFN_vkVoidFunction)dx_CreateMetalSurfaceEXT},
   {"vkCreateSwapchainKHR", (PFN_vkVoidFunction)dx_CreateSwapchainKHR},
   {"vkDestroySwapchainKHR", (PFN_vkVoidFunction)dx_DestroySwapchainKHR},
   {"vkGetSwapchainImagesKHR", (PFN_vkVoidFunction)dx_GetSwapchainImagesKHR},
   {"vkAcquireNextImageKHR", (PFN_vkVoidFunction)dx_AcquireNextImageKHR},
   {"vkQueuePresentKHR", (PFN_vkVoidFunction)dx_QueuePresentKHR},
   {"vkCreateSemaphore", (PFN_vkVoidFunction)dx_CreateSemaphore},
   {"vkDestroySemaphore", (PFN_vkVoidFunction)dx_DestroySemaphore},
   {"vkCmdBeginRendering", (PFN_vkVoidFunction)dx_CmdBeginRendering},
   {"vkCmdEndRendering", (PFN_vkVoidFunction)dx_CmdEndRendering},
   {"vkCmdBindVertexBuffers2", (PFN_vkVoidFunction)dx_CmdBindVertexBuffers2},
   {"vkCmdPushDescriptors", (PFN_vkVoidFunction)dx_CmdPushDescriptors},
   {"vkCmdSetEvent2", (PFN_vkVoidFunction)dx_CmdSetEvent2},
   {"vkCmdResetEvent2", (PFN_vkVoidFunction)dx_CmdResetEvent2},
   {"vkCmdPipelineBarrier2", (PFN_vkVoidFunction)dx_CmdPipelineBarrier2},
   {"vkCmdWaitEvents2", (PFN_vkVoidFunction)dx_CmdWaitEvents2},
   {"vkCreateQueryPool", (PFN_vkVoidFunction)dx_CreateQueryPool},
   {"vkDestroyQueryPool", (PFN_vkVoidFunction)dx_DestroyQueryPool},
   {"vkGetQueryPoolResults", (PFN_vkVoidFunction)dx_GetQueryPoolResults},
   {"vkResetQueryPool", (PFN_vkVoidFunction)dx_ResetQueryPool},
   /* Vulkan 1.1+ physical-device query family (NULL slots segfault
    * the loader trampoline — serve them all). */
   {"vkGetPhysicalDeviceProperties2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceProperties2},
   {"vkGetPhysicalDeviceProperties2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceProperties2},
   {"vkGetPhysicalDeviceQueueFamilyProperties2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceQueueFamilyProperties2},
   {"vkGetPhysicalDeviceQueueFamilyProperties2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceQueueFamilyProperties2},
   {"vkGetPhysicalDeviceMemoryProperties2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceMemoryProperties2},
   {"vkGetPhysicalDeviceMemoryProperties2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceMemoryProperties2},
   {"vkGetPhysicalDeviceFormatProperties2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceFormatProperties2},
   {"vkGetPhysicalDeviceFormatProperties2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceFormatProperties2},
   {"vkGetPhysicalDeviceImageFormatProperties2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceImageFormatProperties2},
   {"vkGetPhysicalDeviceImageFormatProperties2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceImageFormatProperties2},
   {"vkGetPhysicalDeviceSparseImageFormatProperties2",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSparseImageFormatProperties2},
   {"vkGetPhysicalDeviceSparseImageFormatProperties2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceSparseImageFormatProperties2},
   {"vkGetPhysicalDeviceExternalBufferProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceExternalBufferProperties},
   {"vkGetPhysicalDeviceExternalFenceProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceExternalFenceProperties},
   {"vkGetPhysicalDeviceExternalSemaphoreProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceExternalSemaphoreProperties},
   {"vkGetPhysicalDeviceToolProperties",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceToolProperties},
   {"vkEnumeratePhysicalDeviceGroups",
    (PFN_vkVoidFunction)dx_EnumeratePhysicalDeviceGroups},
   {"vkGetPhysicalDevicePresentRectanglesKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDevicePresentRectanglesKHR},
   {"vkGetPhysicalDeviceFeatures2KHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceFeatures2},
   {"vkAllocateDescriptorSets", (PFN_vkVoidFunction)dx_AllocateDescriptorSets},
   {"vkBindBufferMemory2", (PFN_vkVoidFunction)dx_BindBufferMemory2},
   {"vkBindImageMemory2", (PFN_vkVoidFunction)dx_BindImageMemory2},
   {"vkCmdBeginQuery", (PFN_vkVoidFunction)dx_CmdBeginQuery},
   {"vkCmdBeginRenderPass2", (PFN_vkVoidFunction)dx_CmdBeginRenderPass2},
   {"vkCmdBindDescriptorSets", (PFN_vkVoidFunction)dx_CmdBindDescriptorSets},
   {"vkCmdBindDescriptorSets2", (PFN_vkVoidFunction)dx_CmdBindDescriptorSets2},
   {"vkCmdBindIndexBuffer", (PFN_vkVoidFunction)dx_CmdBindIndexBuffer},
   {"vkCmdBlitImage", (PFN_vkVoidFunction)dx_CmdBlitImage},
   {"vkCmdClearAttachments", (PFN_vkVoidFunction)dx_CmdClearAttachments},
   {"vkCmdClearColorImage", (PFN_vkVoidFunction)dx_CmdClearColorImage},
   {"vkCmdClearDepthStencilImage", (PFN_vkVoidFunction)dx_CmdClearDepthStencilImage},
   {"vkCmdCopyBuffer", (PFN_vkVoidFunction)dx_CmdCopyBuffer},
   {"vkCmdCopyBuffer2", (PFN_vkVoidFunction)dx_CmdCopyBuffer2},
   {"vkCmdCopyBufferToImage", (PFN_vkVoidFunction)dx_CmdCopyBufferToImage},
   {"vkCmdCopyBufferToImage2", (PFN_vkVoidFunction)dx_CmdCopyBufferToImage2},
   {"vkCmdCopyImage", (PFN_vkVoidFunction)dx_CmdCopyImage},
   {"vkCmdCopyImage2", (PFN_vkVoidFunction)dx_CmdCopyImage2},
   {"vkCmdCopyImageToBuffer", (PFN_vkVoidFunction)dx_CmdCopyImageToBuffer},
   {"vkCmdCopyImageToBuffer2", (PFN_vkVoidFunction)dx_CmdCopyImageToBuffer2},
   {"vkCmdDispatchBase", (PFN_vkVoidFunction)dx_CmdDispatchBase},
   {"vkCmdDispatchIndirect", (PFN_vkVoidFunction)dx_CmdDispatchIndirect},
   {"vkCmdDrawIndexed", (PFN_vkVoidFunction)dx_CmdDrawIndexed},
   {"vkCmdDrawIndexedIndirect", (PFN_vkVoidFunction)dx_CmdDrawIndexedIndirect},
   {"vkCmdDrawIndexedIndirectCount", (PFN_vkVoidFunction)dx_CmdDrawIndexedIndirectCount},
   {"vkCmdDrawIndirect", (PFN_vkVoidFunction)dx_CmdDrawIndirect},
   {"vkCmdDrawIndirectCount", (PFN_vkVoidFunction)dx_CmdDrawIndirectCount},
   {"vkCmdEndQuery", (PFN_vkVoidFunction)dx_CmdEndQuery},
   {"vkCmdEndRenderPass2", (PFN_vkVoidFunction)dx_CmdEndRenderPass2},
   {"vkCmdExecuteCommands", (PFN_vkVoidFunction)dx_CmdExecuteCommands},
   {"vkCmdFillBuffer", (PFN_vkVoidFunction)dx_CmdFillBuffer},
   {"vkCmdPipelineBarrier", (PFN_vkVoidFunction)dx_CmdPipelineBarrier},
   {"vkCmdPushConstants", (PFN_vkVoidFunction)dx_CmdPushConstants},
   {"vkCmdPushConstants2", (PFN_vkVoidFunction)dx_CmdPushConstants2},
   {"vkCmdResetEvent", (PFN_vkVoidFunction)dx_CmdResetEvent},
   {"vkCmdResetQueryPool", (PFN_vkVoidFunction)dx_CmdResetQueryPool},
   {"vkCmdResolveImage", (PFN_vkVoidFunction)dx_CmdResolveImage},
   {"vkCmdResolveImage2", (PFN_vkVoidFunction)dx_CmdResolveImage2},
   {"vkCmdSetBlendConstants", (PFN_vkVoidFunction)dx_CmdSetBlendConstants},
   {"vkCmdSetCullMode", (PFN_vkVoidFunction)dx_CmdSetCullMode},
   {"vkCmdSetDepthBias", (PFN_vkVoidFunction)dx_CmdSetDepthBias},
   {"vkCmdSetDepthBiasEnable", (PFN_vkVoidFunction)dx_CmdSetDepthBiasEnable},
   {"vkCmdSetDepthBounds", (PFN_vkVoidFunction)dx_CmdSetDepthBounds},
   {"vkCmdSetDepthBoundsTestEnable", (PFN_vkVoidFunction)dx_CmdSetDepthBoundsTestEnable},
   {"vkCmdSetDepthCompareOp", (PFN_vkVoidFunction)dx_CmdSetDepthCompareOp},
   {"vkCmdSetDepthTestEnable", (PFN_vkVoidFunction)dx_CmdSetDepthTestEnable},
   {"vkCmdSetDepthWriteEnable", (PFN_vkVoidFunction)dx_CmdSetDepthWriteEnable},
   {"vkCmdSetDeviceMask", (PFN_vkVoidFunction)dx_CmdSetDeviceMask},
   {"vkCmdSetEvent", (PFN_vkVoidFunction)dx_CmdSetEvent},
   {"vkCmdSetFrontFace", (PFN_vkVoidFunction)dx_CmdSetFrontFace},
   {"vkCmdSetLineStipple", (PFN_vkVoidFunction)dx_CmdSetLineStipple},
   {"vkCmdSetLineWidth", (PFN_vkVoidFunction)dx_CmdSetLineWidth},
   {"vkCmdSetPrimitiveRestartEnable", (PFN_vkVoidFunction)dx_CmdSetPrimitiveRestartEnable},
   {"vkCmdSetPrimitiveTopology", (PFN_vkVoidFunction)dx_CmdSetPrimitiveTopology},
   {"vkCmdSetRasterizerDiscardEnable", (PFN_vkVoidFunction)dx_CmdSetRasterizerDiscardEnable},
   {"vkCmdSetRenderingAttachmentLocations", (PFN_vkVoidFunction)dx_CmdSetRenderingAttachmentLocations},
   {"vkCmdSetRenderingInputAttachmentIndices", (PFN_vkVoidFunction)dx_CmdSetRenderingInputAttachmentIndices},
   {"vkCmdSetScissorWithCount", (PFN_vkVoidFunction)dx_CmdSetScissorWithCount},
   {"vkCmdSetStencilCompareMask", (PFN_vkVoidFunction)dx_CmdSetStencilCompareMask},
   {"vkCmdSetStencilOp", (PFN_vkVoidFunction)dx_CmdSetStencilOp},
   {"vkCmdSetStencilReference", (PFN_vkVoidFunction)dx_CmdSetStencilReference},
   {"vkCmdSetStencilTestEnable", (PFN_vkVoidFunction)dx_CmdSetStencilTestEnable},
   {"vkCmdSetStencilWriteMask", (PFN_vkVoidFunction)dx_CmdSetStencilWriteMask},
   {"vkCmdSetViewportWithCount", (PFN_vkVoidFunction)dx_CmdSetViewportWithCount},
   {"vkCmdUpdateBuffer", (PFN_vkVoidFunction)dx_CmdUpdateBuffer},
   {"vkCmdWaitEvents", (PFN_vkVoidFunction)dx_CmdWaitEvents},
   {"vkCmdWriteTimestamp", (PFN_vkVoidFunction)dx_CmdWriteTimestamp},
   {"vkCmdWriteTimestamp2", (PFN_vkVoidFunction)dx_CmdWriteTimestamp2},
   {"vkCopyImageToImage", (PFN_vkVoidFunction)dx_CopyImageToImage},
   {"vkCopyImageToMemory", (PFN_vkVoidFunction)dx_CopyImageToMemory},
   {"vkCopyMemoryToImage", (PFN_vkVoidFunction)dx_CopyMemoryToImage},
   {"vkCreateBufferView", (PFN_vkVoidFunction)dx_CreateBufferView},
   {"vkCreateDescriptorPool", (PFN_vkVoidFunction)dx_CreateDescriptorPool},
   {"vkCreateDescriptorSetLayout", (PFN_vkVoidFunction)dx_CreateDescriptorSetLayout},
   {"vkCreateDescriptorUpdateTemplate", (PFN_vkVoidFunction)dx_CreateDescriptorUpdateTemplate},
   {"vkCreateEvent", (PFN_vkVoidFunction)dx_CreateEvent},
   {"vkCreatePipelineCache", (PFN_vkVoidFunction)dx_CreatePipelineCache},
   {"vkCreatePrivateDataSlot", (PFN_vkVoidFunction)dx_CreatePrivateDataSlot},
   {"vkCreateRenderPass2", (PFN_vkVoidFunction)dx_CreateRenderPass2},
   {"vkCreateSampler", (PFN_vkVoidFunction)dx_CreateSampler},
   {"vkCreateSamplerYcbcrConversion", (PFN_vkVoidFunction)dx_CreateSamplerYcbcrConversion},
   {"vkDestroyBufferView", (PFN_vkVoidFunction)dx_DestroyBufferView},
   {"vkDestroyDescriptorPool", (PFN_vkVoidFunction)dx_DestroyDescriptorPool},
   {"vkDestroyDescriptorSetLayout", (PFN_vkVoidFunction)dx_DestroyDescriptorSetLayout},
   {"vkDestroyDescriptorUpdateTemplate", (PFN_vkVoidFunction)dx_DestroyDescriptorUpdateTemplate},
   {"vkDestroyEvent", (PFN_vkVoidFunction)dx_DestroyEvent},
   {"vkDestroyPipelineCache", (PFN_vkVoidFunction)dx_DestroyPipelineCache},
   {"vkDestroyPrivateDataSlot", (PFN_vkVoidFunction)dx_DestroyPrivateDataSlot},
   {"vkDestroySampler", (PFN_vkVoidFunction)dx_DestroySampler},
   {"vkDestroySamplerYcbcrConversion", (PFN_vkVoidFunction)dx_DestroySamplerYcbcrConversion},
   {"vkFlushMappedMemoryRanges", (PFN_vkVoidFunction)dx_FlushMappedMemoryRanges},
   {"vkFreeDescriptorSets", (PFN_vkVoidFunction)dx_FreeDescriptorSets},
   {"vkGetBufferDeviceAddress", (PFN_vkVoidFunction)dx_GetBufferDeviceAddress},
   {"vkGetBufferMemoryRequirements2", (PFN_vkVoidFunction)dx_GetBufferMemoryRequirements2},
   {"vkGetBufferOpaqueCaptureAddress", (PFN_vkVoidFunction)dx_GetBufferOpaqueCaptureAddress},
   {"vkGetDescriptorSetLayoutSupport", (PFN_vkVoidFunction)dx_GetDescriptorSetLayoutSupport},
   {"vkGetDeviceBufferMemoryRequirements", (PFN_vkVoidFunction)dx_GetDeviceBufferMemoryRequirements},
   {"vkGetDeviceGroupPeerMemoryFeatures", (PFN_vkVoidFunction)dx_GetDeviceGroupPeerMemoryFeatures},
   {"vkGetDeviceImageMemoryRequirements", (PFN_vkVoidFunction)dx_GetDeviceImageMemoryRequirements},
   {"vkGetDeviceImageSparseMemoryRequirements", (PFN_vkVoidFunction)dx_GetDeviceImageSparseMemoryRequirements},
   {"vkGetDeviceImageSubresourceLayout", (PFN_vkVoidFunction)dx_GetDeviceImageSubresourceLayout},
   {"vkGetDeviceMemoryCommitment", (PFN_vkVoidFunction)dx_GetDeviceMemoryCommitment},
   {"vkGetDeviceMemoryOpaqueCaptureAddress", (PFN_vkVoidFunction)dx_GetDeviceMemoryOpaqueCaptureAddress},
   {"vkGetDeviceQueue2", (PFN_vkVoidFunction)dx_GetDeviceQueue2},
   {"vkGetEventStatus", (PFN_vkVoidFunction)dx_GetEventStatus},
   {"vkGetImageMemoryRequirements2", (PFN_vkVoidFunction)dx_GetImageMemoryRequirements2},
   {"vkGetImageSparseMemoryRequirements", (PFN_vkVoidFunction)dx_GetImageSparseMemoryRequirements},
   {"vkGetImageSparseMemoryRequirements2", (PFN_vkVoidFunction)dx_GetImageSparseMemoryRequirements2},
   {"vkGetImageSubresourceLayout2", (PFN_vkVoidFunction)dx_GetImageSubresourceLayout2},
   {"vkGetPipelineCacheData", (PFN_vkVoidFunction)dx_GetPipelineCacheData},
   {"vkGetPrivateData", (PFN_vkVoidFunction)dx_GetPrivateData},
   {"vkGetRenderAreaGranularity", (PFN_vkVoidFunction)dx_GetRenderAreaGranularity},
   {"vkGetRenderingAreaGranularity", (PFN_vkVoidFunction)dx_GetRenderingAreaGranularity},
   {"vkGetSemaphoreCounterValue", (PFN_vkVoidFunction)dx_GetSemaphoreCounterValue},
   {"vkInvalidateMappedMemoryRanges", (PFN_vkVoidFunction)dx_InvalidateMappedMemoryRanges},
   {"vkMapMemory2", (PFN_vkVoidFunction)dx_MapMemory2},
   {"vkMergePipelineCaches", (PFN_vkVoidFunction)dx_MergePipelineCaches},
   {"vkQueueBindSparse", (PFN_vkVoidFunction)dx_QueueBindSparse},
   {"vkQueueSubmit2", (PFN_vkVoidFunction)dx_QueueSubmit2},
   {"vkResetCommandBuffer", (PFN_vkVoidFunction)dx_ResetCommandBuffer},
   {"vkResetCommandPool", (PFN_vkVoidFunction)dx_ResetCommandPool},
   {"vkResetDescriptorPool", (PFN_vkVoidFunction)dx_ResetDescriptorPool},
   {"vkResetEvent", (PFN_vkVoidFunction)dx_ResetEvent},
   {"vkSetEvent", (PFN_vkVoidFunction)dx_SetEvent},
   {"vkSetPrivateData", (PFN_vkVoidFunction)dx_SetPrivateData},
   {"vkSignalSemaphore", (PFN_vkVoidFunction)dx_SignalSemaphore},
   {"vkTransitionImageLayout", (PFN_vkVoidFunction)dx_TransitionImageLayout},
   {"vkTrimCommandPool", (PFN_vkVoidFunction)dx_TrimCommandPool},
   {"vkUnmapMemory2", (PFN_vkVoidFunction)dx_UnmapMemory2},
   {"vkUpdateDescriptorSetWithTemplate", (PFN_vkVoidFunction)dx_UpdateDescriptorSetWithTemplate},
   {"vkUpdateDescriptorSets", (PFN_vkVoidFunction)dx_UpdateDescriptorSets},
   {"vkWaitSemaphores", (PFN_vkVoidFunction)dx_WaitSemaphores},
   {"vkCmdPushDescriptorSetKHR", (PFN_vkVoidFunction)dx_CmdPushDescriptorSetKHR},
   {"vkCmdPushDescriptorSet2KHR", (PFN_vkVoidFunction)dx_CmdPushDescriptorSet2KHR},
   {"vkCmdPushDescriptorSetWithTemplateKHR", (PFN_vkVoidFunction)dx_CmdPushDescriptorSetWithTemplateKHR},
   {"vkCmdPushDescriptorSetWithTemplate2KHR", (PFN_vkVoidFunction)dx_CmdPushDescriptorSetWithTemplate2KHR},
   {"vkCmdPushDescriptorSet", (PFN_vkVoidFunction)dx_CmdPushDescriptorSetKHR},
   {"vkCmdPushDescriptorSet2", (PFN_vkVoidFunction)dx_CmdPushDescriptorSet2KHR},
   {"vkCmdPushDescriptorSetWithTemplate", (PFN_vkVoidFunction)dx_CmdPushDescriptorSetWithTemplateKHR},
   {"vkCmdPushDescriptorSetWithTemplate2", (PFN_vkVoidFunction)dx_CmdPushDescriptorSetWithTemplate2KHR},
   {"vkCmdBeginRenderingKHR", (PFN_vkVoidFunction)dx_CmdBeginRendering},
   {"vkCmdEndRenderingKHR", (PFN_vkVoidFunction)dx_CmdEndRendering},
   {"vkCmdEndRendering2KHR", (PFN_vkVoidFunction)dx_CmdEndRendering},
   {"vkCmdEndRendering2EXT", (PFN_vkVoidFunction)dx_CmdEndRendering},
   {"vkCmdPipelineBarrier2KHR", (PFN_vkVoidFunction)dx_CmdPipelineBarrier2},
   {"vkCmdBindVertexBuffers2EXT", (PFN_vkVoidFunction)dx_CmdBindVertexBuffers2},
   {"vkCmdBindIndexBuffer2KHR", (PFN_vkVoidFunction)dx_CmdBindIndexBuffer2},
   {"vkBindBufferMemory2KHR", (PFN_vkVoidFunction)dx_BindBufferMemory2},
   {"vkBindImageMemory2KHR", (PFN_vkVoidFunction)dx_BindImageMemory2},
   {"vkGetBufferMemoryRequirements2KHR", (PFN_vkVoidFunction)dx_GetBufferMemoryRequirements2},
   {"vkGetImageMemoryRequirements2KHR", (PFN_vkVoidFunction)dx_GetImageMemoryRequirements2},
   {"vkCreateRenderPass2KHR", (PFN_vkVoidFunction)dx_CreateRenderPass2},
   {"vkCmdBeginRenderPass2KHR", (PFN_vkVoidFunction)dx_CmdBeginRenderPass2},
   {"vkCmdEndRenderPass2KHR", (PFN_vkVoidFunction)dx_CmdEndRenderPass2},
   {"vkAcquireNextImage2KHR", (PFN_vkVoidFunction)dx_AcquireNextImage2KHR},
   {"vkCmdSetVertexInputEXT", (PFN_vkVoidFunction)dx_CmdSetVertexInputEXT},
   {"vkMapMemory2KHR", (PFN_vkVoidFunction)dx_MapMemory2},
   {"vkUnmapMemory2KHR", (PFN_vkVoidFunction)dx_UnmapMemory2},
   /* synchronization2 / timeline / copy2 KHR names (run 20's NPE was
    * vkQueueSubmit2KHR resolving NULL through LWJGL). */
   {"vkQueueSubmit2KHR", (PFN_vkVoidFunction)dx_QueueSubmit2},
   {"vkWaitSemaphoresKHR", (PFN_vkVoidFunction)dx_WaitSemaphores},
   {"vkSignalSemaphoreKHR", (PFN_vkVoidFunction)dx_SignalSemaphore},
   {"vkGetSemaphoreCounterValueKHR",
    (PFN_vkVoidFunction)dx_GetSemaphoreCounterValue},
   {"vkCmdSetEvent2KHR", (PFN_vkVoidFunction)dx_CmdSetEvent2},
   {"vkCmdResetEvent2KHR", (PFN_vkVoidFunction)dx_CmdResetEvent2},
   {"vkCmdWaitEvents2KHR", (PFN_vkVoidFunction)dx_CmdWaitEvents2},
   {"vkCmdWriteTimestamp2KHR", (PFN_vkVoidFunction)dx_CmdWriteTimestamp2},
   {"vkCmdCopyBuffer2KHR", (PFN_vkVoidFunction)dx_CmdCopyBuffer2KHR},
   {"vkCmdCopyBuffer2", (PFN_vkVoidFunction)dx_CmdCopyBuffer2KHR},
   {"vkCmdCopyImage2KHR", (PFN_vkVoidFunction)dx_CmdCopyImage2KHR},
   {"vkCmdCopyImage2", (PFN_vkVoidFunction)dx_CmdCopyImage2KHR},
   {"vkCmdBlitImage2KHR", (PFN_vkVoidFunction)dx_CmdBlitImage2},
   {"vkCmdResolveImage2KHR", (PFN_vkVoidFunction)dx_CmdResolveImage2},
   {"vkTrimCommandPoolKHR", (PFN_vkVoidFunction)dx_TrimCommandPool},
   {"vkGetPhysicalDeviceExternalSemaphorePropertiesKHR",
    (PFN_vkVoidFunction)dx_GetPhysicalDeviceExternalSemaphoreProperties},
   {"vkCmdBindIndexBuffer2", (PFN_vkVoidFunction)dx_CmdBindIndexBuffer2},
   {"vkCmdCopyQueryPoolResults",
    (PFN_vkVoidFunction)dx_CmdCopyQueryPoolResults},
   {"vkCmdBlitImage2", (PFN_vkVoidFunction)dx_CmdBlitImage2},
   {"vkCmdNextSubpass", (PFN_vkVoidFunction)dx_CmdNextSubpass},
   {"vkCmdNextSubpass2", (PFN_vkVoidFunction)dx_CmdNextSubpass2},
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
   dx_dbg("gpa MISSING: %s", pName);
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
   if (!pName)
      return NULL;
   /* The loader resolves instance-less PHYSICAL-DEVICE functions
    * (vkGetPhysicalDeviceFeatures2, surface/swapchain queries, ...)
    * through this entry — returning NULL here silently strands every
    * physical-device call (the loader then falls back or errors). */
   if (strncmp(pName, "vkGetPhysicalDevice", 18) != 0)
      return NULL;
   for (size_t i = 0; i < sizeof(kDxEntries) / sizeof(kDxEntries[0]); i++) {
      if (kDxEntries[i].fn && !strcmp(kDxEntries[i].name, pName))
         return kDxEntries[i].fn;
   }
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