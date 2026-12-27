// agx_api_dump.m - dump the ObjC class/method surface of Apple's private
// IOGPU framework (the user-space AGX driver) for direct-AGX Vulkan ICD
// research. Read-only reflection; no GPU submission is attempted.
//
// Build:
//   clang -o agx_api_dump agx_api_dump.m \
//       "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"
#include <dlfcn.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// Dump properties and ivars (with type encodings) - the raw material for
// reverse-engineering the private descriptor/argument structs.
static void dump_props_ivars(Class cls) {
    unsigned int pc = 0;
    objc_property_t *props = class_copyPropertyList(cls, &pc);
    printf("-- properties (%u):\n", pc);
    for (unsigned int i = 0; i < pc; i++) {
        const char *t = property_getAttributes(props[i]);
        printf("   @ %s (%s)\n", property_getName(props[i]), t ? t : "?");
    }
    free(props);
    unsigned int ic = 0;
    Ivar *ivars = class_copyIvarList(cls, &ic);
    printf("-- ivars (%u):\n", ic);
    for (unsigned int i = 0; i < ic; i++) {
        const char *t = ivar_getTypeEncoding(ivars[i]);
        printf("   $ %s : %s\n", ivar_getName(ivars[i]), t ? t : "?");
    }
    free(ivars);
}

// Dump class (metaclass) methods of a named class.
static void dump_class_methods_of(const char *name, int limit) {
    Class c = objc_getClass(name);
    if (!c) {
        printf("== %s: NOT FOUND ==\n", name);
        return;
    }
    Class meta = objc_getMetaClass(name);
    unsigned n = 0;
    Method *ms = class_copyMethodList(meta, &n);
    printf("== %s class methods (%u) ==\n", name, n);
    for (unsigned i = 0; i < n && (int)i < limit; i++) {
        printf("   + %s\n", sel_getName(method_getName(ms[i])));
    }
    free(ms);
}

static void dump_methods(Class cls, int limit) {
    unsigned int mc = 0;
    Method *methods = class_copyMethodList(cls, &mc);
    printf("== %s: %u methods ==\n", class_getName(cls), mc);
    for (unsigned int j = 0; j < mc && (int)j < limit; j++) {
        // Type encodings expose inline C structs in signatures - the first
        // material for reverse-engineering private descriptor layouts (M2).
        const char *te = method_getTypeEncoding(methods[j]);
        printf("   - %s  [%s]\n", sel_getName(method_getName(methods[j])),
               te ? te : "?");
    }
    if ((int)mc > limit) {
        printf("   ... (+%u more)\n", mc - (unsigned int)limit);
    }
    free(methods);
}

int main(void) {
    // The framework binary lives only in the dyld shared cache on modern
    // macOS; dlopen resolves it from there.
    void *h = dlopen("/System/Library/PrivateFrameworks/IOGPU.framework/IOGPU",
                     RTLD_NOW);
    if (!h) {
        printf("dlopen IOGPU failed: %s\n", dlerror());
        return 1;
    }
    printf("dlopen IOGPU: OK\n");

    // M4 finding: the AGX generation classes (AGXG18G* on M6) do NOT exist
    // after loading IOGPU alone - Metal.framework registers them lazily when
    // a device is created. Trigger that here so the generation-class dump
    // below can see them. Metal is loaded via dlsym to stay header-free.
    void *metal = dlopen("/System/Library/Frameworks/Metal.framework/Metal",
                         RTLD_NOW);
    if (metal) {
        void (*create_dev)(void) =
            (void (*)(void))dlsym(metal, "MTLCreateSystemDefaultDevice");
        if (create_dev) {
            create_dev();
            printf("Metal device creation triggered\n");
        }
    }

    // 1) Full IOGPU* class inventory.
    int n = objc_getClassList(NULL, 0);
    Class *list = (Class *)malloc(sizeof(Class) * (size_t)n);
    n = objc_getClassList(list, n);
    printf("\n-- IOGPU* classes --\n");
    for (int i = 0; i < n; i++) {
        const char *nm = class_getName(list[i]);
        if (strncmp(nm, "IOGPU", 5) == 0) {
            printf("  %s\n", nm);
        }
    }

    // 2) Method-level API of the key submission/resource classes.
    const char *keys[] = {
        "IOGPUMetalDevice",
        "IOGPUMetalCommandQueue",
        "IOGPUMetal4CommandQueue",
        "IOGPUMTLFence",
        "IOGPUMetalBuffer",
        "IOGPUMetalHeap",
        // Descriptor/storage classes surfaced by the type encodings (M2).
        "MTLCommandQueueDescriptorInternal",
        "IOGPUMetalCommandBufferStorage",
        "IOGPUMetalDeviceShmemPool",
        // Accelerator-service client referenced by _acceleratorService (M4).
        "MTLIOAccelService",
    };
    printf("\n-- method surface --\n");
    for (size_t k = 0; k < sizeof(keys) / sizeof(keys[0]); k++) {
        Class c = objc_getClass(keys[k]);
        if (c) {
            dump_methods(c, 40);
        } else {
            printf("== %s: NOT FOUND ==\n", keys[k]);
        }
    }

    // 3) Properties/ivars for struct-RE starting points.
    const char *ivar_keys[] = {
        "IOGPUMetalDevice",
        "IOGPUMetalCommandQueue",
        "IOGPUMetal4CommandQueue",
        "IOGPUMTLFence",
        "IOGPUMetalBuffer",
        "MTLCommandQueueDescriptorInternal",
    };
    printf("\n-- properties/ivars --\n");
    for (size_t k = 0; k < sizeof(ivar_keys) / sizeof(ivar_keys[0]); k++) {
        Class c = objc_getClass(ivar_keys[k]);
        if (c) {
            printf("== %s ==\n", ivar_keys[k]);
            dump_props_ivars(c);
        }
    }

    // 4) AGX G18 generation classes (the M6 GPU): declared instance methods
    //    + factories. M4 goal: find the real init/creation entry points the
    //    public Metal API uses, since hooking the IOGPUMetalDevice base-class
    //    methods did not fire during MTLCreateSystemDefaultDevice().
    const char *agx_keys[] = {
        "AGXG18GDevice",
        "AGXG18GFamilyDevice",
        "AGXG18GFamilyCommandQueue",
        "AGXG18GFamilyCommandBuffer",
        "AGXG18GFamilyBlitContext",
        "AGXG18GFamilyRenderContext",
        "AGXG18GFamilyComputeContext",
        "AGXG18GFamilyTexture",
        "AGXG18GFamilyBuffer",
    };
    printf("\n-- AGX G18 generation classes --\n");
    for (size_t k = 0; k < sizeof(agx_keys) / sizeof(agx_keys[0]); k++) {
        Class c = objc_getClass(agx_keys[k]);
        if (!c) {
            printf("== %s: NOT FOUND ==\n", agx_keys[k]);
            continue;
        }
        printf("== %s ==\n", agx_keys[k]);
        dump_methods(c, 300);
        dump_class_methods_of(agx_keys[k], 20);
    }

    free(list);
    return 0;
}
