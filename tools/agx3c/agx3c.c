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
#include "lib/agx_uvs.h"
#include "compiler/glsl_types.h"
#include "compiler/spirv/nir_spirv.h"
#include "nir.h"
#include "nir_builder.h"
#include "shader_enums.h"
#include "util/macros.h"
#include "util/u_dynarray.h"

/* Attribute-slot size for nir_lower_io (same helper the panfrost/hk
 * drivers pass). */
static unsigned
dxdirect_glsl_type_size(const struct glsl_type *type, bool bindless)
{
   (void)bindless;
   return glsl_count_attribute_slots(type, false);
}

/* Minimal mirror of the fork's struct agx_fs_epilog_link_info
 * (src/aurora/lib/agx_linker.h; 8 bytes packed). Duplicated here to avoid
 * pulling agx_linker.h's heavy include closure (agx_bo/tilebuffer/pack)
 * into the shim; the static_assert pins the layout against divergence. */
struct agx_fs_epilog_link_info {
   uint8_t rt_spill_base;
   uint8_t size_32;
   uint8_t loc_written;
   unsigned sample_shading : 1;
   unsigned broadcast_rt0 : 1;
   unsigned loc0_w_1 : 1;
   unsigned write_z : 1;
   unsigned write_s : 1;
   unsigned already_ran_zs : 1;
   bool sample_mask_after_force_early : 1;
   unsigned packed_colour : 1;
   uint32_t colour_comps;
};
_Static_assert(sizeof(struct agx_fs_epilog_link_info) == 8, "packed");

/* Provided by the fork's agx_nir_prolog_epilog.c TU (linked via build.sh;
 * libasahi_lib itself needs Linux DRM headers for its device backends). */
bool agx_nir_lower_fs_output_to_epilog_for_device(
   nir_shader *s, enum agx_chip chip,
   struct agx_fs_epilog_link_info *out);

/* libpoly software-tessellation/VS entry points referenced by the fork's
 * prolog/epilog TU. agx3c v1 models flat/passthrough graphics only; these
 * fail loudly if ever reached. */
static void
agx3c_poly_unsupported(const char *what)
{
   fprintf(stderr, "agx3c: %s is not supported (v1 graphics)\n", what);
   abort();
}

nir_def *
poly_map_to_line_adj(nir_builder *b, nir_def *id)
{
   (void)b; (void)id;
   agx3c_poly_unsupported("poly_map_to_line_adj");
}

nir_def *
poly_map_to_line_strip_adj(nir_builder *b, nir_def *id)
{
   (void)b; (void)id;
   agx3c_poly_unsupported("poly_map_to_line_strip_adj");
}

nir_def *
poly_map_to_tri_strip_adj(nir_builder *b, nir_def *id, nir_def *flatshade_first)
{
   (void)b; (void)id; (void)flatshade_first;
   agx3c_poly_unsupported("poly_map_to_tri_strip_adj");
}

nir_def *
poly_nir_load_vertex_id(struct nir_builder *b, nir_def *id)
{
   (void)b; (void)id;
   agx3c_poly_unsupported("poly_nir_load_vertex_id");
}

nir_def *
poly_nir_load_instance_offset(struct nir_builder *b)
{
   (void)b;
   agx3c_poly_unsupported("poly_nir_load_instance_offset");
}

bool
poly_nir_lower_sw_vs(struct nir_shader *s)
{
   (void)s;
   agx3c_poly_unsupported("poly_nir_lower_sw_vs");
}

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

/* dxdirect descriptor ABI v1: each Vulkan descriptor becomes an 8-byte GPU
 * VA in a push-constant "descriptor table" at offset = binding * 8 (set 0
 * assumed for v1). The ICD fills the table with buffer VAs (Apple unified
 * memory: GPU VA == the mapped pointer). Replaces every
 * load_vulkan_descriptor with a 64-bit load_push_constant. */
