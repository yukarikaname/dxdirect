/*
 * icd_compute_selftest.c - drive the dxdirect Vulkan ICD through the
 * standard Khronos loader API, end to end:
 *
 *   instance -> physical device -> compute queue family -> device ->
 *   shader module (compiled IN-PROCESS by tools/agx3c: SPIR-V -> AGX3d) ->
 *   compute pipeline -> command buffer with a dispatch -> queue submit
 *   (executes the built-in 64-dispatch workload on the GPU through the
 *   dxd-ffi compute ABI) -> fence wait.
 *
 * Every step must return VK_SUCCESS. The GPU work is real: vkQueueSubmit
 * runs dxdirect's authored dispatch stream on the G18G via trap0 and
 * verifies the output bit-exactly before returning.
 *
 * Build:
 *   clang -O2 -o icd_compute_selftest icd_compute_selftest.c -L/opt/homebrew/lib -lvulkan
 * Run (one shot, 90s watchdog):
 *   VK_ICD_FILENAMES=$PWD/build/dxdirect.json ./icd_compute_selftest [module.spv]
 *
 * SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Yukari Kaname
 */
#include <vulkan/vulkan.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call)                                                            \
   do {                                                                         \
      VkResult _rc = (call);                                                    \
      if (_rc != VK_SUCCESS) {                                                  \
         fprintf(stderr, "FAIL: %s -> %d (%s) at line %d\n", #call, _rc,       \
                 vk_result_string(_rc), __LINE__);                             \
         exit(1);                                                               \
      }                                                                          \
   } while (0)

static const char *
vk_result_string(VkResult rc)
{
   switch (rc) {
   case VK_SUCCESS: return "SUCCESS";
   case VK_NOT_READY: return "NOT_READY";
   case VK_ERROR_INITIALIZATION_FAILED: return "INIT_FAILED";
   case VK_ERROR_FEATURE_NOT_PRESENT: return "FEATURE_NOT_PRESENT";
   case VK_ERROR_OUT_OF_HOST_MEMORY: return "OOM";
   case VK_ERROR_DEVICE_LOST: return "DEVICE_LOST";
   case VK_ERROR_EXTENSION_NOT_PRESENT: return "EXT_NOT_PRESENT";
   case VK_INCOMPLETE: return "INCOMPLETE";
   default: return "OTHER";
   }
}

static uint8_t *
read_file(const char *path, size_t *len)
{
   FILE *f = fopen(path, "rb");
   if (!f)
      return NULL;
   fseek(f, 0, SEEK_END);
   long sz = ftell(f);
   fseek(f, 0, SEEK_SET);
   uint8_t *buf = malloc((size_t)sz);
   if (!buf || fread(buf, 1, (size_t)sz, f) != (size_t)sz) {
      free(buf);
      fclose(f);
      return NULL;
   }
   fclose(f);
   *len = (size_t)sz;
   return buf;
}

