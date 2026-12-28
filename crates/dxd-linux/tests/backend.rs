//! Core-facing Linux backend tests over an in-memory vendor device.
//!
//! The vendor device here implements `VendorDevice` with plain host
//! allocations so the dxd-core glue (resource tables, validated command
//! streams, copies/clears, compute dispatch plumbing) is exercised without
//! GPU hardware.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dxd_core::{
    Backend, BackendKind, BindingKind, BufferDesc, BufferUsage, Command, DescriptorBinding,
    DescriptorSetLayout, DescriptorSlot, Error, FenceSignal, GraphicsPipelineDesc,
    GraphicsPipelineState, PipelineDesc, PipelineKind, ScissorRect, ShaderSource, ShaderStage,
    Submission, TextureDesc, TextureFormat, TextureUsage, Viewport,
};
use dxd_linux::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result as VendorResult, Submission as VendorSubmission,
    VendorDevice, VendorError, VendorKind,
};
use dxd_linux::{LinuxBackend, ProgramCompiler};

const VA_BASE: u64 = 0x7000_0000_0000;
const VA_STRIDE: u64 = 0x1_0000;
const FIRST_ID: u64 = 0x100;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DispatchCall {
    program: u64,
    grid: [u32; 3],
    workgroup: [u32; 3],
    kernargs: Vec<u8>,
    buffers: Vec<u64>,
}

#[derive(Default)]
struct VendorLog {
    map_calls: u32,
    unmap_calls: u32,
    freed: Vec<u64>,
    loads: Vec<u64>,
    dispatches: Vec<DispatchCall>,
    waited: Vec<u64>,
}

struct MemVendor {
    allocs: HashMap<u64, Vec<u8>>,
    programs: HashMap<u64, CompiledProgram>,
    next_alloc: u64,
    next_program: u64,
    next_sub: u64,
    log: Arc<Mutex<VendorLog>>,
}

impl MemVendor {
    fn new() -> (Self, Arc<Mutex<VendorLog>>) {
        let log = Arc::new(Mutex::new(VendorLog::default()));
        (
            Self {
                allocs: HashMap::new(),
                programs: HashMap::new(),
                next_alloc: FIRST_ID,
                next_program: 1,
                next_sub: 1,
                log: log.clone(),
            },
            log,
        )
    }
}

impl VendorDevice for MemVendor {
    fn vendor(&self) -> VendorKind {
        VendorKind::Nvidia
    }

    fn device_name(&self) -> String {
        "mem-vendor".to_string()
    }

    fn alloc_gpu(&mut self, size: u64) -> VendorResult<GpuMem> {
        let handle = self.next_alloc;
        self.next_alloc += 1;
        let aligned = (size.max(1) + 4095) & !4095;
        self.allocs.insert(handle, vec![0u8; aligned as usize]);
        Ok(GpuMem {
            handle,
            gpu_va: VA_BASE + handle * VA_STRIDE,
            size: aligned,
            // CPU mapping is granted on demand through map_cpu.
            cpu_ptr: None,
        })
    }

    fn free_gpu(&mut self, mem: &GpuMem) -> VendorResult<()> {
        if self.allocs.remove(&mem.handle).is_none() {
            return Err(VendorError::Internal("free of unknown allocation"));
        }
        self.log.lock().unwrap().freed.push(mem.handle);
        Ok(())
    }

    fn map_cpu(&mut self, mem: &mut GpuMem) -> VendorResult<()> {
        let bytes = self
            .allocs
            .get_mut(&mem.handle)
            .ok_or(VendorError::Internal("map of unknown allocation"))?;
        mem.cpu_ptr = Some(bytes.as_mut_ptr());
        self.log.lock().unwrap().map_calls += 1;
        Ok(())
    }

    fn unmap_cpu(&mut self, _mem: &mut GpuMem) -> VendorResult<()> {
        self.log.lock().unwrap().unmap_calls += 1;
        Ok(())
    }

    fn upload(&mut self, mem: &mut GpuMem, data: &[u8]) -> VendorResult<()> {
        let ptr = mem
            .cpu_ptr
            .ok_or(VendorError::Unsupported("upload requires a CPU mapping"))?;
        if data.len() as u64 > mem.size {
            return Err(VendorError::Internal("upload exceeds allocation"));
        }
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
        Ok(())
    }

