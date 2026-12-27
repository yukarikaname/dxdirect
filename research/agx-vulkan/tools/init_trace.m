// init_trace.m - DYLD_INSERT_LIBRARIES tracer for the private AGX device
// initialization sequence (M4 groundwork for Path 1: driving the private
// stack without the public Metal framework).
//
// Hooks (log-and-forward, zero risk):
//   +[IOGPUMetalDevice registerDevices]
//   +[IOGPUMetalDevice registerAcceleratorService:]
//   -[IOGPUMetalDevice initWithAcceleratorPort:]
//   -[IOGPUMetalDevice newCommandQueueWithDescriptor:]
// Running agx_spike (which calls MTLCreateSystemDefaultDevice) under this
// tracer reveals what the public API does internally, i.e. the exact private
// init sequence a Metal-free ICD would have to reproduce.
//
// Build:
//   clang -fobjc-arc -dynamiclib -o init_trace.dylib init_trace.m \
//       "$(xcrun --show-sdk-path)/usr/lib/libobjc.A.tbd"
// Use:
//   DYLD_INSERT_LIBRARIES=./init_trace.dylib ./agx_spike 2>init-trace.log
#import <objc/message.h>
#import <objc/runtime.h>
#import <dlfcn.h>
#import <pthread.h>
#import <stdio.h>
#include <execinfo.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static IMP g_orig_register = NULL;
static IMP g_orig_reg_service = NULL;
static IMP g_orig_init_port = NULL;
static IMP g_orig_new_queue = NULL;

static void traced_registerDevices(Class self, SEL _cmd) {
    fprintf(stderr, "[TRACE] +[IOGPUMetalDevice registerDevices] CALLED\n");
    if (g_orig_register) {
        ((void (*)(Class, SEL))g_orig_register)(self, _cmd);
    }
}

static void traced_registerAcceleratorService(Class self, SEL _cmd, id svc) {
    fprintf(stderr, "[TRACE] +[IOGPUMetalDevice registerAcceleratorService:] "
                    "CALLED svc=%p class=%s\n",
            svc, svc ? class_getName(object_getClass(svc)) : "nil");
    if (g_orig_reg_service) {
        ((void (*)(Class, SEL, id))g_orig_reg_service)(self, _cmd, svc);
    }
}

static id traced_initWithAcceleratorPort(id self, SEL _cmd, int port) {
    fprintf(stderr, "[TRACE] -[IOGPUMetalDevice initWithAcceleratorPort:] "
                    "CALLED port=%d\n",
            port);
    if (g_orig_init_port) {
        return ((id (*)(id, SEL, int))g_orig_init_port)(self, _cmd, port);
    }
    return nil;
}

static id traced_newCommandQueueWithDescriptor(id self, SEL _cmd, id desc) {
    fprintf(stderr, "[TRACE] -[IOGPUMetalDevice newCommandQueueWithDescriptor:] "
                    "CALLED desc=%p class=%s\n",
            desc, desc ? class_getName(object_getClass(desc)) : "nil");
    if (g_orig_new_queue) {
        return ((id (*)(id, SEL, id))g_orig_new_queue)(self, _cmd, desc);
    }
    return nil;
}

static IMP hook_class_method(const char *cls, const char *sel_name,
                             IMP replacement, IMP *saved) {
    Class c = objc_getClass(cls);
    if (!c) return NULL;
    SEL sel = sel_registerName(sel_name);
    Method m = class_getClassMethod(c, sel);
    if (!m) return NULL;
    *saved = method_getImplementation(m);
    method_setImplementation(m, replacement);
    return *saved;
}

static IMP hook_instance_method(const char *cls, const char *sel_name,
                                IMP replacement, IMP *saved) {
    Class c = objc_getClass(cls);
    if (!c) return NULL;
    SEL sel = sel_registerName(sel_name);
    Method m = class_getInstanceMethod(c, sel);
    if (!m) return NULL;
    *saved = method_getImplementation(m);
    method_setImplementation(m, replacement);
    return *saved;
}

// --- v2: generation-level (AGXG18G*) hooks --------------------------------

