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
 *   --fs-epilog          fragment: link the colour epilog part into the
 *                        output (monolithic program, G18G v1)
 *   -o       <out.bin>         raw machine code (default stdout is skipped)
 *   --meta   <out.json>        metadata sidecar
 *
 * SPDX-License-Identifier: MIT (dxdirect); links MIT-licensed Mesa code.
 * Copyright (c) 2026 Yukari Kaname
 */

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <execinfo.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>

#include "aurora/compiler/agx3_pixel_core.h"
#include "aurora/compiler/agx_compile.h"
#include "aurora/compiler/agx_nir.h"
#include "aurora/lib/agx_chip.h"
#include "aurora/lib/agx_linker.h"
#include "aurora/lib/agx_nir_lower_vbo.h"

/* Pipeline checkpoints for bisecting compiler walls; silent unless
 * AGX3C_CKPT=1 (the ICD captures agx3c stderr, so keep normal runs
 * quiet). */
#define AGX3C_CKPT(...) \
   do { \
      if (getenv("AGX3C_CKPT")) \
         fprintf(stderr, __VA_ARGS__); \
   } while (0)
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

/* The fork's real fragment-epilog structs and declarations
 * (src/aurora/lib/agx_linker.h). agx3c links the fork's
 * agx_nir_prolog_epilog.c TU, which defines agx_nir_fs_epilog() and
 * agx_nir_lower_fs_output_to_epilog_for_device(); the header's include
 * closure (agx_bo/tilebuffer/pack, genxml agx_pack.h, util/blend.h)
 * resolves through build.sh's -I set. libasahi_lib's device backends
 * still need Linux DRM headers, so agx3c takes declarations from here
 * but never links agx_linker.c itself. */
#include "aurora/lib/agx_linker.h"

/* Provided by the fork's agx_nir_prolog_epilog.c TU (linked via build.sh;
 * not declared by agx_linker.h). */
bool agx_nir_lower_fs_output_to_epilog_for_device(
   nir_shader *s, enum agx_chip chip,
   struct agx_fs_epilog_link_info *out);

/* Verbatim copy of the fork's agx_fs_epilog_apply_device_policy
 * (src/aurora/lib/agx_linker.c:45, aurora-wip MIT, 2026). agx3c cannot
 * link agx_linker.c (its agx_fast_link drags in the whole Gallium
 * device/BO backend), but the epilog must compile under the exact device
 * policy or its wait/format fields diverge from the driver's. Pure key
 * manipulation; every helper is a static inline in agx_chip.h. */
static void
agx3c_fs_epilog_apply_device_policy(enum agx_chip chip,
                                    struct agx_fs_epilog_key *key)
{
   if (!key)
      return;

   const bool g17p = agx_chip_native_agx3(chip);
   /* G18 coverage also dirties color during depth-only or fully masked draws.
    * Preserve the previous tile value while executing the other side effects.
    */
   key->preserve_zero_mask = g17p || agx_chip_hal300_path(chip);
   /* A tile load returns one value however many samples its mask names, so a
    * preserving load/store pair for the whole pixel gives every covered sample
    * the colour of one. Go sample by sample wherever a colour is preserved,
    * unless one covered sample of one target is enough
    * (agx_nir_lower_tilebuffer.c). */
   key->sample_loop_mrt = key->preserve_zero_mask && key->nr_samples > 1;
   /* G18G: both AGX3 tile interfaces move packed bytes. The RGB transfer
    * function belongs around blending; alpha remains linear. R11G11B10 is
    * explicitly packed into one raw tile word, and the end-of-tile PBE stores
    * that word in the format's own class (agx_rt0_pbe_format()). */
   key->lower_srgb = agx_chip_is_agx3d(chip);
   key->lower_r11g11b10 = agx_chip_is_agx3d(chip);
   key->ms_whole_sample = agx_chip_is_agx3d(chip);
   key->native_epilog = agx_chip_is_agx3d(chip);
   if (agx_chip_is_agx3d(chip) &&
       (key->nr_samples == 1 || key->nr_samples == 2 || key->nr_samples == 4)) {
      /* Match the render-pass layout when the caller leaves tile budgets unset.
       * Native G18's 48-byte MS samples retain 32x32 at 2x and 32x16 at 4x:
       * 96 KiB and 2048 raster samples. Single-sample MRT defaults to 32 KiB
       * and 1024 samples, while Gallium's 2-8 RGBA32 MRT layout supplies
       * 128 KiB and must not be overwritten. */
      if (!key->max_bytes_per_tile)
         key->max_bytes_per_tile = key->nr_samples == 1 ? 32768 : 98304;
      if (!key->max_samples_per_tile)
         key->max_samples_per_tile = key->nr_samples == 1 ? 1024 : 2048;
   }
   key->m5_coverage = agx_chip_g17_m5(chip);
   key->g17p_tile_formats = g17p || agx_chip_g17_m5(chip);
   /* Without a constant program the source products are computed per pixel;
    * writing the destination term first keeps them off the dependency chain
    * of the tile load (agx3_hoist_pixel_independent()). */
   key->blend_dst_first =
      agx_chip_native_agx3(chip) && !agx_chip_native_preamble(chip);
}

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