    fn download(&mut self, mem: &GpuMem, dst: &mut [u8]) -> VendorResult<()> {
        let ptr = mem
            .cpu_ptr
            .ok_or(VendorError::Unsupported("download requires a CPU mapping"))?;
        if dst.len() as u64 > mem.size {
            return Err(VendorError::Internal("download exceeds allocation"));
        }
        unsafe { std::ptr::copy_nonoverlapping(ptr, dst.as_mut_ptr(), dst.len()) };
        Ok(())
    }

    fn load_program(&mut self, prog: &CompiledProgram) -> VendorResult<u64> {
        let id = self.next_program;
        self.next_program += 1;
        self.programs.insert(id, prog.clone());
        self.log.lock().unwrap().loads.push(id);
        Ok(id)
    }

    fn submit_compute(&mut self, program: u64, args: &DispatchArgs) -> VendorResult<VendorSubmission> {
        let load = self
            .programs
            .get(&program)
            .ok_or(VendorError::Internal("submit of unknown program"))?;
        self.log.lock().unwrap().dispatches.push(DispatchCall {
            program,
            grid: args.grid,
            workgroup: args.workgroup,
            kernargs: args.kernargs.clone(),
            buffers: args.buffers.iter().map(|mem| mem.gpu_va).collect(),
        });
        // Simulated kernel: a program whose meta carries `fill_value`
        // writes that u32 into the first bound buffer.
        if let Some(value) = load.meta.get("fill_value")
            && let Some(first) = args.buffers.first()
            && let Some(bytes) = self.allocs.get_mut(&first.handle)
            && bytes.len() >= 4
        {
            bytes[..4].copy_from_slice(&(*value as u32).to_le_bytes());
        }
        let id = self.next_sub;
        self.next_sub += 1;
        Ok(VendorSubmission { id })
    }

    fn wait(&mut self, sub: &VendorSubmission, _timeout: std::time::Duration) -> VendorResult<()> {
        self.log.lock().unwrap().waited.push(sub.id);
        Ok(())
    }
}

struct FillCompiler;

impl ProgramCompiler for FillCompiler {
    fn compile(
        &mut self,
        vendor: VendorKind,
        stage: ShaderStage,
        source: ShaderSource<'_>,
    ) -> VendorResult<CompiledProgram> {
        let bytes = match source {
            ShaderSource::Dxbc(b) | ShaderSource::Dxil(b) | ShaderSource::SpirV(b) => b,
        };
        if stage != ShaderStage::Compute || bytes.is_empty() {
            return Err(VendorError::Unsupported("not a compute shader"));
        }
        let mut meta = HashMap::new();
        meta.insert("local_size_x".to_string(), 64);
        meta.insert("local_size_y".to_string(), 1);
        meta.insert("local_size_z".to_string(), 1);
        meta.insert("fill_value".to_string(), 0x1234_5678);
        Ok(CompiledProgram {
            vendor,
            isa: bytes.to_vec(),
            entry: "main".to_string(),
            meta,
        })
    }
}

fn backend() -> (LinuxBackend, Arc<Mutex<VendorLog>>) {
    let (vendor, log) = MemVendor::new();
    (LinuxBackend::new(Box::new(vendor)), log)
}

fn backend_with_compiler() -> (LinuxBackend, Arc<Mutex<VendorLog>>) {
    let (vendor, log) = MemVendor::new();
    (
        LinuxBackend::with_compiler(Box::new(vendor), Box::new(FillCompiler)),
        log,
    )
}

fn empty_layout(backend: &LinuxBackend) -> dxd_core::DescriptorSetLayoutId {
    backend
        .create_descriptor_set_layout(&DescriptorSetLayout { slots: vec![] })
        .unwrap()
}

