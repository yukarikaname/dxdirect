//! dxdirect Android vendor kernel interfaces (no Vulkan, no vendor userspace
//! driver): the Android execution layer talks straight to the GPU kernel
//! driver through its UAPI ioctls.
//!
//!   Qualcomm Adreno -> KGSL `/dev/kgsl-3d0` (`kgsl` module; also the only
//!                      usable GPU interface on the live probe device:
//!                      Pixel 7 Pro `alioth` SM8250 / Adreno 650, kernel
//!                      4.19.157-perf, `CONFIG_QCOM_KGSL=y`,
//!                      `CONFIG_DRM_MSM=n`)
//!   ARM Mali        -> kbase `/dev/mali0` (`kbase` module; CSF arch >= 10,
//!                      JM arch <= 9)
//!   PowerVR         -> mainline `drm/imagination` render node (`pvr`
//!                      module; modern Rogue/D-Series VM/HWRT/free-list
//!                      architecture, NOT legacy SGX/Midgard ioctls and NOT
//!                      the out-of-tree proprietary `pvrsrvkm` Android
//!                      driver)
//!
//! The owner directive (ROADMAP): bypass Vulkan, drive the vendor kernel
//! interface directly; code first, verify on borrowed hardware. First-run
//! order is KGSL -> mali-kbase -> PVR. All ioctl numbers and struct sizes
//! were cross-checked against C translation units including the fetched
//! uapi headers (`kgsl` against `msm_kgsl.h`, `kbase` against
//! `mali_kbase_ioctl.h` + `mali_kbase_csf_ioctl.h`, `pvr` against
//! `pvr_drm.h` + `drm.h`); no header text is vendored.
//!
//! Live evidence: `kgsl` was exercised on the Pixel 7 Pro with a raw-syscall
//! probe (version 3.14.3.1, device id 1, chip id 0x06050002, GMEM 0x120000,
//! draw context create/destroy, GPUOBJ_ALLOC + mmap + readback + FREE,
//! GPUOBJ_SYNC, GPUMEM_SYNC_CACHE, READTIMESTAMP_CTXTID all rc 0). The
//! Adreno CP command-stream builder + ir3 compiler is the documented
//! first-run task; until it lands `submit_compute` reports `Unsupported`
//! while the raw kernel path is fully wired.

pub mod kbase;
pub mod kgsl;
pub mod pvr;

use dxd_core::BackendKind;
use dxd_linux::LinuxBackend;
use dxd_linux::vendor::Result;

/// Which Android GPU kernel driver a node belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidVendor {
    /// Qualcomm KGSL (`/dev/kgsl-3d0`).
    AdrenoKgsl,
    /// ARM Mali kbase (`/dev/mali0`).
    MaliKbase,
    /// Mainline PowerVR `drm/imagination` (`/dev/dri/renderD*` driven by
    /// `powervr`).
    PowerVr,
}

/// Enumerate Android GPU kernel driver nodes that exist on this system.
///
/// Order is the first-run priority (KGSL -> kbase -> PVR).
pub fn detect() -> Vec<(String, AndroidVendor)> {
    let mut out = Vec::new();
    for path in ["/dev/kgsl-3d0", "/dev/kgsl-2d0", "/dev/kgsl-2d1"] {
        if std::path::Path::new(path).exists() {
            out.push((path.to_string(), AndroidVendor::AdrenoKgsl));
            break;
        }
    }
    if std::path::Path::new("/dev/mali0").exists() {
        out.push(("/dev/mali0".to_string(), AndroidVendor::MaliKbase));
    }
    // Mainline PowerVR exposes a DRM render node whose driver symlink name
    // is `powervr` (or a `pvr*` char node on some older trees).
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if !name.starts_with("renderD") {
                continue;
            }
            let driver = std::fs::read_link(ent.path().join("device/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_default();
            if driver == "powervr" {
                out.push((format!("/dev/{}", name), AndroidVendor::PowerVr));
            }
        }
    }
    out
}

/// Open the vendor device for a detected Android node.
pub fn open(node: &str, vendor: AndroidVendor) -> Result<Box<dyn dxd_linux::vendor::VendorDevice>> {
    match vendor {
        AndroidVendor::AdrenoKgsl => Ok(Box::new(kgsl::KgslDev::open(node)?)),
        AndroidVendor::MaliKbase => Ok(Box::new(kbase::KbaseDev::open(node)?)),
        AndroidVendor::PowerVr => Ok(Box::new(pvr::PvrDev::open(node)?)),
    }
}

/// Open the dxd-core-facing Android backend for a vendor `BackendKind`.
///
/// Picks the matching detected node and wraps the vendor device in
/// [`LinuxBackend`] (shared resource/command-stream glue; no shader compiler
/// is wired yet — attach one with [`LinuxBackend::with_compiler`] when the
/// vendor ISA chain is available).
pub fn open_backend(kind: BackendKind) -> dxd_core::Result<LinuxBackend> {
    let (want, name) = match kind {
        BackendKind::AdrenoKgsl => (AndroidVendor::AdrenoKgsl, "Qualcomm Adreno (KGSL)"),
        BackendKind::MaliKbase => (AndroidVendor::MaliKbase, "ARM Mali (kbase)"),
        BackendKind::PowerVr => (AndroidVendor::PowerVr, "PowerVR (drm/imagination)"),
        _ => {
            return Err(dxd_core::Error::InvalidArgument(
                "not an Android vendor backend kind",
            ));
        }
    };
    let (node, vendor) = detect()
        .into_iter()
        .find(|(_, detected)| *detected == want)
        .ok_or_else(|| dxd_core::Error::Backend(format!("no {name} GPU kernel node detected")))?;
    let device = open(&node, vendor)?;
    Ok(LinuxBackend::new(device))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_runs_without_panic() {
        let _ = detect();
    }

    #[test]
    fn open_backend_rejects_linux_kinds() {
        for kind in [
            BackendKind::Mock,
            BackendKind::Agx,
            BackendKind::NvidiaRm,
            BackendKind::AmdDrm,
            BackendKind::IntelDrm,
            BackendKind::MsmDrm,
        ] {
            match open_backend(kind) {
                Err(dxd_core::Error::InvalidArgument(_)) => {}
                other => panic!("unexpected result for {kind:?}: {:?}", other.err()),
            }
        }
    }
}
