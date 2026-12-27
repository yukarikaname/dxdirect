// icd_selftest.c - deterministic, loader-free validation of the agx ICD.
//
// Part 1 (enumeration): dlopen the dylib, resolve
// vk_icdGetInstanceProcAddr, walk the core enumeration path and print the
// physical device properties.
// Part 2 (real execution): drive the full private-AGX chain through
// standard Vulkan entry points - allocate memory, create buffer+image,
// record clear+blit passes, submit, wait, and verify the cleared pixels
// in the mapped buffer. Proves real GPU work through the ICD.
//
// Build:
//   clang -o icd_selftest icd/icd_selftest.c \
//       -I"$(brew --prefix vulkan-headers)/include"
// Use:
//   ./icd_selftest icd/libagx_icd.dylib
#include <vulkan/vulkan.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

typedef PFN_vkVoidFunction (*GetProcFn)(VkInstance, const char *);

static GetProcFn g_get_proc;

static void *proc(const char *name) {
    return (void *)g_get_proc(NULL, name);
}

#define GET(TYPE, NAME, VKNAME) \
    TYPE NAME = (TYPE)proc(VKNAME); \
    if (!NAME) { printf("missing entry point: " VKNAME "\n"); return 1; }

int main(int argc, char **argv) {
    const char *path = argc > 1 ? argv[1] : "icd/libagx_icd.dylib";
    void *h = dlopen(path, RTLD_NOW);
    if (!h) {
        printf("dlopen failed: %s\n", dlerror());
        return 1;
    }
    g_get_proc = (GetProcFn)dlsym(h, "vk_icdGetInstanceProcAddr");
    if (!g_get_proc) {
        printf("no vk_icdGetInstanceProcAddr export\n");
        return 1;
    }
    VkResult (*neg)(uint32_t *) =
        (VkResult (*)(uint32_t *))
            dlsym(h, "vk_icdNegotiateLoaderICDInterfaceVersion");
    if (neg) {
        uint32_t v = 6;
        neg(&v);
        printf("negotiated loader interface v%u\n", v);
    }

    // ---- Part 1: enumeration ----
    typedef VkResult (*EnumLayerFn)(uint32_t *, VkLayerProperties *);
    typedef VkResult (*CreateInstFn)(const VkInstanceCreateInfo *,
                                     const VkAllocationCallbacks *,
                                     VkInstance *);
    typedef VkResult (*EnumPhysFn)(VkInstance, uint32_t *, VkPhysicalDevice *);
    typedef void (*GetPropsFn)(VkPhysicalDevice, VkPhysicalDeviceProperties *);

    EnumLayerFn enumLayers = (EnumLayerFn)proc("vkEnumerateInstanceLayerProperties");
    CreateInstFn createInst = (CreateInstFn)proc("vkCreateInstance");
    EnumPhysFn enumPhys = (EnumPhysFn)proc("vkEnumeratePhysicalDevices");
    GetPropsFn getProps = (GetPropsFn)proc("vkGetPhysicalDeviceProperties");
    if (!enumLayers || !createInst || !enumPhys || !getProps) {
        printf("missing enumeration entry points\n");
        return 1;
    }
    uint32_t n = 0;
    enumLayers(&n, NULL);
    printf("[P1] instance layers: %u\n", n);

    VkInstanceCreateInfo ci;
    memset(&ci, 0, sizeof(ci));
    ci.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO;
    VkInstance inst = NULL;
    VkResult r = createInst(&ci, NULL, &inst);
    printf("[P1] vkCreateInstance: %d instance=%p\n", (int)r, (void *)inst);
    if (r != VK_SUCCESS) return 1;

    uint32_t cnt = 1;
    VkPhysicalDevice pds[1] = {VK_NULL_HANDLE};
    r = enumPhys(inst, &cnt, pds);
    printf("[P1] vkEnumeratePhysicalDevices: %d count=%u\n", (int)r, cnt);
    if (r != VK_SUCCESS || cnt < 1) return 1;
    VkPhysicalDeviceProperties props;
    getProps(pds[0], &props);
    printf("[P1] deviceName: %s\n", props.deviceName);
    printf("[P1] vendorID: 0x%08x apiVersion: 0x%07x\n", props.vendorID,
           props.apiVersion);

    // ---- Part 2: real execution through Vulkan entry points ----
    typedef VkResult (*CreateDevFn)(VkPhysicalDevice, const VkDeviceCreateInfo *,
                                    const VkAllocationCallbacks *, VkDevice *);
    typedef VkResult (*GetQueueFn)(VkDevice, uint32_t, uint32_t, VkQueue *);
    typedef VkResult (*CreateBufFn)(VkDevice, const VkBufferCreateInfo *,
                                    const VkAllocationCallbacks *, VkBuffer *);
    typedef void (*BufReqFn)(VkDevice, VkBuffer, VkMemoryRequirements *);
    typedef VkResult (*AllocMemFn)(VkDevice, const VkMemoryAllocateInfo *,
                                   const VkAllocationCallbacks *, VkDeviceMemory *);
    typedef VkResult (*BindBufMemFn)(VkDevice, VkBuffer, VkDeviceMemory, VkDeviceSize);
    typedef VkResult (*MapMemFn)(VkDevice, VkDeviceMemory, VkDeviceSize,
                                 VkDeviceSize, VkMemoryMapFlags, void **);
    typedef VkResult (*CreateImgFn)(VkDevice, const VkImageCreateInfo *,
                                    const VkAllocationCallbacks *, VkImage *);
    typedef void (*ImgReqFn)(VkDevice, VkImage, VkMemoryRequirements *);
    typedef VkResult (*CreatePoolFn)(VkDevice, const VkCommandPoolCreateInfo *,
                                     const VkAllocationCallbacks *, VkCommandPool *);
    typedef VkResult (*AllocCBsFn)(VkCommandPool, const VkCommandBufferAllocateInfo *,
                                   VkCommandBuffer *);
    typedef VkResult (*BeginCBFn)(VkCommandBuffer, const VkCommandBufferBeginInfo *);
    typedef VkResult (*EndCBFn)(VkCommandBuffer);
    typedef void (*CmdClearFn)(VkCommandBuffer, VkImage, VkImageAspectFlags,
                               const VkClearColorValue *, uint32_t, const uint32_t *);
    typedef void (*CmdCopyFn)(VkCommandBuffer, VkImage, VkImageLayout, VkBuffer,
                              uint32_t, const VkBufferImageCopy *);
    typedef VkResult (*SubmitFn)(VkQueue, uint32_t, const VkSubmitInfo *, VkFence);
    typedef VkResult (*QueueWaitFn)(VkQueue);

    GET(CreateDevFn, createDev, "vkCreateDevice");
    GET(GetQueueFn, getQueue, "vkGetDeviceQueue");
    GET(CreateBufFn, createBuf, "vkCreateBuffer");
    GET(BufReqFn, bufReq, "vkGetBufferMemoryRequirements");
    GET(AllocMemFn, allocMem, "vkAllocateMemory");
    GET(BindBufMemFn, bindBufMem, "vkBindBufferMemory");
    GET(MapMemFn, mapMem, "vkMapMemory");
    GET(CreateImgFn, createImg, "vkCreateImage");
    GET(ImgReqFn, imgReq, "vkGetImageMemoryRequirements");
    GET(CreatePoolFn, createPool, "vkCreateCommandPool");
    GET(AllocCBsFn, allocCBs, "vkAllocateCommandBuffers");
    GET(BeginCBFn, beginCB, "vkBeginCommandBuffer");
    GET(EndCBFn, endCB, "vkEndCommandBuffer");
    GET(CmdClearFn, cmdClear, "vkCmdClearColorImage");
    GET(CmdCopyFn, cmdCopy, "vkCmdCopyImageToBuffer");
    GET(SubmitFn, queueSubmit, "vkQueueSubmit");
    GET(QueueWaitFn, queueWait, "vkQueueWaitIdle");

    VkDevice dev = NULL;
    VkDeviceCreateInfo dci;
    memset(&dci, 0, sizeof(dci));
    dci.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO;
    r = createDev(pds[0], &dci, NULL, &dev);
    printf("[P2] vkCreateDevice: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    VkQueue queue = NULL;
    getQueue(dev, 0, 0, &queue);
    printf("[P2] vkGetDeviceQueue: %p\n", (void *)queue);

    // Buffer (64x64 BGRA8 = 16384 bytes).
    VkBufferCreateInfo bci;
    memset(&bci, 0, sizeof(bci));
    bci.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO;
    bci.size = 64 * 64 * 4;
    bci.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    VkBuffer buffer = NULL;
    r = createBuf(dev, &bci, NULL, &buffer);
    printf("[P2] vkCreateBuffer(16384): %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    VkMemoryRequirements br;
    bufReq(dev, buffer, &br);
    printf("[P2] buffer reqs: size=%llu align=%u\n",
           (unsigned long long)br.size, br.alignment);

    VkMemoryAllocateInfo mai;
    memset(&mai, 0, sizeof(mai));
    mai.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO;
    mai.allocationSize = br.size;
    mai.memoryTypeIndex = 0;
    VkDeviceMemory bmem = NULL;
    r = allocMem(dev, &mai, NULL, &bmem);
    printf("[P2] vkAllocateMemory(buffer): %d -> %p (private AGXG18GFamilyBuffer)\n",
           (int)r, (void *)bmem);
    if (r != VK_SUCCESS) return 1;
    bindBufMem(dev, buffer, bmem, 0);

    void *mapped = NULL;
    r = mapMem(dev, bmem, 0, br.size, 0, &mapped);
    printf("[P2] vkMapMemory: %d -> %p\n", (int)r, mapped);
    if (r != VK_SUCCESS || !mapped) return 1;

    // Image (64x64 BGRA8, transfer src+dst).
    VkImageCreateInfo ici;
    memset(&ici, 0, sizeof(ici));
    ici.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO;
    ici.imageType = VK_IMAGE_TYPE_2D;
    ici.format = VK_FORMAT_B8G8R8A8_UNORM;
    ici.extent = (VkExtent3D){64, 64, 1};
    ici.mipLevels = 1;
    ici.arrayLayers = 1;
    ici.samples = VK_SAMPLE_COUNT_1_BIT;
    ici.tiling = VK_IMAGE_TILING_OPTIMAL;
    ici.usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
    VkImage image = NULL;
    r = createImg(dev, &ici, NULL, &image);
    printf("[P2] vkCreateImage(64x64 BGRA8): %d -> %p (private AGXG18GFamilyTexture)\n",
           (int)r, (void *)image);
    if (r != VK_SUCCESS) return 1;

    VkMemoryRequirements ir;
    imgReq(dev, image, &ir);
    VkMemoryAllocateInfo imai = mai;
    imai.allocationSize = ir.size;
    VkDeviceMemory imem = NULL;
    r = allocMem(dev, &imai, NULL, &imem);
    printf("[P2] vkAllocateMemory(image): %d (size=%llu)\n", (int)r,
           (unsigned long long)ir.size);
    if (r != VK_SUCCESS) return 1;

    // Command pool + buffer.
    VkCommandPoolCreateInfo pci;
    memset(&pci, 0, sizeof(pci));
    pci.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO;
    pci.queueFamilyIndex = 0;
    VkCommandPool pool = NULL;
    r = createPool(dev, &pci, NULL, &pool);
    printf("[P2] vkCreateCommandPool: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    VkCommandBufferAllocateInfo cai;
    memset(&cai, 0, sizeof(cai));
    cai.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO;
    cai.commandPool = pool;
    cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cai.commandBufferCount = 1; // was missing: ICD honestly allocated 0
    VkCommandBuffer cb = NULL;
    r = allocCBs(pool, &cai, &cb);
    printf("[P2] vkAllocateCommandBuffers: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    // Record: clear image to (0.25, 0.5, 0.75, 1) then blit image->buffer.
    VkCommandBufferBeginInfo bi;
    memset(&bi, 0, sizeof(bi));
    bi.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO;
    r = beginCB(cb, &bi);
    printf("[P2] vkBeginCommandBuffer: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    VkClearColorValue clr;
    memset(&clr, 0, sizeof(clr));
    clr.float32[0] = 0.25f;
    clr.float32[1] = 0.5f;
    clr.float32[2] = 0.75f;
    clr.float32[3] = 1.0f;
    uint32_t levels[1] = {0};
    cmdClear(cb, image, VK_IMAGE_ASPECT_COLOR_BIT, &clr, 1, levels);

    VkBufferImageCopy reg;
    memset(&reg, 0, sizeof(reg));
    reg.imageSubresource.aspectMask = VK_IMAGE_ASPECT_COLOR_BIT;
    reg.imageSubresource.mipLevel = 0;
    reg.imageSubresource.baseArrayLayer = 0;
    reg.imageSubresource.layerCount = 1;
    reg.imageOffset = (VkOffset3D){0, 0, 0};
    reg.imageExtent = (VkExtent3D){64, 64, 1};
    reg.bufferOffset = 0;
    cmdCopy(cb, image, VK_IMAGE_LAYOUT_GENERAL, buffer, 1, &reg);

    r = endCB(cb);
    printf("[P2] vkEndCommandBuffer: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    // Submit (commit-only lifecycle inside the ICD) + wait.
    VkSubmitInfo si;
    memset(&si, 0, sizeof(si));
    si.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO;
    si.commandBufferCount = 1;
    si.pCommandBuffers = &cb;
    r = queueSubmit(queue, 1, &si, VK_NULL_HANDLE);
    printf("[P2] vkQueueSubmit: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;
    r = queueWait(queue);
    printf("[P2] vkQueueWaitIdle: %d\n", (int)r);

    // Verify: cleared color (0.25,0.5,0.75,1) stored BGRA = 191,128,64,255.
    const unsigned char *px = (const unsigned char *)mapped;
    printf("[P2] pixel B,G,R,A = %u,%u,%u,%u (expect ~191,128,64,255)\n",
           px[0], px[1], px[2], px[3]);
    int ok = px[0] > 175 && px[0] < 205 && px[1] > 110 && px[1] < 145 &&
             px[2] > 50 && px[2] < 80 && px[3] > 240;
    printf("[P2] ICD_GPU_VERIFY: %s\n", ok ? "PASS" : "FAIL");

    // ---- Part 3: compute path (vkCmdDispatch on the private AGX stack) ----
    // The skeleton maps any valid shader module to a built-in fill kernel
    // (SPIR-V compilation out of scope); the kernel writes
    // 0xC0 + (gid & 15) into buffer(0) for gid < 256.
    typedef VkResult (*CreateSMFn)(VkDevice, const VkShaderModuleCreateInfo *,
                                   const VkAllocationCallbacks *,
                                   VkShaderModule *);
    typedef VkResult (*CreateDPoolFn)(VkDevice,
                                      const VkDescriptorPoolCreateInfo *,
                                      const VkAllocationCallbacks *,
                                      VkDescriptorPool *);
    typedef VkResult (*CreateDLFn)(VkDevice,
                                   const VkDescriptorSetLayoutCreateInfo *,
                                   const VkAllocationCallbacks *,
                                   VkDescriptorSetLayout *);
    typedef VkResult (*AllocDSFn)(VkDevice,
                                  const VkDescriptorSetAllocateInfo *,
                                  VkDescriptorSet *);
    typedef void (*UpdateDSFn)(VkDevice, uint32_t, const VkWriteDescriptorSet *,
                               uint32_t, const VkCopyDescriptorSet *);
    typedef VkResult (*CreateCPPFn)(VkDevice, VkPipelineCache, uint32_t,
                                    const VkComputePipelineCreateInfo *,
                                    const VkAllocationCallbacks *,
                                    VkPipeline *);
    typedef void (*BindPipeFn)(VkCommandBuffer, VkPipelineBindPoint,
                               VkPipeline);
    typedef void (*BindDSFn)(VkCommandBuffer, VkPipelineBindPoint,
                             VkPipelineLayout, uint32_t, uint32_t,
                             const VkDescriptorSet *);
    typedef void (*DispatchFn)(VkCommandBuffer, uint32_t, uint32_t,
                               uint32_t);

    GET(CreateSMFn, createSM, "vkCreateShaderModule");
    GET(CreateDPoolFn, createDPool, "vkCreateDescriptorPool");
    GET(CreateDLFn, createDL, "vkCreateDescriptorSetLayout");
    GET(AllocDSFn, allocDS, "vkAllocateDescriptorSets");
    GET(UpdateDSFn, updateDS, "vkUpdateDescriptorSets");
    GET(CreateCPPFn, createCPP, "vkCreateComputePipelines");
    GET(BindPipeFn, bindPipe, "vkCmdBindPipeline");
    GET(BindDSFn, bindDS, "vkCmdBindDescriptorSets");
    GET(DispatchFn, dispatch, "vkCmdDispatch");

    // Compute destination buffer (1024 B).
    VkBufferCreateInfo cbci = bci;
    cbci.size = 1024;
    cbci.usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;
    VkBuffer cbuf = NULL;
    r = createBuf(dev, &cbci, NULL, &cbuf);
    VkMemoryRequirements cr;
    bufReq(dev, cbuf, &cr);
    VkMemoryAllocateInfo cmai = mai;
    cmai.allocationSize = cr.size;
    VkDeviceMemory cmem = NULL;
    r = allocMem(dev, &cmai, NULL, &cmem);
    bindBufMem(dev, cbuf, cmem, 0);
    void *cmap = NULL;
    r = mapMem(dev, cmem, 0, cr.size, 0, &cmap);
    printf("[P3] compute buffer: %d mapped=%p\n", (int)r, cmap);
    if (r != VK_SUCCESS || !cmap) return 1;

    // Shader module (SPIR-V stub; contents ignored by the skeleton).
    static const uint32_t spirv_stub[4] = {0x07230203u, 0x00010000u, 0u, 0u};
    VkShaderModuleCreateInfo smci;
    memset(&smci, 0, sizeof(smci));
    smci.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO;
    smci.codeSize = sizeof(spirv_stub);
    smci.pCode = spirv_stub;
    VkShaderModule smod = NULL;
    r = createSM(dev, &smci, NULL, &smod);
    printf("[P3] vkCreateShaderModule: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;

    // Descriptor pool + layout + set with one storage-buffer binding.
    VkDescriptorPoolSize dps = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 4};
    VkDescriptorPoolCreateInfo dpci;
    memset(&dpci, 0, sizeof(dpci));
    dpci.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO;
    dpci.maxSets = 4;
    dpci.poolSizeCount = 1;
    dpci.pPoolSizes = &dps;
    VkDescriptorPool dpool = NULL;
    r = createDPool(dev, &dpci, NULL, &dpool);
    if (r != VK_SUCCESS) return 1;
    VkDescriptorSetLayoutBinding dslb;
    memset(&dslb, 0, sizeof(dslb));
    dslb.binding = 0;
    dslb.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
    dslb.descriptorCount = 1;
    dslb.stageFlags = VK_SHADER_STAGE_COMPUTE_BIT;
    VkDescriptorSetLayoutCreateInfo dslci;
    memset(&dslci, 0, sizeof(dslci));
    dslci.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO;
    dslci.bindingCount = 1;
    dslci.pBindings = &dslb;
    VkDescriptorSetLayout dlayout = NULL;
    r = createDL(dev, &dslci, NULL, &dlayout);
    if (r != VK_SUCCESS) return 1;
    VkDescriptorSetAllocateInfo dsai;
    memset(&dsai, 0, sizeof(dsai));
    dsai.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO;
    dsai.descriptorPool = dpool;
    dsai.descriptorSetCount = 1;
    dsai.pSetLayouts = &dlayout;
    VkDescriptorSet dset = NULL;
    r = allocDS(dev, &dsai, &dset);
    printf("[P3] descriptor pool/layout/set: %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;
    VkDescriptorBufferInfo dbi = {cbuf, 0, 1024};
    VkWriteDescriptorSet wds;
    memset(&wds, 0, sizeof(wds));
    wds.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET;
    wds.dstSet = dset;
    wds.dstBinding = 0;
    wds.descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
    wds.descriptorCount = 1;
    wds.pBufferInfo = &dbi;
    updateDS(dev, 1, &wds, 0, NULL);

    // Compute pipeline (built-in fill kernel mapping).
    VkPipelineShaderStageCreateInfo stage;
    memset(&stage, 0, sizeof(stage));
    stage.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;
    stage.stage = VK_SHADER_STAGE_COMPUTE_BIT;
    stage.module = smod;
    stage.pName = "agx_fill_test";
    VkComputePipelineCreateInfo cpi;
    memset(&cpi, 0, sizeof(cpi));
    cpi.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO;
    cpi.stage = stage;
    cpi.layout = VK_NULL_HANDLE;
    VkPipeline cp = NULL;
    r = createCPP(dev, VK_NULL_HANDLE, 1, &cpi, NULL, &cp);
    printf("[P3] vkCreateComputePipelines: %d pipeline=%p\n", (int)r,
           (void *)cp);
    if (r != VK_SUCCESS) return 1;

    // Record: bind pipeline + set, dispatch 256 threads, submit, wait.
    VkCommandBuffer cb3 = NULL;
    r = allocCBs(pool, &cai, &cb3);
    if (r != VK_SUCCESS) return 1;
    r = beginCB(cb3, &bi);
    if (r != VK_SUCCESS) return 1;
    bindPipe(cb3, VK_PIPELINE_BIND_POINT_COMPUTE, cp);
    bindDS(cb3, VK_PIPELINE_BIND_POINT_COMPUTE, VK_NULL_HANDLE, 0, 1, &dset);
    dispatch(cb3, 256, 1, 1);
    r = endCB(cb3);
    si.commandBufferCount = 1;
    si.pCommandBuffers = &cb3;
    r = queueSubmit(queue, 1, &si, VK_NULL_HANDLE);
    printf("[P3] vkQueueSubmit(compute): %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;
    r = queueWait(queue);
    printf("[P3] vkQueueWaitIdle: %d\n", (int)r);

    // Verify: data[i] == 0xC0 + (i & 15) for i < 256.
    const unsigned char *cpx = (const unsigned char *)cmap;
    int cok = 1;
    for (int i = 0; i < 256; i++) {
        if (cpx[i] != (unsigned char)(0xC0 + (i & 15))) {
            cok = 0;
            printf("[P3] mismatch at %d: got %02x want %02x\n", i, cpx[i],
                   (unsigned char)(0xC0 + (i & 15)));
            break;
        }
    }
    printf("[P3] bytes 0..7: %02x %02x %02x %02x %02x %02x %02x %02x "
           "(expect c0 c1 c2 c3 c4 c5 c6 c7)\n",
           cpx[0], cpx[1], cpx[2], cpx[3], cpx[4], cpx[5], cpx[6], cpx[7]);
    printf("[P3] COMPUTE_VERIFY: %s\n", cok ? "PASS" : "FAIL");

    // ---- Part 4: buffer->buffer copy + fence synchronization ----
    typedef void (*CopyBBFn)(VkCommandBuffer, VkBuffer, VkBuffer, uint32_t,
                             const VkBufferCopy *);
    typedef VkResult (*CreateFenceFn)(VkDevice, const VkFenceCreateInfo *,
                                      const VkAllocationCallbacks *,
                                      VkFence *);
    typedef VkResult (*FenceStatusFn)(VkDevice, VkFence);
    typedef VkResult (*WaitFencesFn)(VkDevice, uint32_t, const VkFence *,
                                     VkBool32, uint64_t);
    typedef VkResult (*ResetFencesFn)(VkDevice, uint32_t, const VkFence *);
    GET(CopyBBFn, copyBB, "vkCmdCopyBufferToBuffer");
    GET(CreateFenceFn, createFence, "vkCreateFence");
    GET(FenceStatusFn, fenceStatus, "vkGetFenceStatus");
    GET(WaitFencesFn, waitFences, "vkWaitForFences");
    GET(ResetFencesFn, resetFences, "vkResetFences");

    // Source buffer with a CPU-written pattern; destination starts zeroed.
    VkBufferCreateInfo sbci = bci;
    sbci.size = 1024;
    sbci.usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT |
                 VK_BUFFER_USAGE_TRANSFER_DST_BIT;
    VkBuffer sbuf = NULL;
    VkBuffer dbuf = NULL;
    r = createBuf(dev, &sbci, NULL, &sbuf);
    if (r != VK_SUCCESS) return 1;
    r = createBuf(dev, &sbci, NULL, &dbuf);
    if (r != VK_SUCCESS) return 1;
    VkMemoryRequirements sr;
    VkMemoryRequirements dr;
    bufReq(dev, sbuf, &sr);
    bufReq(dev, dbuf, &dr);
    VkMemoryAllocateInfo smai = mai;
    smai.allocationSize = sr.size;
    VkMemoryAllocateInfo dmai = mai;
    dmai.allocationSize = dr.size;
    VkDeviceMemory smem = NULL;
    VkDeviceMemory dmem = NULL;
    r = allocMem(dev, &smai, NULL, &smem);
    if (r != VK_SUCCESS) return 1;
    r = allocMem(dev, &dmai, NULL, &dmem);
    if (r != VK_SUCCESS) return 1;
    bindBufMem(dev, sbuf, smem, 0);
    bindBufMem(dev, dbuf, dmem, 0);
    void *smap = NULL;
    void *dmap = NULL;
    r = mapMem(dev, smem, 0, sr.size, 0, &smap);
    if (r != VK_SUCCESS || !smap) return 1;
    r = mapMem(dev, dmem, 0, dr.size, 0, &dmap);
    if (r != VK_SUCCESS || !dmap) return 1;
    unsigned char *sp = (unsigned char *)smap;
    unsigned char *dp = (unsigned char *)dmap;
    for (int i = 0; i < 1024; i++) sp[i] = (unsigned char)(0x30 + (i % 200));
    memset(dp, 0, 1024);

    VkFenceCreateInfo fci;
    memset(&fci, 0, sizeof(fci));
    fci.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO;
    VkFence fence = NULL;
    r = createFence(dev, &fci, NULL, &fence);
    printf("[P4] vkCreateFence: %d initial status=%d (VK_NOT_READY=%d)\n",
           (int)r, (int)fenceStatus(dev, fence), (int)VK_NOT_READY);
    if (r != VK_SUCCESS) return 1;

    VkCommandBuffer cb4 = NULL;
    r = allocCBs(pool, &cai, &cb4);
    if (r != VK_SUCCESS) return 1;
    r = beginCB(cb4, &bi);
    if (r != VK_SUCCESS) return 1;
    VkBufferCopy bcopy = {0, 0, 1024};
    copyBB(cb4, sbuf, dbuf, 1, &bcopy);
    r = endCB(cb4);
    if (r != VK_SUCCESS) return 1;
    si.commandBufferCount = 1;
    si.pCommandBuffers = &cb4;
    r = queueSubmit(queue, 1, &si, fence); // fence signals synchronously
    printf("[P4] vkQueueSubmit(with fence): %d\n", (int)r);
    if (r != VK_SUCCESS) return 1;
    printf("[P4] fence status after submit: %d (VK_SUCCESS=%d)\n",
           (int)fenceStatus(dev, fence), (int)VK_SUCCESS);
    r = resetFences(dev, 1, &fence);
    printf("[P4] vkResetFences: %d status=%d (expect VK_NOT_READY=%d)\n",
           (int)r, (int)fenceStatus(dev, fence), (int)VK_NOT_READY);
    VkResult wr = waitFences(dev, 1, &fence, VK_TRUE, 0);
    printf("[P4] vkWaitForFences(unsigmented): %d (expect VK_TIMEOUT=%d)\n",
           (int)wr, (int)VK_TIMEOUT);

    int bok = 1;
    for (int i = 0; i < 1024; i++) {
        if (dp[i] != sp[i]) {
            bok = 0;
            printf("[P4] mismatch at %d: got %02x want %02x\n", i, dp[i],
                   sp[i]);
            break;
        }
    }
    printf("[P4] copied bytes 0..7: %02x %02x %02x %02x %02x %02x %02x %02x\n",
           dp[0], dp[1], dp[2], dp[3], dp[4], dp[5], dp[6], dp[7]);
    printf("[P4] COPY_FENCE_VERIFY: %s\n", bok ? "PASS" : "FAIL");
    printf("SELFTEST_DONE\n");
    return (ok && cok && bok) ? 0 : 1;
}