static void
dump_deref_chain(nir_deref_instr *deref)
{
   if (!getenv("AGX3C_DUMP_DEREF"))
      return;
   fprintf(stderr, "agx3c: deref chain:");
   for (nir_deref_instr *d = deref; d;
        d = nir_src_is_deref(d->parent) ? nir_src_as_deref(d->parent)
                                        : NULL) {
      fprintf(stderr,
              " [dt=%d base=%d arr=%d mat=%d vec=%d str=%d]",
              (int)d->deref_type,
              d->type ? (int)glsl_get_base_type(d->type) : -1,
              d->type ? glsl_type_is_array(d->type) : -1,
              d->type ? glsl_type_is_matrix(d->type) : -1,
              d->type ? glsl_type_is_vector(d->type) : -1,
              d->type ? glsl_type_is_struct(d->type) : -1);
   }
   fprintf(stderr, "\n");
}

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
   /* v2: UBO (constant buffer) derefs fold exactly like SSBOs - vtn
    * produces the same descriptor-rooted deref chain for Uniform-storage
    * variables (MC's Projection/DynamicTransforms matrix blocks). The
    * descriptor handle flows through load_vulkan_descriptor -> preamble
    * VA either way; the folded load_global(address) form is storage
    * agnostic. */
   if (!nir_deref_mode_is(deref, nir_var_mem_ssbo) &&
       !nir_deref_mode_is(deref, nir_var_mem_ubo))
      return false;

   dump_deref_chain(deref);
   /* The pass hands us a builder with an UNSET cursor. */
   b->cursor = nir_before_instr(instr);

   /* Walk the chain outward, accumulating the byte offset. */
   nir_def *off = NULL;
   nir_def *base = NULL;
   bool saw_array = false, saw_struct = false;
   (void)saw_array; (void)saw_struct;
   for (nir_deref_instr *d = deref; d; d = nir_src_is_deref(d->parent)
                                                      ? nir_src_as_deref(d->parent)
                                                      : NULL) {
      switch (d->deref_type) {
      case nir_deref_type_array: {
         /* v3: nesting allowed — each level's math is type-driven and
         * generic (array deref type = element type, so struct-field
         * offsets work over array-of-struct parents too). MC's shaders
         * use arrays of matrices/structs (palettes, bone arrays). */
         /* d->type is the ELEMENT type; the ArrayStride lives on the array
          * type, which is the parent deref's type (e.g. float[] for a
          * deref_array of float). */
         if (!nir_src_is_deref(d->parent)) {
            fd->unsupported = true;
            fd->reason = "array deref without deref parent";
            return false;
         }
         nir_deref_instr *ap = nir_src_as_deref(d->parent);
         unsigned stride = 0;
         if (glsl_type_is_array(ap->type)) {
            stride = glsl_get_explicit_stride(ap->type);
            if (stride == 0) {
               fd->unsupported = true;
               fd->reason = "array explicit stride == 0";
               return false;
            }
         } else if (glsl_type_is_matrix(ap->type)) {
            /* Matrix column indexing (MC's shaders index mat4 columns
             * for matrix multiplies): one column = vector_components *
             * component bytes (std140/packed mat4 columns are
             * contiguous vec4s). */
            const struct glsl_type *col = glsl_get_column_type(ap->type);
            stride = glsl_get_components(col) *
                     (glsl_get_bit_size(col) / 8);
         } else if (glsl_type_is_vector(ap->type)) {
            /* Vector component access: stride = one component. */
            stride = glsl_get_bit_size(ap->type) / 8;
         } else {
            fd->unsupported = true;
            fd->reason = "array deref parent is not array/matrix/vector";
            return false;
         }
         nir_def *idx = nir_u2u64(b, d->arr.index.ssa);
         nir_def *bytes = nir_imul(b, idx, nir_imm_int64(b, stride));
         off = off ? nir_iadd(b, off, bytes) : bytes;
         saw_array = true;
         break;
      }
      case nir_deref_type_struct: {
         /* v3: struct-over-struct and struct-over-array nesting allowed
         * (field offsets resolve against the parent deref's type, which
         * for an array parent is the element struct). */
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
   if (getenv("AGX3C_DUMP_DEREF"))
      fprintf(stderr,
              "agx3c: fold emit base=%p base_bits=%d off=%p off_bits=%d "
              "intrinsic=%s comps=%d bits=%d\n",
              (void *)base, base ? base->bit_size : -1, (void *)off,
              off ? off->bit_size : -1,
              intr->intrinsic == nir_intrinsic_load_deref ? "load"
                                                          : "store",
              intr->def.num_components, intr->def.bit_size);
   if (base) {
      nir_instr *bi = nir_def_instr(base);
      const char *bn = "?";
      if (bi && bi->type == nir_instr_type_intrinsic)
         bn = nir_intrinsic_infos[nir_instr_as_intrinsic(bi)->intrinsic].name;
      fprintf(stderr, "agx3c: fold base instr=%s type=%d\n", bn,
              bi ? (int)bi->type : -1);
   }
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

/* vtn in this fork does not set fs.uses_discard for MC's shaders, so
 * the fork's gated discard pass skips them and the bare demote reaches
 * the emitter ("Unhandled intrinsic demote"). Lower demote directly,
 * mirroring the fork's own shape: demote -> demote_samples(0xFF),
 * demote_if -> bcsel(cond, 0xFF, 0). Downstream (agx preprocess /
 * sample-mask lowering) handles demote_samples as designed. */
static bool
agx3c_lower_demote_cb(nir_builder *b, nir_intrinsic_instr *intr, void *data)
{
   (void)data;
   if (intr->intrinsic != nir_intrinsic_demote &&
       intr->intrinsic != nir_intrinsic_demote_if)
      return false;
   b->cursor = nir_before_instr(&intr->instr);
   nir_def *all = nir_imm_intN_t(b, 0xFF, 16);
   nir_def *none = nir_imm_intN_t(b, 0, 16);
   nir_def *killed = all;
   if (intr->intrinsic == nir_intrinsic_demote_if)
      killed = nir_bcsel(b, intr->src[0].ssa, all, none);
   nir_demote_samples(b, killed);
   nir_instr_remove(&intr->instr);
   return true;
}

/* v0: no depth/stencil pipeline state — fold the shader-part ZS tests
 * intrinsic to "all tests pass", exactly like the fork driver's
 * hk_fold_tests_zs does for discarding shaders (the emitter has no
 * case for the intrinsic; the driver folds it pre-compile). */
static bool
agx3c_fold_tests_zs_cb(nir_builder *b, nir_intrinsic_instr *intr, void *data)
{
   (void)data;
   if (intr->intrinsic != nir_intrinsic_load_shader_part_tests_zs_agx)
      return false;
   b->cursor = nir_before_instr(&intr->instr);
   nir_def_replace(&intr->def,
                   nir_imm_intN_t(b, UINT16_MAX, intr->def.bit_size));
   return true;
}

/* ------------------------------------------------------------------ */
/* v0 texture descriptor conversion                                    */
/*                                                                     */
/* The fork's vtn emits GL-style uniform-variable derefs for           */
/* descriptor-decorated samplers/images (e.g. Sampler0: nir_var_       */
/* uniform|image with var->data.descriptor_set/binding filled; users   */
/* are tex instrs / image intrinsics). The driver converts those via   */
/* hk_nir_lower_descriptors into nir_bindless_image_agx(heap_offs_B,   */
/* .desc_set) — and the emitter resolves the per-set heap base from    */
/* the preamble (agx_compile.c: "nir_load_preamble(desc_set(handle))").*/
/*                                                                     */
/* agx3c v0 uses the dxdirect descriptor ABI convention: 64 bytes per  */
/* binding, descriptor at +0, set base = preamble slot desc_set. The   */
/* ICD builds matching descriptor heaps at submit time (engine work,   */
/* NOTES). Compile-side success is the goal; descriptor arrays and     */
/* anything richer fail closed (left unconverted -> compile fails).    */
/* ------------------------------------------------------------------ */
#define DX_DESC_BINDING_STRIDE_B 64

/* Walk to the variable root through cast/struct derefs: vtn's raw
 * shape is tex_src -> deref_cast -> ... -> var (the conv pass runs
 * right after spirv_to_nir and sees the cast; later passes may
 * collapse the chain). Descriptor arrays fail closed. */
static const nir_variable *
agx3c_tex_deref_var(nir_deref_instr *d)
{
   bool dbg = getenv("AGX3C_DUMP_DEREF") != NULL;
   nir_deref_instr *root = d;
   for (;;) {
      if (root->deref_type == nir_deref_type_var)
         break;
      if (root->deref_type == nir_deref_type_array ||
          root->deref_type == nir_deref_type_array_wildcard ||
          root->deref_type == nir_deref_type_ptr_as_array) {
         if (dbg) fprintf(stderr, "agx3c: tex-conv skip: array deref\n");
         return NULL;
      }
      if (!nir_src_is_deref(root->parent)) {
         if (dbg) fprintf(stderr, "agx3c: tex-conv skip: no var root\n");
         return NULL;
      }
      root = nir_src_as_deref(root->parent);
   }
   const nir_variable *v = root->var;
   if (!(v->data.mode & (nir_var_uniform | nir_var_image))) {
      if (dbg) fprintf(stderr, "agx3c: tex-conv skip: mode=0x%x\n",
                       (unsigned)v->data.mode);
      return NULL;
   }
   const struct glsl_type *t = v->type;
   if (glsl_without_array(t) != t) {
      if (dbg) fprintf(stderr, "agx3c: tex-conv skip: arrayed\n");
      return NULL; /* descriptor array: v0 fails closed */
   }
   if (!glsl_type_is_sampler(t) && !glsl_type_is_image(t) &&
       !glsl_type_is_texture(t)) {
      if (dbg)
         fprintf(stderr, "agx3c: tex-conv skip: type not sampler/image/texture"
                          " (base=%d)\n",
                 (int)glsl_get_base_type(t));
      return NULL;
   }
   return v;
}

static nir_def *
agx3c_texture_deref_to_handle(nir_builder *b, nir_deref_instr *d)
{
   const nir_variable *v = agx3c_tex_deref_var(d);
   if (!v)
      return NULL;
   if (getenv("AGX3C_DUMP_DEREF"))
      fprintf(stderr, "agx3c: tex-conv CONVERT set=%u binding=%u\n",
              v->data.descriptor_set, v->data.binding);
   return nir_bindless_image_agx(
      b,
      nir_imm_int(b, (int)v->data.binding * DX_DESC_BINDING_STRIDE_B),
      .desc_set = v->data.descriptor_set);
}

/* The g17p combined-sampler candidate wants the sampler handle as a
 * bindless_sampler_agx whose byte offset sits 32 past the texture
 * descriptor word (the Gen9 sampled-descriptor layout: 32B texture,
 * sampler state at +32; agx_nir_lower_agx3b_combined_sampler.c
 * g17p_combined_sampler_candidate) and whose second source is the 16-bit
 * native sampler heap index. v0 pins the index to 0: the sampler table
 * is rebased per draw (HAL200 bounded fragment ABI) and the ICD publishes
 * sampler state with its descriptor heap (engine work, NOTES). */
static nir_def *
agx3c_sampler_deref_to_handle(nir_builder *b, nir_deref_instr *d)
{
   const nir_variable *v = agx3c_tex_deref_var(d);
   if (!v)
      return NULL;
   if (getenv("AGX3C_DUMP_DEREF"))
      fprintf(stderr, "agx3c: tex-conv SAMPLER set=%u binding=%u\n",
              v->data.descriptor_set, v->data.binding);
   return nir_bindless_sampler_agx(
      b,
      nir_imm_int(b,
                  (int)v->data.binding * DX_DESC_BINDING_STRIDE_B + 32),
      nir_imm_intN_t(b, 0, 16),
      .desc_set = v->data.descriptor_set);
}

static bool
agx3c_convert_texture_derefs_cb(nir_builder *b, nir_instr *instr, void *data)
{
   (void)data;
   if (instr->type == nir_instr_type_tex) {
      nir_tex_instr *tex = nir_instr_as_tex(instr);
      bool progress = false;
      /* Driver shape (hk_nir_lower_descriptors.c): steal the typed deref
       * srcs, add texture_handle + sampler_handle srcs. Raw src
       * assignment corrupts the use lists / leaves stale src-type tags
       * (nir_validate "error: deref" caught it). */
      int tid = nir_tex_instr_src_index(tex, nir_tex_src_texture_deref);
      if (tid >= 0) {
         nir_deref_instr *d = nir_src_as_deref(tex->src[tid].src);
         b->cursor = nir_before_instr(instr);
         nir_def *h = agx3c_texture_deref_to_handle(b, d);
         if (h) {
            nir_steal_tex_src(tex, nir_tex_src_texture_deref);
            nir_tex_instr_add_src(tex, nir_tex_src_texture_handle, h);
            progress = true;
         }
      }
      int sid = nir_tex_instr_src_index(tex, nir_tex_src_sampler_deref);
      if (sid >= 0) {
         nir_deref_instr *d = nir_src_as_deref(tex->src[sid].src);
         b->cursor = nir_before_instr(instr);
         nir_def *sh = agx3c_sampler_deref_to_handle(b, d);
         if (sh) {
            nir_steal_tex_src(tex, nir_tex_src_sampler_deref);
            nir_tex_instr_add_src(tex, nir_tex_src_sampler_handle, sh);
            progress = true;
         }
      }
      return progress;
   }
   if (instr->type == nir_instr_type_intrinsic) {
      nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
      switch (intr->intrinsic) {
      case nir_intrinsic_image_load:
      case nir_intrinsic_image_store:
      case nir_intrinsic_image_atomic:
      case nir_intrinsic_image_atomic_swap:
      case nir_intrinsic_image_size:
      case nir_intrinsic_image_samples:
         if (nir_src_is_deref(intr->src[0])) {
            b->cursor = nir_before_instr(instr);
            nir_deref_instr *d = nir_src_as_deref(intr->src[0]);
            nir_def *h = agx3c_texture_deref_to_handle(b, d);
            if (h) {
               nir_def_rewrite_uses(&d->def, h);
               return true;
            }
         }
         break;
      default:
         break;
      }
   }
   return false;
}

/* load_descriptor_set_agx -> load_preamble mapping. The indexed-sampler
 * crawls (agx_nir_lower_g17p_indexed_samplers) read their per-set heap
 * base through load_descriptor_set_agx; the AGX emitter has no case for
 * that intrinsic (the driver resolves it in hk lower_uniforms,
 * hk_shader.c). dxdirect convention: descriptor GPU VAs occupy preamble
 * halfwords slot*4 (reserved_preamble=256); slots 60..63 are reserved
 * for per-set heap base pointers, so the crawls' set_base + offset
 * addressing lands inside the ICD-published descriptor heap (engine
 * work, NOTES). Sets beyond the reservation fail closed. */
static bool
agx3c_set_agx_to_preamble_cb(nir_builder *b, nir_instr *instr, void *data)
{
   if (instr->type != nir_instr_type_intrinsic)
      return false;
   nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
   if (intr->intrinsic != nir_intrinsic_load_descriptor_set_agx)
      return false;
   const unsigned set = nir_intrinsic_desc_set(intr);
   if (set > 3)
      return false;
   b->cursor = nir_before_instr(instr);
   nir_def_replace(&intr->def,
                   nir_load_preamble(b, 1, 64, .base = (60 + set) * 4));
   return true;
}

/* load_vbo_stride_agx -> preamble word. The driver resolves dynamic
 * strides through the root table (draw.attrib_strides[slot],
 * hk_nir_lower_descriptors.c); agx3c v0 has no root table, so 32-bit
 * stride slots live above the vertex-ABI region:
 * uniform_base(256) + 4*nr + 2*nr + 8 + 4*slot (VBO bases at 4*vbo,
 * clamps at 4*nr+2*vbo, first_vertex/base_instance after them). The
 * ICD publishes per-binding strides from VkPipelineVertexInputState
 * there later (engine work, NOTES). */
static unsigned g_agx3c_vbo_nr;

static bool
agx3c_vbo_stride_to_preamble_cb(nir_builder *b, nir_instr *instr, void *data)
{
   if (instr->type != nir_instr_type_intrinsic)
      return false;
   nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
   if (intr->intrinsic != nir_intrinsic_load_vbo_stride_agx)
      return false;
   if (!nir_src_is_const(intr->src[0]))
      return false; /* fail closed: emitter refuses what stays */
   const unsigned slot = nir_src_as_uint(intr->src[0]);
   b->cursor = nir_before_instr(instr);
   const unsigned base =
      256 + 4 * g_agx3c_vbo_nr + 2 * g_agx3c_vbo_nr + 8 + 4 * slot;
   nir_def_replace(&intr->def, nir_load_preamble(b, 1, 32, .base = base));
   return true;
}

/* UVS slot indirection: agx_nir_lower_uvs emits load_uvs_index_agx for
 * non-relocatable multi-varying layouts; the driver resolves it at link
 * time (inline_uvs_index, agx_nir_lower_uvs.c). agx3c compiles
 * standalone, so v0 uses the identity mapping (slot = location) -- the
 * ICD's pipeline linking and UVS publication must use the same mapping
 * for VS/FS to agree (engine work, NOTES). */
static bool
agx3c_inline_uvs_index_cb(nir_builder *b, nir_instr *instr, void *data)
{
   if (instr->type != nir_instr_type_intrinsic)
      return false;
   nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
   if (intr->intrinsic != nir_intrinsic_load_uvs_index_agx)
      return false;
   const unsigned slot = nir_intrinsic_io_semantics(intr).location;
   b->cursor = nir_before_instr(instr);
   nir_def_replace(&intr->def, nir_imm_intN_t(b, slot, 16));
   return true;
}

/* Dead var-derefs trip the emitter's "should've been lowered" assert:
 * vtn leaves sampler/uniform placeholder derefs (root=Sampler0,
 * nir_var_uniform) whose users our descriptor/texture foldings remove,
 * and the pipeline's DCE runs before them. Sweep derefs with no users
 * to a fixed point before compile. */
static void
agx3c_drop_dead_derefs(nir_shader *nir)
{
   bool progress = true;
   while (progress) {
      progress = false;
      nir_foreach_function_impl(impl, nir) {
         nir_foreach_block(block, impl) {
            nir_foreach_instr_safe(instr, block) {
               if (instr->type != nir_instr_type_deref)
                  continue;
               nir_deref_instr *dd = nir_instr_as_deref(instr);
               bool used = false;
               nir_foreach_use(use, &dd->def) {
                  used = true;
                  break;
               }
               if (!used) {
                  nir_instr_remove(instr);
                  progress = true;
               }
            }
         }
      }
   }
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

/* Crash visibility: this tool segfaults silently in places (throttled
 * crash reports make diagnosis painful); dump a backtrace on fatal
 * signals. */
static void
agx3c_crash_handler(int sig)
{
   void *bt[48];
   int n = backtrace(bt, 48);
   fprintf(stderr, "agx3c: signal %d backtrace:\n", sig);
   backtrace_symbols_fd(bt, n, 2);
   _exit(128 + sig);
}

int
main(int argc, char **argv)
{
   signal(SIGSEGV, agx3c_crash_handler);
   signal(SIGBUS, agx3c_crash_handler);
   const char *target = "g18g";
   const char *stage_s = "compute";
   const char *env_s = "vulkan";
   const char *entry = "main";
   const char *outfile = NULL, *metafile = NULL;
   const char *infile = NULL;
   bool fs_epilog = false;
   bool no_promote = false;

   for (int i = 1; i < argc; i++) {
      if (!strcmp(argv[i], "--fs-epilog"))
         fs_epilog = true;
      else if (!strcmp(argv[i], "--no-promote"))
         no_promote = true;
      else if (!strcmp(argv[i], "--target") && i + 1 < argc)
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
   /* asahi_clc.c order: lower function-temp initializers, returns, then
    * inline everything into main and drop the callees. vtn emits a real
    * nir_call_instr for every OpFunctionCall (vtn_cfg.c has no inliner);
    * MC's shader-library functions (calculateFinalColor, linear_fog_value)
    * arrive as calls plus param/return_tmp derefs, and the AGX emitter has
    * no case for call instrs -- it dies on "should've been lowered"
    * (agx_compile.c agx_emit_instr). Inlining also lets the texture
    * conversion below see every tex instr in one body. */
   {
      /* bisect: AGX3C_INLINE_STEPS=1 var-inits, 2 +returns, 3 +inline,
       * 4 (default) +remove_non_exported. */
      int steps = 4;
      const char *se = getenv("AGX3C_INLINE_STEPS");
      if (se) steps = atoi(se);
      if (steps >= 1)
         NIR_PASS(_, nir, nir_lower_variable_initializers,
                  nir_var_function_temp);
      if (steps >= 2)
         NIR_PASS(_, nir, nir_lower_returns);
      if (steps >= 3)
         NIR_PASS(_, nir, nir_inline_functions);
      if (steps >= 4) {
         /* vtn only marks is_exported from SpvLinkageTypeExport, which
          * Vulkan SPIR-V never carries -- so main is unexported and
          * nir_remove_non_exported would unlink the ENTRYPOINT itself
          * (nir_shader_get_entrypoint -> NULL -> segfault downstream,
          * bisected via AGX3C_INLINE_STEPS). The fixup exports every
          * entrypoint first (nir_fixup_is_exported.c, written for the
          * OpenCL wrapper case). */
         nir_fixup_is_exported(nir);
         nir_remove_non_exported(nir);
      }
   }
   AGX3C_CKPT("ckpt inline-block done\n\n");
   /* Texture/sampler descriptor derefs -> bindless handles FIRST, so
    * every later lowering (texture, fold, DCE) sees the driver-shape
    * NIR the emitter expects. */
   NIR_PASS(_, nir, nir_shader_instructions_pass,
            agx3c_convert_texture_derefs_cb, nir_metadata_control_flow,
            NULL);
   AGX3C_CKPT("ckpt tex-conv done\n\n");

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
   /* Match the vtn address formats set above: Vulkan derefs are created
    * 32-bit (temp/shared/global = 32bit_offset), the OpenCL path 62-bit.
    * A 62bit pass over 32-bit derefs trips
    * assert(addr->bit_size == deref->def.bit_size) in
    * lower_explicit_io_deref (nir_lower_explicit_io.c:1845) -- it killed
    * every FS with a surviving temp/shared deref (e.g. spirv-011). */
   NIR_PASS(_, nir, nir_lower_explicit_io, nir_var_mem_shared,
            vulkan ? nir_address_format_32bit_offset
                   : nir_address_format_62bit_generic);

   if (vulkan) {
      /* Fold the vtn SSBO deref shape into load_global/store_global with
       * the descriptor handle as the base, then swap the descriptor handle
       * for a preamble/uniform-table load. UBO/texture paths are not
       * modeled yet: fail closed. */
      /* Descriptor lowering FIRST, fold SECOND: this fork's vtn
       * load_vulkan_descriptor handle is 32-bit; folding before the
       * swap would iadd a 32-bit base against 64-bit offsets and trip
       * the nir_builder bit-size assert. After the swap the fold's
       * base is the 64-bit preamble load. */
      NIR_PASS(_, nir, lower_vulkan_descriptors_to_preamble);
      AGX3C_CKPT("ckpt desc-preamble done\n\n");
      bool ok = lower_ssbo_derefs_dxdirect(nir);
      AGX3C_CKPT("ckpt ssbo-fold done\n\n");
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

      /* AGX3 descriptor legalization moved below the I/O + texture
       * lowering sections to match driver order (post_tex runs before
       * the compile entry's g17p legalization). */
   }

   /* Graphics stages: the upstream asahi Vulkan driver's hk_lower_nir I/O
    * sequence — shader-out temporaries, derefs -> load_input/store_output
    * via nir_lower_io, scalarize, then the AGX interpolation/varying
    * lowering (coefficient registers). The fork's colour epilog is linked
    * post-compile with --fs-epilog (G18G v1); ZS/sample-mask/position are
    * not ported yet; v1 targets flat/passthrough varyings. */
   /* Fragment-epilog plumbing: the lowering below records where the main
    * part writes its colour exports; with --fs-epilog the epilog part is
    * built from that record after the main compiles and the two are linked
    * into one monolithic program (the shape Apple's captured shaders have). */
   struct agx_fs_epilog_link_info fs_epilog_link;
   memset(&fs_epilog_link, 0, sizeof(fs_epilog_link));
   bool fs_epilog_ready = false;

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
      AGX3C_CKPT("ckpt io-scalar done\n\n");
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
         AGX3C_CKPT("ckpt interpolation\n\n");
         /* This fork's vtn leaves fs.uses_discard unset even when the
          * shader demotes; the fork's discard/sample-mask passes gate
          * on it. Detect and set it so those passes run. */
         {
            bool has_demote = false;
            nir_foreach_function_impl(impl, nir) {
               nir_foreach_block(block, impl) {
                  nir_foreach_instr(instr, block) {
                     if (instr->type == nir_instr_type_intrinsic) {
                        nir_intrinsic_instr *ii =
                           nir_instr_as_intrinsic(instr);
                        if (ii->intrinsic == nir_intrinsic_demote ||
                            ii->intrinsic == nir_intrinsic_demote_if)
                           has_demote = true;
                     }
                  }
               }
            }
            if (has_demote && !nir->info.fs.uses_discard) {
               nir->info.fs.uses_discard = true;
               if (getenv("AGX3C_DUMP_DEREF"))
                  fprintf(stderr, "agx3c: set uses_discard (vtn gap)\n");
            }
         }
         /* demote/demote_if -> AGX sample-kill: the emitter has no bare
          * demote case (MC's alpha-test paths use it; run 24's shader
          * corpus hit "Unhandled intrinsic demote"). */
         NIR_PASS(_, nir, nir_shader_intrinsics_pass, agx3c_lower_demote_cb,
                  nir_metadata_control_flow, NULL);
         AGX3C_CKPT("ckpt demote-lowered\n\n");
         NIR_PASS(_, nir, agx_nir_lower_discard_zs_emit);
         AGX3C_CKPT("ckpt discard-zs\n\n");
         /* demote_samples -> sample_mask updates (the emitter's supported
          * kill form; this fork's vtn leaves uses_discard unset so the
          * driver-order sample-mask pass would otherwise be skipped). */
         if (getenv("AGX3C_DUMP_PRE_SM"))
            nir_print_shader(nir, stderr);
         NIR_PASS(_, nir, agx_nir_lower_sample_mask);
         AGX3C_CKPT("ckpt sample-mask\n\n");
         NIR_PASS(_, nir, nir_shader_intrinsics_pass, agx3c_fold_tests_zs_cb,
                  nir_metadata_control_flow, NULL);
         AGX3C_CKPT("ckpt fold-tests-zs\n\n");
         /* agx_nir_lower_texture moved below the I/O section: it must
          * run before descriptor legalization and on every stage. */
         if (getenv("AGX3C_DUMP_DEREF")) {
            int nd = 0;
            nir_foreach_function_impl(impl, nir) {
               nir_foreach_block(block, impl) {
                  nir_foreach_instr(instr, block) {
                     if (instr->type == nir_instr_type_intrinsic) {
                        nir_intrinsic_instr *ii =
                           nir_instr_as_intrinsic(instr);
                        if (ii->intrinsic == nir_intrinsic_demote ||
                            ii->intrinsic == nir_intrinsic_demote_if)
                           nd++;
                     }
                  }
               }
            }
            fprintf(stderr, "agx3c: post-discard demotes left=%d\n", nd);
         }
         /* FS colour output -> epilog form: the fork's device epilog
          * lowering (store_output has no AGX emitter case; the epilog part
          * writes the tilebuffer colour registers). v1: no ZS/sample-mask
          * epilog. */
         /* Arrayed FS outputs (RenderPearl's coeff feedback shape:
          * nir_lower_io encodes the output-slot index in
          * store_output.src[1] / load_output.src[0], SSA when the index
          * is dynamic) trip the epilog lowering's nir_src_as_uint
          * asserts (nir_src_is_const, agx_nir_prolog_epilog.c). Fail
          * closed with a clean refusal so the ICD's stub-pipeline
          * fallback engages instead of aborting the compiler. */
         bool dyn_output_slot = false;
         nir_foreach_function_impl(impl, nir) {
            nir_foreach_block(block, impl) {
               nir_foreach_instr(instr, block) {
                  if (instr->type != nir_instr_type_intrinsic)
                     continue;
                  nir_intrinsic_instr *ii = nir_instr_as_intrinsic(instr);
                  if (ii->intrinsic == nir_intrinsic_store_output &&
                      ii->num_components >= 2 &&
                      !nir_src_is_const(ii->src[1]))
                     dyn_output_slot = true;
                  if (ii->intrinsic == nir_intrinsic_load_output &&
                      ii->num_components >= 1 &&
                      !nir_src_is_const(ii->src[0]))
                     dyn_output_slot = true;
               }
            }
         }
         if (dyn_output_slot) {
            fprintf(stderr,
                    "agx3c: dynamic FS output-slot indexing is not "
                    "supported (fail closed)\n");
            return 1;
         }

         AGX3C_CKPT("ckpt pre-epilog\n\n");
         bool epi = agx_nir_lower_fs_output_to_epilog_for_device(
            nir, target_chip(target), &fs_epilog_link);
         AGX3C_CKPT("ckpt epilog-lowering\n\n");
         fs_epilog_ready = epi;
         if (getenv("AGX3C_DUMP_INTRINSICS"))
            fprintf(stderr,
                    "agx3c: fs epilog lowering=%d loc_written=%#x "
                    "size_32=%#x\n",
                    epi, fs_epilog_link.loc_written, fs_epilog_link.size_32);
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

   /* Driver order: texture-op lowering runs BEFORE descriptor
    * legalization (hk_lower_nir_post_tex -> hk_compile_nir_impl), on
    * every stage. The plain pass must not see the indexed crawls'
    * 64-bit texture_offset descriptors: it reads that src as a packed
    * SMP offset and narrows it to 16 bits (spirv-009: u2u16 over the
    * heap-index word -> the packer's "texture descriptor operand"
    * gate refusal). agx3c previously ran this fragment-only and after
    * legalization. */
   NIR_PASS(_, nir, agx_nir_lower_texture);
   if (getenv("AGX3C_DUMP_PRE_EPI"))
      nir_print_shader(nir, stderr);
   AGX3C_CKPT("ckpt lower-texture\n\n");

   /* Driver descriptor legalization for the AGX3 indexed-sampler ABI
    * (hk_shader.c dispatch): single-texture fragments take the
    * combined-sampler lowering -- immediate descriptors over per-draw
    * rebased tables (texture_index = sampler_index = 0, so the emitter
    * forms the imm/imm descriptor pair the AGX3C packer whitelists) --
    * and everything else falls back to the indexed-sampler heap-index
    * crawls. Both passes ship in libasahi_compiler.a; only their NIR
    * shapes matter at compile time (the runtime bookkeeping like
    * agx3_combined_sampler_valid lives in the driver's shader struct
    * and is ICD-side work). The original shader is malloc'd by
    * spirv_to_nir(NULL ctx), so the clone swap leaks it -- harmless in
    * a one-shot tool. */
   if (vulkan && !getenv("AGX3C_SKIP_G17P") &&
       agx_chip_uses_indexed_sampler_path(target_chip(target))) {
      const bool native_agx3 = agx_chip_native_agx3(target_chip(target));
      AGX3C_CKPT("ckpt g17p enter\n\n");
      if (nir->info.stage == MESA_SHADER_FRAGMENT) {
         nir_shader *candidate =
            agx_nir_g17p_combined_sampler_candidate(nir, native_agx3)
               ? nir_shader_clone(NULL, nir)
               : NULL;
         AGX3C_CKPT("ckpt g17p candidate done\n\n");
         struct agx_g17p_combined_sampler_binding binding;
         if (candidate &&
             agx_nir_lower_g17p_combined_sampler(candidate, &binding,
                                                 native_agx3)) {
            if (getenv("AGX3C_DUMP_DEREF"))
               fprintf(stderr,
                       "agx3c: g17p combined-sampler lowering applied "
                       "(tex_offs_B=%u smp_idx_offs_B=%u)\n",
                       binding.texture_offset_B,
                       binding.sampler_index_offset_B);
            AGX3C_CKPT("ckpt g17p combined-lowered\n\n");
            nir = candidate;
         } else {
            AGX3C_CKPT("ckpt g17p combined-refused\n\n");
            /* candidate (if any) is leaked on purpose: it was
             * nir_shader_clone(NULL, ...) (malloc-backed), so
             * ralloc_free on it is not safe, and this is a one-shot
             * CLI process. */
            AGX3C_CKPT("ckpt g17p indexed-fallback done\n\n");
            agx_nir_lower_g17p_indexed_samplers(nir, native_agx3);
         }
      } else {
         agx_nir_lower_g17p_indexed_samplers(nir, native_agx3);
         AGX3C_CKPT("ckpt g17p indexed-nonfs done\n\n");
      }

      NIR_PASS(_, nir, nir_shader_instructions_pass,
               agx3c_set_agx_to_preamble_cb, nir_metadata_control_flow,
               NULL);
      AGX3C_CKPT("ckpt g17p set-agx done\n\n");
      if (getenv("AGX3C_DUMP_POST_G17P"))
         nir_print_shader(nir, stderr);
   }

   /* Vertex attribute fetch lowering (driver order: descriptor
    * legalization first, then hk_compile_shader's lower_vbo call). The
    * driver's attribs[] comes from VkPipelineVertexInputState at pipeline
    * creation; agx3c compiles standalone, so v1 synthesizes the layout
    * from the shader's load_input locations: every read slot becomes
    * R32G32B32A32_SFLOAT with runtime strides (dynamic_strides: the
    * lowering emits nir_load_vbo_stride_agx instead of baking a stride)
    * and soft-fault robustness. The ICD publishes the real layout and
    * VBO bases/strides through the vertex ABI uniforms later (engine
    * work, NOTES). G18G is AGX3D: agx_chip_agx3_path() is false, so the
    * driver uses the plain (non-raw) lowering here. */
   if (stage == MESA_SHADER_VERTEX) {
      NIR_PASS(_, nir, nir_shader_instructions_pass,
               agx3c_inline_uvs_index_cb, nir_metadata_control_flow, NULL);

      struct agx_velem_key attribs[AGX_MAX_ATTRIBS] = {{0}};
      bool too_many = false;
      /* nr for the vertex-ABI uniform layout: the driver reads
       * info.vs.attrib_components_read (its own struct); agx3c computes
       * the same value from the shader's load_input slots -- highest
       * read slot + 1 (lower_vbo consumes the intrinsics below). */
      unsigned max_slot = 0;
      bool any_attrib = false;
      nir_foreach_function_impl(impl, nir) {
         nir_foreach_block(block, impl) {
            nir_foreach_instr(instr, block) {
               if (instr->type != nir_instr_type_intrinsic)
                  continue;
               nir_intrinsic_instr *ii = nir_instr_as_intrinsic(instr);
               if (ii->intrinsic != nir_intrinsic_load_input)
                  continue;
               nir_src *off = nir_get_io_offset_src(ii);
               if (!nir_src_is_const(*off)) {
                  fprintf(stderr,
                          "agx3c: attribute indirects are not supported "
                          "(fail closed)\n");
                  return 1;
               }
               unsigned idx =
                  nir_intrinsic_base(ii) + nir_src_as_uint(*off);
               if (idx >= AGX_MAX_ATTRIBS) {
                  too_many = true;
                  continue;
               }
               attribs[idx].format = PIPE_FORMAT_R32G32B32A32_FLOAT;
               if (idx > max_slot)
                  max_slot = idx;
               any_attrib = true;
            }
         }
      }
      if (too_many) {
         fprintf(stderr, "agx3c: shader reads more than %d attribute "
                         "slots (fail closed)\n",
                 AGX_MAX_ATTRIBS);
         return 1;
      }
      struct agx_robustness rs = {
         .level = AGX_ROBUSTNESS_DISABLED,
         .soft_fault = true,
      };
      agx_nir_lower_vbo(nir, attribs, rs, true);
      AGX3C_CKPT("ckpt lower-vbo done\n\n");

      /* Vertex ABI uniform mapping (driver order: right after lower_vbo,
       * hk_compile_shader): the VUNI intrinsics (per-attribute VBO base,
       * clamp bounds, first_vertex, base_instance) become preamble words.
       * uniform_base=256 keeps the vertex ABI above dxdirect's descriptor
       * table region (halfwords 0..255: GPU-VA slots at slot*4, per-set
       * heap bases at slots 60..63), so UBO and attribute words never
       * collide; the ICD publishes VBO bases/strides at 256 +
       * AGX_ABI_VUNI_* later (engine work, NOTES). */
      unsigned nr = any_attrib ? max_slot + 1 : 0;
      agx_nir_lower_non_monolithic_uniforms_at(nir, nr, 256);
      g_agx3c_vbo_nr = nr;
      NIR_PASS(_, nir, nir_shader_instructions_pass,
               agx3c_vbo_stride_to_preamble_cb, nir_metadata_control_flow,
               NULL);
      AGX3C_CKPT("ckpt vuni-uniforms done\n\n");
   }

   /* Standalone-SPIR-V callers must lower return/goto control flow before
    * the compiler's divergence analyses: nir_divergence_analysis() asserts
    * on nir_jump_return, and the fork names this exact caller shape
    * (agx_nir_lower_subgroups.c: "standalone SPIR-V callers running
    * agx_preprocess_nir() before nir_lower_returns / nir_opt_dead_cf").
    * MC shaders carry OpReturn early exits (vtn -> nir_jump_return). */
   NIR_PASS(_, nir, nir_lower_returns);
   NIR_PASS(_, nir, nir_opt_dead_cf);

   agx_preprocess_nir(nir);
   AGX3C_CKPT("ckpt preprocess done\n\n");

   NIR_PASS(_, nir, nir_opt_deref);
   NIR_PASS(_, nir, nir_lower_vars_to_ssa);
   NIR_PASS(_, nir, nir_remove_dead_derefs);
   NIR_PASS(_, nir, nir_remove_dead_variables,
            nir_var_function_temp | nir_var_shader_temp, NULL);
   NIR_PASS(_, nir, nir_lower_explicit_io,
            nir_var_shader_temp | nir_var_function_temp | nir_var_mem_shared |
               nir_var_mem_global,
            vulkan ? nir_address_format_32bit_offset
                   : nir_address_format_62bit_generic);
   optimize(nir);
   agx3c_drop_dead_derefs(nir);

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
      /* --no-promote: inline literals as ldimm instructions instead of
       * promoting them to uniform slots. The capture-injection tests need
       * this: the tri_m6.cap render state supplies uniforms for the
       * captured shaders' layout, so promoted reads land on slots the
       * capture never wrote (reads back as zero). The ICD path controls
       * its own uniform memory and keeps promotion on. */
      .promote_constants = !no_promote,
      .promote_textures = !no_promote,
      /* dxdirect descriptor table: 256 preamble halfwords = 64 u64 GPU-VA
       * slots at halfword offsets slot*4 (see lower_descriptor_cb). */
      .reserved_preamble = 256,
      .no_preamble = target_is_agx3(target),
      .has_scratch = target_is_agx3(target),
   };
   agx_device_key_set_target(&key.dev, target_chip(target));
   /* --fs-epilog: the main part must fall through into the linked epilog,
    * so suppress its terminal stop -- the driver compiles split fragment
    * mains the same way (hk_shader.c: .no_stop = stage == FRAGMENT).
    * Without this the main's `end` halts the program before the epilog's
    * pixel-entry gate, and a pixel program that exits without ever opening
    * a tile transaction leaves the resolve unwritten. */
   if (stage == MESA_SHADER_FRAGMENT && fs_epilog && fs_epilog_ready)
      key.no_stop = true;

   if (getenv("AGX3C_DUMP_DEREF")) {
      int odd = 0;
      nir_foreach_function_impl(impl, nir) {
         nir_foreach_block(block, impl) {
            nir_foreach_instr(instr, block) {
               if (instr->type != nir_instr_type_alu &&
                   instr->type != nir_instr_type_tex &&
                   instr->type != nir_instr_type_intrinsic &&
                   instr->type != nir_instr_type_load_const &&
                   instr->type != nir_instr_type_jump &&
                   instr->type != nir_instr_type_undef &&
                   instr->type != nir_instr_type_phi) {
                  odd++;
                  if (odd <= 6) {
                     fprintf(stderr,
                             "agx3c: odd instr type=%d pre-compile",
                             (int)instr->type);
                     if (instr->type == nir_instr_type_deref) {
                        nir_deref_instr *dd =
                           nir_instr_as_deref(instr);
                        fprintf(stderr, " deref_type=%d mode_bit=0x%x",
                                (int)dd->deref_type,
                                (unsigned)dd->modes);
                        /* walk to the root var name */
                        nir_deref_instr *r = dd;
                        while (r->deref_type != nir_deref_type_var &&
                               nir_src_is_deref(r->parent))
                           r = nir_src_as_deref(r->parent);
                        if (r->deref_type == nir_deref_type_var &&
                            r->var && r->var->name)
                           fprintf(stderr, " root=%s", r->var->name);
                        /* who uses this deref? */
                        nir_foreach_function_impl(impl2, nir) {
                           nir_foreach_block(b2, impl2) {
                              nir_foreach_instr(i2, b2) {
                                 if (i2->type == nir_instr_type_intrinsic) {
                                    nir_intrinsic_instr *ui =
                                       nir_instr_as_intrinsic(i2);
                                    const unsigned nsrc =
                                       nir_intrinsic_infos[ui->intrinsic]
                                          .num_srcs;
                                    for (unsigned s = 0; s < nsrc; s++)
                                       if (ui->src[s].ssa == &dd->def)
                                          fprintf(stderr, " user=%s",
                                                  nir_intrinsic_infos
                                                     [ui->intrinsic].name);
                                 } else if (i2->type ==
                                            nir_instr_type_alu) {
                                    nir_alu_instr *ai =
                                       nir_instr_as_alu(i2);
                                    const unsigned nsrc =
                                       nir_op_infos[ai->op].num_inputs;
                                    for (unsigned s = 0; s < nsrc; s++)
                                       if (ai->src[s].src.ssa == &dd->def)
                                          fprintf(stderr, " user=alu");
                                 } else if (i2->type ==
                                            nir_instr_type_tex) {
                                    nir_tex_instr *ti =
                                       nir_instr_as_tex(i2);
                                    for (unsigned s = 0; s < ti->num_srcs;
                                         s++)
                                       if (ti->src[s].src.ssa == &dd->def)
                                          fprintf(stderr, " user=tex");
                                 } else if (i2->type ==
                                            nir_instr_type_deref) {
                                    nir_deref_instr *di =
                                       nir_instr_as_deref(i2);
                                    if (di->deref_type !=
                                           nir_deref_type_var &&
                                        nir_src_is_deref(di->parent) &&
                                        nir_src_as_deref(di->parent) == dd)
                                       fprintf(stderr,
                                               " parent-of-deref(dt=%d)",
                                               (int)di->deref_type);
                                 }
                              }
                           }
                        }
                     }
                     fprintf(stderr, "\n");
                  }
               }
            }
         }
      }
      if (odd)
         fprintf(stderr, "agx3c: %d odd instrs pre-compile\n", odd);
   }
   struct agx_shader_part part;
   memset(&part, 0, sizeof(part));
   extern const char *agx_last_compile_refusal(void);
   AGX3C_CKPT("ckpt pre-compile\n\n");
   bool compiled = agx_compile_shader_nir(nir, &key, &part);
   AGX3C_CKPT("ckpt post-compile\n\n");
   if (!compiled)
      fprintf(stderr, "agx3c: compiler refusal: %s\n",
              agx_last_compile_refusal());
   if (getenv("AGX3C_DUMP_DEREF"))
      fprintf(stderr,
              "agx3c: compile ret=%d binary_size=%u push_count=%u "
              "uses_txf=%d local_size=%u scratch=%u\n",
              (int)compiled, part.info.binary_size, part.info.push_count,
              (int)part.info.uses_txf, part.info.local_size,
              part.info.scratch_size);

   if (!part.info.binary_size) {
      fprintf(stderr, "agx3c: compile produced no code\n");
      return 1;
   }

   /* --fs-epilog (fragment, G18G): build the colour epilog from the
    * lowering's link record, compile it as a secondary no-preamble part,
    * and link main+epilog into one monolithic program -- the shape Apple's
    * captured fragment shaders have (main reads/packs, epilog stores the
    * tilebuffer). Recipe from the fork's test-agx3b-srgb-epilog.c plus the
    * split-link byte accounting of agx_fast_link (src/aurora/lib/
    * agx_linker.c), reduced to the simple case: no prolog, one sample, no
    * sample loop, colour store only. */
   const uint8_t *out_bytes = part.binary;
   uint32_t out_size = part.info.binary_size;
   uint32_t out_epi_size = 0;
   uint8_t *linked = NULL;

   if (stage == MESA_SHADER_FRAGMENT && fs_epilog) {
      if (!fs_epilog_ready) {
         fprintf(stderr,
                 "agx3c: --fs-epilog: FS output epilog lowering did not run\n");
         return 1;
      }
      if (target_chip(target) != AGX_CHIP_G18G) {
         fprintf(stderr,
                 "agx3c: --fs-epilog v1 supports G18G only (target %s)\n",
                 target);
         return 1;
      }
      if (fs_epilog_link.write_z || fs_epilog_link.write_s ||
          fs_epilog_link.sample_shading) {
         fprintf(stderr,
                 "agx3c: --fs-epilog v1: ZS/sample-shading outputs are not "
                 "supported\n");
         return 1;
      }

      /* Epilog key: one BGRA8 UNORM target, remapped API location 0 ->
       * attachment 0, no blending (add ONE/ZERO both terms), matching the
       * tri_m6.cap output view's format. The device policy copy fills the
       * G18G tile-format/native-epilog fields exactly as the driver would. */
      struct agx_fs_epilog_key ekey = {0};
      ekey.link = fs_epilog_link;
      ekey.nr_samples = 1;
      memset(ekey.remap, -1, sizeof(ekey.remap));
      ekey.remap[0] = 0;
      ekey.rt_formats[0] = PIPE_FORMAT_R8G8B8A8_UNORM;
      ekey.blend.rt[0].colormask = 0xf;
      ekey.blend.rt[0].mode = agx_pack_blend_standard(
         PIPE_BLEND_ADD, PIPE_BLENDFACTOR_ONE, PIPE_BLENDFACTOR_ZERO,
         PIPE_BLEND_ADD, PIPE_BLENDFACTOR_ONE, PIPE_BLENDFACTOR_ZERO);
      ekey.main_pixel_held = part.info.agx3_pixel_held;
      agx3c_fs_epilog_apply_device_policy(target_chip(target), &ekey);

      nir_builder eb = nir_builder_init_simple_shader(
         MESA_SHADER_FRAGMENT, &agx_nir_options, "dxdirect fs epilog");
      agx_nir_fs_epilog(&eb, &ekey);
      agx_preprocess_nir_g18g(eb.shader);

      struct agx_shader_key ebackend = key;
      ebackend.secondary = true;
      ebackend.no_preamble = true;
      /* The epilog is the linked program's last part: it keeps its terminal
       * stop even when the main was compiled no_stop. */
      ebackend.no_stop = false;
      ebackend.fs.main_pixel_held = part.info.agx3_pixel_held;
      struct agx_shader_part epart;
      memset(&epart, 0, sizeof(epart));
      if (!agx_compile_shader_nir(eb.shader, &ebackend, &epart) ||
          !epart.info.binary_size) {
         fprintf(stderr, "agx3c: epilog compile failed\n");
         free(part.binary);
         return 1;
      }

      const struct agx_shader_part *mp = &part;
      const struct agx_shader_part *ep = &epart;
      const uint8_t *m_code = mp->binary + mp->info.main_offset;
      const uint8_t *e_code = ep->binary + ep->info.main_offset;
      const size_t m_sz = mp->info.main_size;
      const size_t e_sz = ep->info.main_size;
      const struct agx3_colour_link_info *mlink = &mp->info.agx3_colour_link;
      const struct agx3_colour_link_info *elin = &ep->info.agx3_colour_link;

      if (elin->interlock_class1_from_main) {
         fprintf(stderr,
                 "agx3c: --fs-epilog v1: interlock class-1 epilog is not "
                 "supported\n");
         free(part.binary);
         free(epart.binary);
         return 1;
      }

      /* Entry-gate accounting, as agx_fast_link does for this shape: the
       * first part emitting a native pixel-entry gate (pixwait512) keeps
       * it; a later gate is replaced by NOPs in place (size-preserving, so
       * relative branches stay valid) or dropped when provably unspanned. */
      bool e_drop = false, e_nop = false;
      if (mlink->entry_emitted && elin->entry_emitted) {
         e_drop = elin->entry_offset == 0 || elin->entry_unspanned;
         e_nop = !e_drop;
      }
      static const uint8_t g18_gate[AGX3_PIXEL_MAX_LENGTH] = {
         0x07, 0x30, 0x00, 0x05, 0x00, 0x00};
      bool gate_ok = true;
      if (mlink->entry_emitted)
         gate_ok &= mlink->entry_offset % 2 == 0 &&
                    mlink->entry_offset <= m_sz &&
                    m_sz - mlink->entry_offset >= AGX3_PIXEL_MAX_LENGTH &&
                    !memcmp(m_code + mlink->entry_offset, g18_gate,
                            AGX3_PIXEL_MAX_LENGTH);
      if (elin->entry_emitted)
         gate_ok &= elin->entry_offset % 2 == 0 &&
                    elin->entry_offset <= e_sz &&
                    e_sz - elin->entry_offset >= AGX3_PIXEL_MAX_LENGTH &&
                    !memcmp(e_code + elin->entry_offset, g18_gate,
                            AGX3_PIXEL_MAX_LENGTH);
      if (!gate_ok) {
         fprintf(stderr, "agx3c: --fs-epilog: part entry mismatch\n");
         free(part.binary);
         free(epart.binary);
         return 1;
      }

      const size_t linked_size =
         m_sz + e_sz - (e_drop ? AGX3_PIXEL_MAX_LENGTH : 0);
      linked = malloc(linked_size);
      if (!linked) {
         fprintf(stderr, "agx3c: out of memory\n");
         free(part.binary);
         free(epart.binary);
         return 1;
      }
      memcpy(linked, m_code, m_sz);
      const size_t e_off = m_sz;
      if (e_drop) {
         memcpy(linked + e_off, e_code, elin->entry_offset);
         memcpy(linked + e_off + elin->entry_offset,
                e_code + elin->entry_offset + AGX3_PIXEL_MAX_LENGTH,
                e_sz - elin->entry_offset - AGX3_PIXEL_MAX_LENGTH);
      } else {
         memcpy(linked + e_off, e_code, e_sz);
         if (e_nop) {
            uint8_t *gate = linked + e_off + elin->entry_offset;
            for (unsigned h = 0; h < AGX3_PIXEL_MAX_LENGTH; h += 2) {
               gate[h] = 0x08;
               gate[h + 1] = 0x00;
            }
         }
      }
      /* Relocate each part's compiler-proven fltnorm start marker to its
       * linked offset (same calls as agx_fast_link). G18G keeps the
       * epilog's own waits, so no wait rewriting is needed here. */
      if (!agx3_fltnorm_relocate_start(linked, m_sz,
                                       mp->info.agx3_fltnorm_start, 0) ||
          !agx3_fltnorm_relocate_start(linked + e_off, e_sz,
                                       ep->info.agx3_fltnorm_start, e_off)) {
         fprintf(stderr, "agx3c: fltnorm start relocation failed\n");
         free(linked);
         linked = NULL;
         free(part.binary);
         free(epart.binary);
         return 1;
      }
      out_bytes = linked;
      out_size = (uint32_t)linked_size;
      out_epi_size = (uint32_t)e_sz;
      fprintf(stderr,
              "agx3c: fs epilog linked: main %zu + epilog %zu -> %zu bytes "
              "(epilog gate %s)\n",
              m_sz, e_sz, linked_size,
              e_drop ? "dropped" : (e_nop ? "nopped" : "kept"));
      free(epart.binary);
   } else if (stage == MESA_SHADER_FRAGMENT && fs_epilog_ready &&
              getenv("AGX3C_DUMP_INTRINSICS")) {
      fprintf(stderr,
              "agx3c: fs epilog lowering available; pass --fs-epilog to "
              "link the epilog part\n");
   }

   if (outfile) {
      FILE *of = fopen(outfile, "wb");
      if (!of) {
         fprintf(stderr, "agx3c: cannot write %s: %s\n", outfile,
                 strerror(errno));
         free(part.binary);
         free(linked);
         return 1;
      }
      fwrite(out_bytes, 1, out_size, of);
      fclose(of);
      fprintf(stderr, "agx3c: %s -> %s (%u bytes, target %s)\n", infile,
              outfile, out_size, target);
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
                 "  \"reads_tib\": %s,\n"
                 "  \"fs_epilog_size\": %u\n"
                 "}\n",
                 infile, target, stage_s, env_s, out_size,
                 part.info.push_count, part.info.local_size,
                 part.info.imageblock_stride, part.info.scratch_size,
                 part.info.preamble_scratch_size, part.info.main_size,
                 part.info.has_preamble ? "true" : "false",
                 part.info.preamble_offset, part.info.main_offset,
                 part.info.reads_tib ? "true" : "false",
                 out_epi_size);
         fclose(mf);
         fprintf(stderr, "agx3c: metadata -> %s\n", metafile);
      }
   }

   free(part.binary);
   free(linked);
   return 0;
}