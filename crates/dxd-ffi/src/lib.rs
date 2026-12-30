//! C ABI for the dxdirect native core.
//!
//! The definitions here mirror `include/dxd.h` exactly. The C++ Direct3D
//! frontend (and later the macOS Vulkan ICD) loads the resulting cdylib and
//! calls these functions. No panic may unwind across the boundary: every entry
//! point runs inside `catch_unwind`.

use std::cell::RefCell;
use std::ffi::{CString, c_char, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::slice;
use std::sync::Arc;

use dxd_core::{
    Backend, BackendKind, BindingKind, BlendState, BufferDesc, BufferUsage, CommandList, CompareOp,
    CullMode, DepthStencilState, DescriptorBinding, DescriptorSetLayout, DescriptorSlot, Device,
    Error, Fence, FillMode, GraphicsPipelineDesc, GraphicsPipelineState, IndexFormat,
    InputClassification, MockBackend, PipelineDesc, PipelineKind, PrimitiveTopologyType,
    RasterizerState, ScissorRect, ShaderSource, ShaderStage, TextureDesc, TextureFormat,
    TextureUsage, VertexInputElement, VertexInputFormat, Viewport,
};

/// C mirror of `dxd_descriptor_slot` in include/dxd.h.
#[repr(C)]
pub struct DxdDescriptorSlot {
    pub index: u32,
    pub kind: c_int,
}

/// C mirror of `dxd_descriptor_binding` in include/dxd.h.
#[repr(C)]
pub struct DxdDescriptorBinding {
    pub slot: u32,
    pub kind: c_int,
    pub resource: u64,
}

/// C mirror of `dxd_vertex_input_element` in include/dxd.h (ABI v3.4).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxdVertexInputElement {
    pub slot: u32,
    pub offset: u32,
    pub format: c_int,
    pub classification: c_int,
    pub instance_step_rate: u32,
}

/// C mirror of `dxd_graphics_pipeline_desc` in include/dxd.h (ABI v3.4).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxdGraphicsPipelineDesc {
    pub layout: u64,
    pub vertex_shader: u64,
    pub pixel_shader: u64,
    pub topology_type: c_int,
    pub sample_count: u32,
    pub fill_mode: c_int,
    pub cull_mode: c_int,
    pub front_ccw: u32,
    pub depth_clip: u32,
    pub alpha_to_coverage: u32,
    pub blend_enable_mask: u32,
    pub num_render_targets: u32,
    pub render_target_formats: [c_int; 8],
    pub render_target_write_mask: [u32; 8],
    pub depth_format: c_int,
    pub depth_enable: u32,
    pub depth_write: u32,
    pub depth_compare: c_int,
    pub num_input_elements: u32,
    pub input_elements: [DxdVertexInputElement; 16],
}

/// C mirror of `dxd_viewport` in include/dxd.h (ABI v3.4).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxdViewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

/// C mirror of `dxd_rect` in include/dxd.h (ABI v3.4).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DxdRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

const DXD_ABI_VERSION: u32 = 3;

const DXD_OK: c_int = 0;
const DXD_ERR_UNSUPPORTED: c_int = -1;
const DXD_ERR_INVALID_ARGUMENT: c_int = -2;
const DXD_ERR_OUT_OF_MEMORY: c_int = -3;
const DXD_ERR_DEVICE_LOST: c_int = -4;
const DXD_ERR_BACKEND: c_int = -5;
const DXD_ERR_PANIC: c_int = -6;

const DXD_BACKEND_MOCK: i32 = 0;

const DXD_BUFFER_USAGE_COPY_SRC: u32 = 1 << 0;
const DXD_BUFFER_USAGE_COPY_DST: u32 = 1 << 1;
const DXD_BUFFER_USAGE_SHADER_READ: u32 = 1 << 2;
const DXD_BUFFER_USAGE_SHADER_WRITE: u32 = 1 << 3;
const DXD_BUFFER_USAGE_HOST_VISIBLE: u32 = 1 << 4;

thread_local! {
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

fn set_last_error(message: &str) {
    let cleaned = message.replace('\0', " ");
    let cstring = CString::new(cleaned).unwrap_or_default();
    LAST_ERROR.with(|slot| *slot.borrow_mut() = Some(cstring));
}

fn clear_last_error() {
    LAST_ERROR.with(|slot| *slot.borrow_mut() = None);
}

fn error_code(error: &Error) -> c_int {
    match error {
        Error::Unsupported(what) => {
            set_last_error(&format!("unsupported: {what}"));
            DXD_ERR_UNSUPPORTED
        }
        Error::InvalidArgument(what) => {
            set_last_error(&format!("invalid argument: {what}"));
            DXD_ERR_INVALID_ARGUMENT
        }
        Error::OutOfMemory => {
            set_last_error("out of memory");
            DXD_ERR_OUT_OF_MEMORY
        }
        Error::DeviceLost => {
            set_last_error("device lost");
            DXD_ERR_DEVICE_LOST
        }
        Error::Backend(message) => {
            set_last_error(&format!("backend error: {message}"));
            DXD_ERR_BACKEND
        }
        Error::Status(code) => {
            set_last_error(&format!("backend status {code}"));
            DXD_ERR_BACKEND
        }
    }
}

fn guard<F>(body: F) -> c_int
where
    F: FnOnce() -> Result<(), c_int>,
{
    clear_last_error();
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(())) => DXD_OK,
        Ok(Err(code)) => code,
        Err(_) => {
            set_last_error("panic in dxd ffi");
            DXD_ERR_PANIC
        }
    }
}

fn map_result<T>(result: dxd_core::Result<T>) -> Result<T, c_int> {
    result.map_err(|error| error_code(&error))
}

fn decode_pipeline_texture_format(code: c_int) -> dxd_core::Result<TextureFormat> {
    match code {
        0 => Ok(TextureFormat::R8G8B8A8Unorm),
        1 => Ok(TextureFormat::R32G32B32A32Float),
        2 => Ok(TextureFormat::D32Float),
        _ => Err(Error::InvalidArgument("unknown texture format")),
    }
}

fn decode_vertex_format(code: c_int) -> dxd_core::Result<VertexInputFormat> {
    match code {
        0 => Ok(VertexInputFormat::Float32x2),
        1 => Ok(VertexInputFormat::Float32x3),
        2 => Ok(VertexInputFormat::Float32x4),
        3 => Ok(VertexInputFormat::Uint32x1),
        4 => Ok(VertexInputFormat::Uint32x2),
        5 => Ok(VertexInputFormat::Uint32x3),
        6 => Ok(VertexInputFormat::Uint32x4),
        7 => Ok(VertexInputFormat::Sint32x1),
        8 => Ok(VertexInputFormat::Sint32x2),
        9 => Ok(VertexInputFormat::Sint32x3),
        10 => Ok(VertexInputFormat::Sint32x4),
        11 => Ok(VertexInputFormat::Unorm8x4),
        12 => Ok(VertexInputFormat::Snorm8x4),
        13 => Ok(VertexInputFormat::Unorm16x2),
        14 => Ok(VertexInputFormat::Unorm16x4),
        15 => Ok(VertexInputFormat::Float16x2),
        16 => Ok(VertexInputFormat::Float16x4),
        _ => Err(Error::InvalidArgument("unknown vertex format")),
    }
}

fn decode_topology_type(code: c_int) -> dxd_core::Result<PrimitiveTopologyType> {
    match code {
        0 => Ok(PrimitiveTopologyType::Point),
        1 => Ok(PrimitiveTopologyType::Line),
        2 => Ok(PrimitiveTopologyType::Triangle),
        3 => Ok(PrimitiveTopologyType::Patch),
        _ => Err(Error::InvalidArgument("unknown primitive topology type")),
    }
}

