//! NVIDIA vendor module.
//!
//! Execution today bridges to the PROVEN M1L runtime (bit-exact 3x on the
//! RTX 5060 test host; see m1l.rs for the encoded knowledge). A dxdirect-native RM/UVM
//! backend is the follow-up: the constants, ABI-drift record, QMD sizes,
//! compute classes and completion-protocol warnings in m1l.rs are its
//! starting point.

pub mod m1l;

use super::vendor::{
    CompiledProgram, DispatchArgs, GpuMem, Result, Submission, VendorDevice, VendorError, VendorKind,
};
use std::time::Duration;

pub struct NvidiaM1l {
    device_name: String,
}

impl NvidiaM1l {
    /// Open the NVIDIA path. `device_name` comes from PCI enumeration
    /// (vendor 0x10de); the M1L bridge target is the deployed M1L runtime.
    pub fn open(device_name: &str) -> Result<Self> {
        Ok(Self { device_name: device_name.to_string() })
    }

    /// The M1L knowledge bundle (constants + protocol record).
    pub fn knowledge(&self) -> &'static str {
        m1l::PROVEN_RUNTIME
    }
}

impl VendorDevice for NvidiaM1l {
    fn vendor(&self) -> VendorKind {
        VendorKind::Nvidia
    }

    fn device_name(&self) -> String {
        self.device_name.clone()
    }

    fn alloc_gpu(&mut self, _size: u64) -> Result<GpuMem> {
        Err(VendorError::Unsupported(
            "native RM/UVM alloc — bridge to the proven M1L runtime, or implement with m1l.rs constants (follow-up)",
        ))
    }

    fn free_gpu(&mut self, _mem: &GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("native RM/UVM free — follow-up"))
    }

    fn map_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("native RM/UVM map — follow-up"))
    }

    fn unmap_cpu(&mut self, _mem: &mut GpuMem) -> Result<()> {
        Err(VendorError::Unsupported("native RM/UVM unmap — follow-up"))
    }

    fn upload(&mut self, _mem: &mut GpuMem, _data: &[u8]) -> Result<()> {
        Err(VendorError::Unsupported("native RM/UVM upload — follow-up"))
    }

    fn download(&mut self, _mem: &GpuMem, _dst: &mut [u8]) -> Result<()> {
        Err(VendorError::Unsupported("native RM/UVM download — follow-up"))
    }

    fn load_program(&mut self, _prog: &CompiledProgram) -> Result<u64> {
        Err(VendorError::Unsupported("native NAK code load — follow-up (M1L runtime proven)"))
    }

    fn submit_compute(&mut self, _program: u64, _args: &DispatchArgs) -> Result<Submission> {
        Err(VendorError::Unsupported("native RM submit — follow-up (M1L runtime proven)"))
    }

    fn wait(&mut self, _sub: &Submission, _timeout: Duration) -> Result<()> {
        Err(VendorError::Unsupported("native RM wait — follow-up (M1L runtime proven)"))
    }
}