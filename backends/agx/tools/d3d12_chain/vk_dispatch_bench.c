// Vulkan->Metal translation-stack per-dispatch cost, on the SAME machine
// as dxdirect's native path and the Metal baseline (metal_baseline.m).
//
// This measures the lower half of every dx12->metal chain on macOS
// (DXVK+MoltenVK and DXMT both bottom out at Metal the same way MoltenVK
// does here): the per-dispatch CPU cost a translated D3D12/Vulkan app
// pays through the translation stack + Metal runtime.
//
// Workload shape mirrors the dispatch-bound comparison surface: SMALL
// compute dispatches (64 threads), many per frame.
//
// Modes:
//   1. per-dispatch record+submit+wait   (the naive game loop)
//   2. batched: N dispatches in ONE CB   (amortized, GPU-inclusive)
//   3. pipelined: N CBs (1 dispatch each) submitted back-to-back, one
//      wait — the sustained counterpart of dxdirect --pipeline
//   4. record-only CPU cost (no submit)
//
// Build:
//   cc -O2 vk_dispatch_bench.c -o vk_dispatch_bench \
//      -I/opt/homebrew/include -L/opt/homebrew/lib -lvulkan
// Run:
//   VK_ICD_FILENAMES=MoltenVK/build/moltenvk-local-icd.json ./vk_dispatch_bench [add_comp.spv]
#include <vulkan/vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static double now_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e6 + ts.tv_nsec / 1e3;
}

#define CHECK(xmeta)                                             \
    do {                                                         \
        VkResult r_ = (xmeta);                                   \
        if (r_) {                                                \
            fprintf(stderr, "Vulkan error %d in %s at %s:%d\n",  \
                    r_, #xmeta, __FILE__, __LINE__);             \
            exit(1);                                             \
        }                                                        \
    } while (0)

#define N_CBS 4096
#define N_FLOATS 64

static VkInstance inst;
static VkDevice dev;
static VkQueue queue;
static VkCommandPool pool;
static VkPipeline pipeline;
static VkPipelineLayout pipeline_layout;
static VkDescriptorSet ds;
static VkCommandBuffer cbs[N_CBS];
static VkFence fence;
static VkDeviceMemory out_mem;
static float *out_map;

static void record_dispatches(VkCommandBuffer cb, int n) {
    VkCommandBufferBeginInfo bi = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
    };
    // Re-recording the same CB (the record-only loops) requires a reset.
    CHECK(vkResetCommandBuffer(cb, 0));
    CHECK(vkBeginCommandBuffer(cb, &bi));
    vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
    vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE,
                            pipeline_layout, 0, 1, &ds, 0, NULL);
    for (int i = 0; i < n; i++) vkCmdDispatch(cb, 1, 1, 1); // 64 threads (local_size_x)
    CHECK(vkEndCommandBuffer(cb));
}

static void submit_wait(VkCommandBuffer cb) {
    VkSubmitInfo si = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount = 1,
        .pCommandBuffers = &cb,
    };
    CHECK(vkQueueSubmit(queue, 1, &si, fence));
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 5000000000ull));
    CHECK(vkResetFences(dev, 1, &fence));
}

