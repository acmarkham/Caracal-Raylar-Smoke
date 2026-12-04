fn main() {
    for name in [
        "RAYLAR_GIT_HASH",
        "RAYLAR_BUILD_TIMESTAMP",
        "AARDWOLF_BUILD_UNIX",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    if std::env::var_os("CARGO_FEATURE_FIRMWARE").is_none() {
        return;
    }
    let l4 = std::env::var_os("CARGO_FEATURE_BOARD_L4").is_some();
    let u5 = std::env::var_os("CARGO_FEATURE_BOARD_U5").is_some();
    assert!(std::env::var_os("CARGO_FEATURE_BENCH_L4_SD2K").is_none()
        || std::env::var_os("CARGO_FEATURE_BENCH_L4_SD4K").is_none(),
        "Select only one L4 stream buffer experiment");
    assert!(
        l4 ^ u5,
        "Select exactly one of board-l4 or board-u5; use scripts/build_aardwolf.py for both"
    );
    assert!(
        !u5 || std::env::var_os("CARGO_FEATURE_PROFILE_L4").is_none(),
        "profile-l4 cannot be combined with board-u5"
    );
    let target = if l4 {
        "thumbv7em-none-eabihf"
    } else {
        "thumbv8m.main-none-eabihf"
    };
    assert_eq!(
        std::env::var("TARGET").unwrap(),
        target,
        "Board/target mismatch"
    );
    assert!(
        std::env::var_os("CARGO_FEATURE_MONO").is_none(),
        "Aardwolf uses the shared paired profile; legacy mono/WAV reference modes are unsupported"
    );
    if !l4 {
        assert!(
            std::env::var_os("CARGO_FEATURE_BENCH_CODEC").is_none(),
            "The finite fixture bench is an L4 qualification adapter"
        );
    }
    if u5 {
        println!("cargo:rerun-if-changed=boards/u5/stack-check.x");
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::copy(
            "boards/u5/stack-check.x",
            out.join("common-u5-stack-check.x"),
        )
        .unwrap();
        println!("cargo:rustc-link-search={}", out.display());
        println!("cargo:rustc-link-arg-bins=-Tcommon-u5-stack-check.x");
    }
    if l4 {
        println!("cargo:rerun-if-changed=boards/l4/stack-check.x");
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::copy(
            "boards/l4/stack-check.x",
            out.join("common-l4-stack-check.x"),
        )
        .unwrap();
        println!("cargo:rustc-link-search={}", out.display());
        println!("cargo:rustc-link-arg-bins=-Tcommon-l4-stack-check.x");
    }
    // Establish the L4 SRAM2 stack overrides before cortex-m-rt evaluates its
    // stack assertions. Section-address assertions in our scripts are deferred.
    for arg in ["--nmagic", "-Tlink.x", "-Tdefmt.x"] {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
    let git = std::env::var("RAYLAR_GIT_HASH").unwrap_or_else(|_| {
        let r = std::process::Command::new("rtk")
            .args(["proxy", "git", "rev-parse", "--short=12", "HEAD"])
            .output()
            .unwrap();
        assert!(r.status.success());
        String::from_utf8(r.stdout).unwrap().trim().to_owned()
    });
    let seconds = std::env::var("AARDWOLF_BUILD_UNIX").unwrap_or_else(|_| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .to_string()
    });
    let status = std::process::Command::new("rtk")
        .args(["proxy", "git", "status", "--porcelain"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let mode = if std::env::var_os("CARGO_FEATURE_LOCAL_TIME").is_some() {
        "lab"
    } else {
        "gps"
    };
    let short = git.chars().take(12).collect::<String>();
    let identity = format!(
        "aardwolf:{}:{mode}:{short}:{}",
        if l4 { "L4" } else { "U5" },
        if status.stdout.is_empty() {
            "clean"
        } else {
            "dirty"
        }
    );
    assert!(identity.len() <= 64);
    println!("cargo:rustc-env=COMMON_FIRMWARE_ID={identity}");
    for (key, value) in [
        ("L4_GIT", git),
        ("L4_BUILD_UNIX", seconds),
        (
            "L4_GIT_STATE",
            if status.stdout.is_empty() {
                "clean".into()
            } else {
                "dirty".into()
            },
        ),
    ] {
        println!("cargo:rustc-env={key}={value}");
    }
}