fn compute_fixture(
    backend: &LinuxBackend,
    layout: dxd_core::DescriptorSetLayoutId,
) -> (dxd_core::ShaderId, dxd_core::PipelineId) {
    let shader = backend
        .create_shader(ShaderStage::Compute, ShaderSource::Dxil(b"dxil-compute"))
        .unwrap();
    let pipeline = backend
        .create_pipeline(&PipelineDesc {
            kind: PipelineKind::Compute { shader },
            layout,
        })
        .unwrap();
    (shader, pipeline)
}

#[test]
fn host_buffer_round_trip_map_and_gpu_address() {
    let (backend, log) = backend();
    assert_eq!(backend.kind(), BackendKind::NvidiaRm);

    let host = backend
        .create_buffer(&BufferDesc::new(64, BufferUsage::host()).unwrap())
        .unwrap();
    assert_eq!(
        backend.buffer_gpu_address(host).unwrap(),
        VA_BASE + FIRST_ID * VA_STRIDE
    );

    backend.write_buffer(host, 4, b"dxdirect").unwrap();
    assert_eq!(log.lock().unwrap().map_calls, 1, "map_cpu called on demand");
    let mut out = [0u8; 8];
    backend.read_buffer(host, 4, &mut out).unwrap();
    assert_eq!(&out, b"dxdirect");
    assert_eq!(log.lock().unwrap().map_calls, 1, "mapping reused");

    let ptr = backend.map_buffer(host, 12, 4).unwrap();
    // SAFETY: map_buffer returned a valid pointer for 4 bytes at offset 12.
    unsafe { std::ptr::write_bytes(ptr, 0xAA, 4) };
    let mut mapped = [0u8; 4];
    backend.read_buffer(host, 12, &mut mapped).unwrap();
    assert_eq!(mapped, [0xAA; 4]);

    // Out-of-range and non-host-visible accesses are rejected.
    assert!(matches!(
        backend.write_buffer(host, 60, &[0u8; 8]),
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        backend.map_buffer(host, 0, 65),
        Err(Error::InvalidArgument(_))
    ));
    let device_local = backend
        .create_buffer(&BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    assert!(matches!(
        backend.write_buffer(device_local, 0, &[1]),
        Err(Error::InvalidArgument("buffer is not host visible"))
    ));
    assert!(matches!(
        backend.read_buffer(device_local, 0, &mut [0u8; 4]),
        Err(Error::InvalidArgument("buffer is not host visible"))
    ));
    assert!(matches!(
        backend.map_buffer(device_local, 0, 4),
        Err(Error::InvalidArgument("buffer is not host visible"))
    ));

    backend.destroy_buffer(host).unwrap();
    {
        let log = log.lock().unwrap();
        assert_eq!(log.unmap_calls, 1, "map_cpu paired with unmap_cpu");
        assert_eq!(log.freed, vec![FIRST_ID]);
    }
    assert!(matches!(
        backend.read_buffer(host, 0, &mut [0u8; 4]),
        Err(Error::InvalidArgument("unknown buffer"))
    ));
    backend.destroy_buffer(device_local).unwrap();
    assert!(matches!(
        backend.destroy_buffer(device_local),
        Err(Error::InvalidArgument("unknown buffer"))
    ));
}

#[test]
fn copies_fill_and_texture_clear_execute_over_vendor_memory() {
    let (backend, log) = backend();
    let fence = backend.create_fence(0).unwrap();
    let src = backend
        .create_buffer(&BufferDesc::new(32, BufferUsage::host()).unwrap())
        .unwrap();
    let dst = backend
        .create_buffer(&BufferDesc::new(64, BufferUsage::host()).unwrap())
        .unwrap();
    backend.write_buffer(src, 0, b"dxdirect").unwrap();

    let commands = [
        Command::CopyBuffer {
            dst,
            dst_offset: 8,
            src,
            src_offset: 0,
            size: 8,
        },
        Command::FillBuffer {
            dst,
            dst_offset: 0,
            pattern: 0x4142_4344,
            size: 4,
        },
    ];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        })
        .unwrap();
    assert_eq!(backend.poll_fence(fence).unwrap(), 1);
    backend.wait_fence(fence, 1).unwrap();

    let mut bytes = [0u8; 16];
    backend.read_buffer(dst, 0, &mut bytes).unwrap();
    assert_eq!(&bytes[..4], b"DCBA");
    assert_eq!(&bytes[8..16], b"dxdirect");

    // Texture clear (2x2 RGBA8), texture copy and buffer<->texture copies.
    let tex_desc = TextureDesc::new(2, 2, TextureFormat::R8G8B8A8Unorm, TextureUsage::color()).unwrap();
    let tex = backend.create_texture(&tex_desc).unwrap();
    let tex2 = backend.create_texture(&tex_desc).unwrap();
    assert_ne!(backend.texture_gpu_address(tex).unwrap(), 0);
    let color = [0.25f32, 0.5, 0.75, 1.0].map(f32::to_bits);
    let expected_clear: Vec<u8> = [64u8, 128, 191, 255].repeat(4);

    let commands = [
        Command::ClearRenderTargetView { target: tex, color },
        Command::CopyTextureToBuffer {
            texture: tex,
            buffer: dst,
            buffer_offset: 32,
        },
        Command::CopyTextureToTexture { dst: tex2, src: tex },
    ];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 2 }),
        })
        .unwrap();
    let mut cleared = vec![0u8; 16];
    backend.read_buffer(dst, 32, &mut cleared).unwrap();
    assert_eq!(cleared, expected_clear);

    let mut copied = vec![0u8; 16];
    let commands = [Command::CopyTextureToBuffer {
        texture: tex2,
        buffer: dst,
        buffer_offset: 48,
    }];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: Some(dxd_core::FenceWait { fence, value: 2 }),
            signal: Some(FenceSignal { fence, value: 3 }),
        })
        .unwrap();
    backend.read_buffer(dst, 48, &mut copied).unwrap();
    assert_eq!(copied, expected_clear);

    // Buffer -> texture upload through the same path.
    backend.write_buffer(src, 0, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]).unwrap();
    let commands = [Command::CopyBufferToTexture {
        buffer: src,
        buffer_offset: 0,
        texture: tex,
    }];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 4 }),
        })
        .unwrap();
    let commands = [Command::CopyTextureToBuffer {
        texture: tex,
        buffer: dst,
        buffer_offset: 0,
    }];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 5 }),
        })
        .unwrap();
    let mut uploaded = [0u8; 16];
    backend.read_buffer(dst, 0, &mut uploaded).unwrap();
    assert_eq!(uploaded, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);

    // Copies require the matching usage flags.
    let plain = backend
        .create_buffer(&BufferDesc::new(16, BufferUsage::default()).unwrap())
        .unwrap();
    let commands = [Command::CopyBuffer {
        dst: plain,
        dst_offset: 0,
        src,
        src_offset: 0,
        size: 4,
    }];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 6 }),
        }),
        Err(Error::InvalidArgument("buffer lacks copy_dst usage"))
    ));
    assert_eq!(backend.poll_fence(fence).unwrap(), 5, "failed submit did not signal");
    assert_eq!(log.lock().unwrap().dispatches.len(), 0);
    let _ = log;
}

