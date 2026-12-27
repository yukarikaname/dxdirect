#![cfg(not(dxd_ci))]
//! Integration tests for the AGX backend over REAL GPU memory (macOS only).
//!
//! These exercise the first real-backend increment: buffers are actual
//! AGXAccelerator BOs (sel-0x09 ALLOCATE_MEM) with kext-provided CPU
//! mappings and GPU VAs; write/read/map/copy/gpu-address all touch that
//! real memory. GPU-side execution (CDM streams) is the next increment.

#![cfg(target_os = "macos")]

use dxd_agx::AgxBackend;
use dxd_core::{
    Backend, BackendKind, BufferDesc, BufferUsage, Device, TextureDesc, TextureFormat, TextureUsage,
};
use std::sync::Arc;

fn backend() -> AgxBackend {
    AgxBackend::new().expect("AGX device open (is this an Apple Silicon Mac?)")
}

#[test]
fn agx_kind_and_device_open() {
    let b = backend();
    assert_eq!(b.kind(), BackendKind::Agx);
}

#[test]
fn agx_buffer_round_trip_through_real_gpu_memory() {
    let b = backend();
    let usage = BufferUsage::host();
    let a = b.create_buffer(&BufferDesc::new(256, usage).unwrap()).unwrap();
    let c = b.create_buffer(&BufferDesc::new(256, usage).unwrap()).unwrap();
    assert_ne!(a, c);

    // write/read through the backend (host memcpy into the BO's CPU mapping)
    b.write_buffer(a, 4, b"dxdirect").unwrap();
    let mut out = [0u8; 8];
    b.read_buffer(a, 4, &mut out).unwrap();
    assert_eq!(&out, b"dxdirect");

    // out-of-range is rejected, not UB
    assert!(b.write_buffer(a, 250, b"too-long-data-here").is_err());

    // real GPU VA: AGX places BOs high in the GPU VA space
    let va = b.buffer_gpu_address(a).unwrap();
    assert_ne!(va, 0);
    let va2 = b.buffer_gpu_address(c).unwrap();
    assert_ne!(va, va2);

    // map_buffer hands out the live CPU mapping
    let ptr = b.map_buffer(a, 0, 64).unwrap();
    assert!(!ptr.is_null());
    unsafe {
        std::ptr::write_bytes(ptr, 0xCD, 16);
    }
    let mut probe = [0u8; 16];
    b.read_buffer(a, 0, &mut probe).unwrap();
    assert_eq!(probe, [0xCD; 16]);
    b.unmap_buffer(a).unwrap();

    // non-host-visible buffers reject host access (mock semantics)
    let dev_local = BufferUsage {
        host_visible: false,
        ..BufferUsage::host()
    };
    let g = b.create_buffer(&BufferDesc::new(64, dev_local).unwrap()).unwrap();
    assert!(b.write_buffer(g, 0, b"x").is_err());
    assert!(b.map_buffer(g, 0, 4).is_err());

    b.destroy_buffer(a).unwrap();
    b.destroy_buffer(c).unwrap();
    b.destroy_buffer(g).unwrap();
}

#[test]
fn agx_copy_via_submit_moves_real_bytes() {
    let b = backend();
    let dev = Device::new(Arc::new(b)).unwrap();
    let usage = BufferUsage::host();
    let src = dev.create_buffer(BufferDesc::new(64, usage).unwrap()).unwrap();
    let dst = dev.create_buffer(BufferDesc::new(64, usage).unwrap()).unwrap();

    dev.backend().write_buffer(src, 8, b"dxd-copy").unwrap();

    let value = dev
        .submit_with(|list| {
            list.copy_buffer(dst, 16, src, 8, 8)?;
            list.barrier(dxd_core::Barrier::All);
            Ok(())
        })
        .unwrap();
    assert!(value >= 1);

    let mut out = [0u8; 8];
    dev.backend().read_buffer(dst, 16, &mut out).unwrap();
    assert_eq!(&out, b"dxd-copy");

    dev.queue().wait(value).unwrap();
}