// Capture a short native backtrace with image names + offsets (frameworks
// that live only in the dyld shared cache resolve via dladdr).
static void print_backtrace(const char *tag) {
    void *frames[8];
    int n = backtrace(frames, 8);
    fprintf(stderr, "[TRACE] backtrace @%s:\n", tag);
    for (int i = 2; i < n && i < 8; i++) {
        Dl_info info;
        const char *fname = "?";
        uintptr_t offset = 0;
        if (dladdr(frames[i], &info) && info.dli_fname) {
            const char *slash = strrchr(info.dli_fname, '/');
            fname = slash ? slash + 1 : info.dli_fname;
            offset = (uintptr_t)((char *)frames[i] - (char *)info.dli_fbase);
        }
        fprintf(stderr, "   #%d %s+0x%zx\n", i - 2, fname, offset);
    }
}

static IMP g_accel_init = NULL;

// M4 key hook: MTLIOAccelService is constructed from a kernel-assigned
// accelerator port + the generation device class. Capturing this call (and
// its backtrace) reveals who sets up the private device stack.
static id traced_accel_init(id self, SEL _cmd, int port, Class deviceClass) {
    fprintf(stderr,
            "[TRACE] -[MTLIOAccelService initWithAcceleratorPort:"
            "deviceClass:] CALLED port=%d deviceClass=%s\n",
            port, deviceClass ? class_getName(deviceClass) : "nil");
    print_backtrace("accelServiceInit");
    if (g_accel_init) {
        return ((id (*)(id, SEL, int, Class))g_accel_init)(self, _cmd, port,
                                                           deviceClass);
    }
    return nil;
}
// The generation classes are registered lazily by Metal.framework during
// device creation, and AGXG18GDevice OVERRIDES initWithAcceleratorPort:
// (base-class hooks therefore never fire). A polling thread waits for the
// classes to appear, then swizzles their overrides. The queue-level hooks
// reliably catch newCommandQueue calls that happen after device creation.

static IMP g_g18_init_port = NULL;
static IMP g_g18q_init = NULL;
static IMP g_g18fam_newq = NULL;

static id traced_g18_init_port(id self, SEL _cmd, int port) {
    fprintf(stderr, "[TRACE] -[AGXG18GDevice initWithAcceleratorPort:] "
                    "CALLED port=%d self=%p\n", port, self);
    print_backtrace("g18InitPort");
    if (g_g18_init_port) {
        return ((id (*)(id, SEL, int))g_g18_init_port)(self, _cmd, port);
    }
    return nil;
}

// Dump a descriptor object's ivars (compact, diffable) when
// AGX_TRACE_DESC=1 - captures what the PUBLIC newCommandQueue path passes
// vs what a raw alloc/init descriptor contains (M4 C-level gap RE).
static void log_desc_ivars(id desc) {
    if (!desc) {
        fprintf(stderr, "[TRACE]   desc=<nil>\n");
        return;
    }
    fprintf(stderr, "[TRACE]   desc %p ivars:\n", desc);
    for (Class c = object_getClass(desc); c; c = class_getSuperclass(c)) {
        unsigned n = 0;
        Ivar *ivs = class_copyIvarList(c, &n);
        char *base = (char *)(__bridge void *)desc;
        for (unsigned i = 0; i < n; i++) {
            Ivar iv = ivs[i];
            const char *enc = ivar_getTypeEncoding(iv);
            const char *nm = ivar_getName(iv);
            ptrdiff_t off = ivar_getOffset(iv);
            if (!enc) {
                fprintf(stderr, "[TRACE]     %s ?\n", nm);
                continue;
            }
            char t = enc[0];
            if (t == '^' || t == '@' || t == '#') {
                void *v = *(void **)(base + off);
                fprintf(stderr, "[TRACE]     %s %s %p\n", nm, enc, v);
            } else if (t == 'q' || t == 'Q' || t == 'L') {
                unsigned long long v = 0;
                memcpy(&v, base + off, sizeof(v));
                fprintf(stderr, "[TRACE]     %s %s %llu\n", nm, enc, v);
            } else if (t == 'i' || t == 'I') {
                int v = 0;
                memcpy(&v, base + off, sizeof(v));
                fprintf(stderr, "[TRACE]     %s %s %d\n", nm, enc, v);
            } else if (t == 'B' || t == 'c') {
                char v = 0;
                memcpy(&v, base + off, 1);
                fprintf(stderr, "[TRACE]     %s %s %d\n", nm, enc, (int)v);
            } else {
                fprintf(stderr, "[TRACE]     %s %s <undecoded>\n", nm, enc);
            }
        }
        free(ivs);
    }
}

