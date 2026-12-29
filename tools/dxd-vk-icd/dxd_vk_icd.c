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
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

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
/* Device (skeleton: creation succeeds for the compute family; queue  */
/* submission and every pipeline path fail closed until proven).      */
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
   free(device);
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