fn decode_fill_mode(code: c_int) -> dxd_core::Result<FillMode> {
    match code {
        0 => Ok(FillMode::Wireframe),
        1 => Ok(FillMode::Solid),
        _ => Err(Error::InvalidArgument("unknown fill mode")),
    }
}

fn decode_cull_mode(code: c_int) -> dxd_core::Result<CullMode> {
    match code {
        0 => Ok(CullMode::None),
        1 => Ok(CullMode::Front),
        2 => Ok(CullMode::Back),
        _ => Err(Error::InvalidArgument("unknown cull mode")),
    }
}

fn decode_compare_op(code: c_int) -> dxd_core::Result<CompareOp> {
    match code {
        0 => Ok(CompareOp::Never),
        1 => Ok(CompareOp::Less),
        2 => Ok(CompareOp::Equal),
        3 => Ok(CompareOp::LessEqual),
        4 => Ok(CompareOp::Greater),
        5 => Ok(CompareOp::NotEqual),
        6 => Ok(CompareOp::GreaterEqual),
        7 => Ok(CompareOp::Always),
        _ => Err(Error::InvalidArgument("unknown compare op")),
    }
}

fn decode_input_classification(code: c_int) -> dxd_core::Result<InputClassification> {
    match code {
        0 => Ok(InputClassification::PerVertex),
        1 => Ok(InputClassification::PerInstance),
        _ => Err(Error::InvalidArgument("unknown input classification")),
    }
}

/// Opaque device handle exposed to C.
pub struct DxdDevice {
    inner: Device,
}

/// Opaque command list handle exposed to C.
pub struct DxdCommandList {
    inner: CommandList,
}

/// Opaque D3D12-style fence handle exposed to C (ABI v3).
pub struct DxFence {
    inner: Fence,
}