#[test]
fn agx_backend_gpu_copy_path() {
    // Small 4-byte-granular copies run on the GPU (the transplanted m6_copy
    // kernel over the region scratchpad); the counter proves the GPU path
    // ran, not the host fallback. Non-4-byte-granular sizes fall back.
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let src = dev.create_buffer(BufferDesc::new(64, usage).unwrap()).unwrap();
    let dst = dev.create_buffer(BufferDesc::new(64, usage).unwrap()).unwrap();
    dev.backend().write_buffer(src, 8, b"gpu-copy").unwrap();

    dev.submit_with(|list| {
        list.copy_buffer(dst, 16, src, 8, 8)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();

    let mut out = [0u8; 8];
    dev.backend().read_buffer(dst, 16, &mut out).unwrap();
    assert_eq!(&out, b"gpu-copy");
    assert!(
        agx.gpu_copy_count() >= 1,
        "the GPU copy path did not run (counter={})",
        agx.gpu_copy_count()
    );

    // A 6-byte copy is not 4-byte-granular (whole threads only): host
    // fallback, counter unchanged.
    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer(dst, 32, src, 8, 6)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out6 = [0u8; 6];
    dev.backend().read_buffer(dst, 32, &mut out6).unwrap();
    assert_eq!(&out6, b"gpu-co");
    assert_eq!(agx.gpu_copy_count(), before, "non-granular copy hit the GPU path");

    // A 16 KiB copy in chunked dispatches — arbitrary bytes are fine now
    // (the m6_copy kernel is a pure copy, no float semantics).
    let big = dev.create_buffer(BufferDesc::new(16 * 1024, usage).unwrap()).unwrap();
    let big_dst = dev.create_buffer(BufferDesc::new(16 * 1024, usage).unwrap()).unwrap();
    let payload: Vec<u8> = (0..16 * 1024 / 4)
        .flat_map(|i| (i as f32 % 251.0).to_le_bytes())
        .collect();
    dev.backend().write_buffer(big, 0, &payload).unwrap();
    let before_big = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer(big_dst, 0, big, 0, 16 * 1024)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out_big = vec![0u8; 16 * 1024];
    dev.backend().read_buffer(big_dst, 0, &mut out_big).unwrap();
    assert_eq!(out_big, payload, "16 KiB GPU copy mismatch");
    assert_eq!(
        agx.gpu_copy_count(),
        before_big + 1,
        "16 KiB copy did not take the GPU path (thread-count limit?)"
    );
}

#[test]
fn agx_backend_gpu_copy_bit_exact() {
    // The transplanted m6_copy kernel is bit-exact for ALL byte patterns:
    // -0.0 keeps its sign, NaN keeps its payload, denormals and ±inf
    // survive (the add kernel's 0.0+b caveat is gone). A payload of
    // hostile words + deterministic pseudo-random bytes must come back
    // byte-identical through the GPU path.
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let words: [u32; 8] = [
        0x8000_0000, // -0.0
        0x7FC0_ABCD, // quiet NaN with payload
        0x0000_2AAB, // denormal
        0xFFFF_FFFF, // NaN (all bits)
        0xFFC0_0000, // -inf
        0x7F80_0001, // signaling NaN
        0x0000_0001, // smallest denormal
        0x8000_0001, // -denormal
    ];
    // 4 KiB: hostile words repeated + an LCG byte stream (deterministic).
    let mut payload = Vec::with_capacity(4096);
    let mut state = 0x1234_5678u32;
    while payload.len() < 4096 {
        if payload.len() % 64 == 0 {
            payload.extend_from_slice(&words[(payload.len() / 64) % words.len()].to_le_bytes());
        } else {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.push((state >> 24) as u8);
        }
    }
    let src = dev.create_buffer(BufferDesc::new(4096, usage).unwrap()).unwrap();
    let dst = dev.create_buffer(BufferDesc::new(4096, usage).unwrap()).unwrap();
    dev.backend().write_buffer(src, 0, &payload).unwrap();

    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer(dst, 0, src, 0, 4096)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; 4096];
    dev.backend().read_buffer(dst, 0, &mut out).unwrap();
    assert_eq!(out, payload, "hostile-pattern GPU copy is not bit-exact");
    assert_eq!(
        agx.gpu_copy_count(),
        before + 1,
        "the hostile-pattern copy did not take the GPU path"
    );
}

#[test]
fn agx_backend_gpu_copy_large_windowed() {
    // A 200 KiB copy spans both scratch windows: 120 chunks (120 KiB) in
    // region #2, 80 chunks in region #20 — 200 dispatches of 256 threads.
    // Float-safe payload (the add kernel is bit-exact only for normal
    // floats; unsafe patterns fall back to the host by design).
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let size = 200 * 1024u64;
    let src = dev.create_buffer(BufferDesc::new(size, usage).unwrap()).unwrap();
    let dst = dev.create_buffer(BufferDesc::new(size, usage).unwrap()).unwrap();
    let payload: Vec<u8> = (0..size / 4)
        .flat_map(|i| (i as f32 % 251.0).to_le_bytes())
        .collect();
    dev.backend().write_buffer(src, 0, &payload).unwrap();

    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer(dst, 0, src, 0, size)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; size as usize];
    dev.backend().read_buffer(dst, 0, &mut out).unwrap();
    assert_eq!(out, payload, "200 KiB windowed GPU copy mismatch");
    assert_eq!(
        agx.gpu_copy_count(),
        before + 1,
        "the 200 KiB copy did not take the GPU path"
    );
}

