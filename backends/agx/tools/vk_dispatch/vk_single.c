// Minimal single-dispatch Vulkan probe — the KosmicKrisp wedge triage.
//
// One instance, one device, one queue, one tiny compute dispatch,
// vkQueueWaitIdle. Progress to stderr after EVERY step, so a hang pins
// the exact call. If this wedges the GPU, the wedge reproduces with the
// smallest possible footprint (n=1, no bench machinery).
//
// Build:
//   cc -O2 vk_single.c -o vk_single -I/opt/homebrew/include \
//      -L/opt/homebrew/lib -lvulkan
// Run (30s watchdog):
//   timeout 30 env VK_ICD_FILENAMES=<icd.json> ./vk_single add_comp.spv
#include <vulkan/vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

static void step(const char *what) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    fprintf(stderr, "[%ld.%03ld] %s\n", ts.tv_sec, ts.tv_nsec / 1000000, what);
    fflush(stderr);
}

#define CHECK(x)                                              \
    do {                                                      \
        VkResult r_ = (x);                                    \
        if (r_) {                                             \
            fprintf(stderr, "Vulkan error %d in %s\n", r_, #x); \
            exit(1);                                          \
        }                                                     \
    } while (0)

int main(int argc, char **argv) {
    const char *spv = argc > 1 ? argv[1] : "add_comp.spv";
    step("1 instance");
    VkInstanceCreateInfo ici = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .enabledExtensionCount = 1,
        .ppEnabledExtensionNames = (const char *[]){"VK_KHR_portability_enumeration"},
        .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
    };
    VkInstance inst;
    CHECK(vkCreateInstance(&ici, NULL, &inst));

    step("2 enumerate");
    uint32_t nd = 0;
    vkEnumeratePhysicalDevices(inst, &nd, NULL);
    VkPhysicalDevice phys[4];
    CHECK(vkEnumeratePhysicalDevices(inst, &nd, phys));
    step("3 devices");

    uint32_t nf = 8;
    VkQueueFamilyProperties qfp[8];
    vkGetPhysicalDeviceQueueFamilyProperties(phys[0], &nf, qfp);
    uint32_t qf = 0;
    for (uint32_t i = 0; i < nf; i++)
        if (qfp[i].queueFlags & VK_QUEUE_COMPUTE_BIT) { qf = i; break; }
    float prio = 1.0f;
    VkDeviceQueueCreateInfo qci = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = qf, .queueCount = 1, .pQueuePriorities = &prio,
    };
    VkDeviceCreateInfo dci = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
    };
    VkDevice dev;
    step("4 create device");
    CHECK(vkCreateDevice(phys[0], &dci, NULL, &dev));
    VkQueue queue;
    vkGetDeviceQueue(dev, qf, 0, &queue);

    step("5 load spirv");
    FILE *f = fopen(spv, "rb");
    if (!f) { fprintf(stderr, "no %s\n", spv); return 1; }
    static uint8_t buf[1 << 20];
    size_t n = fread(buf, 1, sizeof buf, f);
    fclose(f);
    VkShaderModuleCreateInfo smci = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = n, .pCode = (const uint32_t *)buf,
    };
    VkShaderModule sm;
    CHECK(vkCreateShaderModule(dev, &smci, NULL, &sm));

    step("6 pipeline (JIT)");
    VkDescriptorSetLayoutBinding b = {
        .binding = 0, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
    };
    VkDescriptorSetLayoutCreateInfo dlci = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 1, .pBindings = &b,
    };
    VkDescriptorSetLayout dsl;
    CHECK(vkCreateDescriptorSetLayout(dev, &dlci, NULL, &dsl));
    VkPipelineLayoutCreateInfo plci = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1, .pSetLayouts = &dsl,
    };
    VkPipelineLayout pl;
    CHECK(vkCreatePipelineLayout(dev, &plci, NULL, &pl));
    VkPipelineShaderStageCreateInfo stage = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = sm, .pName = "main",
    };
    VkComputePipelineCreateInfo cpici = {
        .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .stage = stage, .layout = pl,
    };
    VkPipeline pipe;
    CHECK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpici, NULL, &pipe));

    step("7 buffer+memory");
    VkBufferCreateInfo bci = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = 4096,
        .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    VkBuffer vb;
    CHECK(vkCreateBuffer(dev, &bci, NULL, &vb));
    VkMemoryRequirements mr;
    vkGetBufferMemoryRequirements(dev, vb, &mr);
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(phys[0], &mp);
    uint32_t type = UINT32_MAX;
    for (uint32_t t = 0; t < mp.memoryTypeCount; t++)
        if ((mr.memoryTypeBits & (1u << t)) &&
            (mp.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) {
            type = t; break;
        }
    VkMemoryAllocateInfo mai = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = mr.size, .memoryTypeIndex = type,
    };
    VkDeviceMemory mem;
    CHECK(vkAllocateMemory(dev, &mai, NULL, &mem));
    CHECK(vkBindBufferMemory(dev, vb, mem, 0));

    step("8 descriptor set");
    VkDescriptorBufferInfo dbi = {.buffer = vb, .offset = 0, .range = 4096};
    VkWriteDescriptorSet wds = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstBinding = 0, .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .pBufferInfo = &dbi,
    };
    VkDescriptorPoolSize ps = {
        .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1,
    };
    VkDescriptorPool dp;
    CHECK(vkCreateDescriptorPool(dev, &(VkDescriptorPoolCreateInfo){
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &ps,
    }, NULL, &dp));
    VkDescriptorSet ds;
    CHECK(vkAllocateDescriptorSets(dev, &(VkDescriptorSetAllocateInfo){
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = dp, .descriptorSetCount = 1, .pSetLayouts = &dsl,
    }, &ds));
    wds.dstSet = ds;
    vkUpdateDescriptorSets(dev, 1, &wds, 0, NULL);

    step("9 command buffer");
    VkCommandPool pool;
    CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex = qf,
    }, NULL, &pool));
    VkCommandBuffer cb;
    CHECK(vkAllocateCommandBuffers(dev, &(VkCommandBufferAllocateInfo){
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool, .commandBufferCount = 1,
    }, &cb));
    CHECK(vkBeginCommandBuffer(cb, &(VkCommandBufferBeginInfo){
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
    }));
    vkCmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pipe);
    vkCmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, pl, 0, 1, &ds, 0, NULL);
    vkCmdDispatch(cb, 1, 1, 1);
    CHECK(vkEndCommandBuffer(cb));

    step("10 SUBMIT (the wedge candidate)");
    VkSubmitInfo si = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount = 1, .pCommandBuffers = &cb,
    };
    CHECK(vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
    step("11 wait idle");
    CHECK(vkQueueWaitIdle(queue));
    step("12 SINGLE DISPATCH OK — GPU survived");
    return 0;
}