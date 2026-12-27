// agx_inventory.c - enumerate ObjC classes exposed by Apple's private GPU
// frameworks (IOGPU, AGXCompilerCore, Metal) via runtime reflection.
// Purpose: map the user-space submission surface for a direct-AGX Vulkan ICD
// research spike. Read-only inventory; no GPU submission attempted.
#include <dlfcn.h>
#include <objc/runtime.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int matches(const char *name) {
    return strstr(name, "IOGPU") || strstr(name, "AGX") ||
           strstr(name, "CommandQueue") || strstr(name, "CommandBuffer") ||
           strstr(name, "GPUResource") || strstr(name, "GPUDependencies");
}

static void dump(const char *path) {
    void *h = dlopen(path, RTLD_NOW);
    if (!h) { printf("== dlopen %s FAILED: %s\n", path, dlerror()); return; }
    int n = objc_getClassList(NULL, 0);
    Class *list = (Class *)malloc(sizeof(Class) * (size_t)n);
    n = objc_getClassList(list, (int)n);
    int shown = 0;
    for (int i = 0; i < n; i++) {
        const char *name = class_getName(list[i]);
        if (matches(name)) {
            unsigned int mc = 0;
            Method *methods = class_copyMethodList(list[i], &mc);
            printf("CLASS %-42s methods=%u\n", name, mc);
            free(methods);
            shown++;
        }
    }
    printf("== %s: %d matching classes\n", path, shown);
    free(list);
}

int main(int argc, char **argv) {
    for (int i = 1; i < argc; i++) dump(argv[i]);
    return 0;
}

// Force the Objective-C runtime to be linked even though the code above is C.
@interface AGXInventoryProbe @end
@implementation AGXInventoryProbe
@end