/// # Safety
/// `device` must be null or a pointer returned by [`dxd_device_create`] that
/// has not been destroyed.
unsafe fn device_ref<'a>(device: *const DxdDevice) -> Result<&'a DxdDevice, c_int> {
    if device.is_null() {
        set_last_error("device handle is null");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    // SAFETY: guaranteed by the caller contract above.
    Ok(unsafe { &*device })
}

/// # Safety
/// `list` must be null or a live pointer returned by [`dxd_cmdlist_create`].
unsafe fn list_ref<'a>(list: *const DxdCommandList) -> Result<&'a DxdCommandList, c_int> {
    if list.is_null() {
        set_last_error("command list handle is null");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    // SAFETY: guaranteed by the caller contract above.
    Ok(unsafe { &*list })
}

/// # Safety
/// `fence` must be null or a pointer returned by [`dxd_fence_create`] that has
/// not been destroyed, and the caller promises exclusive mutable access for
/// the duration of the call.
unsafe fn fence_mut<'a>(fence: *mut DxFence) -> Result<&'a mut DxFence, c_int> {
    if fence.is_null() {
        set_last_error("fence handle is null");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    // SAFETY: guaranteed by the caller contract above.
    Ok(unsafe { &mut *fence })
}

/// # Safety
/// `list` must be null or a live pointer returned by [`dxd_cmdlist_create`].
unsafe fn list_mut<'a>(list: *mut DxdCommandList) -> Result<&'a mut DxdCommandList, c_int> {
    if list.is_null() {
        set_last_error("command list handle is null");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    // SAFETY: guaranteed by the caller contract above.
    Ok(unsafe { &mut *list })
}

fn out_ptr<T>(out: *mut T) -> Result<(), c_int> {
    if out.is_null() {
        set_last_error("output pointer is null");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    Ok(())
}

fn decode_usage(bits: u32) -> Result<BufferUsage, c_int> {
    if bits & !0x1f != 0 {
        set_last_error("unknown buffer usage bit");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    Ok(BufferUsage {
        copy_src: bits & DXD_BUFFER_USAGE_COPY_SRC != 0,
        copy_dst: bits & DXD_BUFFER_USAGE_COPY_DST != 0,
        shader_read: bits & DXD_BUFFER_USAGE_SHADER_READ != 0,
        shader_write: bits & DXD_BUFFER_USAGE_SHADER_WRITE != 0,
        host_visible: bits & DXD_BUFFER_USAGE_HOST_VISIBLE != 0,
    })
}

fn decode_stage(stage: i32) -> Result<ShaderStage, c_int> {
    match stage {
        0 => Ok(ShaderStage::Vertex),
        1 => Ok(ShaderStage::Hull),
        2 => Ok(ShaderStage::Domain),
        3 => Ok(ShaderStage::Geometry),
        4 => Ok(ShaderStage::Pixel),
        5 => Ok(ShaderStage::Compute),
        _ => {
            set_last_error("unknown shader stage");
            Err(DXD_ERR_INVALID_ARGUMENT)
        }
    }
}

fn decode_backend(kind: i32) -> Result<BackendKind, c_int> {
    match kind {
        DXD_BACKEND_MOCK => Ok(BackendKind::Mock),
        1 => Ok(BackendKind::Agx),
        2 => Ok(BackendKind::NvidiaRm),
        3 => Ok(BackendKind::AmdDrm),
        4 => Ok(BackendKind::IntelDrm),
        5 => Ok(BackendKind::MsmDrm),
        6 => Ok(BackendKind::AdrenoKgsl),
        7 => Ok(BackendKind::MaliKbase),
        8 => Ok(BackendKind::PowerVr),
        _ => {
            set_last_error("unknown backend kind");
            Err(DXD_ERR_INVALID_ARGUMENT)
        }
    }
}

fn encode_backend(kind: BackendKind) -> i32 {
    match kind {
        BackendKind::Mock => 0,
        BackendKind::Agx => 1,
        BackendKind::NvidiaRm => 2,
        BackendKind::AmdDrm => 3,
        BackendKind::IntelDrm => 4,
        BackendKind::MsmDrm => 5,
        BackendKind::AdrenoKgsl => 6,
        BackendKind::MaliKbase => 7,
        BackendKind::PowerVr => 8,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dxd_abi_version() -> u32 {
    DXD_ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn dxd_error_string(status: c_int) -> *const c_char {
    match status {
        DXD_OK => c"ok".as_ptr(),
        DXD_ERR_UNSUPPORTED => c"unsupported".as_ptr(),
        DXD_ERR_INVALID_ARGUMENT => c"invalid argument".as_ptr(),
        DXD_ERR_OUT_OF_MEMORY => c"out of memory".as_ptr(),
        DXD_ERR_DEVICE_LOST => c"device lost".as_ptr(),
        DXD_ERR_BACKEND => c"backend error".as_ptr(),
        DXD_ERR_PANIC => c"panic".as_ptr(),
        _ => c"unknown status".as_ptr(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn dxd_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| match &*slot.borrow() {
        Some(message) => message.as_ptr(),
        None => c"".as_ptr(),
    })
}

/// # Safety
/// `out_device` must be a valid writable pointer. On success it receives a
/// handle that must be released with [`dxd_device_destroy`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create(kind: i32, out_device: *mut *mut DxdDevice) -> c_int {
    guard(|| {
        out_ptr(out_device)?;
        // SAFETY: checked non-null above.
        unsafe { *out_device = ptr::null_mut() };
        let kind = decode_backend(kind)?;
        let backend: Arc<dyn Backend> = match kind {
            BackendKind::Mock => Arc::new(MockBackend::new()),
            #[cfg(target_os = "macos")]
            BackendKind::Agx => match dxd_agx::AgxBackend::new() {
                Ok(backend) => Arc::new(backend),
                Err(error) => {
                    set_last_error(&format!("agx device open failed: {error}"));
                    return Err(DXD_ERR_BACKEND);
                }
            },
            #[cfg(target_os = "linux")]
            BackendKind::NvidiaRm
            | BackendKind::AmdDrm
            | BackendKind::IntelDrm
            | BackendKind::MsmDrm => match dxd_linux::open_backend(kind) {
                Ok(backend) => Arc::new(backend),
                Err(error) => {
                    set_last_error(&format!("linux backend open failed: {error}"));
                    return Err(error_code(&error));
                }
            },
            #[cfg(target_os = "linux")]
            BackendKind::AdrenoKgsl | BackendKind::MaliKbase | BackendKind::PowerVr => {
                match dxd_android::open_backend(kind) {
                    Ok(backend) => Arc::new(backend),
                    Err(error) => {
                        set_last_error(&format!("android backend open failed: {error}"));
                        return Err(error_code(&error));
                    }
                }
            }
            #[allow(unreachable_patterns)]
            _ => {
                let error = Error::Unsupported("backend not implemented yet");
                return Err(error_code(&error));
            }
        };
        let device = map_result(Device::new(backend))?;
        // SAFETY: out_device is valid per the caller contract.
        unsafe {
            *out_device = Box::into_raw(Box::new(DxdDevice { inner: device }));
        }
        Ok(())
    })
}

/// # Safety
/// `device` must be null or a live handle from [`dxd_device_create`]. It must
/// not be used after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy(device: *mut DxdDevice) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !device.is_null() {
            // SAFETY: ownership returns to Rust here.
            drop(unsafe { Box::from_raw(device) });
        }
    }));
}

/// # Safety
/// `device` must be null or a live device handle.
/// Returns a dxd_backend_kind value, or -1 if `device` is not valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_backend_kind(device: *const DxdDevice) -> i32 {
    clear_last_error();
    match catch_unwind(AssertUnwindSafe(|| {
        let device = unsafe { device_ref(device) }?;
        Ok::<i32, c_int>(encode_backend(device.inner.backend().kind()))
    })) {
        Ok(Ok(kind)) => kind,
        Ok(Err(_)) => -1,
        Err(_) => {
            set_last_error("panic in dxd ffi");
            -1
        }
    }
}

/// # Safety
/// `device` must be a live device handle, `out_buffer` a valid writable
/// pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_buffer(
    device: *mut DxdDevice,
    size: u64,
    usage: u32,
    out_buffer: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_buffer)?;
        let usage = decode_usage(usage)?;
        let desc = map_result(BufferDesc::new(size, usage))?;
        let id = map_result(device.inner.create_buffer(desc))?;
        // SAFETY: checked non-null above.
        unsafe { *out_buffer = id.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy_buffer(device: *mut DxdDevice, buffer: u64) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        map_result(device.inner.destroy_buffer(dxd_core::BufferId(buffer)))?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `data` must point to `len` readable
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_write_buffer(
    device: *mut DxdDevice,
    buffer: u64,
    offset: u64,
    data: *const u8,
    len: usize,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        if data.is_null() && len != 0 {
            set_last_error("data pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        // SAFETY: caller guarantees len readable bytes when non-null; a null
        // pointer with len == 0 yields an empty slice.
        let bytes = if len == 0 {
            &[][..]
        } else {
            unsafe { slice::from_raw_parts(data, len) }
        };
        // SAFETY: write_buffer needs a host-visible buffer, validated by the backend.
        map_result(
            device
                .inner
                .backend()
                .write_buffer(dxd_core::BufferId(buffer), offset, bytes),
        )?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `dst` must point to `len` writable
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_read_buffer(
    device: *const DxdDevice,
    buffer: u64,
    offset: u64,
    dst: *mut u8,
    len: usize,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        if dst.is_null() && len != 0 {
            set_last_error("destination pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        // SAFETY: caller guarantees len writable bytes when non-null.
        let bytes = if len == 0 {
            &mut [][..]
        } else {
            unsafe { slice::from_raw_parts_mut(dst, len) }
        };
        map_result(
            device
                .inner
                .backend()
                .read_buffer(dxd_core::BufferId(buffer), offset, bytes),
        )?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `buffer` a live host-visible
/// buffer; `out_ptr` a valid writable pointer. The mapped pointer stays valid
/// until `dxd_buffer_unmap` on the same buffer or until the buffer is
/// destroyed. Backends without a persistent mapping return
/// `DXD_ERR_UNSUPPORTED` (fall back to write/read_buffer).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_buffer_map(
    device: *const DxdDevice,
    buffer: u64,
    offset: u64,
    len: usize,
    mapped_out: *mut *mut u8,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(mapped_out)?;
        let len64 = u64::try_from(len).map_err(|_| DXD_ERR_INVALID_ARGUMENT)?;
        let ptr = map_result(device.inner.backend().map_buffer(
            dxd_core::BufferId(buffer),
            offset,
            len64,
        ))?;
        // SAFETY: mapped_out validated above; ptr is valid per the backend
        // contract until unmap/destroy.
        unsafe { *mapped_out = ptr };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `buffer` must have been mapped with
/// `dxd_buffer_map` and not yet unmapped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_buffer_unmap(device: *const DxdDevice, buffer: u64) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        map_result(
            device
                .inner
                .backend()
                .unmap_buffer(dxd_core::BufferId(buffer)),
        )?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `buffer` a live buffer; `out_address`
/// a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_buffer_get_gpu_address(
    device: *const DxdDevice,
    buffer: u64,
    out_address: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_address)?;
        let addr = map_result(
            device
                .inner
                .backend()
                .buffer_gpu_address(dxd_core::BufferId(buffer)),
        )?;
        // SAFETY: out_address validated above.
        unsafe { *out_address = addr };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `texture` a live texture;
/// `out_address` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_texture_get_gpu_address(
    device: *const DxdDevice,
    texture: u64,
    out_address: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_address)?;
        let addr = map_result(
            device
                .inner
                .backend()
                .texture_gpu_address(dxd_core::TextureId(texture)),
        )?;
        // SAFETY: out_address validated above.
        unsafe { *out_address = addr };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `bytecode` must point to `len`
/// readable bytes; `out_shader` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_shader(
    device: *mut DxdDevice,
    stage: i32,
    source_kind: i32,
    bytecode: *const u8,
    len: usize,
    out_shader: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_shader)?;
        let stage = decode_stage(stage)?;
        if bytecode.is_null() && len != 0 {
            set_last_error("bytecode pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        // SAFETY: caller guarantees len readable bytes when non-null.
        let bytes = if len == 0 {
            &[][..]
        } else {
            unsafe { slice::from_raw_parts(bytecode, len) }
        };
        let source = match source_kind {
            0 => ShaderSource::Dxbc(bytes),
            1 => ShaderSource::Dxil(bytes),
            2 => ShaderSource::SpirV(bytes),
            _ => {
                set_last_error("unknown shader source kind");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
        };
        let id = map_result(device.inner.create_shader(stage, source))?;
        // SAFETY: checked non-null above.
        unsafe { *out_shader = id.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy_shader(device: *mut DxdDevice, shader: u64) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        // SAFETY: destroy is forwarded through the backend trait.
        map_result(
            device
                .inner
                .backend()
                .destroy_shader(dxd_core::ShaderId(shader)),
        )?;
        Ok(())
    })
}

fn decode_texture_format(format: c_int) -> Result<TextureFormat, c_int> {
    match format {
        0 => Ok(TextureFormat::R8G8B8A8Unorm),
        1 => Ok(TextureFormat::R32G32B32A32Float),
        2 => Ok(TextureFormat::D32Float),
        _ => {
            set_last_error("unknown texture format");
            Err(DXD_ERR_INVALID_ARGUMENT)
        }
    }
}

fn decode_texture_usage(bits: u32) -> Result<TextureUsage, c_int> {
    if bits & !0x1f != 0 {
        set_last_error("unknown texture usage bit");
        return Err(DXD_ERR_INVALID_ARGUMENT);
    }
    Ok(TextureUsage {
        copy_src: bits & DXD_TEXTURE_USAGE_COPY_SRC != 0,
        copy_dst: bits & DXD_TEXTURE_USAGE_COPY_DST != 0,
        shader_read: bits & DXD_TEXTURE_USAGE_SHADER_READ != 0,
        shader_write: bits & DXD_TEXTURE_USAGE_SHADER_WRITE != 0,
        render_target: bits & DXD_TEXTURE_USAGE_RENDER_TARGET != 0,
    })
}

const DXD_TEXTURE_USAGE_COPY_SRC: u32 = 1 << 0;
const DXD_TEXTURE_USAGE_COPY_DST: u32 = 1 << 1;
const DXD_TEXTURE_USAGE_SHADER_READ: u32 = 1 << 2;
const DXD_TEXTURE_USAGE_SHADER_WRITE: u32 = 1 << 3;
const DXD_TEXTURE_USAGE_RENDER_TARGET: u32 = 1 << 4;

fn decode_binding_kind(kind: c_int) -> Result<BindingKind, c_int> {
    match kind {
        0 => Ok(BindingKind::Buffer),
        1 => Ok(BindingKind::Texture),
        _ => {
            set_last_error("unknown binding kind");
            Err(DXD_ERR_INVALID_ARGUMENT)
        }
    }
}

/// # Safety
/// `device` must be a live device handle; `out_texture` a valid writable
/// pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_texture(
    device: *mut DxdDevice,
    width: u32,
    height: u32,
    format: c_int,
    usage: u32,
    out_texture: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_texture)?;
        let format = decode_texture_format(format)?;
        let usage = decode_texture_usage(usage)?;
        let desc = map_result(TextureDesc::new(width, height, format, usage))?;
        let id = map_result(device.inner.create_texture(desc))?;
        // SAFETY: checked non-null above.
        unsafe { *out_texture = id.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy_texture(device: *mut DxdDevice, texture: u64) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        // SAFETY: destroy is forwarded through the backend trait.
        map_result(
            device
                .inner
                .backend()
                .destroy_texture(dxd_core::TextureId(texture)),
        )?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `slots` must point to `count`
/// readable `dxd_descriptor_slot` values (may be null when count is 0);
/// `out_layout` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_descriptor_set_layout(
    device: *mut DxdDevice,
    slots: *const DxdDescriptorSlot,
    count: usize,
    out_layout: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_layout)?;
        // SAFETY: caller guarantees count readable slots; null is allowed
        // only for an empty layout.
        let mut decoded = Vec::with_capacity(count);
        if count > 0 {
            // SAFETY: caller guarantees count readable slots.
            let raw = unsafe { slice::from_raw_parts(slots, count) };
            for slot in raw {
                decoded.push(DescriptorSlot {
                    index: slot.index,
                    kind: decode_binding_kind(slot.kind)?,
                });
            }
        }
        let slots = decoded;
        let layout = map_result(
            device
                .inner
                .create_descriptor_set_layout(DescriptorSetLayout { slots }),
        )?;
        // SAFETY: checked non-null above.
        unsafe { *out_layout = layout.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy_descriptor_set_layout(
    device: *mut DxdDevice,
    layout: u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        // SAFETY: destroy is forwarded through the backend trait.
        map_result(
            device
                .inner
                .backend()
                .destroy_descriptor_set_layout(dxd_core::DescriptorSetLayoutId(layout)),
        )?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `bindings` must point to `count`
/// readable `dxd_descriptor_binding` values (may be null when count is 0);
/// `out_set` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_descriptor_set(
    device: *mut DxdDevice,
    layout: u64,
    bindings: *const DxdDescriptorBinding,
    count: usize,
    out_set: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_set)?;
        // SAFETY: caller guarantees count readable bindings; null is allowed
        // only for an empty set. decode_binding_kind errors are mapped below.
        let raw: &[DxdDescriptorBinding] = if count == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(bindings, count) }
        };
        let mut decoded = Vec::with_capacity(raw.len());
        for binding in raw {
            let kind = decode_binding_kind(binding.kind)?;
            decoded.push(match kind {
                BindingKind::Buffer => DescriptorBinding::Buffer {
                    slot: binding.slot,
                    buffer: dxd_core::BufferId(binding.resource),
                },
                BindingKind::Texture => DescriptorBinding::Texture {
                    slot: binding.slot,
                    texture: dxd_core::TextureId(binding.resource),
                },
            });
        }
        let set = map_result(
            device
                .inner
                .create_descriptor_set(dxd_core::DescriptorSetLayoutId(layout), &decoded),
        )?;
        // SAFETY: checked non-null above.
        unsafe { *out_set = set.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy_descriptor_set(
    device: *mut DxdDevice,
    set: u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        // SAFETY: destroy is forwarded through the backend trait.
        map_result(
            device
                .inner
                .backend()
                .destroy_descriptor_set(dxd_core::DescriptorSetId(set)),
        )?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `out_pipeline` a valid writable
/// pointer. `layout` is a descriptor set layout created on `device`;
/// `pixel_shader` may be 0 for a vertex-only pipeline.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_graphics_pipeline(
    device: *mut DxdDevice,
    layout: u64,
    vertex_shader: u64,
    pixel_shader: u64,
    out_pipeline: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_pipeline)?;
        let desc = PipelineDesc {
            kind: PipelineKind::Graphics {
                vertex: dxd_core::ShaderId(vertex_shader),
                pixel: (pixel_shader != 0).then_some(dxd_core::ShaderId(pixel_shader)),
            },
            layout: dxd_core::DescriptorSetLayoutId(layout),
        };
        let id = map_result(device.inner.create_pipeline(desc))?;
        // SAFETY: checked non-null above.
        unsafe { *out_pipeline = id.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle, `desc` a readable full graphics
/// pipeline description, and `out_pipeline` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_graphics_pipeline2(
    device: *mut DxdDevice,
    desc: *const DxdGraphicsPipelineDesc,
    out_pipeline: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_pipeline)?;
        let raw = unsafe {
            desc.as_ref().ok_or_else(|| {
                set_last_error("pipeline description is null");
                DXD_ERR_INVALID_ARGUMENT
            })?
        };
        let num_targets = raw.num_render_targets as usize;
        if num_targets > raw.render_target_formats.len() {
            set_last_error("too many render target formats");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let num_elements = raw.num_input_elements as usize;
        if num_elements > raw.input_elements.len() {
            set_last_error("too many vertex input elements");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let mut render_target_formats = Vec::with_capacity(num_targets);
        for code in &raw.render_target_formats[..num_targets] {
            render_target_formats.push(map_result(decode_pipeline_texture_format(*code))?);
        }
        let depth_format = if raw.depth_format < 0 {
            None
        } else {
            Some(map_result(decode_pipeline_texture_format(
                raw.depth_format,
            ))?)
        };
        let mut input_layout = Vec::with_capacity(num_elements);
        for element in &raw.input_elements[..num_elements] {
            input_layout.push(VertexInputElement {
                slot: element.slot,
                offset: element.offset,
                format: map_result(decode_vertex_format(element.format))?,
                classification: map_result(decode_input_classification(element.classification))?,
                instance_step_rate: element.instance_step_rate,
            });
        }
        let topology_type = map_result(decode_topology_type(raw.topology_type))?;
        let fill_mode = map_result(decode_fill_mode(raw.fill_mode))?;
        let cull_mode = map_result(decode_cull_mode(raw.cull_mode))?;
        let depth_compare = map_result(decode_compare_op(raw.depth_compare))?;
        let mut write_mask = [0u8; 8];
        for (slot, mask) in write_mask.iter_mut().enumerate() {
            let value = raw.render_target_write_mask[slot];
            if value > 0xF {
                set_last_error("render target write mask exceeds RGBA bits");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            *mask = value as u8;
        }
        let desc = GraphicsPipelineDesc {
            base: PipelineDesc {
                kind: PipelineKind::Graphics {
                    vertex: dxd_core::ShaderId(raw.vertex_shader),
                    pixel: (raw.pixel_shader != 0).then_some(dxd_core::ShaderId(raw.pixel_shader)),
                },
                layout: dxd_core::DescriptorSetLayoutId(raw.layout),
            },
            state: GraphicsPipelineState {
                topology_type,
                sample_count: if raw.sample_count == 0 {
                    1
                } else {
                    raw.sample_count
                },
                input_layout,
                rasterizer: RasterizerState {
                    fill_mode,
                    cull_mode,
                    front_ccw: raw.front_ccw != 0,
                    depth_clip: raw.depth_clip != 0,
                },
                blend: BlendState {
                    alpha_to_coverage: raw.alpha_to_coverage != 0,
                    blend_enable_mask: raw.blend_enable_mask,
                    write_mask,
                },
                depth_stencil: DepthStencilState {
                    depth_enable: raw.depth_enable != 0,
                    depth_write: raw.depth_write != 0,
                    depth_compare,
                },
                render_target_formats,
                depth_format,
            },
        };
        let id = map_result(device.inner.create_graphics_pipeline(desc))?;
        // SAFETY: checked non-null above.
        unsafe { *out_pipeline = id.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle; `out_pipeline` a valid writable
/// pointer. `layout` is a descriptor set layout created on `device`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_create_compute_pipeline(
    device: *mut DxdDevice,
    layout: u64,
    compute_shader: u64,
    out_pipeline: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_pipeline)?;
        let desc = PipelineDesc {
            kind: PipelineKind::Compute {
                shader: dxd_core::ShaderId(compute_shader),
            },
            layout: dxd_core::DescriptorSetLayoutId(layout),
        };
        let id = map_result(device.inner.create_pipeline(desc))?;
        // SAFETY: checked non-null above.
        unsafe { *out_pipeline = id.0 };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_destroy_pipeline(
    device: *mut DxdDevice,
    pipeline: u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        // SAFETY: destroy is forwarded through the backend trait.
        map_result(
            device
                .inner
                .backend()
                .destroy_pipeline(dxd_core::PipelineId(pipeline)),
        )?;
        Ok(())
    })
}

/// # Safety
/// `out_list` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_create(out_list: *mut *mut DxdCommandList) -> c_int {
    guard(|| {
        out_ptr(out_list)?;
        let list = Box::new(DxdCommandList {
            inner: CommandList::new(),
        });
        // SAFETY: out_list is valid per the caller contract.
        unsafe { *out_list = Box::into_raw(list) };
        Ok(())
    })
}

/// # Safety
/// `list` must be null or a live handle from [`dxd_cmdlist_create`]. It must
/// not be used after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_destroy(list: *mut DxdCommandList) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !list.is_null() {
            // SAFETY: ownership returns to Rust here.
            drop(unsafe { Box::from_raw(list) });
        }
    }));
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_set_pipeline(
    list: *mut DxdCommandList,
    pipeline: u64,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner.set_pipeline(dxd_core::PipelineId(pipeline));
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_copy_buffer(
    list: *mut DxdCommandList,
    dst: u64,
    dst_offset: u64,
    src: u64,
    src_offset: u64,
    size: u64,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        map_result(list.inner.copy_buffer(
            dxd_core::BufferId(dst),
            dst_offset,
            dxd_core::BufferId(src),
            src_offset,
            size,
        ))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_copy_buffer_to_texture(
    list: *mut DxdCommandList,
    buffer: u64,
    buffer_offset: u64,
    texture: u64,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner.copy_buffer_to_texture(
            dxd_core::BufferId(buffer),
            buffer_offset,
            dxd_core::TextureId(texture),
        );
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_copy_texture_to_buffer(
    list: *mut DxdCommandList,
    texture: u64,
    buffer: u64,
    buffer_offset: u64,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner.copy_texture_to_buffer(
            dxd_core::TextureId(texture),
            dxd_core::BufferId(buffer),
            buffer_offset,
        );
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle; `dst`/`src` live texture
/// handles of the device.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_copy_texture_to_texture(
    list: *mut DxdCommandList,
    dst: u64,
    src: u64,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner
            .copy_texture_to_texture(dxd_core::TextureId(dst), dxd_core::TextureId(src));
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_bind_descriptor_set(
    list: *mut DxdCommandList,
    set: u64,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner
            .bind_descriptor_set(dxd_core::DescriptorSetId(set));
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_dispatch(
    list: *mut DxdCommandList,
    x: u32,
    y: u32,
    z: u32,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        map_result(list.inner.dispatch(x, y, z))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_draw(
    list: *mut DxdCommandList,
    vertex_count: u32,
    instance_count: u32,
    first_vertex: u32,
    first_instance: u32,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        map_result(
            list.inner
                .draw(vertex_count, instance_count, first_vertex, first_instance),
        )?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle; `targets` must point to
/// `count` readable texture handles (may be null when count is 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_bind_render_targets(
    list: *mut DxdCommandList,
    targets: *const u64,
    count: usize,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        if targets.is_null() && count != 0 {
            set_last_error("targets pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let mut decoded = Vec::with_capacity(count);
        if count > 0 {
            // SAFETY: caller guarantees count readable handles.
            let raw = unsafe { slice::from_raw_parts(targets, count) };
            for target in raw {
                decoded.push(dxd_core::TextureId(*target));
            }
        }
        list.inner.bind_render_targets(&decoded);
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle; `color` must point to four
/// readable floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_clear_render_target(
    list: *mut DxdCommandList,
    target: u64,
    color: *const f32,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        if color.is_null() {
            set_last_error("color pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        // SAFETY: caller guarantees four readable components.
        let rgba = unsafe { [*color, *color.add(1), *color.add(2), *color.add(3)] };
        list.inner
            .clear_render_target_view(dxd_core::TextureId(target), rgba);
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_bind_vertex_buffer(
    list: *mut DxdCommandList,
    slot: u32,
    buffer: u64,
    offset: u64,
    stride: u32,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        let buffer = (buffer != 0).then_some(dxd_core::BufferId(buffer));
        map_result(list.inner.bind_vertex_buffer(slot, buffer, offset, stride))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_bind_index_buffer(
    list: *mut DxdCommandList,
    buffer: u64,
    offset: u64,
    format: c_int,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        let format = match format {
            0 => IndexFormat::U16,
            1 => IndexFormat::U32,
            _ => {
                set_last_error("unknown index format");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
        };
        let buffer = (buffer != 0).then_some(dxd_core::BufferId(buffer));
        list.inner.bind_index_buffer(buffer, offset, format);
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_set_primitive_topology(
    list: *mut DxdCommandList,
    topology: u32,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        map_result(list.inner.set_primitive_topology(topology))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_draw_indexed(
    list: *mut DxdCommandList,
    index_count: u32,
    instance_count: u32,
    first_index: u32,
    base_vertex: c_int,
    first_instance: u32,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        map_result(list.inner.draw_indexed(
            index_count,
            instance_count,
            first_index,
            base_vertex,
            first_instance,
        ))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_reset(list: *mut DxdCommandList) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner.reset();
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle; `viewports` must point to
/// `count` readable viewport records (may be null when count is 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_set_viewports(
    list: *mut DxdCommandList,
    viewports: *const DxdViewport,
    count: usize,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        if viewports.is_null() && count != 0 {
            set_last_error("viewports pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let mut decoded = Vec::with_capacity(count);
        if count > 0 {
            // SAFETY: caller guarantees count readable viewport records.
            let raw = unsafe { slice::from_raw_parts(viewports, count) };
            for viewport in raw {
                decoded.push(map_result(Viewport::new(
                    viewport.x,
                    viewport.y,
                    viewport.width,
                    viewport.height,
                    viewport.min_depth,
                    viewport.max_depth,
                ))?);
            }
        }
        map_result(list.inner.set_viewports(&decoded))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle; `rects` must point to `count`
/// readable rect records (may be null when count is 0).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_set_scissor_rects(
    list: *mut DxdCommandList,
    rects: *const DxdRect,
    count: usize,
) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        if rects.is_null() && count != 0 {
            set_last_error("scissor rects pointer is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let mut decoded = Vec::with_capacity(count);
        if count > 0 {
            // SAFETY: caller guarantees count readable rect records.
            let raw = unsafe { slice::from_raw_parts(rects, count) };
            for rect in raw {
                decoded.push(map_result(ScissorRect::new(
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                ))?);
            }
        }
        map_result(list.inner.set_scissor_rects(&decoded))?;
        Ok(())
    })
}

/// # Safety
/// `list` must be a live command list handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_cmdlist_barrier_all(list: *mut DxdCommandList) -> c_int {
    guard(|| {
        let list = unsafe { list_mut(list) }?;
        list.inner.barrier(dxd_core::Barrier::All);
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle, `list` a live command list handle,
/// and `out_signal_value` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_submit(
    device: *mut DxdDevice,
    list: *const DxdCommandList,
    out_signal_value: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        let list = unsafe { list_ref(list) }?;
        out_ptr(out_signal_value)?;
        let value = map_result(device.inner.queue().submit(list.inner.commands()))?;
        // SAFETY: checked non-null above.
        unsafe { *out_signal_value = value };
        Ok(())
    })
}

/// # Safety
/// Same as [`dxd_device_submit`]; `wait_value` must be an earlier returned
/// timeline value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_submit_after(
    device: *mut DxdDevice,
    list: *const DxdCommandList,
    wait_value: u64,
    out_signal_value: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        let list = unsafe { list_ref(list) }?;
        out_ptr(out_signal_value)?;
        let value = map_result(
            device
                .inner
                .queue()
                .submit_after(list.inner.commands(), Some(wait_value)),
        )?;
        // SAFETY: checked non-null above.
        unsafe { *out_signal_value = value };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle and `out_value` a valid writable
/// pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_queue_poll(
    device: *const DxdDevice,
    out_value: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        out_ptr(out_value)?;
        let value = map_result(device.inner.queue().poll())?;
        // SAFETY: checked non-null above.
        unsafe { *out_value = value };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_device_queue_wait(device: *const DxdDevice, value: u64) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        map_result(device.inner.queue().wait(value))?;
        Ok(())
    })
}

/* ---- ABI v3: D3D12-style fences (docs/FRONTEND-D3D12.md §5 G1) ---- */

/// # Safety
/// `device` must be a live device handle and `out_fence` a valid writable
/// pointer; on success `*out_fence` receives a new fence handle owned by the
/// caller (release with [`dxd_fence_destroy`]).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_fence_create(
    device: *const DxdDevice,
    initial: u64,
    out_fence: *mut *mut DxFence,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        if out_fence.is_null() {
            set_last_error("out_fence is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let fence = map_result(device.inner.create_fence(initial))?;
        // SAFETY: checked non-null above; the pointer is freshly written.
        unsafe {
            *out_fence = Box::into_raw(Box::new(DxFence { inner: fence }));
        }
        Ok(())
    })
}

/// # Safety
/// `fence` must be null or a live fence handle from [`dxd_fence_create`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_fence_destroy(fence: *mut DxFence) -> c_int {
    guard(|| {
        if fence.is_null() {
            return Ok(());
        }
        // SAFETY: the caller hands over ownership of the live handle.
        drop(unsafe { Box::from_raw(fence) });
        Ok(())
    })
}

/// # Safety
/// `device` and `list` must be live handles, `fence` a live fence handle with
/// exclusive access, and `out_signal_value` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_fence_signal(
    device: *mut DxdDevice,
    list: *const DxdCommandList,
    fence: *mut DxFence,
    out_signal_value: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        let list = unsafe { list_ref(list) }?;
        let fence = unsafe { fence_mut(fence) }?;
        if out_signal_value.is_null() {
            set_last_error("out_signal_value is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let value = map_result(
            device
                .inner
                .signal_fence(list.inner.commands(), &mut fence.inner),
        )?;
        // SAFETY: checked non-null above.
        unsafe { *out_signal_value = value };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle, `fence` a live fence handle with
/// exclusive access, and `out_value` a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_fence_get_value(
    device: *const DxdDevice,
    fence: *mut DxFence,
    out_value: *mut u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        let fence = unsafe { fence_mut(fence) }?;
        if out_value.is_null() {
            set_last_error("out_value is null");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        let value = map_result(device.inner.fence_value(&mut fence.inner))?;
        // SAFETY: checked non-null above.
        unsafe { *out_value = value };
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle and `fence` a live fence handle with
/// exclusive access. Blocks until the fence's pending value retires; an
/// unsignaled fence returns immediately.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_fence_wait(device: *const DxdDevice, fence: *mut DxFence) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        let fence = unsafe { fence_mut(fence) }?;
        map_result(device.inner.wait_fence(&mut fence.inner))?;
        Ok(())
    })
}

/// # Safety
/// `device` must be a live device handle and `fence` a live fence handle with
/// exclusive access. Binds the fence to an existing timeline value without
/// submitting (the D3D12 `ID3D12CommandQueue::Signal` shape); frontends should
/// pass the value of the most recent submission.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dxd_fence_bind(
    device: *const DxdDevice,
    fence: *mut DxFence,
    value: u64,
) -> c_int {
    guard(|| {
        let device = unsafe { device_ref(device) }?;
        let fence = unsafe { fence_mut(fence) }?;
        map_result(device.inner.bind_fence(&mut fence.inner, value))?;
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Compute session C ABI (macOS/AGX)
//
// The proven native batch submission path (crates/dxd-agx::native_batch::
// BatchSession: captured G18G setup + dxdirect-authored dispatch stream,
// trap0 submission) behind an opaque handle. The Vulkan ICD
// (tools/dxd-vk-icd) uses it for compute execution and its self-test.
//
// Lifecycle: dxd_compute_open -> dxd_compute_run / dxd_compute_read_output
// -> dxd_compute_close. A single handle is not thread-safe.
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod compute_ffi {
    use super::{
        guard, set_last_error, DXD_ERR_BACKEND, DXD_ERR_INVALID_ARGUMENT,
    };
    use std::ffi::c_int;

    /// Opaque compute session handle (owned by the library).
    pub struct DxdComputeSession {
        pub inner: dxd_agx::native_batch::BatchSession,
    }

    /// SAFETY: the handle is exclusively owned by the caller per the
    /// documented lifecycle (open -> run/read -> close), so a mutable
    /// reference aliasing it is sound.
    unsafe fn session_ref<'a>(
        p: *mut DxdComputeSession,
    ) -> Result<&'a mut DxdComputeSession, c_int> {
        if p.is_null() {
            set_last_error("null compute session handle");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        Ok(unsafe { &mut *p })
    }

    /// Open a compute session: opens the G18G AGX service and replays the
    /// captured m6_batch setup (resources, bindings, command stream). No
    /// GPU work is submitted.
    ///
    /// # Safety
    /// `session` must be null or a pointer slot not yet closed.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_compute_open(
        session: *mut *mut DxdComputeSession,
    ) -> c_int {
        guard(|| {
            if session.is_null() {
                set_last_error("dxd_compute_open: null out-param");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            let opened =
                match dxd_agx::native_batch::BatchSession::setup(false) {
                    Ok(s) => s,
                    Err(e) => {
                        set_last_error(&format!("dxd_compute_open: {e}"));
                        return Err(DXD_ERR_BACKEND);
                    }
                };
            let boxed =
                Box::into_raw(Box::new(DxdComputeSession { inner: opened }));
            unsafe { *session = boxed };
            Ok(())
        })
    }

    /// Run the built-in compute workload once on the GPU: writes dxdirect's
    /// authored dispatch stream, zeroes the output window, submits via
    /// trap0, and polls until the output matches the capture's expected
    /// bytes. `dispatches` must be 64 (pinned workload; 0 means 64).
    /// `timeout_ms` bounds the output poll (0 means 5000).
    ///
    /// Returns DXD_OK on bit-exact GPU output, DXD_ERR_BACKEND on any
    /// failure or mismatch (details via dxd_last_error).
    ///
    /// # Safety
    /// `session` must be a live handle from dxd_compute_open.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_compute_run(
        session: *mut DxdComputeSession,
        dispatches: u32,
        timeout_ms: u32,
    ) -> c_int {
        guard(|| {
            let s = unsafe { session_ref(session)? };
            let n = if dispatches == 0 { 64 } else { dispatches as usize };
            if n != 64 {
                set_last_error(
                    "dxd_compute_run: dispatches must be 64 (pinned workload)",
                );
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            let timeout = std::time::Duration::from_millis(if timeout_ms == 0 {
                5000
            } else {
                timeout_ms as u64
            });
            if let Err(e) = s.inner.write_authored_stream(n) {
                set_last_error(&format!("dxd_compute_run: stream: {e}"));
                return Err(DXD_ERR_BACKEND);
            }
            if let Err(e) = s.inner.zero_output(s.inner.expected_len()) {
                set_last_error(&format!("dxd_compute_run: zero: {e}"));
                return Err(DXD_ERR_BACKEND);
            }
            if let Err(e) = s.inner.submit() {
                set_last_error(&format!("dxd_compute_run: submit: {e}"));
                return Err(DXD_ERR_BACKEND);
            }
            match s.inner.verify(timeout) {
                Ok(true) => Ok(()),
                Ok(false) => {
                    set_last_error("dxd_compute_run: output mismatch");
                    Err(DXD_ERR_BACKEND)
                }
                Err(e) => {
                    set_last_error(&format!("dxd_compute_run: verify: {e}"));
                    Err(DXD_ERR_BACKEND)
                }
            }
        })
    }

    /// Copy `len` bytes from the live GPU-computed output window. `len`
    /// must be <= the session's expected output length.
    ///
    /// # Safety
    /// `session` must be a live handle; `buf` writable for `len` bytes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_compute_read_output(
        session: *mut DxdComputeSession,
        buf: *mut u8,
        len: usize,
    ) -> c_int {
        guard(|| {
            let s = unsafe { session_ref(session)? };
            if buf.is_null() {
                set_last_error("dxd_compute_read_output: null buf");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            let mut tmp = vec![0u8; len];
            if let Err(e) = s.inner.read_output(&mut tmp) {
                set_last_error(&format!("dxd_compute_read_output: {e}"));
                return Err(DXD_ERR_BACKEND);
            }
            unsafe { std::ptr::copy_nonoverlapping(tmp.as_ptr(), buf, len) };
            Ok(())
        })
    }

    /// The session's expected output length in bytes (1024 for the captured
    /// workload); 0 when the handle is invalid.
    ///
    /// # Safety
    /// `session` must be a live handle from dxd_compute_open.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_compute_output_len(
        session: *const DxdComputeSession,
    ) -> usize {
        match unsafe { session_ref(session as *mut DxdComputeSession) } {
            Ok(s) => s.inner.expected_len(),
            Err(_) => 0,
        }
    }

    /// Close the session (releases the AGX connection and mappings).
    ///
    /// # Safety
    /// `session` must be a live handle from dxd_compute_open, or null.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_compute_close(
        session: *mut DxdComputeSession,
    ) {
        if !session.is_null() {
            drop(unsafe { Box::from_raw(session) });
        }
    }
}

// ---------------------------------------------------------------------------
// Template-engine template FFI (macOS AGX graphics, v0).
//
// Bridges the render_template carrier map (NOTES 2026-12-30) to C callers
// (the dxdirect Vulkan ICD): open a capture template, author the render
// pass parameters + shader code + geometry, render once on the GPU, and
// read back the resolved 8x8 output view.
//
// Lifecycle: dxd_template_open -> dxd_template_author (repeatable) ->
// dxd_template_render_view (repeatable) -> dxd_template_close. A single
// handle is not thread-safe.
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod template_ffi {
    use super::{
        guard, set_last_error, DXD_ERR_BACKEND, DXD_ERR_INVALID_ARGUMENT,
    };
    use dxd_agx::render_template::RenderTemplate;
    use std::ffi::c_int;

    /// FS code slot inside the shader-library region.
    const LIB_FS_OFFSET: usize = 0x6c0;
    /// Live VS unit inside the library region.
    const LIB_VS_OFFSET: usize = 0x780;
    /// VS code region capacity (up to the next container at +0x840).
    const LIB_VS_CAPACITY: usize = 0xc0;
    /// FS slot capacity (up to the VS container at +0x740).
    const LIB_FS_CAPACITY: usize = 0x80;
    /// The resolved 8x8 BGRA8 view lives at output-heap +0x200 (view #05).
    const VIEW_OFFSET: usize = 0x200;

    /// Opaque template-engine handle (owned by the library).
    pub struct DxdTemplateSession {
        pub template: RenderTemplate,
    }

    /// SAFETY: the handle is exclusively owned by the caller per the
    /// documented lifecycle, so a mutable reference aliasing it is sound.
    unsafe fn session_ref<'a>(
        p: *mut DxdTemplateSession,
    ) -> Result<&'a mut DxdTemplateSession, c_int> {
        if p.is_null() {
            set_last_error("null template session handle");
            return Err(DXD_ERR_INVALID_ARGUMENT);
        }
        Ok(unsafe { &mut *p })
    }

    /// Locate the captured shader-library region. Content-pinned: the
    /// library carries the VS container magic (`a3 00 01 00`) at +0x740
    /// and the FS code slot at +0x6c0. (Size/type alone is NOT unique —
    /// the capture also holds a 0x6c000 float-data region of the same
    /// program type; NOTES 2026-12-30 "shader-library region structure".)
    fn library_region(t: &RenderTemplate) -> Result<u64, c_int> {
        for res in &t.resources {
            if res.request.type_code != dxd_agx::render_template::TYPE_PROGRAM
                || res.reply.gpu_va == 0
            {
                continue;
            }
            if let Some(region) =
                t.regions.iter().find(|r| r.address == res.reply.gpu_va)
            {
                if region.data.len() > LIB_VS_OFFSET + 4
                    && region.data[0x740..0x744] == [0xa3, 0x00, 0x01, 0x00]
                {
                    return Ok(res.reply.gpu_va);
                }
            }
        }
        set_last_error("dxd_template: no shader-library region in capture");
        Err(DXD_ERR_BACKEND)
    }

    /// Open a template session from a raw capture file (tri_m6.cap shape:
    /// 44 setup calls, 26 regions, one TRAP0). No GPU work happens here.
    ///
    /// # Safety
    /// `cap_path` is a NUL-terminated path; `session` must be null or an
    /// uninitialized pointer slot.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_template_open(
        cap_path: *const std::ffi::c_char,
        session: *mut *mut DxdTemplateSession,
    ) -> c_int {
        guard(|| {
            if cap_path.is_null() || session.is_null() {
                set_last_error("dxd_template_open: null argument");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            let path = unsafe { std::ffi::CStr::from_ptr(cap_path) }
                .to_str()
                .map_err(|_| {
                    set_last_error("dxd_template_open: non-UTF8 path");
                    DXD_ERR_INVALID_ARGUMENT
                })?;
            let raw = std::fs::read(path).map_err(|e| {
                set_last_error(&format!("dxd_template_open: read {path}: {e}"));
                DXD_ERR_BACKEND
            })?;
            let template = RenderTemplate::from_capture(&raw).map_err(|e| {
                set_last_error(&format!("dxd_template_open: {e}"));
                DXD_ERR_BACKEND
            })?;
            let boxed = Box::into_raw(Box::new(DxdTemplateSession { template }));
            unsafe { *session = boxed };
            Ok(())
        })
    }

    /// Author one replayed render pass (all parameters from the carrier
    /// map, NOTES 2026-12-30):
    ///
    /// - `width`/`height`: RT dimensions (shmem#2 surface record; 1..4096)
    /// - `clear`: RGBA float4 clear color (PipelineState live copy)
    /// - `format`: VK_FORMAT_B8G8R8A8_UNORM (44) or VK_FORMAT_R8G8B8A8_UNORM
    ///   (37) — the surface-descriptor format byte
    /// - `vs`/`vs_len`: agx3c-compiled vertex machine code (≤ 192 bytes,
    ///   patched at library+0x780); required
    /// - `fs`/`fs_len`: agx3c-compiled fragment machine code (epilog
    ///   linked, ≤ 128 bytes, patched at library+0x6c0); NULL keeps the
    ///   captured FS
    /// - `verts`: six f32 (three float2 clip-space positions) rewritten
    ///   into the output-heap vertex slot
    ///
    /// # Safety
    /// `session` live; `vs`/`fs` (when non-null) readable for their lengths;
    /// `clear`/`verts` readable arrays.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_template_author(
        session: *mut DxdTemplateSession,
        width: u32,
        height: u32,
        clear: *const f32,
        format: i32,
        vs: *const u8,
        vs_len: usize,
        fs: *const u8,
        fs_len: usize,
        verts: *const f32,
    ) -> c_int {
        guard(|| {
            let s = unsafe { session_ref(session)? };
            if width == 0 || height == 0 || width > 4096 || height > 4096 {
                set_last_error("dxd_template_author: extent out of range");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            if clear.is_null() || verts.is_null() || vs.is_null() {
                set_last_error("dxd_template_author: null clear/verts/vs");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            if vs_len == 0 || vs_len > LIB_VS_CAPACITY {
                set_last_error("dxd_template_author: vs length out of range");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            if !fs.is_null() && (fs_len == 0 || fs_len > LIB_FS_CAPACITY) {
                set_last_error("dxd_template_author: fs length out of range");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            let t = &mut s.template;

            t.set_rt_size(width, height)
                .map_err(|e| {
                    set_last_error(&format!("dxd_template_author: {e}"));
                    DXD_ERR_BACKEND
                })?;

            let clr = unsafe { std::slice::from_raw_parts(clear, 4) };
            t.set_clear_color(clr[0], clr[1], clr[2], clr[3])
                .map_err(|e| {
                    set_last_error(&format!("dxd_template_author: {e}"));
                    DXD_ERR_BACKEND
                })?;

            let fmt = match format {
                44 => dxd_agx::render_template::PixelFormat::Bgra8Unorm,
                37 => dxd_agx::render_template::PixelFormat::Rgba8Unorm,
                _ => {
                    set_last_error("dxd_template_author: unsupported format");
                    return Err(DXD_ERR_INVALID_ARGUMENT);
                }
            };
            t.set_pixel_format(fmt)
                .map_err(|e| {
                    set_last_error(&format!("dxd_template_author: {e}"));
                    DXD_ERR_BACKEND
                })?;

            let lib_va = library_region(t)?;
            let vs_bytes = unsafe { std::slice::from_raw_parts(vs, vs_len) };
            t.patch_bytes(lib_va, LIB_VS_OFFSET, vs_bytes)
                .map_err(|e| {
                    set_last_error(&format!("dxd_template_author: vs patch: {e}"));
                    DXD_ERR_BACKEND
                })?;
            if !fs.is_null() {
                let fs_bytes = unsafe { std::slice::from_raw_parts(fs, fs_len) };
                t.patch_bytes(lib_va, LIB_FS_OFFSET, fs_bytes)
                    .map_err(|e| {
                        set_last_error(&format!("dxd_template_author: fs patch: {e}"));
                        DXD_ERR_BACKEND
                    })?;
            }

            let mut tri = [[0f32; 2]; 3];
            let flat = unsafe { std::slice::from_raw_parts(verts, 6) };
            for i in 0..3 {
                tri[i] = [flat[2 * i], flat[2 * i + 1]];
            }
            t.set_heap_vertices(tri)
                .map_err(|e| {
                    set_last_error(&format!("dxd_template_author: verts: {e}"));
                    DXD_ERR_BACKEND
                })?;
            Ok(())
        })
    }

    /// Render the authored pass once on the GPU and copy the resolved
    /// output view (output heap +0x200) into `buf` (`len` bytes, ≤ 64 KiB; the
    /// view window is the captured 8x8 resolve target — larger authored
    /// extents read past it until the view-coff chain authoring lands).
    /// Synchronous: the AGX session executes, waits a fixed 100 ms window
    /// (the captured triangle renders in ~2 ms), and reads back before
    /// returning.
    ///
    /// # Safety
    /// `session` live; `buf` writable for `len` bytes.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_template_render_view(
        session: *mut DxdTemplateSession,
        buf: *mut u8,
        len: usize,
    ) -> c_int {
        guard(|| {
            let s = unsafe { session_ref(session)? };
            if buf.is_null() || len == 0 || len > 65536 {
                set_last_error("dxd_template_render_view: bad buf/len");
                return Err(DXD_ERR_INVALID_ARGUMENT);
            }
            let events = s.template.events_without_expected();
            let mut rs = dxd_agx::render_session::RenderSession::open()
                .map_err(|e| {
                    set_last_error(&format!("dxd_template_render_view: open: {e}"));
                    DXD_ERR_BACKEND
                })?;
            rs.execute_events(&events).map_err(|e| {
                set_last_error(&format!("dxd_template_render_view: execute: {e}"));
                DXD_ERR_BACKEND
            })?;
            std::thread::sleep(std::time::Duration::from_millis(100));
            let heap_va = s
                .template
                .region(dxd_agx::render_template::RegionRole::OutputHeap)
                .map(|r| r.address)
                .ok_or_else(|| {
                    set_last_error("dxd_template_render_view: no OutputHeap");
                    DXD_ERR_BACKEND
                })?;
            let got = rs.read_region(heap_va, VIEW_OFFSET, len).map_err(|e| {
                set_last_error(&format!("dxd_template_render_view: read: {e}"));
                DXD_ERR_BACKEND
            })?;
            unsafe { std::ptr::copy_nonoverlapping(got.as_ptr(), buf, len) };
            Ok(())
        })
    }

    /// Close the handle (releases the template).
    ///
    /// # Safety
    /// `session` must be a live handle from dxd_template_open, or null.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dxd_template_close(session: *mut DxdTemplateSession) {
        if !session.is_null() {
            drop(unsafe { Box::from_raw(session) });
        }
    }

    /// Unused-carrier constants re-exported for C callers that want the
    /// raw bytes (format carriers): returns 1 when `fmt` maps to a known
    /// surface format.
    #[unsafe(no_mangle)]
    pub extern "C" fn dxd_template_format_known(format: i32) -> c_int {
        match format {
            44 | 37 => 1,
            _ => 0,
        }
    }
}
