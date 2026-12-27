// agx_exec.m - Objective-C bridge to the private AGX stack (M4 real
// execution). Implements the P6-verified patterns; see agx_exec.h.
//
// Build (linked into libagx_icd.dylib):
//   clang -c -O2 -fobjc-arc -o agx_exec.o icd/agx_exec.m \
//       -I"$(brew --prefix vulkan-headers)/include"
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/message.h>
#import <objc/runtime.h>

#include "agx_exec.h"

#include <stdio.h>

// Unchecked protocol view of the struct-argument blit copy. P6 finding:
// manual (CopyFn)objc_msgSend casts with struct args corrupt the call
// (garbage selector in the abort exception); protocol-typed calls let
// clang generate the ABI-correct message send. The 9-part selector is
// what AGXG18GFamilyBlitContext declares (the SDK header's options:
// variant is the buffer->texture one).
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
- (void)copyFromBuffer:(id)sourceBuffer
         sourceOffset:(NSUInteger)sourceOffset
             toBuffer:(id)destinationBuffer
    destinationOffset:(NSUInteger)destinationOffset
                 size:(NSUInteger)size;
@end

static id g_device = nil;
static id g_queue = nil;

static id agx_msg1(id obj, SEL sel) {
    return ((id (*)(id, SEL))objc_msgSend)(obj, sel);
}

static id agx_msg2(id obj, SEL sel, id a) {
    return ((id (*)(id, SEL, id))objc_msgSend)(obj, sel, a);
}

void *agx_exec_bootstrap(void) {
    if (g_device) return (__bridge void *)g_device;
    @autoreleasepool {
        g_device = MTLCreateSystemDefaultDevice();
        if (g_device) {
            fprintf(stderr, "[agx_exec] bootstrapped: %s (%p)\n",
                    class_getName(object_getClass(g_device)),
                    (__bridge void *)g_device);
        } else {
            fprintf(stderr, "[agx_exec] bootstrap FAILED\n");
        }
    }
    return (__bridge void *)g_device;
}

void *agx_exec_new_queue(void *dev) {
    id d = dev ? (__bridge id)dev : (__bridge id)agx_exec_bootstrap();
    if (!d) return NULL;
    @autoreleasepool {
        // T2-verified: the public newCommandQueue wrapper performs the
        // post-init setup the bare private init skips.
        g_queue = [(id<MTLDevice>)d newCommandQueue];
    }
    return (__bridge void *)g_queue;
}

void *agx_exec_new_buffer(void *dev, uint64_t length) {
    id d = dev ? (__bridge id)dev : (__bridge id)agx_exec_bootstrap();
    if (!d) return NULL;
    // Shared-only options (P3b finding: usage bits trip cacheMode asserts).
    id buf = ((id (*)(id, SEL, uint64_t, uint64_t))objc_msgSend)(
        d, sel_registerName("newBufferWithLength:options:"), length,
        (uint64_t)MTLResourceStorageModeShared);
    // __bridge_retained hands the C caller a +1 reference. The msgSend
    // result is autoreleased (+0); the C main thread has no autoreleasepool,
    // so a plain __bridge would return a dangling pointer. Leak-by-design
    // policy: the C side never releases.
    return (__bridge_retained void *)buf;
}

void *agx_exec_new_texture(void *dev, uint32_t w, uint32_t h, uint32_t fmt) {
    id d = dev ? (__bridge id)dev : (__bridge id)agx_exec_bootstrap();
    if (!d) return NULL;
    MTLPixelFormat pf = (fmt == 0) ? MTLPixelFormatBGRA8Unorm
                                   : MTLPixelFormatBGRA8Unorm;
    MTLTextureDescriptor *td =
        [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:pf
                                                          width:w
                                                         height:h
                                                      mipmapped:NO];
    td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    id tex = agx_msg2(d, sel_registerName("newTextureWithDescriptor:"), td);
    return (__bridge_retained void *)tex; // +1 to C (see new_buffer note)
}

void *agx_exec_new_command_buffer(void *queue) {
    if (!queue) {
        fprintf(stderr, "[agx_exec] new_command_buffer: NULL queue\n");
        return NULL;
    }
    id q = (__bridge id)queue;
    id cb = agx_msg1(q, sel_registerName("commandBuffer"));
    fprintf(stderr, "[agx_exec] new_command_buffer: queue=%s(%p) cb=%p\n",
            class_getName(object_getClass(q)), q, cb);
    return (__bridge_retained void *)cb; // +1 to C (see new_buffer note)
}

void agx_exec_render_clear(void *cb, void *tex, float r, float g, float b,
                           float a) {
    if (!cb || !tex) return;
    id cbid = (__bridge id)cb;
    MTLRenderPassDescriptor *rpd = [MTLRenderPassDescriptor renderPassDescriptor];
    MTLRenderPassColorAttachmentDescriptor *att = rpd.colorAttachments[0];
    att.texture = (__bridge id)tex;
    att.loadAction = MTLLoadActionClear;
    att.clearColor = MTLClearColorMake(r, g, b, a);
    att.storeAction = MTLStoreActionStore;
    id enc = agx_msg2(cbid, sel_registerName("renderCommandEncoderWithDescriptor:"),
                      rpd);
    if (enc) {
        // No respondsToSelector guard - the encoder classes lie about it.
        agx_msg1(enc, sel_registerName("endEncoding"));
    }
}