#[test]
fn compute_dispatch_compiles_loads_submits_and_waits() {
    let (backend, log) = backend_with_compiler();
    let layout = backend
        .create_descriptor_set_layout(&DescriptorSetLayout {
            slots: vec![DescriptorSlot {
                index: 0,
                kind: BindingKind::Buffer,
            }],
        })
        .unwrap();
    let (_, pipeline) = compute_fixture(&backend, layout);
    let buffer = backend
        .create_buffer(&BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    let va = backend.buffer_gpu_address(buffer).unwrap();
    let readback = backend
        .create_buffer(&BufferDesc::new(16, BufferUsage::host()).unwrap())
        .unwrap();
    let set = backend
        .create_descriptor_set(layout, &[DescriptorBinding::Buffer { slot: 0, buffer }])
        .unwrap();
    let fence = backend.create_fence(0).unwrap();

    let commands = [
        Command::BindDescriptorSet { set },
        Command::Dispatch {
            pipeline,
            groups: [2, 3, 4],
        },
        Command::CopyBuffer {
            dst: readback,
            dst_offset: 0,
            src: buffer,
            src_offset: 0,
            size: 4,
        },
    ];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        })
        .unwrap();

    let mut out = [0u8; 4];
    backend.read_buffer(readback, 0, &mut out).unwrap();
    assert_eq!(u32::from_le_bytes(out), 0x1234_5678);
    assert_eq!(backend.poll_fence(fence).unwrap(), 1);
    {
        let log = log.lock().unwrap();
        assert_eq!(log.loads, vec![1]);
        assert_eq!(log.waited, vec![1]);
        assert_eq!(log.dispatches.len(), 1);
        let call = &log.dispatches[0];
        assert_eq!(call.program, 1);
        assert_eq!(call.grid, [2, 3, 4]);
        assert_eq!(call.workgroup, [64, 1, 1]);
        assert_eq!(call.kernargs, va.to_le_bytes().to_vec());
        assert_eq!(call.buffers, vec![va]);
    }

    // A second dispatch reuses the compiled/loaded program.
    let commands = [Command::BindDescriptorSet { set }, Command::Dispatch {
        pipeline,
        groups: [1, 1, 1],
    }];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: Some(dxd_core::FenceWait { fence, value: 1 }),
            signal: Some(FenceSignal { fence, value: 2 }),
        })
        .unwrap();
    {
        let log = log.lock().unwrap();
        assert_eq!(log.loads, vec![1], "program cached across dispatches");
        assert_eq!(log.dispatches.len(), 2);
        assert_eq!(log.dispatches[1].grid, [1, 1, 1]);
    }
}

