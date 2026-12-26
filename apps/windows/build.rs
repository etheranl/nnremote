use std::env;
use std::path::PathBuf;
use std::process::Command;

// Cargo can locate link.exe even when the SDK tools aren't on the runner's PATH.
fn sdk_rc() -> Option<PathBuf> {
    let host = match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    };
    if let Some(dir) = env::var_os("WindowsSdkVerBinPath") {
        let tool = PathBuf::from(dir).join(host).join("rc.exe");
        if tool.is_file() {
            return Some(tool);
        }
    }
    let kits = env::var_os("WindowsSdkDir")
        .map(PathBuf::from)
        .or_else(|| {
            Some(PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10"))
        })?;
    let mut candidates = std::fs::read_dir(kits.join("bin"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(host).join("rc.exe"))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    candidates.sort();
    candidates.pop()
}

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    for file in [
        "../../assets/logo/nnremote.ico",
        "resources/nnremote.rc",
        "resources/nnremote.manifest",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    for key in ["RC", "WINDRES", "WindowsSdkDir", "WindowsSdkVerBinPath"] {
        println!("cargo:rerun-if-env-changed={key}");
    }

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let resource = out.join(if msvc { "nnremote.res" } else { "nnremote.o" });
    let mut tool = if msvc {
        if env::var("PROFILE").as_deref() == Ok("release") {
            println!("cargo:rustc-link-arg-bin=NNRemote=/OPT:REF");
            println!("cargo:rustc-link-arg-bin=NNRemote=/OPT:ICF");
        }
        let rc = env::var_os("RC").map(PathBuf::from).or_else(sdk_rc);
        if !cfg!(windows) && rc.is_none() {
            // Allow cargo check for the MSVC target from a non-Windows workstation.
            println!("cargo:warning=Cross-check without Windows SDK; set RC when linking NNRemote");
            return;
        }
        println!("cargo:rustc-link-arg-bin=NNRemote=/MANIFEST:NO");
        let mut cmd = Command::new(rc.unwrap_or_else(|| "rc.exe".into()));
        cmd.args(["/nologo", "/fo"])
            .arg(&resource)
            .arg("nnremote.rc");
        cmd
    } else {
        let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
        let windres = env::var_os("WINDRES").unwrap_or_else(|| {
            if cfg!(windows) {
                "windres".into()
            } else {
                format!("{arch}-w64-mingw32-windres").into()
            }
        });
        let mut cmd = Command::new(windres);
        cmd.args(["-i", "nnremote.rc", "-O", "coff", "-o"])
            .arg(&resource);
        cmd
    };
    let status = tool
        .current_dir("resources")
        .status()
        .expect("Windows resource compiler unavailable");
    assert!(
        status.success(),
        "Could not embed the NNRemote icon and manifest"
    );
    println!("cargo:rustc-link-arg-bin=NNRemote={}", resource.display());
}
