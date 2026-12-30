/*
 * icd_graphics_selftest.c - dxdirect ICD graphics-surface v0 selftest.
 *
 * Drives the full graphics object model through the Khronos loader
 * (VK_ICD_FILENAMES=build/dxdirect.json):
 *
 *   instance -> device (graphics queue family)
 *   -> 8x8 BGRA8 image + memory + bind
 *   -> image view -> render pass (CLEAR/STORE) -> framebuffer
 *   -> pipeline layout -> VS+FS shader modules (agx3c-compiled by the ICD:
 *      vertex plain, fragment with --fs-epilog --no-promote)
 *   -> graphics pipeline (triangle list)
 *   -> command buffer: begin render pass, bind pipeline, bind vertex
 *      buffer (fullscreen-triangle vertices written into its mapped
 *      memory), draw(3,1,0,0), end
 *   -> vkQueueSubmit through the template engine (RenderTemplate replay:
 *      authored clear/format/extent/shaders/geometry -> GPU render ->
 *      resolved view copied into the image's bound memory)
 *   -> pixel verification: the authored green fragment shader must paint
 *      all 64 BGRA8 pixels 00 ff 00 ff
 *   -> destroy everything
 *
 * Usage: VK_ICD_FILENAMES=$PWD/build/dxdirect.json \
 *          ./icd_graphics_selftest [vert.spv frag.spv]
 * Defaults: ../agx3c/testdata/{color_vert,const_frag}.spv
 *
 * SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Yukari Kaname
 */
#include <vulkan/vulkan.h>
#include <objc/message.h>
#include <objc/objc.h>
#import <objc/runtime.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures = 0;

#define CHECK(call)                                                            \
   do {                                                                       \
      VkResult _rc = (call);                                                   \
      if (_rc != VK_SUCCESS) {                                                 \
         fprintf(stderr, "FAIL: %s -> %d at line %d\n", #call, (int)_rc,      \
                 __LINE__);                                                    \
         failures++;                                                           \
         goto done;                                                            \
      }                                                                        \
   } while (0)

