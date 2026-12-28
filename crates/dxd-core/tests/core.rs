use std::sync::Arc;

use dxd_core::{
    Backend, BindingKind, BlendState, BufferDesc, BufferUsage, Command, CommandList, CompareOp,
    CullMode, DepthStencilState, DescriptorBinding, DescriptorSetLayout, DescriptorSlot, Device,
    Error, FillMode, GraphicsPipelineDesc, GraphicsPipelineState, InputClassification,
    MockBackend, PipelineDesc, PipelineKind, PrimitiveTopologyType, RasterizerState, ScissorRect,
    ShaderSource, ShaderStage, TextureDesc, TextureFormat, TextureUsage, VertexInputElement,
    VertexInputFormat, Viewport,
};

fn device() -> (Device, Arc<MockBackend>) {
    let backend = Arc::new(MockBackend::new());
    let device = Device::new(backend.clone()).expect("device");
    (device, backend)
}

/// An empty layout: pipelines and sets that bind no resources use it.
fn empty_layout(dev: &Device) -> dxd_core::DescriptorSetLayoutId {
    dev.create_descriptor_set_layout(DescriptorSetLayout { slots: vec![] })
        .unwrap()
}

#[test]
fn copy_buffer_round_trip_through_host_memory() {
    let (dev, backend) = device();
    let usage = BufferUsage::host();
    let src = dev
        .create_buffer(BufferDesc::new(16, usage).unwrap())
        .unwrap();
    let dst = dev
        .create_buffer(BufferDesc::new(16, usage).unwrap())
        .unwrap();
    backend.write_buffer(src, 4, b"dxdirect").unwrap();

    let value = dev
        .submit_with(|list| {
            list.copy_buffer(dst, 8, src, 4, 8)?;
            list.barrier(dxd_core::Barrier::All);
            list.copy_buffer(src, 0, dst, 8, 4)
        })
        .unwrap();
    assert_eq!(value, 1);

    let queue = dev.queue();
    assert_eq!(queue.poll().unwrap(), 1);
    queue.wait(value).unwrap();
    assert_eq!(queue.wait_idle().unwrap(), 1);

    let mut out = [0u8; 8];
    backend.read_buffer(dst, 8, &mut out).unwrap();
    assert_eq!(&out, b"dxdirect");
    let mut head = [0u8; 4];
    backend.read_buffer(src, 0, &mut head).unwrap();
    assert_eq!(&head, b"dxdi");
}

#[test]
fn fill_buffer_writes_pattern_repeated() {
    let (dev, backend) = device();
    let usage = BufferUsage::host();
    let buf = dev
        .create_buffer(BufferDesc::new(32, usage).unwrap())
        .unwrap();
    // Pre-fill with a known pattern so the fill's range is observable.
    backend.write_buffer(buf, 0, &[0xAAu8; 32]).unwrap();

    dev.submit_with(|list| {
        list.fill_buffer(buf, 4, 0x8000_0000, 16)?;
        list.barrier(dxd_core::Barrier::All);
        Ok(())
    })
    .unwrap();
    let queue = dev.queue();
    queue.wait(queue.poll().unwrap()).unwrap();

    let mut out = [0u8; 32];
    backend.read_buffer(buf, 0, &mut out).unwrap();
    // Untouched head/tail.
    assert_eq!(out[0..4], [0xAA; 4]);
    assert_eq!(out[20..24], [0xAA; 4]);
    // The filled range: -0.0 (LE 00 00 00 80) repeated, 4 words.
    for w in 0..4 {
        assert_eq!(
            out[4 + w * 4..8 + w * 4],
            [0x00, 0x00, 0x00, 0x80],
            "word {w} of the fill range"
        );
    }
}

#[test]
fn submissions_are_ordered_by_timeline_value() {
    let (dev, backend) = device();
    let queue = dev.queue();
    assert_eq!(queue.submit(&[]).unwrap(), 1);
    assert_eq!(queue.submit_after(&[], Some(1)).unwrap(), 2);
    assert_eq!(
        queue.submit_after(&[], Some(2)),
        Ok(3),
        "waiting on the newest completed value is valid"
    );
    assert_eq!(queue.submit_after(&[], Some(3)).unwrap(), 4);
    assert_eq!(
        queue.submit_after(&[], Some(5)),
        Err(Error::InvalidArgument(
            "wait value is not an earlier submission"
        ))
    );
    assert_eq!(
        queue.submit_after(&[], Some(0)),
        Err(Error::InvalidArgument("wait value must be non-zero"))
    );
    assert_eq!(queue.poll().unwrap(), 4);
    let recorded = backend.recorded_submissions();
    assert_eq!(recorded.len(), 4);
    assert_eq!(recorded[1].wait.unwrap().value, 1);
    assert_eq!(recorded[2].signal.unwrap().value, 3);
    assert_eq!(recorded[3].signal.unwrap().value, 4);
}

