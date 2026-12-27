// agx_queue_diff.m - M4 RE: diff the ivars of a PUBLIC-created command queue
// vs a BARE-INIT private queue, to find what -[AGXG18GFamilyDevice
// newCommandQueue] sets up that the bare
// -[AGXG18GFamilyCommandQueue initWithDevice:descriptor:] path skips. This
// is the missing HAL setup behind the P4 encoder SIGSEGV (T2 bisection:
// public queue works, bare-init queue SEGVs in ContextCommon::newCommand).
//
// Output format (diffable): "<tag> <ivar> <encoding> <value>" per line.
// Pointer values differ per run - compare nil-ness/kinds, not addresses.
//
// Build:
//   clang -fobjc-arc -o agx_queue_diff tools/agx_queue_diff.m \
//       -framework Metal -framework Foundation \
//       "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <stdio.h>
#include <string.h>
#include <unistd.h>

static void dump_ivars(const char *tag, id obj) {
    printf("== %s (%s) ==\n", tag, class_getName(object_getClass(obj)));
    for (Class c = object_getClass(obj); c; c = class_getSuperclass(c)) {
        unsigned n = 0;
        Ivar *ivs = class_copyIvarList(c, &n);
        char *base = (char *)(__bridge void *)obj;
        for (unsigned i = 0; i < n; i++) {
            Ivar iv = ivs[i];
            const char *enc = ivar_getTypeEncoding(iv);
            const char *nm = ivar_getName(iv);
            ptrdiff_t off = ivar_getOffset(iv);
            if (!enc) {
                printf("%s %s ?\n", tag, nm);
                continue;
            }
            char t = enc[0];
            if (t == '^') {
                void *v = *(void **)(base + off);
                printf("%s %s %s %p\n", tag, nm, enc, v);
            } else if (t == '@' || t == '#') {
                // Print the raw pointer only - calling object_getClass on
                // arbitrary ivar values segfaulted inside Metal internals.
                void *v = *(void **)(base + off);
                printf("%s %s %s %p\n", tag, nm, enc, v);
            } else if (t == 'q' || t == 'Q' || t == 'L') {
                unsigned long long v = 0;
                memcpy(&v, base + off, sizeof(v));
                printf("%s %s %s %llu\n", tag, nm, enc, v);
            } else if (t == 'i' || t == 'I') {
                int v = 0;
                memcpy(&v, base + off, sizeof(v));
                printf("%s %s %s %d\n", tag, nm, enc, v);
            } else if (t == 'B' || t == 'c') {
                char v = 0;
                memcpy(&v, base + off, 1);
                printf("%s %s %s %d\n", tag, nm, enc, (int)v);
            } else {
                printf("%s %s %s <undecoded>\n", tag, nm, enc);
            }
        }
        free(ivs);
    }
}

int main(void) {
    // Line-buffer stdout: a crash must not swallow prior output.
    setvbuf(stdout, NULL, _IOLBF, 0);
    @autoreleasepool {
        dlopen("/System/Library/PrivateFrameworks/IOGPU.framework/IOGPU",
               RTLD_NOW);
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) {
            printf("no device\n");
            return 1;
        }
        printf("device: %s\n", class_getName(object_getClass(dev)));
        // Give init_trace's lazy hook thread (5 ms polling) time to install
        // the initWithDevice:descriptor: hook before queue A is created.
        usleep(300000);

        // Queue A: public creation (known-good path).
        id<MTLCommandQueue> qa = [dev newCommandQueue];
        dump_ivars("A_public", qa); // id<MTLCommandQueue> converts to id

        // Queue B: bare private init (SIGSEGV path).
        Class famQueue = objc_getClass("AGXG18GFamilyCommandQueue");
        Class descInternal = objc_getClass("MTLCommandQueueDescriptorInternal");
        id qb = nil;
        if (famQueue && descInternal) {
            id descAlloc =
                ((id (*)(id, SEL))objc_msgSend)((id)descInternal,
                                                sel_registerName("alloc"));
            id desc = ((id (*)(id, SEL))objc_msgSend)(descAlloc,
                                                      sel_registerName("init"));
            dump_ivars("B_desc", desc);
            id qAlloc =
                ((id (*)(id, SEL))objc_msgSend)((id)famQueue,
                                                sel_registerName("alloc"));
            qb = ((id (*)(id, SEL, id, id))objc_msgSend)(
                qAlloc, sel_registerName("initWithDevice:descriptor:"), dev,
                desc);
        }
        if (qb) {
            dump_ivars("B_bare", qb);
        } else {
            printf("B_bare creation failed\n");
        }
        printf("DIFF_DONE\n");
    }
    return 0;
}
