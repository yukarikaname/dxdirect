//! Rust foundation for the dxdirect AGX backend (ADR-0005).
//!
//! First increment: the proven IOKit bring-up path from `backends/agx`
//! (agx-g16 lineage) — AGX accelerator service discovery across GPU
//! generations, device open, and the kext version query. The command
//! submission path is ported here step by step as it is validated; this
//! crate is the long-term Rust home of the AGX backend that both the
//! D3D11/D3D12 frontend and the macOS Vulkan ICD sit on.
//!
//! Everything here talks to IOKit directly. No Metal, no Vulkan runtime.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

/// IOKit service client types, from the validated C bring-up.
#[cfg(target_os = "macos")]
pub const IOSURFACE_SERVICE_TYPE: u32 = 0x0;
#[cfg(target_os = "macos")]
pub const AGX_SERVICE_TYPE: u32 = 0x100005;

/// Size of the GET_VERSION response struct (validated shape on macOS 26/27).
#[cfg(target_os = "macos")]
pub const AGX_VERSION_SIZE: usize = 456;

/// Offset of the kext build-date C string inside the version response.
#[cfg(target_os = "macos")]
pub const AGX_BUILD_DATE_OFFSET: usize = 25 * 8;

/// Selectors of the validated C device-init sequence (`backends/agx/agx.c`).
#[cfg(target_os = "macos")]
pub mod selector {
    /// IOSurfaceRoot: unknown struct method (40-byte response).
    pub const IOSURFACE_UNKD: u32 = 0xD;
    /// IOSurfaceRoot: graphics comm-page address (scalar).
    pub const IOSURFACE_GET_GRAPHICS_COMM_PAGE_ADDRESS: u32 = 0x20;
    /// AGX: unknown struct method (0-byte response, 64-byte buffer).
    pub const AGX_UNK0: u32 = 0x0;
    /// AGX: unknown struct method (536-byte response).
    pub const AGX_UNK2: u32 = 0x2;
    /// AGX: unknown struct method (32-byte response).
    pub const AGX_UNK5: u32 = 0x5;
    /// AGX: kext version (456-byte response).
    pub const AGX_GET_VERSION: u32 = 0x102;
    /// AGX: unknown struct method (152-byte response).
    pub const AGX_UNK100: u32 = 0x100;
    /// AGX: USC profile init (72-byte request with op 0x0B, 72-byte response).
    pub const AGX_USC_PROFILE_INIT: u32 = 0x105;
}

/// Request opcode byte for USC profile init.
#[cfg(target_os = "macos")]
pub const USC_PROFILE_INIT_OP: u8 = 0x0B;

/// Known AGX accelerator service names, newest generation first (see
/// [`chip::KNOWN_SERVICE_NAMES`]; covers G13–G18 and the known board
/// variants). The kext name encodes the GPU generation (G13 = M1 ...
/// G18 = M6); on macOS the dynamic IORegistry scan in
/// [`enumerate_agx_services`] is the primary discovery path and this list
/// is the fallback.
#[cfg(target_os = "macos")]
pub const AGX_SERVICE_NAMES: &[&str] = chip::KNOWN_SERVICE_NAMES;

#[cfg(target_os = "macos")]
pub(crate) mod ffi {
    use std::ffi::{c_char, c_void};