#[test]
fn pipeline_creation_checks_shader_stages() {
    let (dev, _) = device();
    let compute = dev
        .create_shader(ShaderStage::Compute, ShaderSource::SpirV(&[1, 2, 3]))
        .unwrap();
    let vertex = dev
        .create_shader(ShaderStage::Vertex, ShaderSource::Dxbc(&[4, 5, 6]))
        .unwrap();
    let pixel = dev
        .create_shader(ShaderStage::Pixel, ShaderSource::Dxil(&[7, 8, 9]))
        .unwrap();

    let layout = empty_layout(&dev);
    let compute_pipeline = dev
        .create_pipeline(PipelineDesc {
            kind: PipelineKind::Compute { shader: compute },
            layout,
        })
        .unwrap();
    assert!(
        dev.create_pipeline(PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex: compute,
                pixel: None
            },
            layout,
        })
        .is_err()
    );
    let graphics_pipeline = dev
        .create_pipeline(PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex,
                pixel: Some(pixel),
            },
            layout,
        })
        .unwrap();

    let v = dev
        .submit_with(|list| {
            list.set_pipeline(graphics_pipeline);
            list.draw(3, 1, 0, 0)
        })
        .unwrap();
    assert_eq!(v, 1);
    assert_eq!(dev.queue().poll().unwrap(), 1);

    let dispatch = dev.submit_with(|list| {
        list.set_pipeline(compute_pipeline);
        list.dispatch(1, 1, 1)
    });
    assert_eq!(dispatch, Ok(2));
    let wrong_kind = dev.submit_with(|list| {
        list.set_pipeline(graphics_pipeline);
        list.dispatch(1, 1, 1)
    });
    assert_eq!(
        wrong_kind,
        Err(Error::InvalidArgument(
            "dispatch requires a compute pipeline"
        ))
    );
}

#[test]
fn failed_submission_does_not_consume_a_timeline_value() {
    let (dev, backend) = device();
    let host = dev
        .create_buffer(BufferDesc::new(16, BufferUsage::host()).unwrap())
        .unwrap();
    let storage = dev
        .create_buffer(BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    // dst is 16 bytes; offset 12 + size 8 is out of bounds.
    let result = dev.submit_with(|list| list.copy_buffer(storage, 12, host, 0, 8));
    assert_eq!(result, Err(Error::InvalidArgument("range out of bounds")));
    assert_eq!(dev.queue().poll().unwrap(), 0);
    let next = dev.submit_with(|list| list.copy_buffer(storage, 0, host, 0, 8));
    assert_eq!(next, Ok(1));
    assert_eq!(dev.queue().poll().unwrap(), 1);
    assert_eq!(backend.recorded_submissions().len(), 1);
}

#[test]
fn buffer_mapping_exposes_host_memory() {
    let (dev, backend) = device();
    let usage = BufferUsage::host();
    let id = dev.create_buffer(BufferDesc::new(16, usage).unwrap()).unwrap();
    backend.write_buffer(id, 4, b"dxdirect").unwrap();

    /* The mapping sees exactly what write_buffer wrote. */
    let ptr = backend.map_buffer(id, 0, 16).unwrap();
    let expected: [u8; 12] = [0, 0, 0, 0, b'd', b'x', b'd', b'i', b'r', b'e', b'c', b't'];
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr, 12) }, &expected);

    /* Writes through the mapping are visible to read_buffer. */
    unsafe { ptr.write(0xFF) };
    let mut byte = [0u8; 1];
    backend.read_buffer(id, 0, &mut byte).unwrap();
    assert_eq!(byte, [0xFF]);
    backend.unmap_buffer(id).unwrap();

    /* Mapping at an offset lands mid-buffer. */
    let ptr2 = backend.map_buffer(id, 4, 4).unwrap();
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr2, 4) }, b"dxdi");
    backend.unmap_buffer(id).unwrap();

    /* Out-of-range and non-host-visible mappings are rejected, not UB. */
    assert!(matches!(
        backend.map_buffer(id, 12, 8),
        Err(Error::InvalidArgument("range out of bounds"))
    ));
    let storage = dev
        .create_buffer(BufferDesc::new(8, BufferUsage::storage()).unwrap())
        .unwrap();
    assert!(matches!(
        backend.map_buffer(storage, 0, 8),
        Err(Error::InvalidArgument("buffer is not host visible"))
    ));
}