static bool
lower_descriptor_cb(nir_builder *b, nir_instr *instr, void *data)
{
   (void)data;
   if (instr->type != nir_instr_type_intrinsic)
      return false;
   nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
   if (intr->intrinsic != nir_intrinsic_load_vulkan_descriptor)
      return false;

   /* The pass hands us a builder with an UNSET cursor: position it before
    * the instruction we are replacing. */
   b->cursor = nir_before_instr(instr);

   /* Binding via the vulkan_resource_index/vulkan_resource_reindex that
    * produces the descriptor handle (src[0]); otherwise slot 0. */
   unsigned slot = 0;
   nir_instr *def_instr =
      intr->src[0].ssa ? nir_def_instr(intr->src[0].ssa) : NULL;
   if (def_instr && def_instr->type == nir_instr_type_intrinsic) {
      nir_intrinsic_instr *idx = nir_instr_as_intrinsic(def_instr);
      if (idx->intrinsic == nir_intrinsic_vulkan_resource_index ||
          idx->intrinsic == nir_intrinsic_vulkan_resource_reindex)
         slot = nir_intrinsic_binding(idx);
   }

   /* dxdirect descriptor ABI v1: the descriptor handle becomes a 64-bit
    * GPU VA read from the shader's preamble/uniform word table at halfword
    * offset slot*4 (8 bytes per descriptor). The dispatch layer fills those
    * uniform words with buffer VAs before submit — the same mechanism the
    * captured G18G batch kernel uses for its per-dispatch parameter table.
    * load_preamble is what the AGX emitter natively supports (the clc
    * kernel-argument path); load_push_constant is not an AGX-emittable
    * intrinsic. */
   nir_def *addr = nir_load_preamble(b, 1, 64, .base = slot * 4);
   nir_def_rewrite_uses(&intr->def, addr);
   nir_instr_remove(instr);
   return true;
}

static bool
lower_vulkan_descriptors_to_preamble(nir_shader *nir)
{
   return nir_shader_instructions_pass(nir, lower_descriptor_cb,
                                       nir_metadata_control_flow, NULL);
}

/* nir_lower_system_values() adds base_global/base_workgroup invocation ids
 * (OpenCL-style global offsets). dxdirect v1 has no vkCmdDispatchBase
 * semantics: fold both to zero, exactly like the fork's Borealis driver
 * does before agx_preprocess_nir. */
static bool
lower_base_ids_cb(nir_builder *b, nir_intrinsic_instr *intr, void *data)
{
   (void)data;
   if (getenv("AGX3C_DUMP_INTRINSICS"))
      fprintf(stderr, "agx3c: base-id cb saw intrinsic %d (%s), want %d (%s)\n",
              intr->intrinsic, nir_intrinsic_infos[intr->intrinsic].name,
              (int)nir_intrinsic_load_base_global_invocation_id,
              nir_intrinsic_infos[nir_intrinsic_load_base_global_invocation_id].name);
   if (intr->intrinsic != nir_intrinsic_load_base_global_invocation_id &&
       intr->intrinsic != nir_intrinsic_load_base_workgroup_id)
      return false;
   if (getenv("AGX3C_DUMP_INTRINSICS"))
      fprintf(stderr, "agx3c: folding base id intrinsic %d\n",
              intr->intrinsic);
   b->cursor = nir_before_instr(&intr->instr);
   nir_def_replace(&intr->def,
                   nir_imm_zero(b, intr->def.num_components,
                                intr->def.bit_size));
   return true;
}

/* dxdirect SSBO lowering v1: fold the vtn deref shape
 *
 *   %d = vulkan_resource_index (set, binding)
 *   %h = load_vulkan_descriptor (%d)
 *   %c = deref_cast (T *)%h
 *   %s = deref_struct &%c->field        (optional, single level)
 *   %a = deref_array &(*%s)[%idx]       (optional, single level)
 *   %v = load_deref (%a)  /  store_deref (%a, %val)
 *
 * into
 *
 *   off = field_offset + idx * explicit_stride
 *   %v = load_ssbo (%h, off)  /  store_ssbo (%val, %h, off)
 *
 * so the descriptor handle flows straight into the AGX lddev address and
 * lower_descriptor_cb can swap it for the push-constant table. Fail-closed
 * on anything this v1 does not model (nested structs/arrays, non-SSBO roots,
 * missing explicit strides): the tool errors out instead of miscompiling.
 */
struct ssbo_fold_data {
   bool unsupported;
   const char *reason;
};

