// Compile an MSL source file to a MTLBinaryArchive containing the FINAL g18g
// machine code, for slicing with g18g_extract.py.
//
// MTLBinaryArchive "persists compiled pipeline state objects ... contains all
// compiled code" (MTLBinaryArchive.h). Serializing for the current device
// yields a fat container whose applegpu slice is the final Mach-O GPU machine
// code (same header family as ds.binary.metallib.g18g-a0). This is the
// proven route to g18g machine code for an ARBITRARY shader — the gate that
// was blocking "run a real (non-transplanted) shader on the native path."
//
// Build:  clang -fobjc-arc -framework Metal -framework Foundation \
//             -o g18g_compile g18g_compile.m
// Usage:  ./g18g_compile <shader.metal> <out.mtlbin> [functionName]
//         (functionName defaults to "kernel" / the first kernel found)
// Then:   python3 g18g_extract.py <out.mtlbin>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: %s <shader.metal> <out.mtlbin> [fnName]\n", argv[0]);
        return 2;
    }
    @autoreleasepool {
        NSString *srcPath = [NSString stringWithUTF8String:argv[1]];
        NSString *outPath = [NSString stringWithUTF8String:argv[2]];
        NSString *fnName = (argc > 3) ? [NSString stringWithUTF8String:argv[3]] : @"kernel";

        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        if (!dev) { fprintf(stderr, "no Metal device\n"); return 1; }

        NSString *src = [NSString stringWithContentsOfFile:srcPath
                                                  encoding:NSUTF8StringEncoding error:nil];
        if (!src) { fprintf(stderr, "cannot read %s\n", argv[1]); return 1; }

        NSError *err = nil;
        MTLCompileOptions *opts = [MTLCompileOptions new];
        id<MTLLibrary> lib = [dev newLibraryWithSource:src options:opts error:&err];
        if (!lib) { fprintf(stderr, "compile failed: %s\n",
                            [[err localizedDescription] UTF8String]); return 1; }
        id<MTLFunction> fn = [lib newFunctionWithName:fnName];
        if (!fn) {
            // fall back to the first function in the library
            NSArray<NSString *> *names = [lib functionNames];
            if (names.count == 0) { fprintf(stderr, "no functions\n"); return 1; }
            fn = [lib newFunctionWithName:names[0]];
            fprintf(stderr, "note: using function '%s'\n", [names[0] UTF8String]);
        }

        MTLBinaryArchiveDescriptor *adesc = [MTLBinaryArchiveDescriptor new];
        id<MTLBinaryArchive> archive = [dev newBinaryArchiveWithDescriptor:adesc error:&err];
        if (!archive) { fprintf(stderr, "archive failed: %s\n",
                                [[err localizedDescription] UTF8String]); return 1; }
        MTLComputePipelineDescriptor *pdesc = [MTLComputePipelineDescriptor new];
        pdesc.computeFunction = fn;
        if (![archive addComputePipelineFunctionsWithDescriptor:pdesc error:&err]) {
            fprintf(stderr, "add failed: %s\n", [[err localizedDescription] UTF8String]);
            return 1;
        }
        NSURL *url = [NSURL fileURLWithPath:outPath];
        if (![archive serializeToURL:url error:&err]) {
            fprintf(stderr, "serialize failed: %s\n", [[err localizedDescription] UTF8String]);
            return 1;
        }
        printf("wrote %s\n", outPath.UTF8String);
    }
    return 0;
}
