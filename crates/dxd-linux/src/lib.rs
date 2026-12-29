//! dxdirect Linux D3D12 vendor execution layer.
//!
//! Architecture (ARCHITECTURE.md): dxdirect runs Direct3D 12 at native
//! speed on macOS AND Linux. On Linux the D3D path has no Vulkan
//! runtime, no vkd3d-proton, no DXVK — each vendor is driven through its
//! kernel interface:
//!
//!   AMD    -> /dev/kfd (KFD ioctls) + HSA packets + ACO compiler
//!   Intel  -> /dev/dri/renderD* (DRM/GEM/execbuffer) + brw CS compiler
//!   NVIDIA -> RM/UVM — execution bridged to the PROVEN M1L runtime;
//!             knowledge encoded in nvidia::m1l (bit-exact 3x on the RTX 5060 test host)
//!
//! Above the vendor layer sits the dxdirect execution discipline that
//! the Mac line proved wins (0.108-0.6 us/dispatch, 57-99.8% below the
//! translation stacks): pre-encoded command streams, batched submits,
//! zero per-dispatch API processing. Each vendor module here is only
//! "how to talk to that kernel" — the discipline is vendor-agnostic.
//!
//! STATUS (owner directive 2026-12-27: "implement the code; verify on
//! borrowed hardware"): kernel-interface structs and ioctl numbers are
//! encoded from the vendored uapi headers (crates/dxd-linux/uapi/). NO device
//! verification has run — no AMD/Intel hardware on hand. Every
//! unverified constant/protocol carries an XREF marker; the per-vendor
//! first-run verification plan lives in crates/dxd-linux/README.md.
//!
//! The core-facing glue is `backend::LinuxBackend`: a dxd-core `Backend`
//! over any `VendorDevice` (resource tables, validated command streams,
//! CPU-side copies/fills/clears over vendor memory, and the compute
//! dispatch path compile -> load_program -> submit_compute -> wait).
//! `open_backend` opens the detected vendor node for a BackendKind; the
//! vendor ISA/graphics packet work remains the first-run task.

pub mod amd;
pub mod backend;
pub mod intel;
pub mod nvidia;
pub mod qualcomm;
pub mod vendor;

pub use backend::{LinuxBackend, ProgramCompiler};
use dxd_core::BackendKind;
pub use vendor::VendorKind;
use vendor::{Result, VendorError};

/// Which vendor a render/kfd node belongs to (PCI vendor id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedVendor {
    Amd,
    Intel,
    Nvidia,
    /// Qualcomm Adreno via the upstream MSM DRM render node.
    Qualcomm,
}

/// Enumerate GPU render nodes and their vendors via sysfs PCI ids.
///
/// Scans /sys/class/drm/card*/device for vendor ids:
///   0x1002 AMD, 0x8086 Intel, 0x10de NVIDIA.
pub fn detect() -> Vec<(String, DetectedVendor)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return out;
    };
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        // renderD* nodes are the compute-safe ones (no modesetting).
        if !name.starts_with("renderD") {
            continue;
        }
        let vendor_path = ent.path().join("device/vendor");
        let v = match std::fs::read_to_string(&vendor_path)
            .ok()
            .and_then(|s| u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok())
        {
            Some(0x1002) => DetectedVendor::Amd,
            Some(0x8086) => DetectedVendor::Intel,
            Some(0x10de) => DetectedVendor::Nvidia,
            _ => {
                // Qualcomm GPUs on Linux are platform devices (no PCI
                // vendor file); identify them by the DRM driver name.
                let driver = std::fs::read_link(ent.path().join("device/driver"))
                    .ok()
                    .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                if driver == "msm" || driver == "msm_drm" {
                    DetectedVendor::Qualcomm
                } else {
                    continue;
                }
            }
        };
        out.push((format!("/dev/{}", name), v));
    }
    out
}

/// Open the vendor device for a detected node.
///
/// AMD needs both the KFD fd and the DRM render-node fd (ACQUIRE_VM
/// binds them); this opens KFD on gpu_id 0 for the first detected AMD
/// node (multi-GPU enumeration is a follow-up).
pub fn open(node: &str, v: DetectedVendor) -> Result<Box<dyn vendor::VendorDevice>> {
    match v {
        DetectedVendor::Amd => {
            let drm_fd = open_render_fd(node)?;
            let dev = amd::AmdKfd::open(0, drm_fd);
            // After ACQUIRE_VM the KFD process context holds its own
            // reference to the VM; the DRM fd can be closed (standard
            // KFD usage).
            // SAFETY: drm_fd is ours and unused after the ACQUIRE_VM
            // inside AmdKfd::open.
            unsafe { libc::close(drm_fd) };
            Ok(Box::new(dev?))
        }
        DetectedVendor::Intel => Ok(Box::new(intel::IntelDrmDev::open(node)?)),
        DetectedVendor::Nvidia => Ok(Box::new(nvidia::NvidiaM1l::open(node)?)),
        DetectedVendor::Qualcomm => Ok(Box::new(qualcomm::MsmDrmDev::open(node)?)),
    }
}

fn open_render_fd(node: &str) -> Result<std::os::unix::io::RawFd> {
    // SAFETY: plain libc open; fd returned to the caller (dup'd above).
    let fd = unsafe {
        libc::open(
            std::ffi::CString::new(node).unwrap().as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(VendorError::Io(
            "render node open",
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        ));
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_runs_without_panic() {
        // Whatever GPUs exist (or none, in CI), detection must not panic.
        let _ = detect();
    }

    #[test]
    fn vendor_kind_names() {
        assert_eq!(VendorKind::Amd.name(), "amd");
        assert_eq!(VendorKind::Intel.name(), "intel");
        assert_eq!(VendorKind::Nvidia.name(), "nvidia");
        assert_eq!(VendorKind::Qualcomm.name(), "qualcomm");
        assert_eq!(VendorKind::Adreno.name(), "adreno");
        assert_eq!(VendorKind::Mali.name(), "mali");
        assert_eq!(VendorKind::PowerVr.name(), "powervr");
    }
}
/// Open the dxd-core-facing Linux backend for a vendor `BackendKind`.
///
/// Picks the first render node whose PCI vendor id matches the requested
/// vendor and wraps the vendor device in [`LinuxBackend`] (no shader
/// compiler is wired yet; attach one with [`LinuxBackend::with_compiler`]
/// when the vendor ISA chain is available).
pub fn open_backend(kind: BackendKind) -> dxd_core::Result<LinuxBackend> {
    let (want, name) = match kind {
        BackendKind::NvidiaRm => (DetectedVendor::Nvidia, "NVIDIA"),
        BackendKind::AmdDrm => (DetectedVendor::Amd, "AMD"),
        BackendKind::IntelDrm => (DetectedVendor::Intel, "Intel"),
        BackendKind::MsmDrm => (DetectedVendor::Qualcomm, "Qualcomm Adreno (MSM DRM)"),
        _ => {
            return Err(dxd_core::Error::InvalidArgument(
                "not a Linux vendor backend kind",
            ));
        }
    };
    let (node, vendor) = detect()
        .into_iter()
        .find(|(_, detected)| *detected == want)
        .ok_or_else(|| dxd_core::Error::Backend(format!("no {name} GPU render node detected")))?;
    let device = open(&node, vendor)?;
    Ok(LinuxBackend::new(device))
}