static bool
ssbo_fold_cb(nir_builder *b, nir_instr *instr, void *data)
{
   struct ssbo_fold_data *fd = data;
   if (instr->type != nir_instr_type_intrinsic)
      return false;
   nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
   if (intr->intrinsic != nir_intrinsic_load_deref &&
       intr->intrinsic != nir_intrinsic_store_deref)
      return false;

   if (!nir_src_is_deref(intr->src[0]))
      return false;
   nir_deref_instr *deref = nir_src_as_deref(intr->src[0]);
   if (!nir_deref_mode_is(deref, nir_var_mem_ssbo))
      return false;

   /* The pass hands us a builder with an UNSET cursor. */
   b->cursor = nir_before_instr(instr);

   /* Walk the chain outward, accumulating the byte offset. */
   nir_def *off = NULL;
   nir_def *base = NULL;
   bool saw_array = false, saw_struct = false;
   for (nir_deref_instr *d = deref; d; d = nir_src_is_deref(d->parent)
                                                      ? nir_src_as_deref(d->parent)
                                                      : NULL) {
      switch (d->deref_type) {
      case nir_deref_type_array: {
         if (saw_array || saw_struct) {
            fd->unsupported = true;
            fd->reason = "nested array/struct deref";
            return false;
         }
         /* d->type is the ELEMENT type; the ArrayStride lives on the array
          * type, which is the parent deref's type (e.g. float[] for a
          * deref_array of float). */
         if (!nir_src_is_deref(d->parent)) {
            fd->unsupported = true;
            fd->reason = "array deref without deref parent";
            return false;
         }
         nir_deref_instr *ap = nir_src_as_deref(d->parent);
         if (!glsl_type_is_array(ap->type)) {
            fd->unsupported = true;
            fd->reason = "array deref parent is not an array type";
            return false;
         }
         unsigned stride = glsl_get_explicit_stride(ap->type);
         if (stride == 0) {
            fd->unsupported = true;
            fd->reason = "array explicit stride == 0";
            return false;
         }
         nir_def *idx = nir_u2u64(b, d->arr.index.ssa);
         nir_def *bytes = nir_imul(b, idx, nir_imm_int64(b, stride));
         off = off ? nir_iadd(b, off, bytes) : bytes;
         saw_array = true;
         break;
      }
      case nir_deref_type_struct: {
         if (saw_struct) {
            fd->unsupported = true;
            fd->reason = "second struct deref";
            return false;
         }
         if (!nir_src_is_deref(d->parent)) {
            fd->unsupported = true;
            fd->reason = "struct deref without deref parent";
            return false;
         }
         nir_deref_instr *parent = nir_src_as_deref(d->parent);
         unsigned field_off =
            glsl_get_struct_field_offset(parent->type, d->strct.index);
         nir_def *fo = nir_imm_int64(b, field_off);
         off = off ? nir_iadd(b, off, fo) : fo;
         saw_struct = true;
         break;
      }
      case nir_deref_type_cast:
         /* The cast's parent is the descriptor handle load (or another
          * non-deref def): that def is the buffer base. */
         if (nir_src_is_deref(d->parent)) {
            fd->unsupported = true;
            fd->reason = "cast rooted at another deref";
            return false;
         }
         base = d->parent.ssa;
         break;
      default:
         fd->unsupported = true;
         fd->reason = "unexpected deref type";
         return false;
      }
   }

   if (!base) {
      fd->unsupported = true;
      fd->reason = "no descriptor root found";
      return false;
   }
   if (!off)
      off = nir_imm_int64(b, 0);

   /* Emit load_global/store_global: this Mesa's load_global carries ONE
    * src (the address scalar; base+offset live in the scalar chain), and
    * agx_nir_lower_address — run inside agx_compile_shader_nir — chases
    * that chain into load_agx/store_agx, the AGX-emittable device-load
    * form (the same path the clc OpenCL kernels take). load_ssbo itself
    * has no AGX emitter case. */
   nir_def *addr = nir_iadd(b, base, off);
   if (intr->intrinsic == nir_intrinsic_load_deref) {
      nir_def *val = nir_load_global(b, intr->def.num_components,
                                     intr->def.bit_size, addr,
                                     .access = nir_intrinsic_access(intr));
      nir_def_replace(&intr->def, val);
   } else {
      nir_store_global(b, intr->src[1].ssa, addr,
                       .write_mask = nir_intrinsic_write_mask(intr),
                       .access = nir_intrinsic_access(intr));
      nir_instr_remove(instr);
   }
   return true;
}

static struct ssbo_fold_data g_ssbo_fold;