#[test]
fn agx_backend_gpu_copy_w2_inserted_window() {
    // A 264 KiB copy exhausts windows 0+1 (27 chunks = 216 KiB) and spills
    // into the step-32 inserted region (window 2): 6 more 8 KiB chunks.
    // The inserted region carries the authored binding table
    // (install_authored_table + content-reference relink) — this proves
    // the fresh-resource bindability path end to end THROUGH the backend.
    // Float-safe payload (the add kernel is bit-exact only for normal
    // floats; unsafe patterns fall back to the host by design).
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let size = 264 * 1024u64;
    let src = dev.create_buffer(BufferDesc::new(size, usage).unwrap()).unwrap();
    let dst = dev.create_buffer(BufferDesc::new(size, usage).unwrap()).unwrap();
    let payload: Vec<u8> = (0..size / 4)
        .flat_map(|i| (i as f32 % 251.0).to_le_bytes())
        .collect();
    dev.backend().write_buffer(src, 0, &payload).unwrap();

    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer(dst, 0, src, 0, size)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; size as usize];
    dev.backend().read_buffer(dst, 0, &mut out).unwrap();
    assert_eq!(out, payload, "264 KiB W2 GPU copy mismatch");
    assert_eq!(
        agx.gpu_copy_count(),
        before + 1,
        "the 264 KiB copy did not take the GPU path (W2 window broken?)"
    );
}

