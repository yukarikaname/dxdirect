//! On CI runners (CI env set) emit `dxd_ci` so the hardware-gated test
//! files (tests/agx.rs, tests/native_replay.rs) compile themselves out —
//! CI machines have no AGX GPU. Local runs are unaffected.

fn main() {
    if std::env::var_os("CI").is_some() {
        println!("cargo:rustc-cfg=dxd_ci");
    }
    println!("cargo:rerun-if-env-changed=CI");
}