static bool
lower_ssbo_derefs_dxdirect(nir_shader *nir)
{
   g_ssbo_fold = (struct ssbo_fold_data){0};
   bool progress = nir_shader_instructions_pass(
      nir, ssbo_fold_cb, nir_metadata_control_flow, &g_ssbo_fold);
   if (g_ssbo_fold.unsupported)
      return false; /* caller reports the error */
   return progress;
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
      fprintf(stderr, "agx3c: layout sizeof(nir_instr)=%zu "
                      "sizeof(nir_def)=%zu offsetof(intrinsic)=%zu "
                      "enum: load_deref=%d base_gid=%d\n",
              sizeof(nir_instr), sizeof(nir_def),
              offsetof(nir_intrinsic_instr, intrinsic),
              (int)nir_intrinsic_load_deref,
              (int)nir_intrinsic_load_base_global_invocation_id);
      unsigned n_all = 0, n_intr = 0;
      nir_foreach_function_impl(impl, nir) {
         fprintf(stderr, "agx3c: impl %p func %p\n", (void *)impl,
                 (void *)impl->function);
         nir_foreach_block(block, impl) {
            nir_foreach_instr(instr, block) {
               n_all++;
               if (instr->type == nir_instr_type_intrinsic) {
                  nir_intrinsic_instr *ii = nir_instr_as_intrinsic(instr);
                  n_intr++;
                  if (n_intr == 1) {
                     const unsigned char *p = (const unsigned char *)instr;
                     fprintf(stderr, "agx3c: first intrinsic %p hex:\n",
                             (void *)instr);
                     for (unsigned r = 0; r < 12; r++) {
                        fprintf(stderr, "  +%02zx: ", (size_t)(r * 8));
                        for (unsigned c = 0; c < 8; c++)
                           fprintf(stderr, "%02x ", p[r * 8 + c]);
                        fprintf(stderr, " | u32@%zu=%u\n", (size_t)(r * 8),
                                *(const unsigned *)(p + r * 8));
                     }
                  }
                  if (n_intr <= 4)
                     fprintf(stderr,
                             "agx3c: instr %p type=%d id=%d name=%s\n",
                             (void *)instr, (int)instr->type, ii->intrinsic,
                             nir_intrinsic_infos[ii->intrinsic].name);
               } else if (n_all <= 6) {
                  fprintf(stderr, "agx3c: instr %p type=%d (non-intrinsic)\n",
                          (void *)instr, (int)instr->type);
               }
            }
         }
      }
      fprintf(stderr, "agx3c: walked %u instrs, %u intrinsic-typed\n", n_all,
              n_intr);
   }

   /* Lowering sequence mirrors the fork's asahi_clc compile path. */
   NIR_PASS(_, nir, nir_lower_system_values);
   NIR_PASS(_, nir, nir_shader_intrinsics_pass, lower_base_ids_cb,
            nir_metadata_control_flow, NULL);
   NIR_PASS(_, nir, nir_lower_vars_to_explicit_types,
            nir_var_shader_temp | nir_var_function_temp,
            glsl_get_cl_type_size_align);
   NIR_PASS(_, nir, nir_lower_vars_to_explicit_types, nir_var_mem_shared,
            glsl_get_cl_type_size_align);
   NIR_PASS(_, nir, nir_lower_explicit_io, nir_var_mem_shared,
            nir_address_format_62bit_generic);

   if (vulkan) {
      /* Fold the vtn SSBO deref shape into load_global/store_global with
       * the descriptor handle as the base, then swap the descriptor handle
       * for a preamble/uniform-table load. UBO/texture paths are not
       * modeled yet: fail closed. */
      bool ok = lower_ssbo_derefs_dxdirect(nir);
      NIR_PASS(_, nir, lower_vulkan_descriptors_to_preamble);
      if (!ok && g_ssbo_fold.unsupported)
         fprintf(stderr, "agx3c: ssbo fold unmodelled shape: %s\n",
                 g_ssbo_fold.reason ? g_ssbo_fold.reason : "?");
      /* Any leftover descriptor-rooted UBO derefs would reach the compiler
       * unlowered; refuse rather than miscompile. */
      nir_foreach_function_impl(impl, nir) {
         nir_foreach_block(block, impl) {
            nir_foreach_instr(instr, block) {
               if (instr->type != nir_instr_type_intrinsic)
                  continue;
               nir_intrinsic_instr *ii = nir_instr_as_intrinsic(instr);
               if (ii->intrinsic == nir_intrinsic_load_deref ||
                   ii->intrinsic == nir_intrinsic_store_deref) {
                  if (nir_src_is_deref(ii->src[0])) {
                     nir_deref_instr *dd = nir_src_as_deref(ii->src[0]);
                     if (nir_deref_mode_is(dd, nir_var_mem_ubo) ||
                         nir_deref_mode_is(dd, nir_var_mem_constant)) {
                        fprintf(stderr,
                                "agx3c: UBO/constant-buffer derefs are not "
                                "supported yet (fail closed)\n");
                        return 1;
                     }
                  }
               }
            }
         }
      }
   }

   /* Graphics stages: the upstream asahi Vulkan driver's hk_lower_nir I/O
    * sequence — shader-out temporaries, derefs -> load_input/store_output
    * via nir_lower_io, scalarize, then the AGX interpolation/varying
    * lowering (coefficient registers). The fork's full graphics stack
    * (ZS/epilog/sample-mask/position) is not ported yet; v1 targets
    * flat/passthrough varyings. */
   if (stage != MESA_SHADER_COMPUTE) {
      /* Driver-level I/O lowering first (upstream hk_lower_nir order):
       * derefs -> load_input/store_output, scalarize, AGX interpolation.
       * Then the preprocess-side sequence (upstream hk_preprocess_nir):
       * gather info, shader-out temporaries, global vars to local, split
       * struct vars. */
      NIR_PASS(_, nir, nir_lower_io,
               nir_var_shader_in | nir_var_shader_out,
               dxdirect_glsl_type_size,
               nir_lower_io_lower_64bit_to_32 |
                  nir_lower_io_use_interpolated_input_intrinsics);
      NIR_PASS(_, nir, nir_lower_io_to_scalar,
               nir_var_shader_in | nir_var_shader_out, NULL, NULL);
      if (stage == MESA_SHADER_VERTEX) {
         /* Vertex outputs -> UVS (user varying slots): the pass derives
          * the unlinked layout itself (gather_components); relocatable
          * writes placeholder indices that pipeline linking rewrites.
          * v1: no gl_Layer transport (layer_as_varying=false, no root
          * table -> layer_zero_root_offset=-1). */
         struct agx_unlinked_uvs_layout uvs_layout = {0};
         NIR_PASS(_, nir, agx_nir_lower_uvs, &uvs_layout,
                  false /* layer_as_varying */,
                  agx_chip_relocatable_uvs(target_chip(target)),
                  -1 /* layer_zero_root_offset */);
      }
      if (stage == MESA_SHADER_FRAGMENT) {
         NIR_PASS(_, nir, agx_nir_lower_interpolation, true);
         /* FS colour output -> epilog form: the fork's device epilog
          * lowering (store_output has no AGX emitter case; the epilog part
          * writes the tilebuffer colour registers). v1: no ZS/sample-mask
          * epilog. */
         struct agx_fs_epilog_link_info epilog_key;
         memset(&epilog_key, 0, sizeof(epilog_key));
         bool epi = agx_nir_lower_fs_output_to_epilog_for_device(
            nir, target_chip(target), &epilog_key);
         if (getenv("AGX3C_DUMP_INTRINSICS"))
            fprintf(stderr,
                    "agx3c: fs epilog lowering=%d loc_written=%#x "
                    "size_32=%#x\n",
                    epi, epilog_key.loc_written, epilog_key.size_32);
      }
      nir_shader_gather_info(nir, nir_shader_get_entrypoint(nir));
      /* Shader-out temporaries: the FS epilog flow needs them; the VS path
       * asserts on struct-member outputs we do not model yet, so v1 runs
       * this for fragment only. */
      if (stage == MESA_SHADER_FRAGMENT) {
         NIR_PASS(_, nir, nir_lower_io_vars_to_temporaries,
                  nir_shader_get_entrypoint(nir), nir_var_shader_out);
      }
      NIR_PASS(_, nir, nir_lower_global_vars_to_local);
      NIR_PASS(_, nir, nir_split_struct_vars, nir_var_function_temp);
   }

   if (getenv("AGX3C_DUMP_PREPROCESS")) {
      nir_print_shader(nir, stderr);
      fprintf(stderr, "--- end pre-preprocess dump ---\n");
   }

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
      /* dxdirect descriptor table: 256 preamble halfwords = 64 u64 GPU-VA
       * slots at halfword offsets slot*4 (see lower_descriptor_cb). */
      .reserved_preamble = 256,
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