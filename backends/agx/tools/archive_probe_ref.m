// Decisive experiment: is final g18g machine code obtainable?
// Compile two trivially-different MSL compute shaders via Metal, persist
// each into its own MTLBinaryArchive ("persist compiled pipeline state
// objects ... contains all compiled code"), serialize to disk. Then a
// byte-diff of the two archives isolates the per-shader machine-code
// regions. If those regions look like the ds.binary.metallib.g18g-a0
// kernel blobs (Mach-O __text), extraction -> native dispatch injection
// is feasible.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static const char *kShaders[2] = {
    "kernel void k(device const float *a [[buffer(0)]], device float *o [[buffer(1)]], uint i [[thread_position_in_grid]]) { o[i] = a[i]; }",
    "kernel void k(device const float *a [[buffer(0)]], device float *o [[buffer(1)]], uint i [[thread_position_in_grid]]) { o[i] = a[i] * 2.0f; }",
};

int main(void) {
    @autoreleasepool {
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) { printf("no Metal device\n"); return 1; }
        printf("device: %s\n", [[dev name] UTF8String]);

        for (int s = 0; s < 2; s++) {
            NSError *err = nil;
            MTLCompileOptions *opts = [MTLCompileOptions new];
            id<MTLLibrary> lib = [dev newLibraryWithSource:@(kShaders[s]) options:opts error:&err];
            if (!lib) { printf("compile %d FAILED: %s\n", s, [[err localizedDescription] UTF8String]); return 1; }
            id<MTLFunction> fn = [lib newFunctionWithName:@"k"];
            if (!fn) { printf("function %d not found\n", s); return 1; }

            MTLBinaryArchiveDescriptor *adesc = [MTLBinaryArchiveDescriptor new];
            id<MTLBinaryArchive> archive = [dev newBinaryArchiveWithDescriptor:adesc error:&err];
            if (!archive) { printf("archive %d FAILED: %s\n", s, [[err localizedDescription] UTF8String]); return 1; }

            MTLComputePipelineDescriptor *pdesc = [MTLComputePipelineDescriptor new];
            pdesc.computeFunction = fn;
            if (![archive addComputePipelineFunctionsWithDescriptor:pdesc error:&err]) {
                printf("add %d FAILED: %s\n", s, [[err localizedDescription] UTF8String]); return 1;
            }

            NSString *path = [NSString stringWithFormat:@"/tmp/gpuc/arch%d.mtlbin", s];
            NSURL *url = [NSURL fileURLWithPath:path];
            if (![archive serializeToURL:url error:&err]) {
                printf("serialize %d FAILED: %s\n", s, [[err localizedDescription] UTF8String]); return 1;
            }
            printf("archive %d serialized -> %s\n", s, path.UTF8String);
        }
    }
    return 0;
}