    pub type MachPort = u32;
    pub type IoObject = u32;
    pub type IoIterator = u32;
    pub type KernReturn = i32;
    pub type CfDictionary = *const c_void;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        /// Returns a +1 retained matching dictionary (consumed by
        /// `IOServiceGetMatchingService`).
        pub fn IOServiceNameMatching(name: *const c_char) -> CfDictionary;
        /// Consumes one reference of `matching`; returns 0 when no service
        /// matches.
        pub fn IOServiceGetMatchingService(master_port: MachPort, matching: CfDictionary)
            -> IoObject;
        /// Class-name matching dictionary (consumed by the matching call);
        /// matches the class and its subclasses.
        pub fn IOServiceMatching(name: *const c_char) -> CfDictionary;
        /// Returns an iterator over every matching service (released with
        /// `IOObjectRelease`).
        pub fn IOServiceGetMatchingServices(
            master_port: MachPort,
            matching: CfDictionary,
            iterator: *mut IoIterator,
        ) -> KernReturn;
        /// Next service from an iterator (0 at the end; each one released by
        /// the caller).
        pub fn IOIteratorNext(iterator: IoIterator) -> IoObject;
        /// Registry entry name (the AGX service class name here).
        pub fn IORegistryEntryGetName(entry: IoObject, name: *mut c_char) -> KernReturn;
        pub fn IOServiceOpen(
            service: IoObject,
            owner: MachPort,
            type_: u32,
            connection: *mut MachPort,
        ) -> KernReturn;
        pub fn IOServiceClose(connection: MachPort) -> KernReturn;
        pub fn IOObjectRelease(object: IoObject) -> KernReturn;
        #[allow(clippy::too_many_arguments)]
        pub fn IOConnectCallStructMethod(
            connection: MachPort,
            selector: u32,
            input: *const c_void,
            input_cnt: usize,
            output: *mut c_void,
            output_cnt: *mut usize,
        ) -> KernReturn;
        pub fn IOConnectCallScalarMethod(
            connection: MachPort,
            selector: u32,
            input: *const u64,
            input_cnt: u32,
            output: *mut u64,
            output_cnt: *mut u32,
        ) -> KernReturn;
        /// Full-form call with scalar AND struct inputs/outputs (the
        /// ALLOCATE_MEM path uses struct-in + struct-out, no scalars).
        ///
        /// NOTE: the two struct counts are `size_t` (u64), NOT u32 — the C
        /// header declares `size_t inputStructCnt` and `size_t *
        /// outputStructCnt`. Getting these wrong leaves the high 32 bits of
        /// the count register unspecified (arm64) and makes the kernel write
        /// 8 bytes through a 4-byte pointer; both show up as random
        /// kIOReturnIPCError (0xe00002bf) on ALLOCATE_MEM. Verified against
        /// IOKitLib.h on macOS 27.
        #[allow(clippy::too_many_arguments)]
        pub fn IOConnectCallMethod(
            connection: MachPort,
            selector: u32,
            scalar_input: *const u64,
            scalar_input_cnt: u32,
            struct_input: *const c_void,
            struct_input_cnt: usize,
            scalar_output: *mut u64,
            scalar_output_cnt: *mut u32,
            struct_output: *mut c_void,
            struct_output_cnt: *mut usize,
        ) -> KernReturn;
        pub fn IOConnectTrap1(connection: MachPort, index: i32, p1: usize) -> KernReturn;
        /// Family-specific notification port registration (the C bring-up
        /// pairs this with the CREATE_NOTIFICATION_QUEUE response id).
        pub fn IOConnectSetNotificationPort(
            connection: MachPort,
            kind: u32,
            port: MachPort,
            reference: u64,
        ) -> KernReturn;
        /// Data-queue notification port allocation (IODataQueueClient.h).
        pub fn IODataQueueAllocateNotificationPort() -> MachPort;
        /// Ring-nonempty check over the shared IODataQueueMemory.
        pub fn IODataQueueDataAvailable(queue: *const c_void) -> u8;
        /// Dequeue one entry (size in/out); advances the consumer head.
        pub fn IODataQueueDequeue(
            queue: *mut c_void,
            data: *mut c_void,
            data_size: *mut u32,
        ) -> KernReturn;
    }

    // `mach_task_self()` is a macro over this extern global (mach_init.h).
    unsafe extern "C" {
        pub static mach_task_self_: MachPort;
    }
}

#[cfg(target_os = "macos")]
impl std::fmt::Display for AgxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ServiceNotFound(what) => write!(f, "no IOKit service: {what}"),
            Self::Open(code) => write!(f, "IOServiceOpen failed: kern_return 0x{code:x}"),
            Self::MethodCall(selector, code) => {
                write!(f, "selector 0x{selector:x} failed: kern_return 0x{code:x}")
            }
            Self::VersionShape(len) => {
                write!(f, "GET_VERSION returned {len} bytes, expected {AGX_VERSION_SIZE}")
            }
            Self::Shape(what) => write!(f, "unexpected response shape: {what}"),
        }
    }
}

#[cfg(target_os = "macos")]
impl std::error::Error for AgxError {}

