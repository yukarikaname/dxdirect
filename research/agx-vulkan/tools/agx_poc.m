// agx_poc.m - Route (b) hybrid-bootstrap PoC (M4).
//
// Phase 1 (bootstrap, the ONLY public-API usage): create the system device
//   via MTLCreateSystemDefaultDevice(); extract private state
//   (_deviceRef, _acceleratorPort, generation classes) via runtime
//   reflection.
// Phase 2: create a SECOND command queue entirely through private selectors:
//   [[AGXG18GFamilyCommandQueue alloc] initWithDevice:descriptor:] with an
//   MTLCommandQueueDescriptorInternal descriptor (alloc/init via msgSend).
// Phase 3: create a command buffer via the private "commandBuffer" selector.
// Phase 4 (guarded): encode a real clear-render pass by calling private
//   selectors on the buffer/encoder objects (renderCommandEncoderWith-
//   Descriptor: / endEncoding). Public MTL* classes are used ONLY as data
//   descriptors (texture / render pass), never as command wrappers.
// Phase 5: submit via -[IOGPUMetalCommandQueue submitCommandBuffers:count:]
//   and poll the buffer status via the private "status" selector.
//
// Verification: run under submit_tracer.dylib (the submit hook must fire with
// cb0 class=AGXG18GFamilyCommandBuffer) and init_trace.dylib (the
// queue-creation hook must fire from THIS tool's private path).
//
// Build:
//   clang -fobjc-arc -o agx_poc agx_poc.m -framework Metal -framework Foundation \
//       "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <dlfcn.h>
#import <objc/message.h>
#import <objc/runtime.h>
#import <stdio.h>
#include <limits.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static id msg1(id obj, SEL sel) {
    return ((id (*)(id, SEL))objc_msgSend)(obj, sel);
}

static id msg2(id obj, SEL sel, id a) {
    return ((id (*)(id, SEL, id))objc_msgSend)(obj, sel, a);
}

static id msg4(id obj, SEL sel, id a, id b) {
    return ((id (*)(id, SEL, id, id))objc_msgSend)(obj, sel, a, b);
}

// Unchecked protocol view of the private blit encoder. The manual
// (CopyFn)objc_msgSend cast corrupted the call (the exception showed a
// garbage selector - "òåÙ" - from mangled struct-arg marshalling); going
// through a protocol lets clang generate the exact ABI-conformant
// objc_msgSend call, struct args included.
@protocol AgxBlitCopyPrivate <NSObject>
- (void)copyFromTexture:(id)sourceTexture
            sourceSlice:(NSUInteger)sourceSlice
            sourceLevel:(NSUInteger)sourceLevel
           sourceOrigin:(MTLOrigin)sourceOrigin
             sourceSize:(MTLSize)sourceSize
               toBuffer:(id)destinationBuffer
      destinationOffset:(NSUInteger)destinationOffset
   destinationBytesPerRow:(NSUInteger)destinationBytesPerRow
   destinationBytesPerImage:(NSUInteger)destinationBytesPerImage;
@end

// Read an int ivar by walking the class chain (ARC-safe offset read).
static int read_int_ivar(id obj, const char *name) {
    for (Class c = object_getClass(obj); c; c = class_getSuperclass(c)) {
        Ivar iv = class_getInstanceVariable(c, name);
        if (iv) {
            int v = 0;
            memcpy(&v, (char *)(__bridge void *)obj + ivar_getOffset(iv),
                   sizeof(v));
            return v;
        }
    }
    return INT_MIN;
}

// Read a u64 ivar by walking the class chain.
static unsigned long long read_u64_ivar(id obj, const char *name) {
    for (Class c = object_getClass(obj); c; c = class_getSuperclass(c)) {
        Ivar iv = class_getInstanceVariable(c, name);
        if (iv) {
            unsigned long long v = 0;
            memcpy(&v, (char *)(__bridge void *)obj + ivar_getOffset(iv),
                   sizeof(v));
            return v;
        }
    }
    return ULLONG_MAX;
}

