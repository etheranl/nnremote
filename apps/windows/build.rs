fn main() {
    println!("cargo:rerun-if-changed=../../assets/logo/nnremote.ico");
    println!("cargo:rerun-if-changed=resources/nnremote.rc");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // MSVC release dead-code stripping & identical COMDAT folding (zero debug-mode LNK4075 warnings).
    if std::env::var("PROFILE").as_deref() == Ok("release")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=NNRemote=/OPT:REF");
        println!("cargo:rustc-link-arg-bin=NNRemote=/OPT:ICF");
    }

    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    let res_path = std::path::PathBuf::from(out_dir).join("nnremote.res");
    let Some(res_str) = res_path.to_str() else {
        return;
    };

    if let Ok(status) = std::process::Command::new("rc.exe")
        .args(["/nologo", "/fo", res_str, "resources/nnremote.rc"])
        .status()
    {
        if status.success() {
            println!("cargo:rustc-link-arg-bin=NNRemote={res_str}");
        }
    }
}
