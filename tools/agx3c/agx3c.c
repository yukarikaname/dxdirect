/*
 * agx3c - dxdirect's SPIR-V -> AGX machine-code compiler shim.
 *
 * Links the Mesa (MIT) NIR/SPIR-V frontend and the aurora-silicon/mesa
 * (aurora-wip, MIT) AGX3 compiler to turn a SPIR-V shader into raw AGX
 * machine code for a chosen Apple GPU target, plus a metadata sidecar.
 * This is the shader-compile path dxdirect's Vulkan ICD will use for
 * Minecraft-class SPIR-V; compute is the proven stage first.
 *
 * Pipeline (mirrors the fork's asahi_clc, minus its libagx precomp
 * machinery):
 *   SPIR-V --spirv_to_nir--> NIR --agx lowers--> agx_compile_shader_nir
 *         --> agx_shader_part {binary, info}
 *
 * Build: ./build.sh (see build.sh for the Mesa tree it links against).
 * Usage: ./agx3c [options] input.spv
 *   --target <g13g|g13x|g15s|g15g|g16g|g17p|g17g|g18g>  default g18g
 *   --stage  <compute|vertex|fragment|tesc|tese|geom|mesh|task>
 *   --env    <opencl|vulkan>   SPIR-V environment; default vulkan
 *   -o       <out.bin>         raw machine code (default stdout is skipped)
 *   --meta   <out.json>        metadata sidecar
 *
 * SPDX-License-Identifier: MIT (dxdirect); links MIT-licensed Mesa code.
 * Copyright (c) 2026 Yukari Kaname
 */

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "aurora/compiler/agx_compile.h"
#include "aurora/compiler/agx_nir.h"
#include "aurora/lib/agx_chip.h"
#include "compiler/glsl_types.h"
#include "compiler/spirv/nir_spirv.h"
#include "nir.h"
#include "nir_builder.h"
#include "shader_enums.h"
#include "util/macros.h"
#include "util/u_dynarray.h"

static enum agx_chip
target_chip(const char *target)
{
   if (!strcmp(target, "g17p"))
      return AGX_CHIP_G17P;
   if (!strcmp(target, "g17g"))
      return AGX_CHIP_G17G;
   if (!strcmp(target, "g15s"))
      return AGX_CHIP_G15S;
   if (!strcmp(target, "g15g"))
      return AGX_CHIP_G15G;
   if (!strcmp(target, "g16g"))
      return AGX_CHIP_G16G;
   if (!strcmp(target, "g18g"))
      return AGX_CHIP_G18G;
   if (!strcmp(target, "g13x"))
      return AGX_CHIP_G13X;
   return AGX_CHIP_G13G;
}

static bool target_is_agx3(const char *target)
{
   return agx_encoding_is_agx3(agx_chip_isa_encoding(target_chip(target)));
}

static enum mesa_shader_stage
parse_stage(const char *s)
{
   if (!strcmp(s, "compute"))
      return MESA_SHADER_COMPUTE;
   if (!strcmp(s, "vertex"))
      return MESA_SHADER_VERTEX;
   if (!strcmp(s, "fragment"))
      return MESA_SHADER_FRAGMENT;
   if (!strcmp(s, "tesc"))
      return MESA_SHADER_TESS_CTRL;
   if (!strcmp(s, "tese"))
      return MESA_SHADER_TESS_EVAL;
   if (!strcmp(s, "geom"))
      return MESA_SHADER_GEOMETRY;
   fprintf(stderr, "agx3c: unsupported stage %s\n", s);
   exit(2);
}

static void
optimize(nir_shader *nir)
{
   bool progress;
   do {
      progress = false;
      NIR_PASS(progress, nir, nir_split_struct_vars, nir_var_function_temp);
      NIR_PASS(progress, nir, nir_lower_vars_to_ssa);
      NIR_PASS(progress, nir, nir_remove_dead_variables,
               nir_var_function_temp | nir_var_shader_temp, NULL);
      NIR_PASS(progress, nir, nir_opt_dce);
      NIR_PASS(progress, nir, nir_opt_cse);
      NIR_PASS(progress, nir, nir_opt_algebraic);
      NIR_PASS(progress, nir, nir_opt_constant_folding);
      NIR_PASS(progress, nir, nir_opt_dead_cf);
      NIR_PASS(progress, nir, nir_opt_loop_unroll);
   } while (progress);
}

