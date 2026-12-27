// agx_spike.m — M2/M3 feasibility spike for the direct-AGX Vulkan ICD track.
//
// Runs entirely in our own process (no attaching, no entitlements needed):
//  1. dlopen the private IOGPU framework (resolved from the dyld shared cache).
//  2. Create the system default device through the public Metal API and
//     discover its runtime class + superclass chain (is it IOGPUMetalDevice?).
//  3. Dump every ivar of the live device object, including the raw
//     `__IOGPUDevice` pointer (`_deviceRef`), and hex-dump the first 16
//     qwords of that struct (M2 layout material).
//  4. List factory (class) methods of IOGPUMetalDevice/IOGPUMetalCommandQueue.
//  5. Create a command queue, commit an EMPTY command buffer and wait for
//     completion - this drives the private submission path end-to-end and is
//     the target of the lldb submitCommandBuffers:count: trace.
//
// Build:
//   clang -fobjc-arc -o agx_spike agx_spike.m \
//       -framework Metal -framework Foundation \
//       "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <dlfcn.h>
#import <objc/runtime.h>
#import <stdio.h>
#import <stdlib.h>
#import <string.h>
#include <unistd.h> // sleep(), for the optional debugger pause

static void print_class_chain(id obj) {
    for (Class c = object_getClass(obj); c; c = class_getSuperclass(c)) {
        printf("  chain: %s\n", class_getName(c));
    }
}

static void dump_class_methods(const char *name) {
    Class meta = objc_getMetaClass(name);
    if (!meta) {
        printf("== %s: class not found ==\n", name);
        return;
    }
    unsigned n = 0;
    Method *ms = class_copyMethodList(meta, &n);
    printf("== %s class methods (%u) ==\n", name, n);
    for (unsigned i = 0; i < n; i++) {
        printf("   + %s\n", sel_getName(method_getName(ms[i])));
    }
    free(ms);
}

// Dump all ivars (whole superclass chain) of a live object with values for
// scalar/pointer/object encodings. Bounded output.
static void dump_all_ivars(id obj, int limit) {
    Class c = object_getClass(obj);
    Ivar *ivs = (Ivar *)malloc(sizeof(Ivar) * 96);
    unsigned n = 0;
    for (Class k = c; k && n < 96; k = class_getSuperclass(k)) {
        unsigned cnt = 0;
        Ivar *list = class_copyIvarList(k, &cnt);
        for (unsigned i = 0; i < cnt && n < 96; i++) {
            ivs[n++] = list[i];
        }
        free(list);
    }
    printf("-- ivars of %s (%u shown, cap %d) --\n", class_getName(c), n, limit);
    int shown = 0;
    for (unsigned i = 0; i < n && shown < limit; i++) {
        Ivar iv = ivs[i];
        const char *enc = ivar_getTypeEncoding(iv);
        const char *nm = ivar_getName(iv);
        if (!enc) {
            printf("   %s: <no encoding>\n", nm);
            shown++;
            continue;
        }
        char t = enc[0];
        // ARC forbids object_getInstanceVariable; read ivars by offset.
        char *base = (char *)(__bridge void *)obj;
        ptrdiff_t off = ivar_getOffset(iv);
        if (t == '^') {
            void *val = *(void **)(base + off);
            printf("   %s: %s = %p\n", nm, enc, val);
        } else if (t == '@' || t == '#') {
            void *val = *(void **)(base + off);
            id o = (__bridge id)val;
            printf("   %s: %s = %p (%s)\n", nm, enc, val,
                   o ? class_getName(object_getClass(o)) : "nil");
        } else if (t == 'q' || t == 'Q' || t == 'L') {
            long long v = 0;
            memcpy(&v, base + off, sizeof(v));
            printf("   %s: %s = %lld\n", nm, enc, v);
        } else if (t == 'i' || t == 'I') {
            int v = 0;
            memcpy(&v, base + off, sizeof(v));
            printf("   %s: %s = %d\n", nm, enc, v);
        } else if (t == 'B' || t == 'c') {
            char v = 0;
            memcpy(&v, base + off, 1);
            printf("   %s: %s = %d\n", nm, enc, (int)v);
        } else {
            printf("   %s: %s = <encoding not decoded>\n", nm, enc);
        }
        shown++;
    }
    free(ivs);
}

// Hex-dump the first `nwords` qwords of an opaque C struct pointer.
static void hexdump_qwords(const void *p, int nwords) {
    if (!p) {
        printf("  (null pointer)\n");
        return;
    }
    const unsigned long long *w = (const unsigned long long *)p;
    for (int i = 0; i < nwords; i++) {
        printf("   +%03zx: %016llx\n", (size_t)i * sizeof(unsigned long long),
               w[i]);
    }
}

