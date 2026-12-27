// Batched Metal compute: N dispatches encoded into ONE command buffer,
// committed ONCE — the batching model dxdirect must match to close its
// ~17us/trap0 vs Metal's ~1.8us/dispatch gap. Captured to inspect how
// Metal encodes/submits a multi-dispatch command buffer (the RE data for
// dxdirect stream batching).
// Run under capture: CAPTURE_PATH=m6_batch.cap DYLD_INSERT_LIBRARIES=./iokit_capture.dylib ./metal_batch

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdio.h>
#include <string.h>
#include "capture_helpers.h"

static const char *kSource =
	"#include <metal_stdlib>\n"
	"using namespace metal;\n"
	"kernel void add_arrays(device const float *a [[buffer(0)]],\n"
	"                       device const float *b [[buffer(1)]],\n"
	"                       device float *out [[buffer(2)]],\n"
	"                       uint i [[thread_position_in_grid]]) {\n"
	"    out[i] = a[i] + b[i];\n"
	"}\n";

#define NBATCH 64

int main(int argc, char **argv)
{
	(void)argc; (void)argv;

	@autoreleasepool {
		const NSUInteger n = 4;
		float ha[] = { 1, 2, 3, 4 };
		float hb[] = { 10, 20, 30, 40 };

		id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
		if (!dev) { fprintf(stderr, "no Metal device\n"); return 1; }

		NSError *err = nil;
		id<MTLLibrary> lib = [dev newLibraryWithSource:@(kSource) options:nil error:&err];
		if (!lib) { fprintf(stderr, "compile failed: %s\n", [[err localizedDescription] UTF8String]); return 1; }
		id<MTLFunction> fn = [lib newFunctionWithName:@"add_arrays"];
		id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
		if (!pso) { fprintf(stderr, "pso failed: %s\n", [[err localizedDescription] UTF8String]); return 1; }

		id<MTLBuffer> bufa = [dev newBufferWithBytes:ha length:sizeof(ha) options:MTLResourceStorageModeShared];
		id<MTLBuffer> bufb = [dev newBufferWithBytes:hb length:sizeof(hb) options:MTLResourceStorageModeShared];
		// one big output; each dispatch writes at a distinct offset so the
		// 64 dispatches are genuinely distinct (varying binding offsets).
		const NSUInteger obytes = NBATCH * n * sizeof(float);
		id<MTLBuffer> bufo = [dev newBufferWithLength:obytes options:MTLResourceStorageModeShared];
		memset(bufo.contents, 0, obytes);

		id<MTLCommandQueue> queue = [dev newCommandQueue];
		id<MTLCommandBuffer> cb = [queue commandBuffer];
		id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
		[enc setComputePipelineState:pso];
		for (int d = 0; d < NBATCH; d++) {
			[enc setBuffer:bufa offset:0 atIndex:0];
			[enc setBuffer:bufb offset:0 atIndex:1];
			[enc setBuffer:bufo offset:(NSUInteger)d * n * sizeof(float) atIndex:2];
			[enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(n, 1, 1)];
		}
		[enc endEncoding];
		[cb commit];
		[cb waitUntilCompleted];

		// verify: every batch slot == expected sum
		float *of = (float *)bufo.contents;
		int ok = 1;
		for (int d = 0; d < NBATCH; d++)
			for (NSUInteger i = 0; i < n; i++) {
				float want = ha[i] + hb[i];
				if (of[d * n + i] != want) ok = 0;
			}
		agx_capture_expected(bufo.contents, obytes);
		printf("batched %d dispatches in one command buffer: %s\n", NBATCH, ok ? "OK" : "MISMATCH");
		return ok ? 0 : 2;
	}
}
