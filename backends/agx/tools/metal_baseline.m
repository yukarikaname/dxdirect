// Metal baseline benchmark — the proxy for "dx12->metal" performance.
// DXMT/MoltenVK ultimately execute via Metal; their per-frame cost is
// ~Metal dispatch (translation is cached). This measures the Metal
// baseline dxdirect's native path must beat by >=50%:
//   1. compute throughput: an add kernel over a large buffer (GB/s)
//   2. compute per-dispatch latency: many small dispatches (us/dispatch)
//   3. blit copy throughput: MTLBlitCommandEncoder copyBytes (GB/s)
//   4. host-visible copy throughput: memcpy into a shared buffer (GB/s)
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static const char *kAddSrc =
    "kernel void addk(device const float *a [[buffer(0)]],\n"
    "                 device const float *b [[buffer(1)]],\n"
    "                 device float *o [[buffer(2)]],\n"
    "                 uint i [[thread_position_in_grid]]) {\n"
    "    o[i] = a[i] + b[i];\n"
    "}\n";

static double now_s(void) {
    return (double)clock() / CLOCKS_PER_SEC;  // fallback; replaced below
}

int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) { printf("no device\n"); return 1; }
        printf("device: %s\n", [[dev name] UTF8String]);

        NSError *err = nil;
        id<MTLLibrary> lib = [dev newLibraryWithSource:@(kAddSrc) options:nil error:&err];
        if (!lib) { printf("compile: %s\n", [[err localizedDescription] UTF8String]); return 1; }
        id<MTLFunction> fn = [lib newFunctionWithName:@"addk"];
        id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
        if (!pso) { printf("pso: %s\n", [[err localizedDescription] UTF8String]); return 1; }
        id<MTLCommandQueue> q = [dev newCommandQueue];

        const size_t MB = 64;
        const size_t N = MB * 1024 * 1024 / sizeof(float);  // floats

        // GPU-resident buffers
        id<MTLBuffer> A = [dev newBufferWithLength:N * sizeof(float) options:MTLResourceStorageModeShared];
        id<MTLBuffer> B = [dev newBufferWithLength:N * sizeof(float) options:MTLResourceStorageModeShared];
        id<MTLBuffer> O = [dev newBufferWithLength:N * sizeof(float) options:MTLResourceStorageModeShared];
        float *af = A.contents, *bf = B.contents;
        for (size_t i = 0; i < N; i++) { af[i] = (float)i; bf[i] = 1.0f; }

        CFAbsoluteTime t0, t1;

        // 1. compute throughput (one big dispatch)
        t0 = CFAbsoluteTimeGetCurrent();
        for (int iter = 0; iter < 20; iter++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            [e setComputePipelineState:pso];
            [e setBuffer:A offset:0 atIndex:0];
            [e setBuffer:B offset:0 atIndex:1];
            [e setBuffer:O offset:0 atIndex:2];
            [e dispatchThreads:MTLSizeMake(N, 1, 1) threadsPerThreadgroup:MTLSizeMake(256,1,1)];
            [e endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
        }
        t1 = CFAbsoluteTimeGetCurrent();
        double comp_s = (t1 - t0) / 20.0;
        double comp_gbps = (3.0 * N * sizeof(float)) / comp_s / 1e9;  // read a,b + write o
        printf("1. compute add 64MiB: %.3f ms/dispatch  -> %.1f GB/s (3-buffer traffic)\n",
               comp_s * 1e3, comp_gbps);

        // 2. per-dispatch latency (small buffer, many dispatches)
        const size_t NS = 256 * 256;  // small
        id<MTLBuffer> As = [dev newBufferWithLength:NS * sizeof(float) options:MTLResourceStorageModeShared];
        id<MTLBuffer> Bs = [dev newBufferWithLength:NS * sizeof(float) options:MTLResourceStorageModeShared];
        id<MTLBuffer> Os = [dev newBufferWithLength:NS * sizeof(float) options:MTLResourceStorageModeShared];
        t0 = CFAbsoluteTimeGetCurrent();
        int ndisp = 2000;
        for (int iter = 0; iter < ndisp; iter++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            [e setComputePipelineState:pso];
            [e setBuffer:As offset:0 atIndex:0];
            [e setBuffer:Bs offset:0 atIndex:1];
            [e setBuffer:Os offset:0 atIndex:2];
            [e dispatchThreads:MTLSizeMake(NS, 1, 1) threadsPerThreadgroup:MTLSizeMake(256,1,1)];
            [e endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
        }
        t1 = CFAbsoluteTimeGetCurrent();
        printf("2. per-dispatch latency (small, commit+wait each): %.2f us/dispatch\n",
               (t1 - t0) * 1e6 / ndisp);

        // 2b. batched: many dispatches in ONE command buffer (amortized)
        t0 = CFAbsoluteTimeGetCurrent();
        {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
            [e setComputePipelineState:pso];
            [e setBuffer:As offset:0 atIndex:0];
            [e setBuffer:Bs offset:0 atIndex:1];
            [e setBuffer:Os offset:0 atIndex:2];
            for (int iter = 0; iter < ndisp; iter++)
                [e dispatchThreads:MTLSizeMake(NS, 1, 1) threadsPerThreadgroup:MTLSizeMake(256,1,1)];
            [e endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
        }
        t1 = CFAbsoluteTimeGetCurrent();
        printf("2b.batched dispatches in one CB: %.3f us/dispatch (amortized)\n",
               (t1 - t0) * 1e6 / ndisp);

        // 2c. CPU-only encode+commit rate (NO wait per dispatch — the
        // fair CPU counterpart of dxdirect's trap0 submit cost; 2b's
        // 1.83us included waitUntilCompleted, i.e. GPU time).
        t0 = CFAbsoluteTimeGetCurrent();
        {
            for (int iter = 0; iter < ndisp; iter++) {
                id<MTLCommandBuffer> cb = [q commandBuffer];
                id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
                [e setComputePipelineState:pso];
                [e setBuffer:As offset:0 atIndex:0];
                [e setBuffer:Bs offset:0 atIndex:1];
                [e setBuffer:Os offset:0 atIndex:2];
                [e dispatchThreads:MTLSizeMake(NS, 1, 1) threadsPerThreadgroup:MTLSizeMake(256,1,1)];
                [e endEncoding];
                [cb commit];
            }
        }
        t1 = CFAbsoluteTimeGetCurrent();
        printf("2c.encode+commit only (no wait): %.3f us/dispatch (CPU floor)\n",
               (t1 - t0) * 1e6 / ndisp);
        // drain whatever is in flight so the next section starts clean
        {
            id<MTLCommandBuffer> drain = [q commandBuffer];
            [drain commit];
            [drain waitUntilCompleted];
        }

        // 3. blit copy throughput
        id<MTLBuffer> C = [dev newBufferWithLength:N * sizeof(float) options:MTLResourceStorageModeShared];
        t0 = CFAbsoluteTimeGetCurrent();
        for (int iter = 0; iter < 20; iter++) {
            id<MTLCommandBuffer> cb = [q commandBuffer];
            id<MTLBlitCommandEncoder> e = [cb blitCommandEncoder];
            [e copyFromBuffer:A sourceOffset:0 toBuffer:C destinationOffset:0 size:N * sizeof(float)];
            [e endEncoding];
            [cb commit];
            [cb waitUntilCompleted];
        }
        t1 = CFAbsoluteTimeGetCurrent();
        double blit_s = (t1 - t0) / 20.0;
        printf("3. blit copy 64MiB: %.3f ms  -> %.1f GB/s (read+write)\n",
               blit_s * 1e3, (2.0 * N * sizeof(float)) / blit_s / 1e9);

        // 4. host-visible memcpy throughput (shared memory)
        t0 = CFAbsoluteTimeGetCurrent();
        for (int iter = 0; iter < 20; iter++) memcpy(C.contents, A.contents, N * sizeof(float));
        t1 = CFAbsoluteTimeGetCurrent();
        double hc_s = (t1 - t0) / 20.0;
        printf("4. host memcpy 64MiB (shared): %.3f ms -> %.1f GB/s (read+write)\n",
               hc_s * 1e3, (2.0 * N * sizeof(float)) / hc_s / 1e9);
    }
    return 0;
}