void agx_exec_blit_copy(void *cb, void *tex, void *buf, uint64_t offset,
                        uint64_t bytesPerRow, uint64_t bytesPerImage,
                        uint32_t w, uint32_t h) {
    if (!cb || !tex || !buf) return;
    id blit = agx_msg1((__bridge id)cb, sel_registerName("blitCommandEncoder"));
    if (!blit) return;
    id<AgxBlitCopyPrivate> proto = blit; // unchecked upcast
    [proto copyFromTexture:(__bridge id)tex
               sourceSlice:0
               sourceLevel:0
              sourceOrigin:MTLOriginMake(0, 0, 0)
                sourceSize:MTLSizeMake(w, h, 1)
                  toBuffer:(__bridge id)buf
         destinationOffset:offset
      destinationBytesPerRow:bytesPerRow
      destinationBytesPerImage:bytesPerImage];
    agx_msg1(blit, sel_registerName("endEncoding"));
}

void agx_exec_blit_copy_buffers(void *cb, void *src, uint64_t srcOffset,
                                void *dst, uint64_t dstOffset,
                                uint64_t size) {
    if (!cb || !src || !dst) return;
    // No respondsToSelector guard (the AGXG18GFamily* classes lie - P6).
    id blit = agx_msg1((__bridge id)cb, sel_registerName("blitCommandEncoder"));
    if (!blit) return;
    id<AgxBlitCopyPrivate> proto = blit; // unchecked upcast
    [proto copyFromBuffer:(__bridge id)src
             sourceOffset:srcOffset
                 toBuffer:(__bridge id)dst
        destinationOffset:dstOffset
                     size:size];
    agx_msg1(blit, sel_registerName("endEncoding"));
}

void agx_exec_commit(void *cb) {
    if (cb) agx_msg1((__bridge id)cb, sel_registerName("commit"));
}

void agx_exec_wait(void *cb) {
    if (cb) agx_msg1((__bridge id)cb, sel_registerName("waitUntilCompleted"));
}

void *agx_exec_buffer_contents(void *buf) {
    if (!buf) return NULL;
    return ((void *(*)(id, SEL))objc_msgSend)(
        (__bridge id)buf, sel_registerName("contents"));
}

const char *agx_exec_class_name(void *obj) {
    if (!obj) return "nil";
    return class_getName(object_getClass((__bridge id)obj));
}

// ---------------------------------------------------------------------------
// Compute path (Part 3).
// ---------------------------------------------------------------------------

// Unchecked protocol view of the private compute encoder. The struct-arg
// dispatch goes through a protocol-typed call per the P6 finding (manual
// objc_msgSend casts corrupt struct args). IMPORTANT RE finding: the
// generation class AGXG18GFamilyComputeContext declares NO single-argument
// dispatchThreads: - only the two-MTLSize variants (dump: 87 methods,
// dispatchThreadgroups:threadsPerThreadgroup: etc.). Use the standard
// threadgroups form: (1,1,1) groups x (x,y,z) threads per group.
@protocol AgxComputePrivate <NSObject>
- (void)setComputePipelineState:(id)pso;
- (void)setBuffer:(id)buffer offset:(NSUInteger)offset atIndex:(NSUInteger)index;
- (void)dispatchThreadgroups:(MTLSize)groups
      threadsPerThreadgroup:(MTLSize)perThreadgroup;
@end

void *agx_exec_new_compute_pipeline_msl(void *dev, const char *source,
                                        const char *entry) {
    id d = dev ? (__bridge id)dev : (__bridge id)agx_exec_bootstrap();
    if (!d || !source || !entry) return NULL;
    NSError *err = nil;
    NSString *src = [NSString stringWithUTF8String:source];
    // Library compilation via public Metal (bootstrap-class operation; the
    // pipeline state object underneath is private).
    id<MTLLibrary> lib = [(id<MTLDevice>)d newLibraryWithSource:src
                                                        options:nil
                                                          error:&err];
    if (!lib) {
        fprintf(stderr, "[agx_exec] MSL library compile failed: %s\n",
                err.localizedDescription.UTF8String ?: "?");
        return NULL;
    }
    id<MTLFunction> fn = [lib newFunctionWithName:[NSString stringWithUTF8String:entry]];
    if (!fn) {
        fprintf(stderr, "[agx_exec] entry '%s' not found in library\n", entry);
        return NULL;
    }
    id pso = [(id<MTLDevice>)d newComputePipelineStateWithFunction:fn
                                                             error:&err];
    if (!pso) {
        fprintf(stderr, "[agx_exec] compute pipeline compile failed: %s\n",
                err.localizedDescription.UTF8String ?: "?");
        return NULL;
    }
    fprintf(stderr, "[agx_exec] compute pipeline: %s\n",
            class_getName(object_getClass(pso)));
    return (__bridge_retained void *)pso; // +1 to C (leak-by-design)
}

void agx_exec_compute_dispatch(void *cb, void *pso, void *buf, uint64_t offset,
                               uint32_t index, uint32_t x, uint32_t y,
                               uint32_t z) {
    if (!cb || !pso) return;
    // No respondsToSelector guard (the AGXG18GFamily* classes lie - P6).
    id enc = agx_msg1((__bridge id)cb, sel_registerName("computeCommandEncoder"));
    if (!enc) {
        fprintf(stderr, "[agx_exec] computeCommandEncoder returned nil\n");
        return;
    }
    id<AgxComputePrivate> proto = enc; // unchecked upcast
    [proto setComputePipelineState:(__bridge id)pso];
    if (buf) {
        [proto setBuffer:(__bridge id)buf offset:offset atIndex:index];
    }
    // One threadgroup of (x,y,z) threads - the generation class only
    // declares the two-MTLSize dispatch variants (see protocol comment).
    [proto dispatchThreadgroups:MTLSizeMake(1, 1, 1)
          threadsPerThreadgroup:MTLSizeMake(x, y, z)];
    agx_msg1(enc, sel_registerName("endEncoding"));
}
