// submit_tracer.m - DYLD_INSERT_LIBRARIES tracer for the private AGX
// submission path.
//
// Hooks -[IOGPUMetalCommandQueue submitCommandBuffers:count:] by swapping the
// IMP in a constructor (before main runs), logs the arguments (command buffer
// array pointer + count + per-buffer class), then forwards to the original
// implementation. This replaces the flaky lldb batch approach (the user's
// ~/.lldbinit loads Unreal Engine formatters and stalls).
//
// Build:
//   clang -fobjc-arc -dynamiclib -o submit_tracer.dylib submit_tracer.m \
//       "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"
// Use:
//   DYLD_INSERT_LIBRARIES=./submit_tracer.dylib ./agx_spike 2>trace.log
#import <objc/message.h>
#import <objc/runtime.h>
#import <dlfcn.h>
#import <stdio.h>

static IMP g_orig_submit = NULL;

static void traced_submit(id self, SEL _cmd, void *const *cbs,
                          unsigned long long count) {
    fprintf(stderr, "[TRACE] submitCommandBuffers self=%p count=%llu cbs0=%p\n",
            self, count, (count > 0 && cbs) ? cbs[0] : NULL);
    if (count > 0 && cbs && cbs[0]) {
        id cb0 = (__bridge id)cbs[0];
        fprintf(stderr, "[TRACE]   cb0 class=%s\n",
                class_getName(object_getClass(cb0)));
    }
    if (g_orig_submit) {
        typedef void (*SubmitFn)(id, SEL, void *const *, unsigned long long);
        ((SubmitFn)g_orig_submit)(self, _cmd, cbs, count);
    }
}

__attribute__((constructor))
static void install_tracer(void) {
    // IOGPU lives only in the dyld shared cache; load it first so its
    // classes are registered before we hook them.
    dlopen("/System/Library/PrivateFrameworks/IOGPU.framework/IOGPU",
           RTLD_NOW);
    Class c = objc_getClass("IOGPUMetalCommandQueue");
    if (!c) {
        fprintf(stderr, "[TRACE] IOGPUMetalCommandQueue not found\n");
        return;
    }
    Method m = class_getInstanceMethod(c, sel_registerName("submitCommandBuffers:count:"));
    if (!m) {
        fprintf(stderr, "[TRACE] submitCommandBuffers:count: not found\n");
        return;
    }
    g_orig_submit = method_getImplementation(m);
    method_setImplementation(m, (IMP)traced_submit);
    fprintf(stderr, "[TRACE] hooked -[IOGPUMetalCommandQueue "
                    "submitCommandBuffers:count:] (orig=%p)\n",
            g_orig_submit);
}
