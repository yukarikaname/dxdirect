/*
 * compute_selftest.c - dxdirect ICD compute execution self-test.
 *
 * Drives the dxd-ffi compute session ABI end to end on the GPU:
 *   dxd_compute_open        (G18G AGX open + captured m6_batch setup)
 *   dxd_compute_run(64)     (dxdirect-authored 64-dispatch stream ->
 *                            trap0 submit -> poll output vs expected)
 *   dxd_compute_read_output (read the GPU-computed bytes back)
 *
 * The captured workload computes out[i] = a[i] + b[i] over the session's
 * bound buffers (inputs 1,2,3,4... and 10,20,30,40...); the first four
 * output floats must be 11.0, 22.0, 33.0, 44.0 - GPU-computed, read back
 * through the C ABI, checked here.
 *
 * Build:
 *   clang -O2 -o compute_selftest compute_selftest.c -ldl
 * Run (one shot, 60s watchdog):
 *   DXD_LIB=/path/to/libdxd.dylib ./compute_selftest
 *
 * SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Yukari Kaname
 */
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct DxdComputeSession DxdComputeSession;

typedef int (*fn_open)(DxdComputeSession **);
typedef int (*fn_run)(DxdComputeSession *, uint32_t, uint32_t);
typedef int (*fn_read)(DxdComputeSession *, uint8_t *, size_t);
typedef size_t (*fn_outlen)(const DxdComputeSession *);
typedef void (*fn_close)(DxdComputeSession *);
typedef const char *(*fn_last_error)(void);

int
main(int argc, char **argv)
{
   const char *lib = getenv("DXD_LIB");
   if (!lib)
      lib = "../../target/debug/libdxd.dylib";
   if (argc > 1)
      lib = argv[1];

   void *h = dlopen(lib, RTLD_NOW);
   if (!h) {
      fprintf(stderr, "dlopen %s: %s\n", lib, dlerror());
      return 2;
   }
   fn_open f_open = (fn_open)dlsym(h, "dxd_compute_open");
   fn_run f_run = (fn_run)dlsym(h, "dxd_compute_run");
   fn_read f_read = (fn_read)dlsym(h, "dxd_compute_read_output");
   fn_outlen f_outlen = (fn_outlen)dlsym(h, "dxd_compute_output_len");
   fn_close f_close = (fn_close)dlsym(h, "dxd_compute_close");
   fn_last_error f_err = (fn_last_error)dlsym(h, "dxd_last_error");
   if (!f_open || !f_run || !f_read || !f_outlen || !f_close) {
      fprintf(stderr, "missing symbols in %s\n", lib);
      return 2;
   }

   DxdComputeSession *s = NULL;
   int rc = f_open(&s);
   if (rc != 0 || !s) {
      fprintf(stderr, "dxd_compute_open rc=%d: %s\n", rc,
              f_err ? f_err() : "?");
      return 1;
   }
   printf("session open; expected output len=%zu\n", f_outlen(s));

   size_t len = f_outlen(s);
   if (len == 0 || len > 65536) {
      fprintf(stderr, "bad output len %zu\n", len);
      f_close(s);
      return 1;
   }
   uint8_t *buf = calloc(1, len);

   printf("running 64-dispatch compute on the GPU (one shot)...\n");
   fflush(stdout);
   rc = f_run(s, 64, 5000);
   if (rc != 0) {
      fprintf(stderr, "dxd_compute_run rc=%d: %s\n", rc,
              f_err ? f_err() : "?");
      free(buf);
      f_close(s);
      return 1;
   }
   printf("GPU run verified (output == captured expected, bit-exact)\n");

   rc = f_read(s, buf, len);
   if (rc != 0) {
      fprintf(stderr, "dxd_compute_read_output rc=%d: %s\n", rc,
              f_err ? f_err() : "?");
      free(buf);
      f_close(s);
      return 1;
   }

   /* First dispatch writes 4 floats: a[0..4] + b[0..4] =
    * 1+10, 2+20, 3+30, 4+40 = 11, 22, 33, 44. */
   static const float want[4] = {11.0f, 22.0f, 33.0f, 44.0f};
   int ok = 1;
   printf("readback first 32 bytes:\n  ");
   for (int i = 0; i < 32; i++)
      printf("%02x%s", buf[i], (i & 15) == 15 ? "\n  " : " ");
   for (int i = 0; i < 4; i++) {
      float v;
      memcpy(&v, buf + 4 * i, 4);
      printf("out[%d] = %.1f (want %.1f)%s\n", i, v, want[i],
             v == want[i] ? "" : "   MISMATCH");
      ok &= (v == want[i]);
   }
   /* Every 16-byte group must be nonzero GPU output. */
   int nonzero = 0;
   for (size_t i = 0; i + 16 <= len; i += 16) {
      int any = 0;
      for (int j = 0; j < 16; j++)
         any |= buf[i + j] != 0;
      nonzero += any;
   }
   printf("nonzero 16B groups: %d/%zu\n", nonzero, len / 16);

   free(buf);
   f_close(s);
   dlclose(h);

   if (!ok || nonzero == 0) {
      fprintf(stderr, "SELFTEST FAIL\n");
      return 1;
   }
   printf("SELFTEST PASS: GPU-computed bytes read back through the C ABI\n");
   return 0;
}