int
main(int argc, char **argv)
{
   const char *target = "g18g";
   const char *stage_s = "compute";
   const char *env_s = "vulkan";
   const char *entry = "main";
   const char *outfile = NULL, *metafile = NULL;
   const char *infile = NULL;

   for (int i = 1; i < argc; i++) {
      if (!strcmp(argv[i], "--target") && i + 1 < argc)
         target = argv[++i];
      else if (!strcmp(argv[i], "--stage") && i + 1 < argc)
         stage_s = argv[++i];
      else if (!strcmp(argv[i], "--env") && i + 1 < argc)
         env_s = argv[++i];
      else if (!strcmp(argv[i], "--entry") && i + 1 < argc)
         entry = argv[++i];
      else if ((!strcmp(argv[i], "-o") || !strcmp(argv[i], "--out")) && i + 1 < argc)
         outfile = argv[++i];
      else if (!strcmp(argv[i], "--meta") && i + 1 < argc)
         metafile = argv[++i];
      else if (argv[i][0] != '-')
         infile = argv[i];
      else {
         fprintf(stderr, "agx3c: unknown option %s\n", argv[i]);
         return 2;
      }
   }
   if (!infile) {
      fprintf(stderr, "usage: agx3c [--target T] [--stage S] [--env E] "
                      "-o out.bin [--meta out.json] input.spv\n");
      return 2;
   }

   /* Read SPIR-V. */
   FILE *fp = fopen(infile, "rb");
   if (!fp) {
      fprintf(stderr, "agx3c: cannot open %s: %s\n", infile, strerror(errno));
      return 1;
   }
   fseek(fp, 0, SEEK_END);
   long sz = ftell(fp);
   fseek(fp, 0, SEEK_SET);
   if (sz <= 0 || sz % 4) {
      fprintf(stderr, "agx3c: %s is not SPIR-V (%ld bytes)\n", infile, sz);
      return 1;
   }
   uint32_t *words = malloc((size_t)sz);
   if (fread(words, 1, (size_t)sz, fp) != (size_t)sz ||
       words[0] != 0x07230203u) {
      fprintf(stderr, "agx3c: %s has no SPIR-V magic\n", infile);
      return 1;
   }
   fclose(fp);

   void *mem_ctx = ralloc_context(NULL);
   glsl_type_singleton_init_or_ref();

   enum mesa_shader_stage stage = parse_stage(stage_s);
   bool vulkan = !strcmp(env_s, "vulkan");
   if (!vulkan && strcmp(env_s, "opencl")) {
      fprintf(stderr, "agx3c: --env must be vulkan or opencl\n");
      return 2;
   }

   struct spirv_to_nir_options spirv_options = {
      .environment = vulkan ? NIR_SPIRV_VULKAN : NIR_SPIRV_OPENCL,
      .create_library = false,
      .printf = true,
   };
   if (vulkan) {
      spirv_options.ubo_addr_format = nir_address_format_32bit_offset;
      spirv_options.ssbo_addr_format = nir_address_format_62bit_generic;
      spirv_options.phys_ssbo_addr_format = nir_address_format_62bit_generic;
      spirv_options.push_const_addr_format =
         nir_address_format_32bit_offset;
      spirv_options.shared_addr_format = nir_address_format_32bit_offset;
      spirv_options.global_addr_format = nir_address_format_32bit_offset;
      spirv_options.temp_addr_format = nir_address_format_32bit_offset;
   } else {
      spirv_options.shared_addr_format = nir_address_format_62bit_generic;
      spirv_options.global_addr_format = nir_address_format_62bit_generic;
      spirv_options.temp_addr_format = nir_address_format_62bit_generic;
      spirv_options.constant_addr_format = nir_address_format_64bit_global;
   }

   nir_shader *nir = spirv_to_nir(words, (size_t)sz / 4, NULL, stage, entry,
                                  &spirv_options, &agx_nir_options);
   if (!nir) {
      fprintf(stderr, "agx3c: spirv_to_nir failed\n");
      return 1;
   }
   nir_validate_shader(nir, "after spirv_to_nir");

   if (getenv("AGX3C_DUMP_INTRINSICS")) {
      nir_print_shader(nir, stderr);
   }

   /* Lowering sequence mirrors the fork's asahi_clc compile path. */
   NIR_PASS(_, nir, nir_lower_system_values);
   NIR_PASS(_, nir, nir_lower_vars_to_explicit_types,
            nir_var_shader_temp | nir_var_function_temp,
            glsl_get_cl_type_size_align);
   NIR_PASS(_, nir, nir_lower_vars_to_explicit_types, nir_var_mem_shared,
            glsl_get_cl_type_size_align);
   NIR_PASS(_, nir, nir_lower_explicit_io, nir_var_mem_shared,
            nir_address_format_62bit_generic);

   agx_preprocess_nir(nir);

   NIR_PASS(_, nir, nir_opt_deref);
   NIR_PASS(_, nir, nir_lower_vars_to_ssa);
   NIR_PASS(_, nir, nir_remove_dead_derefs);
   NIR_PASS(_, nir, nir_remove_dead_variables,
            nir_var_function_temp | nir_var_shader_temp, NULL);
   NIR_PASS(_, nir, nir_lower_explicit_io,
            nir_var_shader_temp | nir_var_function_temp | nir_var_mem_shared |
               nir_var_mem_global,
            nir_address_format_62bit_generic);
   optimize(nir);

   if (getenv("AGX3C_DUMP_INTRINSICS")) {
      static const char *types[] = {"var", "load_const", "undef", "param",
                                    "intrinsic", "alu", "tex", "jump", "phi",
                                    "call", "interface", "imm"};
      int counts[12] = {0};
      nir_foreach_function_impl(impl, nir) {
         nir_foreach_block(block, impl) {
            nir_foreach_instr(instr, block) {
               if (instr->type < 12)
                  counts[instr->type]++;
               else
                  counts[11]++;
            }
         }
      }
      for (int t = 0; t < 12; t++)
         if (counts[t])
            fprintf(stderr, "instr type %d (%s): %d\n", t, types[t],
                    counts[t]);
   }

   struct agx_shader_key key = {
      .promote_constants = true,
      .promote_textures = true,
      .no_preamble = target_is_agx3(target),
      .has_scratch = target_is_agx3(target),
   };
   agx_device_key_set_target(&key.dev, target_chip(target));

   struct agx_shader_part part;
   memset(&part, 0, sizeof(part));
   agx_compile_shader_nir(nir, &key, &part);

   if (!part.info.binary_size) {
      fprintf(stderr, "agx3c: compile produced no code\n");
      return 1;
   }

   if (outfile) {
      FILE *of = fopen(outfile, "wb");
      if (!of) {
         fprintf(stderr, "agx3c: cannot write %s: %s\n", outfile,
                 strerror(errno));
         return 1;
      }
      fwrite(part.binary, 1, part.info.binary_size, of);
      fclose(of);
      fprintf(stderr, "agx3c: %s -> %s (%u bytes, target %s)\n", infile,
              outfile, part.info.binary_size, target);
   }

   if (metafile) {
      FILE *mf = fopen(metafile, "wb");
      if (mf) {
         fprintf(mf,
                 "{\n"
                 "  \"source\": \"%s\",\n"
                 "  \"target\": \"%s\",\n"
                 "  \"stage\": \"%s\",\n"
                 "  \"env\": \"%s\",\n"
                 "  \"binary_size\": %u,\n"
                 "  \"push_count\": %u,\n"
                 "  \"local_size\": %u,\n"
                 "  \"imageblock_stride\": %u,\n"
                 "  \"scratch_size\": %u,\n"
                 "  \"preamble_scratch_size\": %u,\n"
                 "  \"main_size\": %u,\n"
                 "  \"has_preamble\": %s,\n"
                 "  \"preamble_offset\": %u,\n"
                 "  \"main_offset\": %u,\n"
                 "  \"reads_tib\": %s\n"
                 "}\n",
                 infile, target, stage_s, env_s, part.info.binary_size,
                 part.info.push_count, part.info.local_size,
                 part.info.imageblock_stride, part.info.scratch_size,
                 part.info.preamble_scratch_size, part.info.main_size,
                 part.info.has_preamble ? "true" : "false",
                 part.info.preamble_offset, part.info.main_offset,
                 part.info.reads_tib ? "true" : "false");
         fclose(mf);
         fprintf(stderr, "agx3c: metadata -> %s\n", metafile);
      }
   }

   free(part.binary);
   return 0;
}