#[test]
fn mock_gpu_addresses_are_deterministic_and_validated() {
    let (dev, backend) = device();
    let usage = BufferUsage::host();
    let a = dev.create_buffer(BufferDesc::new(16, usage).unwrap()).unwrap();
    let b = dev.create_buffer(BufferDesc::new(16, usage).unwrap()).unwrap();

    let va_a = backend.buffer_gpu_address(a).unwrap();
    let va_b = backend.buffer_gpu_address(b).unwrap();
    assert_ne!(va_a, 0);
    assert_ne!(va_a, va_b);
    assert_eq!(va_a, backend.buffer_gpu_address(a).unwrap()); /* stable */
    assert!(va_a >= (1u64 << 40)); /* region-B-style address class */

    let texture = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color()).unwrap(),
        )
        .unwrap();
    assert_ne!(backend.texture_gpu_address(texture).unwrap(), 0);

    assert!(matches!(
        backend.buffer_gpu_address(dxd_core::BufferId(0xDEAD)),
        Err(Error::InvalidArgument("unknown buffer"))
    ));
    assert!(matches!(
        backend.texture_gpu_address(dxd_core::TextureId(0xDEAD)),
        Err(Error::InvalidArgument("unknown texture"))
    ));
}

#[test]
fn host_visibility_and_device_lost_are_enforced() {
    let (dev, backend) = device();
    let storage = dev
        .create_buffer(BufferDesc::new(8, BufferUsage::storage()).unwrap())
        .unwrap();
    let mut byte = [0u8; 1];
    assert_eq!(
        backend.read_buffer(storage, 0, &mut byte),
        Err(Error::InvalidArgument("buffer is not host visible"))
    );

    backend.lose_device();
    assert_eq!(
        dev.create_buffer(BufferDesc::new(8, BufferUsage::host()).unwrap()),
        Err(Error::DeviceLost)
    );
    assert_eq!(dev.queue().submit(&[]), Err(Error::DeviceLost));
}

#[test]
fn texture_copy_round_trip_between_buffer_and_texture() {
    let (dev, backend) = device();
    let host = dev
        .create_buffer(BufferDesc::new(64, BufferUsage::host()).unwrap())
        .unwrap();
    // 128 bytes, host-visible: the texture (64 B) lands at offset 8 and is
    // read back from the host.
    let readback = dev
        .create_buffer(BufferDesc::new(128, BufferUsage::host()).unwrap())
        .unwrap();
    let texture = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color())
                .unwrap(),
        )
        .unwrap();

    let pattern: Vec<u8> = (0..64u8).collect();
    backend.write_buffer(host, 0, &pattern).unwrap();

    dev.submit_with(|list| {
        list.copy_buffer_to_texture(host, 0, texture);
        list.copy_texture_to_buffer(texture, readback, 8);
        Ok(())
    })
    .unwrap();

    let tex_bytes = backend.texture_bytes(texture).unwrap();
    assert_eq!(tex_bytes.len(), 4 * 4 * 4);
    assert_eq!(&tex_bytes[..16], &pattern[..16]);

    let mut out = [0u8; 16];
    backend.read_buffer(readback, 8, &mut out).unwrap();
    assert_eq!(&out, &pattern[..16]);
}

#[test]
fn texture_copy_texture_to_texture_round_trip() {
    let (dev, backend) = device();
    let host = dev
        .create_buffer(BufferDesc::new(64, BufferUsage::host()).unwrap())
        .unwrap();
    let src = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color())
                .unwrap(),
        )
        .unwrap();
    let dst = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color())
                .unwrap(),
        )
        .unwrap();

    let pattern: Vec<u8> = (0..64u8).collect();
    backend.write_buffer(host, 0, &pattern).unwrap();

    dev.submit_with(|list| {
        list.copy_buffer_to_texture(host, 0, src);
        list.copy_texture_to_texture(dst, src);
        Ok(())
    })
    .unwrap();

    let src_bytes = backend.texture_bytes(src).unwrap();
    let dst_bytes = backend.texture_bytes(dst).unwrap();
    assert_eq!(dst_bytes, src_bytes);
    assert_eq!(&dst_bytes[..], &pattern[..]);

    // Size mismatch is a validation error (submit fails, nothing moves).
    let small = dev
        .create_texture(
            TextureDesc::new(2, 2, TextureFormat::R8G8B8A8Unorm, TextureUsage::color())
                .unwrap(),
        )
        .unwrap();
    let err = dev.submit_with(|list| {
        list.copy_texture_to_texture(small, src);
        Ok(())
    });
    assert!(err.is_err(), "mismatched texture sizes must fail validation");
    assert_eq!(backend.texture_bytes(small).unwrap(), vec![0u8; 16]);
}