#[test]
fn dispatch_validation_and_missing_compiler() {
    // Without a compiler, dispatch is unsupported and nothing is submitted.
    let (no_compiler, log) = backend();
    let layout = no_compiler
        .create_descriptor_set_layout(&DescriptorSetLayout { slots: vec![] })
        .unwrap();
    let (_, pipeline) = compute_fixture(&no_compiler, layout);
    let set = no_compiler.create_descriptor_set(layout, &[]).unwrap();
    let fence = no_compiler.create_fence(0).unwrap();
    let commands = [Command::BindDescriptorSet { set }, Command::Dispatch {
        pipeline,
        groups: [1, 1, 1],
    }];
    assert!(matches!(
        no_compiler.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        }),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(log.lock().unwrap().dispatches.len(), 0);
    assert_eq!(no_compiler.poll_fence(fence).unwrap(), 0);

    // With a compiler: layout mismatch, wrong pipeline kind and zero groups
    // are rejected before any earlier command executes.
    let (backend, log) = backend_with_compiler();
    let layout_a = backend
        .create_descriptor_set_layout(&DescriptorSetLayout {
            slots: vec![DescriptorSlot {
                index: 0,
                kind: BindingKind::Buffer,
            }],
        })
        .unwrap();
    let layout_b = empty_layout(&backend);
    let (_, compute) = compute_fixture(&backend, layout_a);
    let buffer = backend
        .create_buffer(&BufferDesc::new(16, BufferUsage::storage()).unwrap())
        .unwrap();
    let readback = backend
        .create_buffer(&BufferDesc::new(16, BufferUsage::host()).unwrap())
        .unwrap();
    let set_a = backend
        .create_descriptor_set(layout_a, &[DescriptorBinding::Buffer { slot: 0, buffer }])
        .unwrap();
    let set_b = backend.create_descriptor_set(layout_b, &[]).unwrap();
    let fence = backend.create_fence(0).unwrap();

    // Layout mismatch at Dispatch (set bound from layout B to pipeline A).
    let commands = [Command::BindDescriptorSet { set: set_b }, Command::Dispatch {
        pipeline: compute,
        groups: [1, 1, 1],
    }];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        }),
        Err(Error::InvalidArgument(
            "descriptor set layout does not match the dispatch pipeline"
        ))
    ));

    // First dispatch is valid, second has zero groups: validation runs for
    // the whole stream first, so the valid dispatch must not execute.
    let commands = [
        Command::BindDescriptorSet { set: set_a },
        Command::Dispatch {
            pipeline: compute,
            groups: [1, 1, 1],
        },
        Command::Dispatch {
            pipeline: compute,
            groups: [1, 0, 1],
        },
    ];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        }),
        Err(Error::InvalidArgument("dispatch group is zero"))
    ));
    let mut untouched = [0u8; 16];
    backend.read_buffer(readback, 0, &mut untouched).unwrap();
    assert!(untouched.iter().all(|b| *b == 0));
    assert_eq!(log.lock().unwrap().dispatches.len(), 0);
    assert_eq!(backend.poll_fence(fence).unwrap(), 0);

    // Dispatch against a graphics pipeline is rejected.
    let vs = backend
        .create_shader(ShaderStage::Vertex, ShaderSource::Dxil(b"vs"))
        .unwrap();
    let graphics = backend
        .create_pipeline(&PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex: vs,
                pixel: None,
            },
            layout: layout_b,
        })
        .unwrap();
    let commands = [Command::Dispatch {
        pipeline: graphics,
        groups: [1, 1, 1],
    }];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        }),
        Err(Error::InvalidArgument("dispatch requires a compute pipeline"))
    ));
}