int main(void) {
    @autoreleasepool {
        if (!dlopen("/System/Library/PrivateFrameworks/IOGPU.framework/IOGPU",
                    RTLD_NOW)) {
            printf("dlopen IOGPU failed: %s\n", dlerror());
            return 1;
        }
        printf("[1] dlopen IOGPU: OK\n");

        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) {
            printf("[2] MTLCreateSystemDefaultDevice: NULL\n");
            return 1;
        }
        printf("[2] device class: %s\n", class_getName(object_getClass(dev)));
        printf("[2] device name: %s\n", [[dev name] UTF8String]);
        print_class_chain(dev);

        Class iogpuDev = objc_getClass("IOGPUMetalDevice");
        if (iogpuDev) {
            printf("[3] isKindOfClass(IOGPUMetalDevice): %s\n",
                   [dev isKindOfClass:iogpuDev] ? "YES" : "no");
        }

        printf("[4] device ivars:\n");
        dump_all_ivars(dev, 48);

        // Locate _deviceRef (raw __IOGPUDevice*) along the class chain and
        // hex-dump its head (ARC-safe offset read).
        Ivar ref = NULL;
        for (Class c = object_getClass(dev); c && !ref;
             c = class_getSuperclass(c)) {
            ref = class_getInstanceVariable(c, "_deviceRef");
        }
        if (ref) {
            char *base = (char *)(__bridge void *)dev;
            void *raw = *(void **)(base + ivar_getOffset(ref));
            printf("[5] _deviceRef = %p; first 16 qwords of __IOGPUDevice:\n",
                   raw);
            hexdump_qwords(raw, 16);
        } else {
            printf("[5] _deviceRef ivar not found on device class chain\n");
        }

        dump_class_methods("IOGPUMetalDevice");
        dump_class_methods("IOGPUMetalCommandQueue");

        // Optional debugger pause: lets lldb install the submit breakpoint
        // before the private submission path is exercised.
        if (getenv("AGX_SPIKE_PAUSE")) {
            printf("[pause] AGX_SPIKE_PAUSE set; sleeping 5s for lldb\n");
            fflush(stdout);
            sleep(5);
        }

        // Command queue + empty command buffer commit: drives the private
        // submission path (lldb trace target).
        id<MTLCommandQueue> q = [dev newCommandQueue];
        printf("[6] command queue class: %s\n",
               class_getName(object_getClass(q)));
        print_class_chain(q);

        id<MTLCommandBuffer> cb = [q commandBuffer];
        [cb commit];
        [cb waitUntilCompleted];
        printf("[7] empty command buffer status: %ld (0=notEncountered "
               "1=queued 2=committed 3=completed 4=error) error=%s\n",
               (long)cb.status, cb.error ? [[cb.error localizedDescription]
                                               UTF8String]
                                         : "none");

        // --- M3: real GPU work through the private stack ---
        // Clear-render into a texture, then blit-readback it. Verifies that
        // our own process drives the AGX GPU end-to-end (the empty-buffer
        // control above may legitimately error; this must not).
        MTLTextureDescriptor *td =
            [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                              width:64
                                                             height:64
                                                          mipmapped:NO];
        td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
        id<MTLTexture> rt = [dev newTextureWithDescriptor:td];

        MTLRenderPassDescriptor *rpd =
            [MTLRenderPassDescriptor renderPassDescriptor];
        MTLRenderPassColorAttachmentDescriptor *att = rpd.colorAttachments[0];
        att.texture = rt;
        att.loadAction = MTLLoadActionClear;
        att.clearColor = MTLClearColorMake(0.25, 0.5, 0.75, 1.0);
        att.storeAction = MTLStoreActionStore;

        id<MTLCommandBuffer> cb2 = [q commandBuffer];
        id<MTLRenderCommandEncoder> rce =
            [cb2 renderCommandEncoderWithDescriptor:rpd];
        [rce endEncoding];
        [cb2 commit];
        [cb2 waitUntilCompleted];
        printf("[8] clear-render status: %ld error=%s (domain=%ld code=%ld)\n",
               (long)cb2.status,
               cb2.error ? [[cb2.error localizedDescription] UTF8String] : "none",
               (long)cb2.error.domain, (long)cb2.error.code);

        // Diagnostic: the private device exposes a `headless` property; a
        // headless Mac mini may explain status=Error with a nil error object
        // while the GPU work itself completes correctly.
        @try {
            id anyDev = dev; // KVC is not declared on id<MTLDevice>
            printf("[8b] device headless property: %s; lowPower: %s\n",
                   [[[anyDev valueForKey:@"headless"] description] UTF8String],
                   [[[anyDev valueForKey:@"lowPower"] description] UTF8String]);
        } @catch (NSException *e) {
            printf("[8b] headless property unavailable: %s\n",
                   [[e reason] UTF8String]);
        }

        if (cb2.status == MTLCommandBufferStatusCompleted) {
            id<MTLBuffer> rb = [dev newBufferWithLength:64 * 64 * 4
                                               options:MTLResourceStorageModeShared];
            id<MTLCommandBuffer> cb3 = [q commandBuffer];
            id<MTLBlitCommandEncoder> blit = [cb3 blitCommandEncoder];
            [blit copyFromTexture:rt
                      sourceSlice:0
                      sourceLevel:0
                     sourceOrigin:MTLOriginMake(0, 0, 0)
                       sourceSize:MTLSizeMake(64, 64, 1)
                        toBuffer:rb
               destinationOffset:0
           destinationBytesPerRow:64 * 4
           destinationBytesPerImage:64 * 64 * 4
                         options:0];
            [blit endEncoding];
            [cb3 commit];
            [cb3 waitUntilCompleted];
            const unsigned char *px = (const unsigned char *)[rb contents];
            // BGRA8Unorm stores bytes in B,G,R,A order; the clear color was
            // (R=0.25, G=0.5, B=0.75, A=1) => expected bytes 191,128,64,255.
            printf("[9] readback status: %ld; first pixel B,G,R,A = %u,%u,%u,%u "
                   "(expect ~191,128,64,255)\n",
                   (long)cb3.status, px[0], px[1], px[2], px[3]);
            int ok = px[0] > 175 && px[0] < 205 && px[1] > 110 && px[1] < 145 &&
                     px[2] > 50 && px[2] < 80 && px[3] > 240;
            printf("[9] PIXEL_VERIFY: %s\n", ok ? "PASS" : "FAIL");
        }

        printf("SPIKE_DONE\n");
    }
    return 0;
}
