use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    println!("cargo:rerun-if-changed=website/bareed.ico");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let script = out.join("bareed.rc");
    let resource = out.join("bareed.res");
    std::fs::write(&script, "101 ICON \"website/bareed.ico\"\n").unwrap();
    let status = Command::new("rc.exe")
        .arg("/nologo")
        .arg("/fo")
        .arg(&resource)
        .arg(script)
        .status()
        .expect("Run Cargo from the Visual Studio Developer Command Prompt");
    assert!(status.success(), "Icon compilation failed");
    println!("cargo:rustc-link-arg={}", resource.display());
}