#[test]
fn graphics_pipeline_state_draw_and_validation() {
    let (backend, _log) = backend();
    let layout = empty_layout(&backend);
    let rt_desc = TextureDesc::new(4, 4, TextureFormat::R8G8B8A8Unorm, TextureUsage::color()).unwrap();
    let rt = backend.create_texture(&rt_desc).unwrap();
    let float_desc =
        TextureDesc::new(4, 4, TextureFormat::R32G32B32A32Float, TextureUsage::color()).unwrap();
    let float_rt = backend.create_texture(&float_desc).unwrap();

    let vs = backend
        .create_shader(ShaderStage::Vertex, ShaderSource::Dxil(b"vs"))
        .unwrap();
    let ps = backend
        .create_shader(ShaderStage::Pixel, ShaderSource::Dxil(b"ps"))
        .unwrap();
    let state = GraphicsPipelineState {
        render_target_formats: vec![TextureFormat::R8G8B8A8Unorm],
        input_layout: vec![dxd_core::VertexInputElement {
            slot: 0,
            offset: 0,
            format: dxd_core::VertexInputFormat::Float32x3,
            classification: dxd_core::InputClassification::PerVertex,
            instance_step_rate: 0,
        }],
        ..GraphicsPipelineState::default()
    };
    let pipeline = backend
        .create_graphics_pipeline(&GraphicsPipelineDesc {
            base: PipelineDesc {
                kind: PipelineKind::Graphics {
                    vertex: vs,
                    pixel: Some(ps),
                },
                layout,
            },
            state: state.clone(),
        })
        .unwrap();
    let fence = backend.create_fence(0).unwrap();

    // Full graphics stream: viewport, scissor, render target, draw. The draw
    // is validated and left as a no-op, so the render target stays cleared.
    let commands = [
        Command::SetViewports {
            viewports: vec![Viewport::new(0.0, 0.0, 4.0, 4.0, 0.0, 1.0).unwrap()],
        },
        Command::SetScissorRects {
            rects: vec![ScissorRect::new(0, 0, 4, 4).unwrap()],
        },
        Command::BindVertexBuffer {
            slot: 0,
            buffer: Some(
                backend
                    .create_buffer(&BufferDesc::new(36, BufferUsage::host()).unwrap())
                    .unwrap(),
            ),
            offset: 0,
            stride: 12,
        },
        Command::BindRenderTargets {
            targets: vec![rt],
        },
        Command::Draw {
            pipeline,
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        },
    ];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 1 }),
        })
        .unwrap();
    assert_eq!(backend.poll_fence(fence).unwrap(), 1);
    let mut readback = [0u8; 4];
    let probe = backend
        .create_buffer(&BufferDesc::new(64, BufferUsage::host()).unwrap())
        .unwrap();
    backend
        .submit(&Submission {
            commands: &[Command::CopyTextureToBuffer {
                texture: rt,
                buffer: probe,
                buffer_offset: 0,
            }],
            wait: None,
            signal: Some(FenceSignal { fence, value: 2 }),
        })
        .unwrap();
    backend.read_buffer(probe, 0, &mut readback).unwrap();
    assert_eq!(readback, [0, 0, 0, 0], "draws are no-ops until graphics packets land");

    // Render-target format and count must match the pipeline's state.
    let commands = [
        Command::BindRenderTargets {
            targets: vec![float_rt],
        },
        Command::Draw {
            pipeline,
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        },
    ];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 3 }),
        }),
        Err(Error::InvalidArgument(
            "bound render target format does not match the graphics pipeline"
        ))
    ));
    let commands = [
        Command::BindRenderTargets { targets: vec![] },
        Command::Draw {
            pipeline,
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        },
    ];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 3 }),
        }),
        Err(Error::InvalidArgument(
            "bound render target count does not match the graphics pipeline"
        ))
    ));

    // Indexed draws require a bound index buffer.
    let commands = [
        Command::BindRenderTargets {
            targets: vec![rt],
        },
        Command::DrawIndexed {
            pipeline,
            index_count: 3,
            instance_count: 1,
            first_index: 0,
            base_vertex: 0,
            first_instance: 0,
        },
    ];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 3 }),
        }),
        Err(Error::InvalidArgument(
            "draw indexed requires a bound index buffer"
        ))
    ));
    let index = backend
        .create_buffer(&BufferDesc::new(6, BufferUsage::host()).unwrap())
        .unwrap();
    let commands = [
        Command::BindRenderTargets {
            targets: vec![rt],
        },
        Command::BindIndexBuffer {
            buffer: Some(index),
            offset: 0,
            format: dxd_core::IndexFormat::U16,
        },
        Command::DrawIndexed {
            pipeline,
            index_count: 3,
            instance_count: 1,
            first_index: 0,
            base_vertex: 0,
            first_instance: 0,
        },
    ];
    backend
        .submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 3 }),
        })
        .unwrap();
    assert_eq!(backend.poll_fence(fence).unwrap(), 3);

    // Structural validation on create: stage mismatch, compute kind and bad
    // state are rejected.
    let bad_stage = backend
        .create_graphics_pipeline(&GraphicsPipelineDesc {
            base: PipelineDesc {
                kind: PipelineKind::Graphics {
                    vertex: ps,
                    pixel: Some(vs),
                },
                layout,
            },
            state: state.clone(),
        });
    assert!(matches!(bad_stage, Err(Error::InvalidArgument("graphics vertex stage mismatch"))));
    let shader = backend
        .create_shader(ShaderStage::Compute, ShaderSource::Dxil(b"cs"))
        .unwrap();
    let compute_kind = backend.create_graphics_pipeline(&GraphicsPipelineDesc {
        base: PipelineDesc {
            kind: PipelineKind::Compute { shader },
            layout,
        },
        state: state.clone(),
    });
    assert!(matches!(
        compute_kind,
        Err(Error::InvalidArgument(
            "graphics pipeline requires a graphics pipeline kind"
        ))
    ));
    let bad_state = backend.create_graphics_pipeline(&GraphicsPipelineDesc {
        base: PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex: vs,
                pixel: None,
            },
            layout,
        },
        state: GraphicsPipelineState {
            sample_count: 3,
            ..state
        },
    });
    assert!(matches!(bad_state, Err(Error::InvalidArgument(_))));

    // Draw against a compute pipeline and unknown pipeline are rejected.
    let compute = backend
        .create_pipeline(&PipelineDesc {
            kind: PipelineKind::Compute { shader },
            layout,
        })
        .unwrap();
    let commands = [Command::Draw {
        pipeline: compute,
        vertex_count: 3,
        instance_count: 1,
        first_vertex: 0,
        first_instance: 0,
    }];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 4 }),
        }),
        Err(Error::InvalidArgument("draw requires a graphics pipeline"))
    ));
    backend.destroy_pipeline(pipeline).unwrap();
    let commands = [Command::Draw {
        pipeline,
        vertex_count: 3,
        instance_count: 1,
        first_vertex: 0,
        first_instance: 0,
    }];
    assert!(matches!(
        backend.submit(&Submission {
            commands: &commands,
            wait: None,
            signal: Some(FenceSignal { fence, value: 4 }),
        }),
        Err(Error::InvalidArgument("draw pipeline missing"))
    ));
}