/// Errors from the IOKit bring-up path. Plain data, so they can cross a C
/// ABI later unchanged.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgxError {
    /// No matching IOKit service (or no AGX accelerator at all).
    ServiceNotFound(&'static str),
    /// `IOServiceOpen` failed with a kern_return code.
    Open(i32),
    /// A struct/scalar method call failed with its selector and kern_return.
    MethodCall(u32, i32),
    /// GET_VERSION returned an unexpected response size.
    VersionShape(usize),
    /// A response had an unexpected shape (e.g. wrong ALLOCATE_MEM size).
    Shape(&'static str),
}

#[cfg(target_os = "macos")]
type Result<T> = std::result::Result<T, AgxError>;

#[cfg(target_os = "macos")]
fn service_exists(name: &str) -> bool {
    let Ok(c_name) = std::ffi::CString::new(name) else {
        return false;
    };
    // SAFETY: IOKit calls with a valid NUL-terminated name; the matching
    // dictionary is consumed by IOServiceGetMatchingService, and any
    // returned service reference is released here.
    unsafe {
        let dict = ffi::IOServiceNameMatching(c_name.as_ptr());
        if dict.is_null() {
            return false;
        }
        let svc = ffi::IOServiceGetMatchingService(0, dict);
        if svc == 0 {
            return false;
        }
        ffi::IOObjectRelease(svc);
        true
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn open_service(name: &str, type_: u32) -> Option<(ffi::IoObject, ffi::MachPort)> {
    let c_name = std::ffi::CString::new(name).ok()?;
    // SAFETY: see service_exists; on open failure the service reference is
    // released and no connection is returned.
    unsafe {
        let dict = ffi::IOServiceNameMatching(c_name.as_ptr());
        if dict.is_null() {
            return None;
        }
        let svc = ffi::IOServiceGetMatchingService(0, dict);
        if svc == 0 {
            return None;
        }
        let mut port = 0u32;
        let ret = ffi::IOServiceOpen(svc, ffi::mach_task_self_, type_, &mut port);
        if ret != 0 {
            ffi::IOObjectRelease(svc);
            return None;
        }
        Some((svc, port))
    }
}

/// Enumerate every present `AGXAccelerator*` service through the IOKit
/// registry (class match on `AGXAccelerator`, which covers subclasses such
/// as `AGXAcceleratorG18G` and any board variant/revision not in the static
/// list), newest known generation first. Each entry carries the parsed
/// [`chip::AgxChip`] when the name follows the known scheme.
#[cfg(target_os = "macos")]
pub fn enumerate_agx_services() -> Vec<(String, Option<chip::AgxChip>)> {
    let mut names: Vec<String> = Vec::new();
    // SAFETY: IOServiceMatching returns a +1 retained dictionary that
    // IOServiceGetMatchingServices consumes; the iterator and every service
    // reference are released before returning.
    unsafe {
        let matching = ffi::IOServiceMatching(c"AGXAccelerator".as_ptr());
        if !matching.is_null() {
            let mut iter: ffi::IoIterator = 0;
            if ffi::IOServiceGetMatchingServices(0, matching, &mut iter) == 0 && iter != 0 {
                loop {
                    let svc = ffi::IOIteratorNext(iter);
                    if svc == 0 {
                        break;
                    }
                    let mut buf = [0i8; 128];
                    let kr = ffi::IORegistryEntryGetName(svc, buf.as_mut_ptr());
                    ffi::IOObjectRelease(svc);
                    if kr != 0 {
                        continue;
                    }
                    let bytes: Vec<u8> = buf
                        .iter()
                        .take_while(|&&b| b != 0)
                        .map(|&b| b as u8)
                        .collect();
                    if let Ok(name) = String::from_utf8(bytes) {
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
                ffi::IOObjectRelease(iter);
            }
        }
    }
    let mut entries: Vec<(String, Option<chip::AgxChip>)> = names
        .into_iter()
        .map(|name| {
            let parsed = chip::AgxChip::parse_service_name(&name);
            (name, parsed)
        })
        .collect();
    entries.sort_by(|a, b| match (a.1, b.1) {
        (Some(ca), Some(cb)) => cb
            .generation
            .number()
            .cmp(&ca.generation.number())
            .then_with(|| a.0.cmp(&b.0)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.0.cmp(&a.0),
    });
    entries
}

/// Which known AGX accelerator service names resolve on this machine,
/// without opening any connection.
#[cfg(target_os = "macos")]
pub fn probe_services() -> Vec<(&'static str, bool)> {
    AGX_SERVICE_NAMES
        .iter()
        .map(|name| (*name, service_exists(name)))
        .collect()
}

/// An opened AGX accelerator user client: the live service/connection
/// handles plus the identity parsed from the service name.
#[cfg(target_os = "macos")]
pub struct OpenedAgx {
    /// The service name that was opened (e.g. `AGXAcceleratorG18G`).
    pub name: String,
    /// Parsed chip identity, `None` if the name is not in the known scheme.
    pub chip: Option<chip::AgxChip>,
    /// Retained IOKit service object (release on teardown).
    pub service: ffi::IoObject,
    /// Open user-client connection (close on teardown).
    pub conn: ffi::MachPort,
}

/// Open the first resolvable AGX accelerator: dynamically enumerated
/// services (newest generation first), then the static known-name list as
/// a fallback. Works across the M1–M6 family because discovery is by
/// registry class, not a fixed six-name list.
#[cfg(target_os = "macos")]
pub fn open_first_agx(client_type: u32) -> Option<OpenedAgx> {
    let dynamic = enumerate_agx_services();
    for (name, chip) in &dynamic {
        if let Some((service, conn)) = open_service(name, client_type) {
            return Some(OpenedAgx {
                name: name.clone(),
                chip: *chip,
                service,
                conn,
            });
        }
    }
    for &name in AGX_SERVICE_NAMES {
        if dynamic.iter().any(|(n, _)| n == name) {
            continue;
        }
        if let Some((service, conn)) = open_service(name, client_type) {
            return Some(OpenedAgx {
                name: name.to_string(),
                chip: chip::AgxChip::parse_service_name(name),
                service,
                conn,
            });
        }
    }
    None
}

/// Errors from [`open_g18g_capture_agx`].
#[cfg(target_os = "macos")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenAgxError {
    /// No AGX accelerator service resolved.
    NoService,
    /// A device opened, but the chip does not support G18G capture replay
    /// (the payload is the opened service name).
    UnsupportedChip(String),
}

/// Open the first AGX accelerator and require the G18G capture-replay
/// capability. The captured compute/render streams are G18G-only, so on
/// any other chip this fails closed: the opened user client is closed and
/// `UnsupportedChip(service_name)` is returned instead of submitting
/// foreign bytes to the GPU.
#[cfg(target_os = "macos")]
pub fn open_g18g_capture_agx(
    client_type: u32,
) -> std::result::Result<OpenedAgx, OpenAgxError> {
    let opened = open_first_agx(client_type).ok_or(OpenAgxError::NoService)?;
    if opened
        .chip
        .is_some_and(|c| c.capabilities().g18g_capture_replay)
    {
        return Ok(opened);
    }
    // SAFETY: both handles are live and owned by `opened`; closed once here.
    unsafe {
        ffi::IOServiceClose(opened.conn);
        ffi::IOObjectRelease(opened.service);
    }
    Err(OpenAgxError::UnsupportedChip(opened.name))
}

/// Owns partially opened IOKit handles. Closes everything still live when
/// dropped, so early-return error paths cannot leak connections; on success
/// the guard is disarmed and ownership moves into [`AgxDevice`].
#[cfg(target_os = "macos")]
struct HandleGuard {
    iosrf_service: ffi::IoObject,
    iosrf_port: ffi::MachPort,
    agx_service: ffi::IoObject,
    agx_port: ffi::MachPort,
}

#[cfg(target_os = "macos")]
impl HandleGuard {
    const fn new() -> Self {
        Self {
            iosrf_service: 0,
            iosrf_port: 0,
            agx_service: 0,
            agx_port: 0,
        }
    }

    /// Take the handles without closing (success path); Drop then no-ops.
    ///
    /// NOTE: fields are zeroed individually, never via `*self = Self::new()`:
    /// assigning to a `Drop` type drops the old value, which re-enters
    /// `Drop::drop` → `close_live` → assign → … infinitely (stack overflow).
    fn disarm(&mut self) {
        self.agx_port = 0;
        self.agx_service = 0;
        self.iosrf_port = 0;
        self.iosrf_service = 0;
    }

    fn close_live(&mut self) {
        // SAFETY: each nonzero handle is live and owned by this guard; the
        // fields are zeroed after closing, so every handle is released at
        // most once (and the zeroing never re-enters Drop).
        unsafe {
            if self.agx_port != 0 {
                ffi::IOServiceClose(self.agx_port);
            }
            if self.agx_service != 0 {
                ffi::IOObjectRelease(self.agx_service);
            }
            if self.iosrf_port != 0 {
                ffi::IOServiceClose(self.iosrf_port);
            }
            if self.iosrf_service != 0 {
                ffi::IOObjectRelease(self.iosrf_service);
            }
        }
        self.disarm();
    }
}

#[cfg(target_os = "macos")]
impl Drop for HandleGuard {
    fn drop(&mut self) {
        self.close_live();
    }
}

/// One struct-method call with a zeroed input and a fixed output buffer,
/// mirroring the C bring-up's `IOConnectCallStructMethod(port, sel, NULL, 0,
/// resp, &size)` pattern.
#[cfg(target_os = "macos")]
fn struct_call(port: ffi::MachPort, sel: u32, buf: &mut [u8]) -> Result<()> {
    let mut len = buf.len();
    // SAFETY: buf is `buf.len()` bytes; len is in/out for the call.
    let ret = unsafe {
        ffi::IOConnectCallStructMethod(
            port,
            sel,
            std::ptr::null(),
            0,
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if ret != 0 {
        return Err(AgxError::MethodCall(sel, ret));
    }
    Ok(())
}

/// The USC profile init call: a 72-byte request whose first byte is the
/// opcode, and a 72-byte response (C: `agx_usc_profile_init`).
#[cfg(target_os = "macos")]
fn usc_profile_init(port: ffi::MachPort) -> Result<()> {
    let mut req = [0u8; 72];
    req[0] = USC_PROFILE_INIT_OP;
    let mut resp = [0u8; 72];
    let mut len = resp.len();
    // SAFETY: req/resp are 72 bytes each; len is in/out.
    let ret = unsafe {
        ffi::IOConnectCallStructMethod(
            port,
            selector::AGX_USC_PROFILE_INIT,
            req.as_ptr().cast(),
            req.len(),
            resp.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if ret != 0 {
        return Err(AgxError::MethodCall(selector::AGX_USC_PROFILE_INIT, ret));
    }
    Ok(())
}

/// An opened, initialized AGX device: IOSurfaceRoot + one AGX accelerator
/// connection, the graphics comm-page address, and the kext version blob.
/// Drop closes both connections.
#[cfg(target_os = "macos")]
pub struct AgxDevice {
    service_name: String,
    chip: Option<chip::AgxChip>,
    agx_service: ffi::IoObject,
    agx_port: ffi::MachPort,
    iosrf_service: ffi::IoObject,
    iosrf_port: ffi::MachPort,
    comm_page_address: u64,
    version: [u8; AGX_VERSION_SIZE],
    build_date: String,
}

#[cfg(target_os = "macos")]
impl AgxDevice {
    /// Open IOSurfaceRoot and the first present AGX accelerator, then run
    /// the validated device-init sequence: IOSurfaceRoot UNKD + graphics
    /// comm page, AGX UNK2 / UNK0 / UNK5 / GET_VERSION / UNK100, and the USC
    /// profile init. Mirrors `agx_create_device` + `agx_usc_profile_init`
    /// from the C bring-up; on any failure every opened handle is closed.
    pub fn open() -> Result<Self> {
        let trace = std::env::var_os("DXD_AGX_TRACE").is_some();
        macro_rules! trace {
            ($($arg:tt)*) => {
                if trace {
                    eprintln!("trace: {}", format_args!($($arg)*));
                }
            };
        }
        let mut guard = HandleGuard::new();

        let (iosrf_service, iosrf_port) =
            open_service("IOSurfaceRoot", IOSURFACE_SERVICE_TYPE)
                .ok_or(AgxError::ServiceNotFound("IOSurfaceRoot"))?;
        guard.iosrf_service = iosrf_service;
        guard.iosrf_port = iosrf_port;
        trace!("IOSurfaceRoot open");

        // IOSurfaceRoot init (C: agx_create_device).
        let mut unkd = [0u8; 40];
        struct_call(iosrf_port, selector::IOSURFACE_UNKD, &mut unkd)?;
        trace!("UNKD ok");
        let mut comm_page = 0u64;
        let mut cnt = 1u32;
        // SAFETY: comm_page is a live local; cnt is in/out = 1 (uint32 per
        // the IOKitLib.h signature).
        trace!("comm page scalar");
        let ret = unsafe {
            ffi::IOConnectCallScalarMethod(
                iosrf_port,
                selector::IOSURFACE_GET_GRAPHICS_COMM_PAGE_ADDRESS,
                std::ptr::null(),
                0,
                &mut comm_page,
                &mut cnt,
            )
        };
        trace!("comm page ret={ret} value={comm_page:#x}");
        if ret != 0 {
            return Err(AgxError::MethodCall(
                selector::IOSURFACE_GET_GRAPHICS_COMM_PAGE_ADDRESS,
                ret,
            ));
        }

        // Open the first present AGX accelerator (dynamic family scan).
        let opened =
            open_first_agx(AGX_SERVICE_TYPE).ok_or(AgxError::ServiceNotFound("AGXAccelerator"))?;
        let service_name = opened.name;
        let chip = opened.chip;
        let agx_port = opened.conn;
        guard.agx_service = opened.service;
        guard.agx_port = agx_port;
        trace!("AGX open: {service_name} ({chip:?})");

        // AGX init in the C order; only GET_VERSION has a validated response
        // shape, the rest only need ret == 0 (same as C).
        let mut unk2 = [0u8; 536];
        trace!("UNK2");
        struct_call(agx_port, selector::AGX_UNK2, &mut unk2)?;
        let mut unk0 = [0u8; 64];
        trace!("UNK0");
        struct_call(agx_port, selector::AGX_UNK0, &mut unk0)?;
        let mut unk5 = [0u8; 32];
        trace!("UNK5");
        struct_call(agx_port, selector::AGX_UNK5, &mut unk5)?;
        trace!("UNK5 ok");

        let mut version = [0u8; AGX_VERSION_SIZE];
        let mut len = AGX_VERSION_SIZE;
        trace!("GET_VERSION");
        // SAFETY: version buffer is AGX_VERSION_SIZE bytes; len is in/out.
        let ret = unsafe {
            ffi::IOConnectCallStructMethod(
                agx_port,
                selector::AGX_GET_VERSION,
                std::ptr::null(),
                0,
                version.as_mut_ptr().cast(),
                &mut len,
            )
        };
        trace!("GET_VERSION ret={ret} len={len}");
        if ret != 0 {
            return Err(AgxError::MethodCall(selector::AGX_GET_VERSION, ret));
        }
        if len != AGX_VERSION_SIZE {
            return Err(AgxError::VersionShape(len));
        }

        let mut unk100 = [0u8; 152];
        trace!("UNK100");
        struct_call(agx_port, selector::AGX_UNK100, &mut unk100)?;
        trace!("UNK100 ok");

        trace!("USC profile init");
        usc_profile_init(agx_port)?;
        trace!("USC ok");

        let build_date = {
            let tail = &version[AGX_BUILD_DATE_OFFSET..];
            let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
            String::from_utf8_lossy(&tail[..end]).into_owned()
        };
        trace!("build_date = {build_date:?}");

        let device = Self {
            service_name,
            chip,
            agx_service: guard.agx_service,
            agx_port: guard.agx_port,
            iosrf_service: guard.iosrf_service,
            iosrf_port: guard.iosrf_port,
            comm_page_address: comm_page,
            version,
            build_date,
        };
        trace!("device built");
        guard.disarm();
        trace!("disarmed");
        Ok(device)
    }

    /// The graphics comm-page address from IOSurfaceRoot.
    pub fn comm_page_address(&self) -> u64 {
        self.comm_page_address
    }

    /// The AGX service name that was opened (e.g. `AGXAcceleratorG18G`).
    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    /// Parsed chip identity (generation/variant/revision), `None` if the
    /// opened service name is outside the known AGX scheme.
    pub fn chip(&self) -> Option<chip::AgxChip> {
        self.chip
    }

    /// The kext build date string from GET_VERSION.
    pub fn build_date(&self) -> &str {
        &self.build_date
    }

    /// Raw AGX connection port, for the command-path selectors ported later.
    pub fn agx_port(&self) -> ffi::MachPort {
        self.agx_port
    }

    /// Raw IOSurfaceRoot connection port.
    pub fn iosrf_port(&self) -> ffi::MachPort {
        self.iosrf_port
    }

    /// The full GET_VERSION response blob.
    pub fn version_blob(&self) -> &[u8; AGX_VERSION_SIZE] {
        &self.version
    }
}

#[cfg(target_os = "macos")]
impl Drop for AgxDevice {
    fn drop(&mut self) {
        // SAFETY: the connections and service references are owned by this
        // struct and released exactly once, here.
        unsafe {
            ffi::IOServiceClose(self.agx_port);
            ffi::IOObjectRelease(self.agx_service);
            ffi::IOServiceClose(self.iosrf_port);
            ffi::IOObjectRelease(self.iosrf_service);
        }
    }
}

#[cfg(target_os = "macos")]
#[cfg(test)]
mod tests {
    use super::*;

    /// True on CI runners (GitHub Actions sets CI=true), which have no
    /// AGX GPU access — hardware tests skip there instead of failing.
    fn on_ci_runner() -> bool {
        std::env::var_os("CI").is_some()
    }

    #[test]
    fn finds_a_known_agx_service_on_this_machine() {
        let found: Vec<&str> = probe_services()
            .into_iter()
            .filter(|&(_, present)| present)
            .map(|(name, _)| name)
            .collect();
        if found.is_empty() {
            if on_ci_runner() {
                eprintln!("skip: no AGXAccelerator* service visible on CI runner");
                return;
            }
            panic!("no AGXAccelerator* service found; probe list may be stale");
        }
    }

    #[test]
    fn opens_device_and_runs_the_full_init_sequence() {
        let device = match AgxDevice::open() {
            Ok(d) => d,
            Err(e) => {
                if on_ci_runner() {
                    eprintln!("skip: cannot open AGX device on CI runner ({e})");
                    return;
                }
                panic!("open the AGX device: {e}");
            }
        };
        assert!(
            device.service_name().starts_with("AGXAccelerator"),
            "unexpected service {}",
            device.service_name()
        );
        let build_date = device.build_date();
        assert!(!build_date.is_empty(), "kext build date is empty");
        assert!(
            build_date
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == ':' || c == '-'),
            "build date looks wrong: {build_date:?}"
        );
        assert_ne!(
            device.comm_page_address(),
            0,
            "graphics comm-page address is zero"
        );
        assert_ne!(device.agx_port(), 0);
        assert_ne!(device.iosrf_port(), 0);
        let chip = device.chip().expect("service name must parse as a chip");
        assert_eq!(chip.service_name(), device.service_name());
        assert!(chip.capabilities().device_open);
    }

    /// The dynamic family scan finds the machine's accelerator by registry
    /// class (not a fixed name list), newest generation first, and the
    /// static probe list falls back when enumeration returns nothing.
    #[test]
    fn family_scan_lists_the_present_accelerator() {
        let found = enumerate_agx_services();
        if found.is_empty() {
            if on_ci_runner() {
                eprintln!("skip: no AGXAccelerator* service visible on CI runner");
                return;
            }
            panic!("IORegistry class scan found no AGXAccelerator service");
        }
        assert!(
            found.iter().any(|(name, chip)| {
                name.starts_with("AGXAccelerator")
                    && chip.is_some_and(|c| c.capabilities().device_open)
            }),
            "no parsed AGX chip in {found:?}"
        );
        let gens: Vec<u32> = found
            .iter()
            .filter_map(|(_, c)| c.map(|c| c.generation.number()))
            .collect();
        assert!(gens.windows(2).all(|w| w[0] >= w[1]), "{gens:?}");
    }
}


/// Buffer (BO) allocation over the proven sel-0x09 ALLOCATE_MEM path
/// (`backends/agx/agx.c: agx_bo_alloc`): one struct-in/struct-out call
/// returns {gpu_va, cpu mapping, index, guid} — the CPU mapping comes back
/// with the allocation, no separate map call.
#[cfg(target_os = "macos")]
pub mod buffer {
    use super::ffi::{self, KernReturn};
    use std::ffi::c_void;
    use super::AgxDevice;
    use super::AgxError;

    /// AGX_SELECTOR_ALLOCATE_MEM (validated C bring-up).
    pub const SELECTOR_ALLOCATE_MEM: u32 = 0x9;
    /// AGX_SELECTOR_TRAP1_FREE_MEM.
    pub const TRAP1_FREE_MEM: i32 = 0x1;

    /// Agx_Bo_Desc defaults from the proven C path (agx_bo_desc_init).
    const BO_BITS_BASE: u32 = 0x430;
    const MEM_TYPE_UNK: u32 = 0x08000000;
    const WIDTH_HEIGHT: u32 = 0x10001;
    const DESC_SIZE: usize = 0x68;
    /// Agx_Create_Bo_Resp is 88 bytes (gpu_va, cpu, record_cpu, three unknowns,
/// index, root_size, guid, shared_guid, four unknowns, sub_size). The kext's
/// external method declares struct_out_sz=88 and the IOKit glue rejects a
/// mismatched caller count with 0xe00002c2 — verified empirically.
const RESP_SIZE: usize = 0x58;

    /// A live buffer object: kext index, GPU VA, CPU mapping address, size.
    #[derive(Debug, Clone, Copy)]
    pub struct AgxBuffer {
        pub index: u32,
        pub gpu_va: u64,
        /// CPU mapping address as an integer (the kext's resp.cpu); cast to
        /// a pointer only while the BO is alive.
        pub cpu: usize,
        pub size: u64,
        pub guid: u64,
    }

    impl AgxBuffer {
        /// SAFETY: the returned pointer is valid while the BO lives (the
        /// backend destroys BOs only through `free`, under its lock).
        pub unsafe fn cpu_ptr(&self) -> *mut u8 {
            self.cpu as *mut u8
        }
    }

    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    fn get_u32(buf: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
    }

    fn get_u64(buf: &[u8], off: usize) -> u64 {
        u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
    }

    /// Allocate a CPU-visible BO of `size` bytes.
    pub fn alloc(device: &AgxDevice, size: u64) -> Result<AgxBuffer, AgxError> {
        if size == 0 {
            return Err(AgxError::Shape("buffer size must be non-zero"));
        }
        let mut desc = [0u8; DESC_SIZE];
        put_u32(&mut desc, 0x08, WIDTH_HEIGHT);
        put_u32(&mut desc, 0x0c, 1);
        desc[0x10] = 1;
        desc[0x11] = 1;
        desc[0x12] = 0;
        desc[0x13] = 1; // bytes_per_pixel
        put_u32(&mut desc, 0x14, BO_BITS_BASE);
        put_u64(&mut desc, 0x48, size); // root_size
        put_u32(&mut desc, 0x58, MEM_TYPE_UNK); // type

        if std::env::var_os("DXD_AGX_DUMP_DESC").is_some() {
            eprint!("desc:");
            for b in desc.iter() {
                eprint!(" {b:02x}");
            }
            eprintln!();
        }
        let mut resp = [0u8; RESP_SIZE];
        let mut resp_sz: usize = RESP_SIZE;
        let kr: KernReturn = unsafe {
            ffi::IOConnectCallMethod(
                device.agx_port(),
                SELECTOR_ALLOCATE_MEM,
                std::ptr::null(),
                0,
                desc.as_ptr().cast::<c_void>(),
                DESC_SIZE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                resp.as_mut_ptr().cast::<c_void>(),
                &mut resp_sz,
            )
        };
        if kr != 0 {
            return Err(AgxError::MethodCall(SELECTOR_ALLOCATE_MEM, kr));
        }
        if resp_sz != RESP_SIZE {
            return Err(AgxError::Shape("ALLOCATE_MEM response size mismatch"));
        }
        let cpu = get_u64(&resp, 0x08);
        if cpu == 0 {
            return Err(AgxError::Shape("ALLOCATE_MEM returned no CPU mapping"));
        }
        Ok(AgxBuffer {
            index: get_u32(&resp, 0x24),
            gpu_va: get_u64(&resp, 0x00),
            cpu: cpu as usize,
            size,
            guid: get_u64(&resp, 0x30),
        })
    }

    /// Free a BO by kext index (IOConnectTrap1 on the same port — the C
    /// bring-up's agx_trap_connection is the identity).
    pub fn free(device: &AgxDevice, index: u32) -> Result<(), AgxError> {
        let kr = unsafe { ffi::IOConnectTrap1(device.agx_port(), TRAP1_FREE_MEM, index as usize) };
        if kr != 0 {
            return Err(AgxError::MethodCall(TRAP1_FREE_MEM as u32, kr));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub mod backend;
#[cfg(target_os = "macos")]
pub use backend::AgxBackend;
#[cfg(target_os = "macos")]
pub mod native_ops;
#[cfg(target_os = "macos")]
pub mod native_ops_batch;
#[cfg(target_os = "macos")]
pub mod native;
#[cfg(target_os = "macos")]
pub mod native_batch;

/// Apple AGX chip family map (M1–M6 / G13–G18): service-name parsing,
/// known variants, and the per-generation capability matrix. Pure Rust,
/// host-independent.
pub mod chip;

/// G17/G18 render descriptor encoder — pure Rust, host-independent
/// (adapted from the MIT-licensed asahi Linux M5 graphics backend; see
/// `render/mod.rs` and THIRD_PARTY.md).
pub mod render;

/// AGX IOKit capture-format parser + address remap — pure Rust,
/// host-independent (see `cap.rs`).
pub mod cap;

/// G18G batched-compute command-stream authoring — pure Rust,
/// host-independent (template + per-dispatch parameter rule; see
/// `batch_stream.rs`).
pub mod batch_stream;
pub mod render_stream;
pub mod render_template;

/// Native render replay: executes a parsed G18G capture's setup sequence +
/// TRAP0 submit through dxdirect's own IOKit path (the M1 triangle proof).
#[cfg(target_os = "macos")]
pub mod render_session;