static uint8_t *read_file(const char *path, size_t *len)
{
   FILE *f = fopen(path, "rb");
   if (!f)
      return NULL;
   fseek(f, 0, SEEK_END);
   long sz = ftell(f);
   fseek(f, 0, SEEK_SET);
   if (sz <= 0) {
      fclose(f);
      return NULL;
   }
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

int main(int argc, char **argv)
{
   const char *vert_path = argc > 1
      ? argv[1] : "../agx3c/testdata/color_vert.spv";
   const char *frag_path = argc > 2
      ? argv[2] : "../agx3c/testdata/const_frag.spv";
   size_t vert_len = 0, frag_len = 0;
   uint8_t *vert = read_file(vert_path, &vert_len);
   uint8_t *frag = read_file(frag_path, &frag_len);
   if (!vert || !frag) {
      fprintf(stderr, "cannot read SPIR-V (%s / %s)\n", vert_path, frag_path);
      return 2;
   }
   printf("SPIR-V: %s (%zu B) + %s (%zu B)\n", vert_path, vert_len,
          frag_path, frag_len);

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
   /* The loader only dispatches known-extension entry points (e.g.
    * vkCreateMetalSurfaceEXT) when the extension is enabled at
    * instance creation — same gate the game passes through. */
   static const char *inst_exts[] = {"VK_KHR_surface", "VK_EXT_metal_surface"};
   CHECK(vkCreateInstance(&(VkInstanceCreateInfo){
             .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
             .pApplicationInfo = &app_info,
             .enabledExtensionCount = 2,
             .ppEnabledExtensionNames = inst_exts,
         },
         NULL, &inst));

   uint32_t dev_count = 0;
   CHECK(vkEnumeratePhysicalDevices(inst, &dev_count, NULL));
   if (dev_count != 1) {
      fprintf(stderr, "expected 1 device, got %u\n", dev_count);
      failures++;
      goto done;
   }
   VkPhysicalDevice phys = VK_NULL_HANDLE;
   CHECK(vkEnumeratePhysicalDevices(inst, &dev_count, &phys));

   uint32_t fam_count = 0;
   vkGetPhysicalDeviceQueueFamilyProperties(phys, &fam_count, NULL);
   VkQueueFamilyProperties fams[8];
   fam_count = fam_count < 8 ? fam_count : 8;
   vkGetPhysicalDeviceQueueFamilyProperties(phys, &fam_count, fams);
   uint32_t family = VK_QUEUE_FAMILY_IGNORED;
   for (uint32_t i = 0; i < fam_count; i++)
      if (fams[i].queueFlags & VK_QUEUE_GRAPHICS_BIT)
         family = i;
   if (family == VK_QUEUE_FAMILY_IGNORED) {
      fprintf(stderr, "no graphics queue family\n");
      failures++;
      goto done;
   }
   printf("graphics queue family %u\n", family);

   const float prio = 1.0f;
   VkDeviceQueueCreateInfo qci = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = family,
      .queueCount = 1,
      .pQueuePriorities = &prio,
   };
   VkDevice dev = VK_NULL_HANDLE;
   /* The loader only populates device dispatch slots for extensions
    * ENABLED here; without VK_KHR_swapchain the swapchain entry is
    * NULL and the loader aborts (wsi.c). Enable the game's set. */
   static const char *dev_exts[] = {
      "VK_KHR_swapchain",           "VK_KHR_dynamic_rendering",
      "VK_KHR_push_descriptor",     "VK_KHR_synchronization2",
      "VK_EXT_vertex_attribute_divisor", "VK_KHR_portability_subset",
   };
   CHECK(vkCreateDevice(phys, &(VkDeviceCreateInfo){
             .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
             .queueCreateInfoCount = 1,
             .pQueueCreateInfos = &qci,
             .enabledExtensionCount = 6,
             .ppEnabledExtensionNames = dev_exts,
         },
         NULL, &dev));
   VkQueue queue = VK_NULL_HANDLE;
   vkGetDeviceQueue(dev, family, 0, &queue);

   /* Image format properties must admit the surface. */
   VkImageFormatProperties ifp;
   CHECK(vkGetPhysicalDeviceImageFormatProperties(
      phys, VK_FORMAT_B8G8R8A8_UNORM, VK_IMAGE_TYPE_2D,
      VK_IMAGE_TILING_OPTIMAL, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, 0, &ifp));
   printf("image format props: maxExtent %ux%u samples %#x\n",
          ifp.maxExtent.width, ifp.maxExtent.height, ifp.sampleCounts);

   /* Image + memory. */
   VkImage img = VK_NULL_HANDLE;
   CHECK(vkCreateImage(dev, &(VkImageCreateInfo){
             .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
             .imageType = VK_IMAGE_TYPE_2D,
             .format = VK_FORMAT_B8G8R8A8_UNORM,
             .extent = {8, 8, 1},
             .mipLevels = 1,
             .arrayLayers = 1,
             .samples = VK_SAMPLE_COUNT_1_BIT,
             .tiling = VK_IMAGE_TILING_OPTIMAL,
             .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
                    | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
         },
         NULL, &img));
   VkMemoryRequirements reqs;
   vkGetImageMemoryRequirements(dev, img, &reqs);
   printf("image requirements: size=%llu align=%llu types=%#x\n",
          (unsigned long long)reqs.size, (unsigned long long)reqs.alignment,
          reqs.memoryTypeBits);
   VkDeviceMemory mem = VK_NULL_HANDLE;
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){
             .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
             .allocationSize = reqs.size,
             .memoryTypeIndex = 0,
         },
         NULL, &mem));
   CHECK(vkBindImageMemory(dev, img, mem, 0));

   VkImageView view = VK_NULL_HANDLE;
   CHECK(vkCreateImageView(dev, &(VkImageViewCreateInfo){
             .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
             .image = img,
             .viewType = VK_IMAGE_VIEW_TYPE_2D,
             .format = VK_FORMAT_B8G8R8A8_UNORM,
             .subresourceRange = {
                .aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
                .baseMipLevel = 0, .levelCount = 1,
                .baseArrayLayer = 0, .layerCount = 1,
             },
         },
         NULL, &view));

   /* Render pass + framebuffer. */
   VkRenderPass rp = VK_NULL_HANDLE;
   CHECK(vkCreateRenderPass(dev, &(VkRenderPassCreateInfo){
             .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
             .attachmentCount = 1,
             .pAttachments = &(VkAttachmentDescription){
                .format = VK_FORMAT_B8G8R8A8_UNORM,
                .samples = VK_SAMPLE_COUNT_1_BIT,
                .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
                .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
             },
             .subpassCount = 1,
             .pSubpasses = &(VkSubpassDescription){
                .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
                .colorAttachmentCount = 1,
                .pColorAttachments = &(VkAttachmentReference){
                   .attachment = 0,
                   .layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                },
             },
         },
         NULL, &rp));
   VkFramebuffer fb = VK_NULL_HANDLE;
   CHECK(vkCreateFramebuffer(dev, &(VkFramebufferCreateInfo){
             .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
             .renderPass = rp,
             .attachmentCount = 1,
             .pAttachments = &view,
             .width = 8,
             .height = 8,
         },
         NULL, &fb));

   /* Pipeline layout + shader modules + graphics pipeline. The ICD
    * compiles the stages through agx3c here (vertex plain; fragment with
    * --fs-epilog --no-promote for the template-engine replay). */
   VkPipelineLayout layout = VK_NULL_HANDLE;
   CHECK(vkCreatePipelineLayout(dev, &(VkPipelineLayoutCreateInfo){
             .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
         },
         NULL, &layout));
   VkShaderModule vmod = VK_NULL_HANDLE, fmod = VK_NULL_HANDLE;
   CHECK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){
             .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
             .codeSize = vert_len,
             .pCode = (const uint32_t *)vert,
         },
         NULL, &vmod));
   CHECK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){
             .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
             .codeSize = frag_len,
             .pCode = (const uint32_t *)frag,
         },
         NULL, &fmod));
   VkPipeline pipe = VK_NULL_HANDLE;
   VkPipelineShaderStageCreateInfo stages[2] = {
      {
         .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_VERTEX_BIT,
         .module = vmod,
         .pName = "main",
      },
      {
         .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_FRAGMENT_BIT,
         .module = fmod,
         .pName = "main",
      },
   };
   CHECK(vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1,
         &(VkGraphicsPipelineCreateInfo){
            .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            .stageCount = 2,
            .pStages = stages,
            .layout = layout,
            .renderPass = rp,
            .subpass = 0,
         },
         NULL, &pipe));
   printf("graphics pipeline created (VS+FS agx3c-compiled, FS epilog linked)\n");

   /* Vertex buffer (dummy; the replay engine rewrites the captured slot). */
   VkBuffer vbuf = VK_NULL_HANDLE;
   CHECK(vkCreateBuffer(dev, &(VkBufferCreateInfo){
             .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
             .size = 64,
             .usage = VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
         },
         NULL, &vbuf));
   VkDeviceMemory vmem = VK_NULL_HANDLE;
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){
             .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
             .allocationSize = 256,
             .memoryTypeIndex = 0,
         },
         NULL, &vmem));
   CHECK(vkBindBufferMemory(dev, vbuf, vmem, 0));
   /* Write the fullscreen-triangle vertices (the ICD reads them from the
    * buffer's host backing at submit). */
   {
      float *vptr = NULL;
      CHECK(vkMapMemory(dev, vmem, 0, 256, 0, (void **)&vptr));
      const float tri[6] = {-1.f, -1.f, 3.f, -1.f, -1.f, 3.f};
      memcpy(vptr, tri, sizeof(tri));
      vkUnmapMemory(dev, vmem);
   }

   /* Command buffer recording. */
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
   vkCmdBeginRenderPass(cmd, &(VkRenderPassBeginInfo){
             .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
             .renderPass = rp,
             .framebuffer = fb,
             .renderArea = {{0, 0}, {8, 8}},
             .clearValueCount = 1,
             .pClearValues = &(VkClearValue){
                .color = {{0.f, 0.f, 0.f, 1.f}},
             },
         },
         VK_SUBPASS_CONTENTS_INLINE);
   vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipe);
   vkCmdBindVertexBuffers(cmd, 0, 1, &vbuf, &(VkDeviceSize){0});
   vkCmdSetViewport(cmd, 0, 1, &(VkViewport){
      .x = 0, .y = 0, .width = 8, .height = 8, .minDepth = 0, .maxDepth = 1,
   });
   vkCmdSetScissor(cmd, 0, 1, &(VkRect2D){{0, 0}, {8, 8}});
   vkCmdDraw(cmd, 3, 1, 0, 0);
   vkCmdEndRenderPass(cmd);
   CHECK(vkEndCommandBuffer(cmd));
   printf("command buffer recorded (render pass + triangle draw)\n");

   /* Submit through the template engine: the recorded triangle (authored
    * green fragment shader + authored fullscreen vertices) must render and
    * the resolved view must land in the image's bound memory. */
   VkFence fence = VK_NULL_HANDLE;
   CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){
             .sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
         },
         NULL, &fence));
   CHECK(vkQueueSubmit(queue, 1,
         &(VkSubmitInfo){
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
            .commandBufferCount = 1,
            .pCommandBuffers = &cmd,
         },
         fence));
   printf("graphics submit OK (template engine rendered)\n");
   CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000));

   /* Pixel verification: const_frag is vec4(0,1,0,1) (green) and the
    * vertex shader covers the full viewport, so every one of the 64 BGRA8
    * pixels must be 00 ff 00 ff. */
   {
      void *iptr = NULL;
      CHECK(vkMapMemory(dev, mem, 0, reqs.size, 0, &iptr));
      const uint8_t *px = (const uint8_t *)iptr;
      int green = 0;
      for (uint32_t i = 0; i + 3 < 8 * 8 * 4; i += 4)
         if (px[i] == 0x00 && px[i + 1] == 0xff && px[i + 2] == 0x00 &&
             px[i + 3] == 0xff)
            green++;
      printf("image pixels: %d/64 green (00 ff 00 ff BGRA8)\n", green);
      if (green != 64) {
         fprintf(stderr, "FAIL: expected 64/64 green, got %d\n", green);
         fprintf(stderr, "first 16 pixels:");
         for (uint32_t i = 0; i < 64; i += 4)
            fprintf(stderr, " %02x%02x%02x%02x", px[i], px[i+1], px[i+2], px[i+3]);
         fprintf(stderr, "\n");
         failures++;
      }
      vkUnmapMemory(dev, mem);
   }

   /* ---- Phase 2: the game's init-chain surface (NOTES build queue) ---- */

   /* Instance extensions: VK_KHR_surface + VK_EXT_metal_surface. */
   {
      uint32_t n = 0;
      CHECK(vkEnumerateInstanceExtensionProperties(NULL, &n, NULL));
      VkExtensionProperties exts[8];
      if (n > 8)
         n = 8;
      CHECK(vkEnumerateInstanceExtensionProperties(NULL, &n, exts));
      int has_surface = 0, has_metal = 0;
      for (uint32_t i = 0; i < n; i++) {
         if (!strcmp(exts[i].extensionName, "VK_KHR_surface"))
            has_surface = 1;
         if (!strcmp(exts[i].extensionName, "VK_EXT_metal_surface"))
            has_metal = 1;
      }
      printf("instance extensions: %u (surface=%d metal=%d)\n", n,
             has_surface, has_metal);
      if (!has_surface || !has_metal) {
         fprintf(stderr, "FAIL: missing instance surface extensions\n");
         failures++;
      }
   }

   /* Device extensions: the game's required set. */
   {
      uint32_t n = 0;
      CHECK(vkEnumerateDeviceExtensionProperties(phys, NULL, &n, NULL));
      VkExtensionProperties exts[16];
      if (n > 16)
         n = 16;
      CHECK(vkEnumerateDeviceExtensionProperties(phys, NULL, &n, exts));
      static const char *want[] = {
         "VK_KHR_swapchain", "VK_KHR_dynamic_rendering",
         "VK_KHR_push_descriptor", "VK_KHR_synchronization2",
         "VK_EXT_vertex_attribute_divisor", "VK_KHR_portability_subset",
      };
      for (size_t w = 0; w < sizeof(want) / sizeof(want[0]); w++) {
         int found = 0;
         for (uint32_t i = 0; i < n; i++)
            if (!strcmp(exts[i].extensionName, want[w]))
               found = 1;
         if (!found) {
            fprintf(stderr, "FAIL: device extension %s missing\n", want[w]);
            failures++;
         }
      }
      printf("device extensions: %u\n", n);
   }

   /* Features2: the pNext structs the game's FeatureSets use. */
   {
      VkPhysicalDeviceVulkan11Features f11 = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES};
      VkPhysicalDeviceVulkan12Features f12 = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
         .pNext = &f11};
      VkPhysicalDeviceSynchronization2Features fsync = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES,
         .pNext = &f12};
      VkPhysicalDeviceDynamicRenderingFeatures fdyn = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES,
         .pNext = &fsync};
      VkPhysicalDeviceFeatures2 f2 = {
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
         .pNext = &fdyn};
      vkGetPhysicalDeviceFeatures2(phys, &f2);
      int ok = f2.features.multiDrawIndirect && f2.features.samplerAnisotropy
            && f11.shaderDrawParameters && f12.timelineSemaphore
            && f12.hostQueryReset && fsync.synchronization2
            && fdyn.dynamicRendering;
      printf("features2: multiDraw=%d sdp=%d timeline=%d hqr=%d sync2=%d dyn=%d\n",
             f2.features.multiDrawIndirect, f11.shaderDrawParameters,
             f12.timelineSemaphore, f12.hostQueryReset, fsync.synchronization2,
             fdyn.dynamicRendering);
      if (!ok) {
         fprintf(stderr, "FAIL: features2 chain incomplete\n");
         failures++;
      }
   }

   /* Surface (dummy CAMetalLayer pointer — stored, not dereferenced). */
   {
      /* A REAL offscreen CAMetalLayer: the ICD's v0 pixel path calls
       * nextDrawable/replaceRegion/present through the ObjC runtime —
       * a dummy pointer segfaults objc_msgSend (run 25 selftest crash). */
      Class metalLayerCls = objc_lookUpClass("CAMetalLayer");
      id (*msg_alloc)(Class, SEL) = (id (*)(Class, SEL))objc_msgSend;
      id (*msg_init)(id, SEL) = (id (*)(id, SEL))objc_msgSend;
      id realLayer = NULL;
      if (metalLayerCls) {
         realLayer = msg_init(msg_alloc(metalLayerCls,
                                        sel_registerName("alloc")),
                              sel_registerName("init"));
      }
      VkSurfaceKHR surf = VK_NULL_HANDLE;
      CHECK(vkCreateMetalSurfaceEXT(inst, &(VkMetalSurfaceCreateInfoEXT){
                .sType = VK_STRUCTURE_TYPE_METAL_SURFACE_CREATE_INFO_EXT,
                .pNext = NULL,
                .pLayer = realLayer,
            },
            NULL, &surf));
      VkBool32 supported = VK_FALSE;
      CHECK(vkGetPhysicalDeviceSurfaceSupportKHR(phys, 0, surf, &supported));
      VkSurfaceCapabilitiesKHR caps;
      CHECK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(phys, surf, &caps));
      uint32_t fcount = 0;
      CHECK(vkGetPhysicalDeviceSurfaceFormatsKHR(phys, surf, &fcount, NULL));
      uint32_t pcount = 0;
      CHECK(vkGetPhysicalDeviceSurfacePresentModesKHR(phys, surf, &pcount, NULL));
      printf("surface: supported=%d caps=%ux%u..%ux%u formats=%u modes=%u\n",
             supported, caps.minImageExtent.width, caps.minImageExtent.height,
             caps.maxImageExtent.width, caps.maxImageExtent.height, fcount,
             pcount);
      if (!supported || caps.maxImageExtent.width < 64) {
         fprintf(stderr, "FAIL: surface capabilities inadequate\n");
         failures++;
      }

      /* Swapchain lifecycle: create, images, acquire, present, destroy. */
      VkSwapchainKHR sc = VK_NULL_HANDLE;
      CHECK(vkCreateSwapchainKHR(dev, &(VkSwapchainCreateInfoKHR){
                .sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
                .pNext = NULL,
                .surface = surf,
                .minImageCount = 2,
                .imageFormat = VK_FORMAT_B8G8R8A8_UNORM,
                .imageColorSpace = VK_COLOR_SPACE_SRGB_NONLINEAR_KHR,
                .imageExtent = {64, 64},
                .imageArrayLayers = 1,
                .imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                .imageSharingMode = VK_SHARING_MODE_EXCLUSIVE,
                .queueFamilyIndexCount = 0,
                .pQueueFamilyIndices = NULL,
                .preTransform = VK_SURFACE_TRANSFORM_IDENTITY_BIT_KHR,
                .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
                .presentMode = VK_PRESENT_MODE_FIFO_KHR,
                .clipped = VK_TRUE,
                .oldSwapchain = VK_NULL_HANDLE,
            },
            NULL, &sc));
      uint32_t icount = 0;
      CHECK(vkGetSwapchainImagesKHR(dev, sc, &icount, NULL));
      VkImage imgs[4];
      if (icount > 4)
         icount = 4;
      CHECK(vkGetSwapchainImagesKHR(dev, sc, &icount, imgs));
      VkSemaphore sem = VK_NULL_HANDLE;
      CHECK(vkCreateSemaphore(dev, &(VkSemaphoreCreateInfo){
                .sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO},
            NULL, &sem));
      uint32_t img_index = 0;
      CHECK(vkAcquireNextImageKHR(dev, sc, 1000000, sem, VK_NULL_HANDLE,
                                  &img_index));
      VkPresentInfoKHR pi = {
         .sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
         .waitSemaphoreCount = 1,
         .pWaitSemaphores = &sem,
         .swapchainCount = 1,
         .pSwapchains = &sc,
         .pImageIndices = &img_index,
      };
      CHECK(vkQueuePresentKHR(queue, &pi));
      printf("swapchain: %u images (64x64), acquire idx=%u, present ok\n",
             icount, img_index);
      vkDestroySemaphore(dev, sem, NULL);
      vkDestroySwapchainKHR(dev, sc, NULL);
      vkDestroySurfaceKHR(inst, surf, NULL);
   }

   vkDestroyFence(dev, fence, NULL);
   vkFreeCommandBuffers(dev, pool, 1, &cmd);
   vkDestroyCommandPool(dev, pool, NULL);
   vkDestroyBuffer(dev, vbuf, NULL);
   vkFreeMemory(dev, vmem, NULL);
   vkDestroyPipeline(dev, pipe, NULL);
   vkDestroyShaderModule(dev, vmod, NULL);
   vkDestroyShaderModule(dev, fmod, NULL);
   vkDestroyPipelineLayout(dev, layout, NULL);
   vkDestroyFramebuffer(dev, fb, NULL);
   vkDestroyRenderPass(dev, rp, NULL);
   vkDestroyImageView(dev, view, NULL);
   vkFreeMemory(dev, mem, NULL);
   vkDestroyImage(dev, img, NULL);
   vkDestroyDevice(dev, NULL);
   vkDestroyInstance(inst, NULL);

done:
   free(vert);
   free(frag);
   if (failures) {
      printf("ICD GRAPHICS SELFTEST FAIL (%d)\n", failures);
      return 1;
   }
   printf("ICD GRAPHICS SELFTEST PASS\n");
   return 0;
}