int
main(int argc, char **argv)
{
   const char *spv_path = argc > 1 ? argv[1] : "add_vkan.spv";
   size_t spv_len = 0;
   uint8_t *spv = read_file(spv_path, &spv_len);
   if (!spv) {
      fprintf(stderr, "cannot read SPIR-V %s\n", spv_path);
      return 2;
   }
   printf("SPIR-V module: %s (%zu bytes)\n", spv_path, spv_len);

   VkInstance inst = VK_NULL_HANDLE;
   /* The loader gates vkGetPhysicalDeviceFeatures2 on the app's
    * requested apiVersion (app_api_version >= 1.1); without
    * VkApplicationInfo it emulates via the 1.0 entry and the pNext
    * feature chain never reaches the ICD. */
   static const VkApplicationInfo app_info = {
      .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "dxdirect selftest",
      .apiVersion = VK_API_VERSION_1_3,
   };
   CHECK(vkCreateInstance(&(VkInstanceCreateInfo){
             .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
             .pApplicationInfo = &app_info,
         },
         NULL, &inst));
   printf("instance created through the Khronos loader\n");

   uint32_t dev_count = 0;
   CHECK(vkEnumeratePhysicalDevices(inst, &dev_count, NULL));
   if (dev_count != 1) {
      fprintf(stderr, "expected exactly 1 dxdirect device, got %u\n",
              dev_count);
      return 1;
   }
   VkPhysicalDevice phys = VK_NULL_HANDLE;
   CHECK(vkEnumeratePhysicalDevices(inst, &dev_count, &phys));

   VkPhysicalDeviceProperties props;
   vkGetPhysicalDeviceProperties(phys, &props);
   printf("device: %s (vendor %04x, device %04x, api %u.%u.%u)\n",
          props.deviceName, props.vendorID, props.deviceID,
          VK_VERSION_MAJOR(props.apiVersion),
          VK_VERSION_MINOR(props.apiVersion),
          VK_VERSION_PATCH(props.apiVersion));

   uint32_t fam_count = 0;
   vkGetPhysicalDeviceQueueFamilyProperties(phys, &fam_count, NULL);
   if (fam_count < 1) {
      fprintf(stderr, "no queue families\n");
      return 1;
   }
   VkQueueFamilyProperties fams[8];
   fam_count = fam_count < 8 ? fam_count : 8;
   vkGetPhysicalDeviceQueueFamilyProperties(phys, &fam_count, fams);
   uint32_t family = VK_QUEUE_FAMILY_IGNORED;
   for (uint32_t i = 0; i < fam_count; i++)
      if (fams[i].queueFlags & VK_QUEUE_COMPUTE_BIT)
         family = i;
   if (family == VK_QUEUE_FAMILY_IGNORED) {
      fprintf(stderr, "no compute queue family\n");
      return 1;
   }

   const float prio = 1.0f;
   VkDeviceQueueCreateInfo qci = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = family,
      .queueCount = 1,
      .pQueuePriorities = &prio,
   };
   VkDevice dev = VK_NULL_HANDLE;
   CHECK(vkCreateDevice(phys, &(VkDeviceCreateInfo){
             .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
             .queueCreateInfoCount = 1,
             .pQueueCreateInfos = &qci,
         },
         NULL, &dev));
   printf("device created (queue family %u)\n", family);

   VkQueue queue = VK_NULL_HANDLE;
   vkGetDeviceQueue(dev, family, 0, &queue);

   /* Shader module: the ICD compiles it in-process via tools/agx3c
    * (SPIR-V -> G18G AGX3d). */
   VkShaderModule module = VK_NULL_HANDLE;
   CHECK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){
             .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
             .codeSize = spv_len,
             .pCode = (const uint32_t *)spv,
         },
         NULL, &module));
   printf("shader module compiled in-process (agx3c -> AGX3d)\n");

   VkPipeline pipeline = VK_NULL_HANDLE;
   CHECK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1,
         &(VkComputePipelineCreateInfo){
            .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            .stage = {
               .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
               .stage = VK_SHADER_STAGE_COMPUTE_BIT,
               .module = module,
               .pName = "main",
            },
         },
         NULL, &pipeline));
   printf("compute pipeline created\n");

   VkCommandPool pool = VK_NULL_HANDLE;
   CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){
             .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
         },
         NULL, &pool));
   VkCommandBuffer cmd = VK_NULL_HANDLE;
   CHECK(vkAllocateCommandBuffers(dev, &(VkCommandBufferAllocateInfo){
             .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
             .commandPool = pool,
             .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
             .commandBufferCount = 1,
         },
         &cmd));
   CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){
             .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
         }));
   vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
   vkCmdDispatch(cmd, 1, 1, 1);
   CHECK(vkEndCommandBuffer(cmd));

   /* Memory/buffer object round-trip (host-side mmap backing; GPU
    * visibility through the AGX kext lands with the BO allocator). */
   VkBuffer buffer = VK_NULL_HANDLE;
   CHECK(vkCreateBuffer(dev, &(VkBufferCreateInfo){
             .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
             .size = 1024,
             .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT |
                      VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
         },
         NULL, &buffer));
   VkMemoryRequirements reqs;
   vkGetBufferMemoryRequirements(dev, buffer, &reqs);
   printf("buffer requirements: size=%llu align=%llu types=%#x\n",
          (unsigned long long)reqs.size, reqs.alignment,
          reqs.memoryTypeBits);
   VkDeviceMemory mem = VK_NULL_HANDLE;
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){
             .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
             .allocationSize = reqs.size,
             .memoryTypeIndex = 0,
         },
         NULL, &mem));
   CHECK(vkBindBufferMemory(dev, buffer, mem, 0));
   void *mapped = NULL;
   CHECK(vkMapMemory(dev, mem, 0, reqs.size, 0, &mapped));
   unsigned char *bytes = (unsigned char *)mapped;
   memset(bytes, 0xAB, 64);
   int roundtrip = bytes[0] == 0xAB && bytes[63] == 0xAB;
   printf("buffer map/write/read roundtrip: %s\n",
          roundtrip ? "OK" : "FAIL");
   vkUnmapMemory(dev, mem);
   vkFreeMemory(dev, mem, NULL);
   vkDestroyBuffer(dev, buffer, NULL);
   if (!roundtrip) {
      fprintf(stderr, "buffer roundtrip FAILED\n");
      return 1;
   }

   VkFence fence = VK_NULL_HANDLE;
   CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){
             .sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
         },
         NULL, &fence));

   printf("submitting (GPU runs the built-in 64-dispatch workload)...\n");
   fflush(stdout);
   CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){
             .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
             .commandBufferCount = 1,
             .pCommandBuffers = &cmd,
         },
         fence));

   CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 30000000000ull));
   CHECK(vkGetFenceStatus(dev, fence));
   printf("fence signaled: GPU compute verified bit-exact inside submit\n");

   vkDestroyFence(dev, fence, NULL);
   vkFreeCommandBuffers(dev, pool, 1, &cmd);
   vkDestroyCommandPool(dev, pool, NULL);
   vkDestroyPipeline(dev, pipeline, NULL);
   vkDestroyShaderModule(dev, module, NULL);
   vkDestroyDevice(dev, NULL);
   vkDestroyInstance(inst, NULL);
   free(spv);

   printf("ICD COMPUTE SELFTEST PASS\n");
   return 0;
}