#[test]
fn agx_backend_gpu_fill_path() {
    // A 128 KiB fill (the full proof dispatch: 32768 threads, dst at
    // region20+0) with a hostile pattern (-0.0): the GPU proof path runs
    // the transplanted m6_fill kernel (counter increments) and the BO
    // result is bit-exact. The fill session is separate from the copy
    // session (its stream #23 transplant cannot serve copies).
    let agx = Arc::new(backend());
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let size = 128 * 1024u64;
    let buf = dev.create_buffer(BufferDesc::new(size, usage).unwrap()).unwrap();

    let before = agx.gpu_fill_count();
    dev.submit_with(|list| {
        list.fill_buffer(buf, 0, 0x8000_0000, size)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; size as usize];
    dev.backend().read_buffer(buf, 0, &mut out).unwrap();
    assert!(
        out.chunks(4).all(|w| w == [0x00, 0x00, 0x00, 0x80]),
        "fill is not bit-exact (-0.0 pattern)"
    );
    assert_eq!(
        agx.gpu_fill_count(),
        before + 1,
        "the GPU fill proof did not run (fill session?)"
    );

    // A second fill with a different pattern on the SAME session (the
    // stream transplant is persistent; per-dispatch patches re-apply).
    let before2 = agx.gpu_fill_count();
    dev.submit_with(|list| {
        list.fill_buffer(buf, 0, 0xDEAD_BEEFu32, 4096)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out2 = vec![0u8; 4096];
    dev.backend().read_buffer(buf, 0, &mut out2).unwrap();
    assert!(
        out2.chunks(4).all(|w| w == 0xDEAD_BEEF_u32.to_le_bytes()),
        "second fill is not bit-exact"
    );
    assert_eq!(agx.gpu_fill_count(), before2 + 1);
}

#[test]
fn agx_backend_gpu_copy_large() {
    // Large copies: 600 KiB, 1.2 MiB and 4 MiB (beyond the old 2.3 MiB
    // pool ceiling) — dst-slot reuse makes per-session capacity unbounded,
    // 64 KiB chunks keep the serial dispatch chain short. Arbitrary bytes —
    // the copy kernel is bit-exact for all patterns.
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let mut state = 0xDEAD_BEEFu32;
    let mut payload_of = |size: usize| -> Vec<u8> {
        let mut v = Vec::with_capacity(size);
        while v.len() < size {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            v.extend_from_slice(&state.to_le_bytes());
        }
        v.truncate(size);
        v
    };

    for size in [600 * 1024usize, 1200 * 1024, 4 * 1024 * 1024] {
        let src = dev.create_buffer(BufferDesc::new(size as u64, usage).unwrap()).unwrap();
        let dst = dev.create_buffer(BufferDesc::new(size as u64, usage).unwrap()).unwrap();
        let payload = payload_of(size);
        dev.backend().write_buffer(src, 0, &payload).unwrap();

        let before = agx.gpu_copy_count();
        dev.submit_with(|list| {
            list.copy_buffer(dst, 0, src, 0, size as u64)?;
            list.barrier(dxd_core::Barrier::All);
            Ok(())
        })
        .unwrap();
        let mut out = vec![0u8; size];
        dev.backend().read_buffer(dst, 0, &mut out).unwrap();
        assert_eq!(out, payload, "{size} B large GPU copy mismatch");
        assert_eq!(
            agx.gpu_copy_count(),
            before + 1,
            "{size} B copy did not take the GPU path (large-copy path?)"
        );
    }
}

#[test]
fn agx_backend_host_copy_default() {
    // The product default: buffer copies go through host memcpy (fast,
    // ~17x the GPU path per host_copy_bench, still direct-to-GPU — the
    // data lands in the BO's GPU memory), NOT the chunked GPU dispatch
    // path. The GPU counter stays flat; the result is bit-exact. The GPU
    // proof path remains available via set_gpu_copy_first (the tests
    // above) and stays the texture-copy/fill default.
    let agx = Arc::new(backend());
    let dev = Device::new(agx.clone()).unwrap();
    let usage = BufferUsage::host();
    let size = 256 * 1024usize;
    let src = dev
        .create_buffer(BufferDesc::new(size as u64, usage).unwrap())
        .unwrap();
    let dst = dev
        .create_buffer(BufferDesc::new(size as u64, usage).unwrap())
        .unwrap();
    let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    dev.backend().write_buffer(src, 0, &payload).unwrap();

    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer(dst, 0, src, 0, size as u64)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; size];
    dev.backend().read_buffer(dst, 0, &mut out).unwrap();
    assert_eq!(out, payload, "host-default copy mismatch");
    assert_eq!(
        agx.gpu_copy_count(),
        before,
        "the default copy path must be host memcpy (GPU counter flat)"
    );
}

#[test]
fn agx_texture_copy_round_trip() {
    // BO-backed textures: buffer -> texture -> buffer round-trip,
    // bit-exact. The GPU proof path (transplanted copy kernel) runs
    // inside gpu_copy with host fallback; texture_gpu_address returns
    // the real BO GPU VA.
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let tdesc = TextureDesc {
        width: 64,
        height: 64,
        format: TextureFormat::R8G8B8A8Unorm,
        usage: TextureUsage::storage(),
    };
    let tex = dev.create_texture(tdesc).unwrap();
    let taddr = dev.backend().texture_gpu_address(tex).unwrap();
    assert_ne!(taddr, 0, "texture GPU address must be a real BO VA");

    let size = tdesc.byte_size();
    let bufa = dev.create_buffer(BufferDesc::new(size, BufferUsage::host()).unwrap()).unwrap();
    let bufb = dev.create_buffer(BufferDesc::new(size, BufferUsage::host()).unwrap()).unwrap();
    let payload: Vec<u8> = (0..size as usize).map(|i| (i % 251) as u8).collect();
    dev.backend().write_buffer(bufa, 0, &payload).unwrap();

    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer_to_texture(bufa, 0, tex);
        list.barrier(dxd_core::Barrier::All);
        list.copy_texture_to_buffer(tex, bufb, 0);
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; size as usize];
    dev.backend().read_buffer(bufb, 0, &mut out).unwrap();
    assert_eq!(out, payload, "texture copy round-trip mismatch");
    assert!(
        agx.gpu_copy_count() >= before + 1,
        "the GPU proof path did not run for texture copies"
    );

    // Usage validation: a texture WITHOUT copy_dst must reject the
    // buffer->texture direction (mirrors the mock's rules).
    let tdesc_ro = TextureDesc {
        usage: TextureUsage {
            copy_dst: false,
            ..TextureUsage::storage()
        },
        ..tdesc
    };
    let tex_ro = dev.create_texture(tdesc_ro).unwrap();
    let err = dev.submit_with(|list| {
        list.copy_buffer_to_texture(bufa, 0, tex_ro);
        Ok(())
    });
    assert!(err.is_err(), "copy_dst-less texture must reject buffer->texture");

    dev.backend().destroy_texture(tex).unwrap();
    assert!(dev.backend().texture_gpu_address(tex).is_err());
}

#[test]
fn agx_texture_to_texture_copy() {
    // CopyTextureToTexture: buffer -> texture A -> texture B -> buffer,
    // bit-exact; the tex->tex leg runs the same gpu_copy proof path.
    let agx = Arc::new(backend());
    agx.set_gpu_copy_first(true); // GPU proof path (host memcpy is the default)
    let dev = Device::new(agx.clone()).unwrap();
    let tdesc =
        TextureDesc::new(64, 64, TextureFormat::R8G8B8A8Unorm, TextureUsage::storage()).unwrap();
    let tex_a = dev.create_texture(tdesc).unwrap();
    let tex_b = dev.create_texture(tdesc).unwrap();
    let size = tdesc.byte_size();
    let bufa = dev
        .create_buffer(BufferDesc::new(size, BufferUsage::host()).unwrap())
        .unwrap();
    let bufb = dev
        .create_buffer(BufferDesc::new(size, BufferUsage::host()).unwrap())
        .unwrap();
    let payload: Vec<u8> = (0..size as usize).map(|i| (i % 253) as u8).collect();
    dev.backend().write_buffer(bufa, 0, &payload).unwrap();

    let before = agx.gpu_copy_count();
    dev.submit_with(|list| {
        list.copy_buffer_to_texture(bufa, 0, tex_a);
        list.copy_texture_to_texture(tex_b, tex_a);
        list.copy_texture_to_buffer(tex_b, bufb, 0);
        Ok(())
    })
    .unwrap();
    let mut out = vec![0u8; size as usize];
    dev.backend().read_buffer(bufb, 0, &mut out).unwrap();
    assert_eq!(out, payload, "texture->texture copy mismatch");
    assert!(
        agx.gpu_copy_count() >= before + 2,
        "both copy legs must run the GPU proof path"
    );

    // Size mismatch: submit fails validation; tex_b stays untouched.
    let small = dev
        .create_texture(
            TextureDesc::new(2, 2, TextureFormat::R8G8B8A8Unorm, TextureUsage::storage()).unwrap(),
        )
        .unwrap();
    let err = dev.submit_with(|list| {
        list.copy_texture_to_texture(small, tex_a);
        Ok(())
    });
    assert!(err.is_err(), "mismatched texture sizes must fail validation");

    dev.backend().destroy_texture(tex_a).unwrap();
    dev.backend().destroy_texture(tex_b).unwrap();
    dev.backend().destroy_texture(small).unwrap();
}

#[test]
fn agx_compute_spine_shapes() {
    // shader storage + pipeline validation + fence timeline (the F0 spine's
    // backend-level pieces; dispatch execution lands with CDM streams)
    let b = backend();
    let shader = b
        .create_shader(
            dxd_core::ShaderStage::Compute,
            dxd_core::ShaderSource::Dxil(&[0xd6, 0xa3, 0xf8, 0x5c]),
        )
        .unwrap();
    assert!(b
        .create_shader(dxd_core::ShaderStage::Compute, dxd_core::ShaderSource::Dxil(&[]))
        .is_err());

    let layout = b
        .create_descriptor_set_layout(&dxd_core::DescriptorSetLayout::new(vec![]).unwrap())
        .unwrap();
    let pso = b
        .create_pipeline(&dxd_core::PipelineDesc {
            kind: dxd_core::PipelineKind::Compute { shader },
            layout,
        })
        .unwrap();
    // wrong-stage shaders are rejected
    let vs = b
        .create_shader(
            dxd_core::ShaderStage::Vertex,
            dxd_core::ShaderSource::Dxbc(&[1, 2, 3, 4]),
        )
        .unwrap();
    assert!(b
        .create_pipeline(&dxd_core::PipelineDesc {
            kind: dxd_core::PipelineKind::Compute { shader: vs },
            layout,
        })
        .is_err());

    let fence = b.create_fence(0).unwrap();
    assert_eq!(b.poll_fence(fence).unwrap(), 0);
    b.destroy_pipeline(pso).unwrap();
    b.destroy_fence(fence).unwrap();
}