static id traced_g18q_init(id self, SEL _cmd, id dev, id desc) {
    fprintf(stderr, "[TRACE] -[AGXG18GFamilyCommandQueue "
                    "initWithDevice:descriptor:] CALLED dev=%p desc=%p "
                    "descClass=%s\n",
            dev, desc, desc ? class_getName(object_getClass(desc)) : "nil");
    if (getenv("AGX_TRACE_DESC")) {
        log_desc_ivars(desc);
    }
    if (g_g18q_init) {
        return ((id (*)(id, SEL, id, id))g_g18q_init)(self, _cmd, dev, desc);
    }
    return nil;
}

static id traced_g18fam_newq(id self, SEL _cmd, id desc) {
    fprintf(stderr, "[TRACE] -[AGXG18GFamilyDevice "
                    "newCommandQueueWithDescriptor:] CALLED desc=%p "
                    "descClass=%s\n",
            desc, desc ? class_getName(object_getClass(desc)) : "nil");
    if (g_g18fam_newq) {
        return ((id (*)(id, SEL, id))g_g18fam_newq)(self, _cmd, desc);
    }
    return nil;
}

static void *lazy_hook_thread(void *arg) {
    (void)arg;
    int done_g18 = 0;
    int done_accel = 0;
    for (int i = 0; i < 2400 && !(done_g18 && done_accel); i++) {
        if (!done_g18) {
            Class g18dev = objc_getClass("AGXG18GDevice");
            Class g18fam = objc_getClass("AGXG18GFamilyDevice");
            Class g18q = objc_getClass("AGXG18GFamilyCommandQueue");
            if (g18dev && g18fam && g18q) {
                Method m1 = class_getInstanceMethod(
                    g18dev, sel_registerName("initWithAcceleratorPort:"));
                if (m1) {
                    g_g18_init_port = method_getImplementation(m1);
                    method_setImplementation(m1, (IMP)traced_g18_init_port);
                }
                Method m2 = class_getInstanceMethod(
                    g18q, sel_registerName("initWithDevice:descriptor:"));
                if (m2) {
                    g_g18q_init = method_getImplementation(m2);
                    method_setImplementation(m2, (IMP)traced_g18q_init);
                }
                Method m3 = class_getInstanceMethod(
                    g18fam,
                    sel_registerName("newCommandQueueWithDescriptor:"));
                if (m3) {
                    g_g18fam_newq = method_getImplementation(m3);
                    method_setImplementation(m3, (IMP)traced_g18fam_newq);
                }
                fprintf(stderr, "[TRACE] lazy G18 hooks installed "
                                "(initPort=%p qInit=%p famNewQ=%p)\n",
                        g_g18_init_port, g_g18q_init, g_g18fam_newq);
                done_g18 = 1;
            }
        }
        if (!done_accel) {
            Class accel = objc_getClass("MTLIOAccelService");
            if (accel) {
                Method ma = class_getInstanceMethod(
                    accel, sel_registerName("initWithAcceleratorPort:"
                                                "deviceClass:"));
                if (ma) {
                    g_accel_init = method_getImplementation(ma);
                    method_setImplementation(ma, (IMP)traced_accel_init);
                    fprintf(stderr, "[TRACE] lazy accel-service hook "
                                    "installed (init=%p)\n",
                            g_accel_init);
                }
                done_accel = 1;
            }
        }
        usleep(5000);
    }
    if (!done_accel) {
        fprintf(stderr, "[TRACE] MTLIOAccelService never appeared\n");
    }
    return NULL;
}

__attribute__((constructor))
static void install_tracer(void) {
    dlopen("/System/Library/PrivateFrameworks/IOGPU.framework/IOGPU",
           RTLD_NOW);
    hook_class_method("IOGPUMetalDevice", "registerDevices",
                      (IMP)traced_registerDevices, &g_orig_register);
    hook_class_method("IOGPUMetalDevice", "registerAcceleratorService:",
                      (IMP)traced_registerAcceleratorService,
                      &g_orig_reg_service);
    hook_instance_method("IOGPUMetalDevice", "initWithAcceleratorPort:",
                         (IMP)traced_initWithAcceleratorPort, &g_orig_init_port);
    hook_instance_method("IOGPUMetalDevice", "newCommandQueueWithDescriptor:",
                         (IMP)traced_newCommandQueueWithDescriptor,
                         &g_orig_new_queue);
    fprintf(stderr, "[TRACE] init hooks installed "
                    "(register=%p regService=%p initPort=%p newQueue=%p)\n",
            g_orig_register, g_orig_reg_service, g_orig_init_port,
            g_orig_new_queue);
    pthread_t t;
    if (pthread_create(&t, NULL, lazy_hook_thread, NULL) == 0) {
        pthread_detach(t);
    }
}