// Read a pointer ivar by walking the class chain.
static void *read_ptr_ivar(id obj, const char *name) {
    for (Class c = object_getClass(obj); c; c = class_getSuperclass(c)) {
        Ivar iv = class_getInstanceVariable(c, name);
        if (iv) {
            return *(void **)((char *)(__bridge void *)obj + ivar_getOffset(iv));
        }
    }
    return NULL;
}

int main(int argc, char **argv) {
    // Line-buffer stdout so crash diagnosis keeps prior output.
    setvbuf(stdout, NULL, _IOLBF, 0);
    // Optional max phase (1-5, argv[1]); default 5. Phase 4 (render encoding
    // via private selectors) is additionally opt-in via AGX_POC_ENCODE=1 -
    // it is the riskiest step and the core claim does not depend on it.
    int max_phase = 5;
    if (argc > 1) max_phase = atoi(argv[1]);
    int encode_ok = getenv("AGX_POC_ENCODE") != NULL;
    @autoreleasepool {
        // ---- Phase 1: bootstrap (the only public-API usage) ----
        if (!dlopen("/System/Library/PrivateFrameworks/IOGPU.framework/IOGPU",
                    RTLD_NOW)) {
            printf("[POC] dlopen IOGPU failed: %s\n", dlerror());
            return 1;
        }
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) {
            printf("[POC] no Metal device\n");
            return 1;
        }
        printf("[POC] P1 bootstrap device: %s (name=%s)\n",
               class_getName(object_getClass(dev)), [[dev name] UTF8String]);
        printf("[POC] P1 _acceleratorPort=%d _deviceRef=%p\n",
               read_int_ivar(dev, "_acceleratorPort"),
               read_ptr_ivar(dev, "_deviceRef"));

        Class famDevice = objc_getClass("AGXG18GFamilyDevice");
        Class famQueue = objc_getClass("AGXG18GFamilyCommandQueue");
        Class descInternal = objc_getClass("MTLCommandQueueDescriptorInternal");
        printf("[POC] P1 classes: famDevice=%s famQueue=%s descInternal=%s\n",
               famDevice ? "ok" : "MISSING", famQueue ? "ok" : "MISSING",
               descInternal ? "ok" : "MISSING");
        if (!famDevice || !famQueue || !descInternal) {
            printf("[POC] P1 abort: private classes missing\n");
            return 1;
        }

        if (max_phase < 2) {
            printf("[POC] stop after P%d\n", max_phase);
            printf("POC_DONE\n");
            return 0;
        }

        // ---- Phase 2: second queue via private selectors ----
        id desc = nil;
        {
            id descAlloc = msg1((id)descInternal, sel_registerName("alloc"));
            desc = msg1(descAlloc, sel_registerName("init"));
            printf("[POC] P2 descriptor: %p class=%s\n", desc,
                   desc ? class_getName(object_getClass(desc)) : "nil");
            if (desc) {
                // Hypothesis: a raw alloc/init descriptor leaves internal
                // counters (e.g. _maxCommandBufferCount) unset, so the
                // queue's command-storage pool is mis-sized and
                // ContextCommon::newCommand SEGVs later. Read them.
                printf("[POC] P2 descriptor _maxCommandBufferCount=%llu "
                       "_qosLevel=%llu _devicePartition=%llu\n",
                       (unsigned long long)read_u64_ivar(
                           desc, "_maxCommandBufferCount"),
                       (unsigned long long)read_u64_ivar(desc, "_qosLevel"),
                       (unsigned long long)read_u64_ivar(desc,
                                                         "_devicePartition"));
            }
        }
        id queue = nil;
        if (getenv("AGX_POC_PUBLIC_QUEUE") || getenv("AGX_POC_EXEC")) {
            // Exec mode requires the T2 public-queue path (bare-init queues
            // SEGV in the encoder HAL context).
            // T2 bisection: public queue creation (the known-good path from
            // the M3 spike) with everything else still private.
            queue = [dev newCommandQueue];
            printf("[POC] P2 queue via PUBLIC [dev newCommandQueue] "
                   "(T2 bisection)\n");
        } else if (desc) {
            id qAlloc = msg1((id)famQueue, sel_registerName("alloc"));
            queue = msg4(qAlloc, sel_registerName("initWithDevice:descriptor:"),
                         dev, desc);
            if (queue) {
                printf("[POC] P2 queue created via "
                       "-[AGXG18GFamilyCommandQueue "
                       "initWithDevice:descriptor:]\n");
            }
        }
        if (!queue &&
            [famDevice instancesRespondToSelector:
                sel_registerName("newCommandQueueWithDescriptor:")]) {
            queue = msg2(dev, sel_registerName("newCommandQueueWithDescriptor:"),
                         desc);
            printf("[POC] P2 queue via -[AGXG18GFamilyDevice "
                   "newCommandQueueWithDescriptor:]\n");
        }
        if (!queue) {
            printf("[POC] P2 FAILED to create private queue\n");
            return 1;
        }
        printf("[POC] P2 private queue: %p class=%s\n", queue,
               class_getName(object_getClass(queue)));

        if (max_phase < 3) {
            printf("[POC] stop after P%d\n", max_phase);
            printf("POC_DONE\n");
            return 0;
        }

        // ---- Phase 3: command buffer via private selector ----
        SEL selCB = sel_registerName("commandBuffer");
        if (![queue respondsToSelector:selCB]) {
            printf("[POC] P3 FAILED: queue lacks commandBuffer\n");
            return 1;
        }
        id cb = msg1(queue, selCB);
        printf("[POC] P3 command buffer: %p class=%s\n", cb,
               class_getName(object_getClass(cb)));

        // ---- Phase 3b: buffer allocation via private selector ----
        // -[AGXG18GFamilyDevice newBufferWithLength:options:] (signature from
        // the dump: [@32@0:8Q16Q24] = (u64 length, u64 options)). Shared
        // storage + read/write usage, then a contents write/readback test.
        SEL selBuf = sel_registerName("newBufferWithLength:options:");
        if ([famDevice instancesRespondToSelector:selBuf]) {
            // The selector is an INSTANCE method on the device (listed under
            // AGXG18GFamilyDevice instance methods in the dump); sending it
            // to the CLASS aborts with unrecognized-selector.
            id buffer =
                ((id (*)(id, SEL, unsigned long long, unsigned long long))
                     objc_msgSend)(
                    dev, selBuf, 4096ULL,
                    // Shared storage only: the M3 spike proved this exact
                    // options value works; OR-ing in Read|Write usage bits
                    // trips "Invalid cacheMode 3" inside
                    // -[IOGPUMetalBuffer initWithDevice:pointer:length:...].
                    (unsigned long long)MTLResourceStorageModeShared);
            printf("[POC] P3b buffer: %p class=%s\n", buffer,
                   buffer ? class_getName(object_getClass(buffer)) : "nil");
            if (buffer) {
                void *contents =
                    ((void *(*)(id, SEL))objc_msgSend)(
                        buffer, sel_registerName("contents"));
                if (contents) {
                    unsigned char *p = (unsigned char *)contents;
                    for (int i = 0; i < 16; i++) {
                        p[i] = (unsigned char)(0xA0 + i);
                    }
                    int ok = 1;
                    for (int i = 0; i < 16; i++) {
                        ok &= (p[i] == (unsigned char)(0xA0 + i));
                    }
                    printf("[POC] P3b contents readback: %s (first bytes "
                           "%02x %02x %02x %02x)\n",
                           ok ? "PASS" : "FAIL", p[0], p[1], p[2], p[3]);
                } else {
                    printf("[POC] P3b contents selector returned NULL\n");
                }
            }
        } else {
            printf("[POC] P3b skipped: famDevice lacks "
                   "newBufferWithLength:options:\n");
        }

        // ---- Phase 4 (guarded, opt-in): encode a clear pass via private
        // selectors. Public MTL* classes appear ONLY as data descriptors.
        if (max_phase < 4 || !encode_ok) {
            printf("[POC] P4 skipped (max_phase=%d encode_ok=%d)\n", max_phase,
                   encode_ok);
        } else {
        SEL selTex = sel_registerName("newTextureWithDescriptor:");
        id texture = nil;
        if ([famDevice instancesRespondToSelector:selTex]) {
            MTLTextureDescriptor *td =
                [MTLTextureDescriptor
                    texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                 width:64
                                                height:64
                                             mipmapped:NO];
            // T1 experiment: match the spike's flags exactly (RenderTarget +
            // ShaderRead) - the render-pass setup in beginRenderPass may take
            // an abnormal path (SEGV in ContextCommon::newCommand) with
            // RenderTarget-only usage.
            td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
            texture = msg2(dev, selTex, td);
            printf("[POC] P4 texture: %p class=%s\n", texture,
                   texture ? class_getName(object_getClass(texture)) : "nil");
        }
        if (texture) {
            MTLRenderPassDescriptor *rpd =
                [MTLRenderPassDescriptor renderPassDescriptor];
            MTLRenderPassColorAttachmentDescriptor *att =
                rpd.colorAttachments[0];
            att.texture = texture;
            att.loadAction = MTLLoadActionClear;
            att.clearColor = MTLClearColorMake(0.125, 0.25, 0.5, 1.0);
            att.storeAction = MTLStoreActionStore;
            SEL selEnc = sel_registerName("renderCommandEncoderWithDescriptor:");
            SEL selEnd = sel_registerName("endEncoding");
            if ([cb respondsToSelector:selEnc]) {
                id enc = msg2(cb, selEnc, rpd);
                printf("[POC] P4 encoder: %p class=%s\n", enc,
                       enc ? class_getName(object_getClass(enc)) : "nil");
                if (enc && [enc respondsToSelector:selEnd]) {
                    msg1(enc, selEnd);
                    printf("[POC] P4 clear pass encoded via private selectors\n");
                }
            } else {
                printf("[POC] P4 skipped: buffer lacks "
                       "renderCommandEncoderWithDescriptor:\n");
            }
        } else {
            printf("[POC] P4 skipped: no texture (selector missing)\n");
        }
        } // end P4 opt-in block

        // ---- Phase 5: submit via the private selector + status poll ----
        SEL selSubmit = sel_registerName("submitCommandBuffers:count:");
        printf("[POC] P5 queue responds to submitCommandBuffers:count:: %s\n",
               [queue respondsToSelector:selSubmit] ? "yes" : "NO");
        // Private lifecycle finding (M4): commit ALONE schedules the
        // submission (internally reaching
        // -[IOGPUMetalCommandQueue submitCommandBuffers:count:]). Calling
        // submit manually after commit double-submits the buffer and trips
        // the assertion "_completedCallbacksDone == false" in
        // -[IOGPUMetalCommandBuffer didCompleteWithStartTime:endTime:error:]
        // (SIGABRT). Submitting without commit first traps (SIGTRAP).
        // So commit-only is the correct private flow; the manual submit
        // stays behind AGX_POC_MANUAL_SUBMIT=1 to reproduce the assert.
        SEL selCommit = sel_registerName("commit");
        if ([cb respondsToSelector:selCommit]) {
            msg1(cb, selCommit);
            printf("[POC] P5 committed via -[AGXG18GFamilyCommandBuffer "
                   "commit] (internal scheduler submits)\n");
        }
        if (getenv("AGX_POC_MANUAL_SUBMIT")) {
            void *cbs[] = { (__bridge void *)cb };
            ((void (*)(id, SEL, void *const *, unsigned long long))objc_msgSend)(
                queue, selSubmit, cbs, 1ULL);
            printf("[POC] P5 manual submitCommandBuffers:count: (reproduces "
                   "the double-submit assert)\n");
        }

        SEL selStatus = sel_registerName("status");
        int finalStatus = -1;
        if ([cb respondsToSelector:selStatus]) {
            for (int i = 0; i < 300; i++) {
                NSUInteger st =
                    ((NSUInteger (*)(id, SEL))objc_msgSend)(cb, selStatus);
                if (st == 3 || st == 4) {
                    finalStatus = (int)st;
                    break;
                }
                usleep(10000);
            }
        } else {
            printf("[POC] P5 status selector missing on buffer\n");
        }
        printf("[POC] P5 buffer final status=%d (3=Completed 4=Error; see "
               "FINDINGS for the status quirk)\n",
               finalStatus);

        // ---- Phase 6 (opt-in, AGX_POC_EXEC=1): FULL private execution ----
        // Texture alloc + buffer alloc + render encoder (clear) + blit
        // encoder (texture->buffer) + commit + waitUntilCompleted + pixel
        // verification. Every GPU object is created and driven through
        // private selectors; only the bootstrap and queue creation use the
        // public API (T2-verified path).
        if (getenv("AGX_POC_EXEC")) {
            printf("[POC] P6 full private execution (AGX_POC_EXEC=1)\n");
            MTLTextureDescriptor *td2 =
                [MTLTextureDescriptor
                    texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                 width:64
                                                height:64
                                             mipmapped:NO];
            td2.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
            id tex2 = msg2(dev, sel_registerName("newTextureWithDescriptor:"), td2);
            printf("[POC] P6 texture: %p class=%s\n", tex2,
                   tex2 ? class_getName(object_getClass(tex2)) : "nil");

            id buf2 =
                ((id (*)(id, SEL, unsigned long long, unsigned long long))
                     objc_msgSend)(
                    dev, sel_registerName("newBufferWithLength:options:"),
                    64ULL * 64ULL * 4ULL,
                    (unsigned long long)MTLResourceStorageModeShared);
            printf("[POC] P6 buffer: %p class=%s\n", buf2,
                   buf2 ? class_getName(object_getClass(buf2)) : "nil");

            if (tex2 && buf2) {
                id cb6 = msg1(queue, sel_registerName("commandBuffer"));
                printf("[POC] P6 command buffer: class=%s\n", cb6 ? class_getName(object_getClass(cb6)) : "nil");
                MTLRenderPassDescriptor *rpd6 =
                    [MTLRenderPassDescriptor renderPassDescriptor];
                MTLRenderPassColorAttachmentDescriptor *att6 =
                    rpd6.colorAttachments[0];
                att6.texture = tex2;
                att6.loadAction = MTLLoadActionClear;
                att6.clearColor = MTLClearColorMake(0.25, 0.5, 0.75, 1.0);
                att6.storeAction = MTLStoreActionStore;
                SEL selREnc = sel_registerName("renderCommandEncoderWithDescriptor:");
                SEL selEnd = sel_registerName("endEncoding");
                SEL selBlitEnc = sel_registerName("blitCommandEncoder");
                // The runtime class dump (inventory/ioGPU-api-dump.txt) shows
                // AGXG18GFamilyBlitContext declaring the 9-part texture->buffer
                // selector WITHOUT options: (the options: variant in the SDK
                // header is the buffer->texture one). Use the 9-part form.
                SEL selCopy = sel_registerName(
                    @"copyFromTexture:sourceSlice:sourceLevel:sourceOrigin:"
                    @"sourceSize:toBuffer:destinationOffset:"
                    @"destinationBytesPerRow:destinationBytesPerImage:");
                SEL selCommit6 = sel_registerName("commit");
                SEL selWait = sel_registerName("waitUntilCompleted");
                SEL selStatus6 = sel_registerName("status");
                if ([cb6 respondsToSelector:selREnc] &&
                    [cb6 respondsToSelector:selBlitEnc]) {
                    id enc6 = msg2(cb6, selREnc, rpd6);
                    printf("[POC] P6 render encoder: %p class=%s\n", enc6,
                           enc6 ? class_getName(object_getClass(enc6)) : "nil");
                    // IMPORTANT: the AGXG18GFamily* encoder classes LIE about
                    // respondsToSelector: (diagnostics: both copy selectors
                    // return NO despite being declared in the method list).
                    // Never guard encoder methods with respondsToSelector -
                    // call them directly; they dispatch fine.
                    if (enc6) {
                        msg1(enc6, selEnd);
                        printf("[POC] P6 render encoder ended\n");
                    }
                    id blit6 = msg1(cb6, selBlitEnc);
                    printf("[POC] P6 blit encoder: %p class=%s\n", blit6,
                           blit6 ? class_getName(object_getClass(blit6)) : "nil");
                    // Runtime diagnostics: the class dump says the 9-part
                    // selector is declared, but respondsToSelector reported
                    // NO in earlier runs - check both variants and enumerate
                    // the declared copy methods directly.
                    if (blit6) {
                        SEL selCopy10 = sel_registerName(
                            @"copyFromTexture:sourceSlice:sourceLevel:"
                            @"sourceOrigin:sourceSize:toBuffer:"
                            @"destinationOffset:destinationBytesPerRow:"
                            @"destinationBytesPerImage:options:");
                        printf("[POC] P6 diag: blit class=%s responds9=%d "
                               "responds10=%d\n",
                               class_getName(object_getClass(blit6)),
                               [blit6 respondsToSelector:selCopy],
                               [blit6 respondsToSelector:selCopy10]);
                        unsigned mn = 0;
                        Method *mm =
                            class_copyMethodList(object_getClass(blit6), &mn);
                        int found = 0;
                        for (unsigned mi = 0; mi < mn; mi++) {
                            const char *sn =
                                sel_getName(method_getName(mm[mi]));
                            if (strstr(sn, "copyFromTexture") &&
                                strstr(sn, "toBuffer")) {
                                printf("[POC] P6 diag: declared %s\n", sn);
                                found++;
                            }
                        }
                        if (!found) {
                            printf("[POC] P6 diag: NO copyFromTexture...toBuffer "
                                   "declared on %s (%u methods)\n",
                                   class_getName(object_getClass(blit6)), mn);
                        }
                        free(mm);
                    }
                    if (blit6) {
                        // Direct call - no respondsToSelector guard (the
                        // class lies about it; the method list has it).
                        // Protocol-typed call: clang generates the correct
                        // objc_msgSend marshalling for the struct args.
                        id<AgxBlitCopyPrivate> blitProto = blit6; // unchecked
                        [blitProto copyFromTexture:tex2
                                       sourceSlice:0
                                       sourceLevel:0
                                      sourceOrigin:MTLOriginMake(0, 0, 0)
                                        sourceSize:MTLSizeMake(64, 64, 1)
                                          toBuffer:buf2
                                 destinationOffset:0
                            destinationBytesPerRow:64 * 4
                            destinationBytesPerImage:64 * 64 * 4];
                        printf("[POC] P6 blit copy issued\n");
                    }
                    if (blit6) {
                        msg1(blit6, selEnd);
                        printf("[POC] P6 blit encoder ended\n");
                    }
                    if ([cb6 respondsToSelector:selCommit6]) {
                        msg1(cb6, selCommit6);
                        printf("[POC] P6 committed\n");
                    }
                    if ([cb6 respondsToSelector:selWait]) {
                        msg1(cb6, selWait);
                        printf("[POC] P6 waitUntilCompleted returned\n");
                    }
                    if ([cb6 respondsToSelector:selStatus6]) {
                        NSUInteger st6 =
                            ((NSUInteger (*)(id, SEL))objc_msgSend)(cb6, selStatus6);
                        printf("[POC] P6 final status=%lu\n", (unsigned long)st6);
                    }
                    void *contents6 =
                        ((void *(*)(id, SEL))objc_msgSend)(
                            buf2, sel_registerName("contents"));
                    if (contents6) {
                        const unsigned char *px = (const unsigned char *)contents6;
                        printf("[POC] P6 pixel B,G,R,A = %u,%u,%u,%u "
                               "(expect ~191,128,64,255)\n",
                               px[0], px[1], px[2], px[3]);
                        int ok = px[0] > 175 && px[0] < 205 && px[1] > 110 &&
                                 px[1] < 145 && px[2] > 50 && px[2] < 80 &&
                                 px[3] > 240;
                        printf("[POC] P6 GPU_EXEC_VERIFY: %s\n",
                               ok ? "PASS" : "FAIL");
                    } else {
                        printf("[POC] P6 contents NULL\n");
                    }
                } else {
                    printf("[POC] P6 skipped: cb lacks encoder selectors\n");
                }
            }
        }
        printf("POC_DONE\n");
    }
    return 0;
}