int main(int argc, char **argv) {
    const char *spv_path = argc > 1 ? argv[1] : "add_comp.spv";
    const int ndisp = 2000; // dispatches per mode (same count as metal_baseline)

    // ---- instance / device / queue ----
    VkInstanceCreateInfo ici = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .enabledExtensionCount = 1,
        .ppEnabledExtensionNames = (const char *[]){"VK_KHR_portability_enumeration"},
        .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
    };
    CHECK(vkCreateInstance(&ici, NULL, &inst));
    uint32_t nd = 0;
    CHECK(vkEnumeratePhysicalDevices(inst, &nd, NULL));
    VkPhysicalDevice phys[8];
    CHECK(vkEnumeratePhysicalDevices(inst, &nd, phys));
    uint32_t nf = 8;
    VkQueueFamilyProperties qfp[8];
    vkGetPhysicalDeviceQueueFamilyProperties(phys[0], &nf, qfp);
    uint32_t qf = 0;
    for (uint32_t i = 0; i < nf; i++)
        if (qfp[i].queueFlags & VK_QUEUE_COMPUTE_BIT) {
            qf = i;
            break;
        }
    float prio = 1.0f;
    VkDeviceQueueCreateInfo qci = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = qf,
        .queueCount = 1,
        .pQueuePriorities = &prio,
    };
    VkDeviceCreateInfo dci = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &qci,
    };
    CHECK(vkCreateDevice(phys[0], &dci, NULL, &dev));
    vkGetDeviceQueue(dev, qf, 0, &queue);

    // ---- SPIR-V + compute pipeline ----
    FILE *f = fopen(spv_path, "rb");
    if (!f) {
        fprintf(stderr, "cannot open %s\n", spv_path);
        return 1;
    }
    static uint8_t spv[1 << 20];
    size_t spv_n = fread(spv, 1, sizeof spv, f);
    fclose(f);
    VkShaderModuleCreateInfo smci = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = spv_n,
        .pCode = (const uint32_t *)spv,
    };
    VkShaderModule sm;
    CHECK(vkCreateShaderModule(dev, &smci, NULL, &sm));
    VkPipelineShaderStageCreateInfo stage = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        .stage = VK_SHADER_STAGE_COMPUTE_BIT,
        .module = sm,
        .pName = "main",
    };

    // ---- descriptors: 3 storage buffers ----
    VkDescriptorSetLayoutBinding bindings[3];
    for (int i = 0; i < 3; i++) {
        bindings[i] = (VkDescriptorSetLayoutBinding){
            .binding = i,
            .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            .descriptorCount = 1,
            .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
        };
    }
    VkDescriptorSetLayoutCreateInfo dlci = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 3,
        .pBindings = bindings,
    };
    VkDescriptorSetLayout dsl;
    CHECK(vkCreateDescriptorSetLayout(dev, &dlci, NULL, &dsl));
    VkPipelineLayoutCreateInfo plci = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1,
        .pSetLayouts = &dsl,
    };
    CHECK(vkCreatePipelineLayout(dev, &plci, NULL, &pipeline_layout));

    const VkDeviceSize BSZ = N_FLOATS * sizeof(float);
    VkBuffer bufs[3];
    VkDeviceMemory mems[3];
    void *maps[3];
    for (int i = 0; i < 3; i++) {
        VkBufferCreateInfo bci = {
            .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            .size = BSZ,
            .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
        };
        CHECK(vkCreateBuffer(dev, &bci, NULL, &bufs[i]));
        VkMemoryRequirements mr;
        vkGetBufferMemoryRequirements(dev, bufs[i], &mr);
        VkPhysicalDeviceMemoryProperties mp;
        vkGetPhysicalDeviceMemoryProperties(phys[0], &mp);
        uint32_t type = UINT32_MAX;
        for (uint32_t t = 0; t < mp.memoryTypeCount; t++)
            if ((mr.memoryTypeBits & (1u << t)) &&
                (mp.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
                type = t;
                break;
            }
        if (type == UINT32_MAX) {
            fprintf(stderr, "no host-visible memory type\n");
            return 1;
        }
        VkMemoryAllocateInfo mai = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = mr.size,
            .memoryTypeIndex = type,
        };
        CHECK(vkAllocateMemory(dev, &mai, NULL, &mems[i]));
        CHECK(vkBindBufferMemory(dev, bufs[i], mems[i], 0));
        CHECK(vkMapMemory(dev, mems[i], 0, BSZ, 0, &maps[i]));
        float *fp = maps[i];
        for (int j = 0; j < N_FLOATS; j++)
            fp[j] = (i == 0) ? (float)j : (i == 1) ? (float)(2 * j) : 0.0f;
    }
    out_mem = mems[2];
    out_map = maps[2];

    VkDescriptorBufferInfo dbi[3];
    for (int i = 0; i < 3; i++)
        dbi[i] = (VkDescriptorBufferInfo){.buffer = bufs[i], .offset = 0, .range = BSZ};
    VkWriteDescriptorSet wds[3];
    for (int i = 0; i < 3; i++)
        wds[i] = (VkWriteDescriptorSet){
            .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            .dstSet = VK_NULL_HANDLE, // set below
            .dstBinding = i,
            .descriptorCount = 1,
            .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            .pBufferInfo = &dbi[i],
        };
    VkDescriptorPoolSize ps = {
        .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 3,
    };
    VkDescriptorPool dp;
    CHECK(vkCreateDescriptorPool(dev, &(VkDescriptorPoolCreateInfo){
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1,
        .poolSizeCount = 1,
        .pPoolSizes = &ps,
    }, NULL, &dp));
    CHECK(vkAllocateDescriptorSets(dev, &(VkDescriptorSetAllocateInfo){
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = dp,
        .descriptorSetCount = 1,
        .pSetLayouts = &dsl,
    }, &ds));
    for (int i = 0; i < 3; i++) wds[i].dstSet = ds;
    vkUpdateDescriptorSets(dev, 3, wds, 0, NULL);

    VkComputePipelineCreateInfo cpici = {
        .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .stage = stage,
        .layout = pipeline_layout,
    };
    CHECK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpici, NULL, &pipeline));

    // ---- command pool + buffers + fence ----
    CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        .queueFamilyIndex = qf,
    }, NULL, &pool));
    for (int i = 0; i < N_CBS; i++)
        CHECK(vkAllocateCommandBuffers(dev, &(VkCommandBufferAllocateInfo){
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            .commandPool = pool,
            .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            .commandBufferCount = 1,
        }, &cbs[i]));
    CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){
        .sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
    }, NULL, &fence));

    // RECORD-ONLY mode (VK_BENCH_RECORD_ONLY=1): everything up to
    // command-buffer RECORDING is CPU-side (device init, SPIR-V JIT via
    // the Metal compiler service, CB recording) — NO vkQueueSubmit, so
    // no GPU scheduler jobs, zero wedge risk. Modes 1-3 (which submit)
    // are skipped; mode 4 (record-only CPU cost) still runs. This
    // measures the translation stack's CPU-side per-dispatch cost —
    // the surface where dxdirect's batching win lives.
    const int record_only = getenv("VK_BENCH_RECORD_ONLY") != NULL;
    if (!record_only) {
        // correctness gate: one batched run, check out[0] == 0 + 0
        record_dispatches(cbs[0], 4);
        submit_wait(cbs[0]);
        if (out_map[0] != 0.0f) {
            fprintf(stderr, "compute wrong: out[0]=%f\n", out_map[0]);
            return 1;
        }
    }

    double m1 = 0, m2 = 0, m3 = 0;
    if (!record_only) {
        // ---- mode 1: per-dispatch record+submit+wait ----
        double t0 = now_us();
        for (int i = 0; i < ndisp; i++) {
            record_dispatches(cbs[0], 1);
            submit_wait(cbs[0]);
        }
        m1 = (now_us() - t0) / ndisp;

        // ---- mode 2: batched, one CB, N dispatches ----
        t0 = now_us();
        record_dispatches(cbs[0], ndisp);
        submit_wait(cbs[0]);
        m2 = (now_us() - t0) / ndisp;

        // ---- mode 3: pipelined sustained — N_CBS CBs, one dispatch
        // each, all submitted back-to-back, one wait ----
        int rounds = ndisp / N_CBS + (ndisp % N_CBS ? 1 : 0);
        t0 = now_us();
        for (int r = 0; r < rounds; r++) {
            int chunk = (r == rounds - 1 && ndisp % N_CBS) ? ndisp % N_CBS : N_CBS;
            for (int i = 0; i < chunk; i++) {
                record_dispatches(cbs[i], 1);
                VkSubmitInfo si = {
                    .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                    .commandBufferCount = 1,
                    .pCommandBuffers = &cbs[i],
                };
                CHECK(vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
            }
        }
        CHECK(vkQueueWaitIdle(queue));
        m3 = (now_us() - t0) / ndisp;
    }

    // ---- mode 4: record-only CPU cost (no submit — zero GPU risk) ----
    double t0 = now_us();
    for (int i = 0; i < ndisp / 64; i++) record_dispatches(cbs[0], 64);
    double m4 = (now_us() - t0) / (ndisp / 64) / 64;
    // Also: per-CB record overhead (begin/bind/descriptor/end + 1 dispatch)
    // — the shape a per-dispatch game loop pays.
    t0 = now_us();
    for (int i = 0; i < ndisp; i++) record_dispatches(cbs[0], 1);
    double m4b = (now_us() - t0) / ndisp;

    printf("vk_dispatch_bench%s (Vulkan->Metal, %d threads/dispatch, %d dispatches)\n",
           record_only ? " [RECORD-ONLY: no submits]" : "", N_FLOATS, ndisp);
    if (!record_only) {
        printf("1. per-dispatch record+submit+wait: %.3f us/dispatch\n", m1);
        printf("2. batched in one CB (GPU-incl):    %.3f us/dispatch\n", m2);
        printf("3. pipelined (sustained, GPU-incl): %.3f us/dispatch\n", m3);
    }
    printf("4. record-only CPU (64 disp/CB):     %.3f us/dispatch\n", m4);
    printf("5. record-only CPU (1 disp/CB):      %.3f us/dispatch (per-CB loop shape)\n", m4b);
    return 0;
}