#[test]
fn texture_copy_validates_usage_and_bounds() {
    let (dev, _) = device();
    // Host-only texture usage lacks copy_dst.
    let texture = dev
        .create_texture(
            TextureDesc::new(
                2,
                2,
                TextureFormat::R8G8B8A8Unorm,
                TextureUsage {
                    copy_src: false,
                    copy_dst: false,
                    shader_read: true,
                    shader_write: false,
                    render_target: false,
                },
            )
            .unwrap(),
        )
        .unwrap();
    let host = dev
        .create_buffer(BufferDesc::new(16, BufferUsage::host()).unwrap())
        .unwrap();
    let result = dev.submit_with(|list| {
        list.copy_buffer_to_texture(host, 0, texture);
        Ok(())
    });
    assert_eq!(
        result,
        Err(Error::InvalidArgument("texture lacks copy_dst usage"))
    );
    assert_eq!(TextureDesc::new(0, 4, TextureFormat::D32Float, TextureUsage::color()),
               Err(Error::InvalidArgument("texture dimensions must be non-zero")));
}

#[test]
fn descriptor_sets_validate_slots_kinds_and_resources() {
    let (dev, _) = device();
    let buffer = dev
        .create_buffer(BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    let texture = dev
        .create_texture(
            TextureDesc::new(2, 2, TextureFormat::R8G8B8A8Unorm, TextureUsage::color())
                .unwrap(),
        )
        .unwrap();
    let layout = dev
        .create_descriptor_set_layout(DescriptorSetLayout {
            slots: vec![
                DescriptorSlot {
                    index: 0,
                    kind: BindingKind::Buffer,
                },
                DescriptorSlot {
                    index: 1,
                    kind: BindingKind::Texture,
                },
            ],
        })
        .unwrap();

    // Wrong kind for slot 0.
    assert_eq!(
        dev.create_descriptor_set(
            layout,
            &[DescriptorBinding::Texture {
                slot: 0,
                texture
            }]
        ),
        Err(Error::InvalidArgument(
            "descriptor binding kind does not match the layout slot"
        ))
    );
    // Slot not in the layout.
    assert_eq!(
        dev.create_descriptor_set(
            layout,
            &[DescriptorBinding::Buffer {
                slot: 7,
                buffer
            }]
        ),
        Err(Error::InvalidArgument(
            "descriptor binding slot is not in the layout"
        ))
    );
    // Missing resource.
    let missing = dev
        .create_buffer(BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    dev.destroy_buffer(missing).unwrap();
    assert_eq!(
        dev.create_descriptor_set(
            layout,
            &[DescriptorBinding::Buffer {
                slot: 0,
                buffer: missing
            }]
        ),
        Err(Error::InvalidArgument(
            "descriptor binding references a missing resource"
        ))
    );
    // Unknown layout.
    assert_eq!(
        dev.create_descriptor_set(
            dxd_core::DescriptorSetLayoutId(0x9999),
            &[DescriptorBinding::Buffer { slot: 0, buffer }]
        ),
        Err(Error::InvalidArgument(
            "descriptor set layout missing"
        ))
    );

    let set = dev
        .create_descriptor_set(
            layout,
            &[
                DescriptorBinding::Buffer { slot: 0, buffer },
                DescriptorBinding::Texture { slot: 1, texture },
            ],
        )
        .unwrap();
    dev.destroy_descriptor_set(set).unwrap();
    assert_eq!(
        dev.destroy_descriptor_set(set),
        Err(Error::InvalidArgument("unknown descriptor set"))
    );
}

#[test]
fn pipelines_require_a_layout_and_bindings_must_match() {
    let (dev, _) = device();
    let compute = dev
        .create_shader(ShaderStage::Compute, ShaderSource::SpirV(&[9]))
        .unwrap();
    let vertex = dev
        .create_shader(ShaderStage::Vertex, ShaderSource::Dxbc(&[9]))
        .unwrap();

    // A pipeline cannot reference a layout that does not exist.
    assert_eq!(
        dev.create_pipeline(PipelineDesc {
            kind: PipelineKind::Compute { shader: compute },
            layout: dxd_core::DescriptorSetLayoutId(0x7777),
        }),
        Err(Error::InvalidArgument(
            "pipeline descriptor layout missing"
        ))
    );

    let buffer_layout = dev
        .create_descriptor_set_layout(DescriptorSetLayout {
            slots: vec![DescriptorSlot {
                index: 0,
                kind: BindingKind::Buffer,
            }],
        })
        .unwrap();
    let other_layout = empty_layout(&dev);

    let buffer = dev
        .create_buffer(BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    let set = dev
        .create_descriptor_set(
            buffer_layout,
            &[DescriptorBinding::Buffer { slot: 0, buffer }],
        )
        .unwrap();

    let pipeline = dev
        .create_pipeline(PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex,
                pixel: None,
            },
            layout: other_layout,
        })
        .unwrap();

    // Binding a set whose layout differs from the drawing pipeline's layout
    // fails at submission time.
    let result = dev.submit_with(|list| {
        list.set_pipeline(pipeline);
        list.bind_descriptor_set(set);
        list.draw(3, 1, 0, 0)
    });
    assert_eq!(
        result,
        Err(Error::InvalidArgument(
            "descriptor set layout does not match the drawing pipeline"
        ))
    );

    // A set matching the pipeline layout records fine.
    let matching = dev
        .create_descriptor_set(
            other_layout,
            &[], // empty set for the empty layout
        )
        .unwrap();
    let ok = dev.submit_with(|list| {
        list.set_pipeline(pipeline);
        list.bind_descriptor_set(matching);
        list.draw(3, 1, 0, 0)
    });
    assert_eq!(ok, Ok(1));
}

#[test]
fn zero_sized_buffer_or_shader_or_texture_is_rejected() {
    let (dev, _) = device();
    assert_eq!(
        BufferDesc::new(0, BufferUsage::host()),
        Err(Error::InvalidArgument("buffer size must be non-zero"))
    );
    assert_eq!(
        dev.create_shader(ShaderStage::Pixel, ShaderSource::SpirV(&[])),
        Err(Error::InvalidArgument("shader bytecode is empty"))
    );
    let mut list = CommandList::new();
    assert_eq!(
        list.dispatch(1, 1, 1),
        Err(Error::InvalidArgument("dispatch without a bound pipeline"))
    );
}

#[test]
fn fence_signal_wait_and_completed_value() {
    let (dev, _backend) = device();

    /* An unsignaled fence is trivially complete at its initial value. */
    let mut fence = dev.create_fence(0).unwrap();
    assert_eq!(dev.fence_value(&mut fence).unwrap(), 0);
    dev.wait_fence(&mut fence).unwrap();
    let seeded = dev.create_fence(5).unwrap();
    let mut seeded = seeded;
    assert_eq!(dev.fence_value(&mut seeded).unwrap(), 5);

    /* The F0 path end to end: compute dispatch -> signal -> wait -> value. */
    let compute = dev
        .create_shader(ShaderStage::Compute, ShaderSource::SpirV(&[1, 2, 3]))
        .unwrap();
    let pipeline = dev
        .create_pipeline(PipelineDesc {
            kind: PipelineKind::Compute { shader: compute },
            layout: empty_layout(&dev),
        })
        .unwrap();
    let mut list = CommandList::new();
    list.set_pipeline(pipeline);
    list.dispatch(1, 1, 1).unwrap();
    let commands = list.finish().unwrap();

    let value = dev.signal_fence(&commands, &mut fence).unwrap();
    assert_eq!(value, 1);
    dev.wait_fence(&mut fence).unwrap();
    assert_eq!(dev.fence_value(&mut fence).unwrap(), 1);

    /* Re-signal advances the pending value (monotonic timeline usage). */
    let value2 = dev.signal_fence(&[], &mut fence).unwrap();
    assert_eq!(value2, 2);
    dev.wait_fence(&mut fence).unwrap();
    assert_eq!(dev.fence_value(&mut fence).unwrap(), 2);

    /* bind_fence attaches an existing timeline value without submitting
     * (the queue->Signal shape). */
    let mut bound = dev.create_fence(0).unwrap();
    dev.bind_fence(&mut bound, 2).unwrap();
    dev.wait_fence(&mut bound).unwrap();
    assert_eq!(dev.fence_value(&mut bound).unwrap(), 2);
    /* Binding ahead of the timeline blocks until it is reached. */
    let mut future = dev.create_fence(0).unwrap();
    dev.bind_fence(&mut future, 3).unwrap();
    dev.queue().submit(&[]).unwrap();
    dev.wait_fence(&mut future).unwrap();
    assert_eq!(dev.fence_value(&mut future).unwrap(), 3);
}

#[test]
fn graphics_render_target_clear_and_indexed_draw() {
    let (dev, backend) = device();
    let vb = dev
        .create_buffer(BufferDesc::new(36, BufferUsage::host()).unwrap())
        .unwrap();
    let ib = dev
        .create_buffer(BufferDesc::new(8, BufferUsage::host()).unwrap())
        .unwrap();
    let host = dev
        .create_buffer(BufferDesc::new(64, BufferUsage::host()).unwrap())
        .unwrap();
    let color_rt = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color()).unwrap(),
        )
        .unwrap();
    let float_rt = dev
        .create_texture(
            TextureDesc::new(
                2,
                1,
                TextureFormat::R32G32B32A32Float,
                TextureUsage::color(),
            )
            .unwrap(),
        )
        .unwrap();
    let depth_rt = dev
        .create_texture(
            TextureDesc::new(2, 2, TextureFormat::D32Float, TextureUsage::color()).unwrap(),
        )
        .unwrap();
    let storage_tex = dev
        .create_texture(
            TextureDesc::new(2, 2, TextureFormat::R8G8B8A8Unorm, TextureUsage::storage()).unwrap(),
        )
        .unwrap();
    let vs = dev
        .create_shader(ShaderStage::Vertex, ShaderSource::Dxbc(&[1, 2, 3]))
        .unwrap();
    let ps = dev
        .create_shader(ShaderStage::Pixel, ShaderSource::Dxbc(&[4, 5, 6]))
        .unwrap();
    let layout = empty_layout(&dev);
    let pso = dev
        .create_pipeline(PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex: vs,
                pixel: Some(ps),
            },
            layout,
        })
        .unwrap();

    let value = dev
        .submit_with(|list| {
            list.set_pipeline(pso);
            list.bind_render_targets(&[color_rt, float_rt, depth_rt]);
            list.clear_render_target_view(color_rt, [0.25, 0.5, 0.75, 1.0]);
            list.clear_render_target_view(float_rt, [1.5, -2.0, 0.0, 0.5]);
            list.clear_render_target_view(depth_rt, [0.5, 0.0, 0.0, 0.0]);
            list.set_primitive_topology(4)?;
            list.bind_vertex_buffer(0, Some(vb), 0, 12)?;
            list.bind_index_buffer(Some(ib), 0, dxd_core::IndexFormat::U16);
            list.draw_indexed(3, 1, 0, 0, 0)?;
            list.draw(3, 1, 0, 0)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(value, 1);

    let rgba = backend.texture_bytes(color_rt).unwrap();
    assert_eq!(rgba.len(), 64);
    assert!(rgba.chunks_exact(4).all(|px| px == [64, 128, 191, 255]));

    let floats = backend.texture_bytes(float_rt).unwrap();
    let expected_floats: Vec<u8> = [1.5f32, -2.0, 0.0, 0.5, 1.5, -2.0, 0.0, 0.5]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    assert_eq!(floats, expected_floats);

    let depth = backend.texture_bytes(depth_rt).unwrap();
    let expected_depth: Vec<u8> = (0..4).flat_map(|_| 0.5f32.to_le_bytes()).collect();
    assert_eq!(depth, expected_depth);

    // A cleared render target round-trips through the staging copy path.
    dev.submit_with(|list| {
        list.copy_texture_to_buffer(color_rt, host, 0);
        Ok(())
    })
    .unwrap();
    let mut out = [0u8; 64];
    backend.read_buffer(host, 0, &mut out).unwrap();
    assert!(out.chunks_exact(4).all(|px| px == [64, 128, 191, 255]));

    // Draw-indexed requires a bound index buffer in this stream.
    assert_eq!(
        dev.submit_with(|list| {
            list.set_pipeline(pso);
            list.draw_indexed(3, 1, 0, 0, 0)
        }),
        Err(Error::InvalidArgument(
            "draw indexed requires a bound index buffer"
        ))
    );
    // Binding/clearing a non-render-target texture is rejected at submit.
    assert_eq!(
        dev.submit_with(|list| {
            list.bind_render_targets(&[storage_tex]);
            Ok(())
        }),
        Err(Error::InvalidArgument("texture lacks render_target usage"))
    );
    assert_eq!(
        dev.submit_with(|list| {
            list.clear_render_target_view(storage_tex, [1.0, 0.0, 0.0, 1.0]);
            Ok(())
        }),
        Err(Error::InvalidArgument("texture lacks render_target usage"))
    );
    // Vertex-buffer / topology validation happens at record time.
    let mut list = CommandList::new();
    assert_eq!(
        list.bind_vertex_buffer(0, Some(vb), 0, 0),
        Err(Error::InvalidArgument(
            "vertex buffer stride must be non-zero"
        ))
    );
    assert_eq!(
        list.bind_vertex_buffer(32, Some(vb), 0, 12),
        Err(Error::InvalidArgument("vertex buffer slot out of range"))
    );
    assert_eq!(
        list.set_primitive_topology(0),
        Err(Error::InvalidArgument("primitive topology is zero"))
    );
    // Reset discards recorded commands and pipeline state.
    list.set_pipeline(pso);
    list.set_primitive_topology(4).unwrap();
    assert_eq!(list.commands().len(), 1);
    list.reset();
    assert!(list.commands().is_empty());
    assert_eq!(
        list.draw(3, 1, 0, 0),
        Err(Error::InvalidArgument("draw without a bound pipeline"))
    );
}

#[test]
fn graphics_pipeline_lowering_state_and_viewport_commands() {
    let (dev, backend) = device();
    let vs = dev
        .create_shader(ShaderStage::Vertex, ShaderSource::Dxbc(&[1, 2, 3]))
        .unwrap();
    let ps = dev
        .create_shader(ShaderStage::Pixel, ShaderSource::Dxbc(&[4, 5, 6]))
        .unwrap();
    let layout = empty_layout(&dev);

    let state = GraphicsPipelineState {
        topology_type: PrimitiveTopologyType::Triangle,
        sample_count: 1,
        input_layout: vec![
            VertexInputElement {
                slot: 0,
                offset: 0,
                format: VertexInputFormat::Float32x3,
                classification: InputClassification::PerVertex,
                instance_step_rate: 0,
            },
            VertexInputElement {
                slot: 1,
                offset: 16,
                format: VertexInputFormat::Float32x4,
                classification: InputClassification::PerInstance,
                instance_step_rate: 1,
            },
        ],
        rasterizer: RasterizerState {
            fill_mode: FillMode::Solid,
            cull_mode: CullMode::Back,
            front_ccw: true,
            depth_clip: true,
        },
        blend: BlendState {
            alpha_to_coverage: false,
            blend_enable_mask: 0,
            write_mask: [0xF; 8],
        },
        depth_stencil: DepthStencilState {
            depth_enable: true,
            depth_write: true,
            depth_compare: CompareOp::LessEqual,
        },
        render_target_formats: vec![TextureFormat::R8G8B8A8Unorm, TextureFormat::R8G8B8A8Unorm],
        depth_format: Some(TextureFormat::D32Float),
    };
    let base = PipelineDesc {
        kind: PipelineKind::Graphics {
            vertex: vs,
            pixel: Some(ps),
        },
        layout,
    };
    let pso = dev
        .create_graphics_pipeline(GraphicsPipelineDesc {
            base,
            state: state.clone(),
        })
        .unwrap();
    assert_eq!(backend.graphics_pipeline_state(pso), Some(state.clone()));

    let rt0 = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color()).unwrap(),
        )
        .unwrap();
    let rt1 = dev
        .create_texture(
            TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color()).unwrap(),
        )
        .unwrap();
    let float_rt = dev
        .create_texture(
            TextureDesc::new(
                4,
                4,
                TextureFormat::R32G32B32A32Float,
                TextureUsage::color(),
            )
            .unwrap(),
        )
        .unwrap();

    // Full PSO: matching RT count and formats submit; viewports and scissor
    // rects are recorded as commands.
    let mut list = CommandList::new();
    list.set_viewports(&[
        Viewport::new(0.0, 0.0, 4.0, 4.0, 0.0, 1.0).unwrap(),
        Viewport::new(1.0, 1.0, 2.0, 2.0, 0.25, 0.75).unwrap(),
    ])
    .unwrap();
    list.set_scissor_rects(&[ScissorRect::new(0, 0, 4, 4).unwrap()])
        .unwrap();
    assert_eq!(
        list.commands()[0],
        Command::SetViewports {
            viewports: vec![
                Viewport::new(0.0, 0.0, 4.0, 4.0, 0.0, 1.0).unwrap(),
                Viewport::new(1.0, 1.0, 2.0, 2.0, 0.25, 0.75).unwrap(),
            ]
        }
    );
    let viewport = Viewport::new(-1.0, 0.5, 3.0, 2.5, 0.0, 1.0).unwrap();
    assert_eq!(viewport.x(), -1.0);
    assert_eq!(viewport.y(), 0.5);
    assert_eq!(viewport.width(), 3.0);
    assert_eq!(viewport.height(), 2.5);
    let rect = ScissorRect::new(1, 2, 3, 4).unwrap();
    assert_eq!((rect.left, rect.top, rect.right, rect.bottom), (1, 2, 3, 4));

    let mut commands = list.finish().unwrap();
    let mut submit = CommandList::new();
    submit.set_pipeline(pso);
    submit.bind_render_targets(&[rt0, rt1]);
    submit.set_primitive_topology(4).unwrap();
    submit.draw(3, 1, 0, 0).unwrap();
    commands.extend(submit.finish().unwrap());
    dev.queue().submit(&commands).unwrap();

    // Wrong render target count or format fails validation before execution.
    assert_eq!(
        dev.submit_with(|l| {
            l.set_pipeline(pso);
            l.bind_render_targets(&[rt0, float_rt]);
            l.draw(3, 1, 0, 0)
        }),
        Err(Error::InvalidArgument(
            "bound render target format does not match the graphics pipeline"
        ))
    );
    assert_eq!(
        dev.submit_with(|l| {
            l.set_pipeline(pso);
            l.bind_render_targets(&[rt0]);
            l.draw(3, 1, 0, 0)
        }),
        Err(Error::InvalidArgument(
            "bound render target count does not match the graphics pipeline"
        ))
    );

    // Legacy create_pipeline keeps working and carries no lowering state.
    let legacy = dev.create_pipeline(base).unwrap();
    assert_eq!(backend.graphics_pipeline_state(legacy), None);
    dev.submit_with(|l| {
        l.set_pipeline(legacy);
        l.bind_render_targets(&[float_rt]);
        l.draw(3, 1, 0, 0)
    })
    .unwrap();

    // State validation shared with the ABI layer.
    let bad = |mutate: &dyn Fn(&mut GraphicsPipelineState)| {
        let mut candidate = state.clone();
        mutate(&mut candidate);
        dev.create_graphics_pipeline(GraphicsPipelineDesc {
            base,
            state: candidate,
        })
    };
    assert_eq!(
        bad(&|s| s.sample_count = 3),
        Err(Error::InvalidArgument(
            "sample count must be 1, 2, 4, 8, or 16"
        ))
    );
    assert_eq!(
        bad(&|s| s.input_layout[0].instance_step_rate = 1),
        Err(Error::InvalidArgument(
            "per-vertex input element must have zero instance step rate"
        ))
    );
    assert_eq!(
        bad(&|s| s.input_layout[1].instance_step_rate = 0x1000),
        Err(Error::InvalidArgument("instance step rate out of range"))
    );
    assert_eq!(
        bad(&|s| s.input_layout[0].slot = 32),
        Err(Error::InvalidArgument("vertex input slot out of range"))
    );
    assert_eq!(
        bad(&|s| s.input_layout = vec![s.input_layout[0]; 33]),
        Err(Error::InvalidArgument("too many vertex input elements"))
    );
    assert_eq!(
        bad(&|s| s.render_target_formats = vec![TextureFormat::R8G8B8A8Unorm; 9]),
        Err(Error::InvalidArgument("too many render target formats"))
    );
    assert_eq!(
        bad(&|s| s.render_target_formats[0] = TextureFormat::D32Float),
        Err(Error::InvalidArgument(
            "color render target cannot use a depth format"
        ))
    );
    assert_eq!(
        bad(&|s| s.depth_format = Some(TextureFormat::R8G8B8A8Unorm)),
        Err(Error::InvalidArgument(
            "depth attachment requires a depth texture format"
        ))
    );
    assert_eq!(
        bad(&|s| s.depth_format = None),
        Err(Error::InvalidArgument(
            "depth testing enabled without a depth format"
        ))
    );
    assert_eq!(
        bad(&|s| s.blend.blend_enable_mask = 0b100),
        Err(Error::InvalidArgument(
            "blend enable mask references a missing render target"
        ))
    );
    assert_eq!(
        bad(&|s| s.blend.write_mask[7] = 0x10),
        Err(Error::InvalidArgument(
            "render target write mask exceeds RGBA bits"
        ))
    );
    // A compute pipeline cannot be created through the graphics entry point.
    let cs = dev
        .create_shader(ShaderStage::Compute, ShaderSource::SpirV(&[1, 2, 3]))
        .unwrap();
    assert_eq!(
        dev.create_graphics_pipeline(GraphicsPipelineDesc {
            base: PipelineDesc {
                kind: PipelineKind::Compute { shader: cs },
                layout,
            },
            state: state.clone(),
        }),
        Err(Error::InvalidArgument(
            "graphics pipeline requires a graphics pipeline kind"
        ))
    );

    // Viewport / scissor validation at record time.
    let mut l = CommandList::new();
    assert_eq!(
        Viewport::new(f32::NAN, 0.0, 1.0, 1.0, 0.0, 1.0),
        Err(Error::InvalidArgument(
            "viewport components must be finite"
        ))
    );
    assert_eq!(
        Viewport::new(0.0, f32::INFINITY, 1.0, 1.0, 0.0, 1.0),
        Err(Error::InvalidArgument(
            "viewport components must be finite"
        ))
    );
    assert_eq!(
        Viewport::new(0.0, 0.0, -1.0, 1.0, 0.0, 1.0),
        Err(Error::InvalidArgument(
            "viewport dimensions must be non-negative"
        ))
    );
    assert_eq!(
        Viewport::new(0.0, 0.0, 1.0, 1.0, 0.0, 1.5),
        Err(Error::InvalidArgument(
            "viewport depth range must satisfy 0 <= min <= max <= 1"
        ))
    );
    assert_eq!(
        Viewport::new(0.0, 0.0, 1.0, 1.0, 0.75, 0.25),
        Err(Error::InvalidArgument(
            "viewport depth range must satisfy 0 <= min <= max <= 1"
        ))
    );
    assert_eq!(
        ScissorRect::new(4, 0, 3, 1),
        Err(Error::InvalidArgument("scissor rect is inverted"))
    );
    let many: Vec<Viewport> = (0..17)
        .map(|_| Viewport::new(0.0, 0.0, 1.0, 1.0, 0.0, 1.0).unwrap())
        .collect();
    assert_eq!(
        l.set_viewports(&many),
        Err(Error::InvalidArgument("too many viewports"))
    );
    let many_rects: Vec<ScissorRect> = (0..17).map(|_| ScissorRect::new(0, 0, 1, 1).unwrap()).collect();
    assert_eq!(
        l.set_scissor_rects(&many_rects),
        Err(Error::InvalidArgument("too many scissor rects"))
    );
    l.set_viewports(&[]).unwrap();
    l.set_scissor_rects(&[]).unwrap();
    assert_eq!(l.commands().len(), 2);
}
