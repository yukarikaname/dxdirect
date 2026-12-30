// Parameterized differential-capture variant of metal_tri.m for the
// resource-management RE: size, clear color, pixel format and a small
// centered triangle (so the clear color is visible around it) are all
// env-controlled. Capture each variant and diff against tri_m6.cap to
// locate the carrier fields (NOTES "RENDER-TARGET DIMENSIONS ARE
// AUTHORED" methodology).
//
// Build: clang -g -O2 -framework Metal -framework Foundation -I<experimental> -o /tmp/metal_tri2 /tmp/metal_tri2.m
// Run:   TRI_W=8 TRI_H=8 TRI_CLEAR=0.25,0.5,0.75,1 TRI_FMT=rgba TRI_SMALL=1 \
//        CAPTURE_PATH=/private/tmp/tri_variant.cap DYLD_INSERT_LIBRARIES=<exp>/iokit_capture.dylib /tmp/metal_tri2

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "capture_helpers.h"

static const char *kSource =
	"#include <metal_stdlib>\n"
	"using namespace metal;\n"
	"struct Vertex { float2 pos; };\n"
	"vertex float4 vtx(const device Vertex *v [[buffer(0)]], uint vid [[vertex_id]]) {\n"
	"    return float4(v[vid].pos, 0.0, 1.0);\n"
	"};\n"
	"fragment float4 frag(float4 pos [[position]]) {\n"
	"    return float4(1.0, 0.0, 0.0, 1.0);\n"
	"};\n";

static NSUInteger uenv(const char *name, NSUInteger dflt) {
	const char *s = getenv(name);
	return s ? (NSUInteger)strtoul(s, NULL, 10) : dflt;
}

static float fenv(const char *name, float dflt) {
	const char *s = getenv(name);
	return s ? strtof(s, NULL) : dflt;
}

int main(int argc, char **argv) {
	(void)argc; (void)argv;

	@autoreleasepool {
		const NSUInteger W = uenv("TRI_W", 8);
		const NSUInteger H = uenv("TRI_H", 8);
		const float cr = fenv("TRI_CR", 0.f), cg = fenv("TRI_CG", 0.f),
			      cb = fenv("TRI_CB", 0.f), ca = fenv("TRI_CA", 1.f);
		const int rgba = getenv("TRI_FMT") && !strcmp(getenv("TRI_FMT"), "rgba");
		const int small = getenv("TRI_SMALL") && !strcmp(getenv("TRI_SMALL"), "1");
		printf("tri2 %lux%lu clear(%g,%g,%g,%g) fmt=%s small=%d\n",
		       (unsigned long)W, (unsigned long)H, cr, cg, cb, ca,
		       rgba ? "rgba" : "bgra", small);

		id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
		if (!dev) { fprintf(stderr, "no Metal device\n"); return 1; }

		NSError *err = nil;
		id<MTLLibrary> lib = [dev newLibraryWithSource:@(kSource) options:nil error:&err];
		if (!lib) { fprintf(stderr, "compile failed: %s\n", [[err localizedDescription] UTF8String]); return 1; }

		id<MTLFunction> vs = [lib newFunctionWithName:@"vtx"];
		id<MTLFunction> fs = [lib newFunctionWithName:@"frag"];
		MTLPixelFormat fmt = rgba ? MTLPixelFormatRGBA8Unorm : MTLPixelFormatBGRA8Unorm;
		id<MTLRenderPipelineState> pso =
			[dev newRenderPipelineStateWithDescriptor:({
				MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
				d.vertexFunction = vs;
				d.fragmentFunction = fs;
				d.colorAttachments[0].pixelFormat = fmt;
				d;
			}) error:&err];
		if (!pso) { fprintf(stderr, "pso failed: %s\n", [[err localizedDescription] UTF8String]); return 1; }

		MTLTextureDescriptor *td = [MTLTextureDescriptor new];
		td.textureType = MTLTextureType2D;
		td.pixelFormat = fmt;
		td.width = W;
		td.height = H;
		td.depth = 1;
		td.mipmapLevelCount = 1;
		td.sampleCount = 1;
		td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
		td.storageMode = MTLStorageModeShared;
		NSUInteger alignment = [dev minimumLinearTextureAlignmentForPixelFormat:fmt];
		NSUInteger row_bytes = ((W * 4 + alignment - 1) / alignment) * alignment;
		id<MTLBuffer> tex_buffer = [dev newBufferWithLength:row_bytes * H
			options:MTLResourceStorageModeShared];
		id<MTLTexture> tex = [tex_buffer newTextureWithDescriptor:td
			offset:0 bytesPerRow:row_bytes];
		if (!tex) { fprintf(stderr, "texture creation failed\n"); return 1; }

		// Big triangle covering the full viewport, or a small centered one
		// (so the clear color stays visible around it).
		struct v2 { float x, y; };
		struct v2 verts[3];
		if (small) {
			verts[0] = (struct v2){ -0.5f, -0.5f };
			verts[1] = (struct v2){  0.5f, -0.5f };
			verts[2] = (struct v2){  0.0f,  0.5f };
		} else {
			verts[0] = (struct v2){ -1.f, -1.f };
			verts[1] = (struct v2){  3.f, -1.f };
			verts[2] = (struct v2){ -1.f,  3.f };
		}
		id<MTLBuffer> vbuf = [dev newBufferWithBytes:verts length:sizeof(verts)
			options:MTLResourceStorageModeShared];

		MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
		pass.colorAttachments[0].texture = tex;
		pass.colorAttachments[0].loadAction = MTLLoadActionClear;
		pass.colorAttachments[0].storeAction = MTLStoreActionStore;
		pass.colorAttachments[0].clearColor = MTLClearColorMake(cr, cg, cb, ca);

		id<MTLCommandQueue> queue = [dev newCommandQueue];
		id<MTLCommandBuffer> cbuf = [queue commandBuffer];
		id<MTLRenderCommandEncoder> enc = [cbuf renderCommandEncoderWithDescriptor:pass];
		[enc setRenderPipelineState:pso];
		[enc setVertexBuffer:vbuf offset:0 atIndex:0];
		[enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
		[enc endEncoding];
		[cbuf commit];
		[cbuf waitUntilCompleted];

		uint8_t pixels[W * H * 4];
		memset(pixels, 0, sizeof(pixels));
		[tex getBytes:pixels bytesPerRow:W * 4
			fromRegion:MTLRegionMake2D(0, 0, W, H) mipmapLevel:0];
		printf("center-ish pixel BGRA %u %u %u %u\n", pixels[0], pixels[1], pixels[2], pixels[3]);

		// Expected word = pixel (0,0) of the texture (clear color corner
		// when small, triangle color otherwise).
		agx_capture_expected((const uint8_t *)tex_buffer.contents + 0, 4);
		printf("tri2 done\n");
		return 0;
	}
}
