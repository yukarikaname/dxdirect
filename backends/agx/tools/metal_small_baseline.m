// Metal SAME-PAYLOAD baseline — the fair counterpart of dxdirect's
// batched native path.
//
// dxdirect's proven workload (m6_batch replay + authored streams): 64
// tiny add dispatches per trap0 submit, each writing 16 B (4 floats),
// ~1.9M dispatches/s sustained. This runs the IDENTICAL shape through
// native Metal so the sustained/end-to-end comparison carries no
// payload caveat:
//   - kernel: o[i] = a[i] + b[i] over 4 floats (a={1,2,3,4},
//     b={10,20,30,40}, expected {11,22,33,44} — the capture's values)
//   - dispatch: 4 threads, 1 threadgroup
//   - batch: 64 dispatches per command buffer
//   - totals: ~2000 dispatches per mode
//
// Modes:
//   1. per-dispatch CB, commit+wait        (naive game loop)
//   2. batched 64/CB, commit+wait          (amortized, GPU-incl)
//   3. encode+commit only, 1/CB            (CPU floor) + drain
//   3b. encode+commit only, 64/CB          (sustained CPU rate) + drain
//   4. pipelined: K CBs x 64 dispatches committed back-to-back, one
//      wait                                 (GPU-incl sustained rate —
//      the dxdirect --pipeline counterpart)
//
// Build:
//   xcrun clang -fobjc-arc -framework Metal -framework Foundation \
//     -o /tmp/metal_small_baseline metal_small_baseline.m
// Run: /tmp/metal_small_baseline
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static const char *kAddSrc =
    "kernel void addk(device const float *a [[buffer(0)]],\n"
    "                 device const float *b [[buffer(1)]],\n"
    "                 device float *o [[buffer(2)]],\n"
    "                 uint i [[thread_position_in_grid]]) {\n"
    "    o[i] = a[i] + b[i];\n"
    "}\n";

int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) { printf("no device\n"); return 1; }
        printf("device: %s\n", [[dev name] UTF8String]);

        NSError *err = nil;
        id<MTLLibrary> lib =
            [dev newLibraryWithSource:@(kAddSrc) options:nil error:&err];
        if (!lib) { printf("compile: %s\n", [[err localizedDescription] UTF8String]); return 1; }
        id<MTLFunction> fn = [lib newFunctionWithName:@"addk"];
        id<MTLComputePipelineState> pso =
            [dev newComputePipelineStateWithFunction:fn error:&err];
        if (!pso) { printf("pso: %s\n", [[err localizedDescription] UTF8String]); return 1; }
        id<MTLCommandQueue> q = [dev newCommandQueue];

        // The capture's exact values: 4 floats in/out.
        id<MTLBuffer> A = [dev newBufferWithBytes:&(float[]){1, 2, 3, 4}
                                           length:16 options:MTLResourceStorageModeShared];
        id<MTLBuffer> B = [dev newBufferWithBytes:&(float[]){10, 20, 30, 40}
                                           length:16 options:MTLResourceStorageModeShared];
        id<MTLBuffer> O = [dev newBufferWithLength:16 options:MTLResourceStorageModeShared];

        MTLSize grid = MTLSizeMake(4, 1, 1);
        MTLSize tg = MTLSizeMake(4, 1, 1);
        const int PER_CB = 64;   // dxdirect's batch size
        const int NDISP = 2000;  // dispatches per mode

        void (^encode)(id<MTLComputeCommandEncoder>) = ^(id<MTLComputeCommandEncoder> e) {
            [e setComputePipelineState:pso];
            [e setBuffer:A offset:0 atIndex:0];
            [e setBuffer:B offset:0 atIndex:1];
            [e setBuffer:O offset:0 atIndex:2];
            [e dispatchThreads:grid threadsPerThreadgroup:tg];
        };

        // ---- mode 1: per-dispatch commit+wait ----
        CFAbsoluteTime t0 = CFAbsoluteTimeGetCurrent();
        for (int i = 0; i < NDISP; i++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            encode(e);
            [e endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
        }
        double m1 = (CFAbsoluteTimeGetCurrent() - t0) * 1e6 / NDISP;

        // ---- mode 2: batched 64/CB commit+wait ----
        t0 = CFAbsoluteTimeGetCurrent();
        int rounds = NDISP / PER_CB;
        for (int r = 0; r < rounds; r++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            for (int i = 0; i < PER_CB; i++) encode(e);
            [e endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
        }
        double m2 = (CFAbsoluteTimeGetCurrent() - t0) * 1e6 / (rounds * PER_CB);
        // correctness gate: the capture's expected output
        float *of = O.contents;
        int okc = of[0] == 11.0f && of[1] == 22.0f && of[2] == 33.0f && of[3] == 44.0f;

        // ---- mode 3: encode+commit only, 1/CB (CPU floor) ----
        t0 = CFAbsoluteTimeGetCurrent();
        for (int i = 0; i < NDISP; i++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            encode(e);
            [e endEncoding];
            [cb commit];
        }
        double m3 = (CFAbsoluteTimeGetCurrent() - t0) * 1e6 / NDISP;
        { id<MTLCommandBuffer> d = [q commandBuffer]; [d commit]; [d waitUntilCompleted]; }

        // ---- mode 3b: encode+commit only, 64/CB (sustained CPU rate) ----
        t0 = CFAbsoluteTimeGetCurrent();
        for (int r = 0; r < rounds; r++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            for (int i = 0; i < PER_CB; i++) encode(e);
            [e endEncoding];
            [cb commit];
        }
        double m3b = (CFAbsoluteTimeGetCurrent() - t0) * 1e6 / (rounds * PER_CB);
        { id<MTLCommandBuffer> d = [q commandBuffer]; [d commit]; [d waitUntilCompleted]; }

        // ---- mode 4: pipelined sustained — K CBs x 64 dispatches,
        // committed back-to-back, ONE wait (dxdirect --pipeline shape) ----
        const int K = 2000;  // batches (dxdirect ran K=2000 and K=10000)
        t0 = CFAbsoluteTimeGetCurrent();
        for (int i = 0; i < K; i++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            for (int j = 0; j < PER_CB; j++) encode(e);
            [e endEncoding];
            [cb commit];
        }
        { id<MTLCommandBuffer> d = [q commandBuffer]; [d commit]; [d waitUntilCompleted]; }
        double m4 = (CFAbsoluteTimeGetCurrent() - t0) * 1e6 / ((double)K * PER_CB);

        printf("metal_small_baseline (4-thread add, %d disp/CB, %d disp/mode)\n", PER_CB, NDISP);
        printf("1. per-dispatch commit+wait:   %8.3f us/dispatch\n", m1);
        printf("2. batched 64/CB (GPU-incl):   %8.3f us/dispatch  correct=%d\n", m2, okc);
        printf("3. encode+commit only (CPU):   %8.3f us/dispatch\n", m3);
        printf("3b. batched CPU (64/CB):       %8.3f us/dispatch\n", m3b);
        printf("4. pipelined sustained:        %8.3f us/dispatch  (%.0f dispatches/s, K=%d x %d)\n",
               m4, 1e6 / m4, K, PER_CB);
        return okc ? 0 : 1;
    }
}