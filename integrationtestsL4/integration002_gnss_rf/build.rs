fn main() {
    for name in ["RF_STATE_SECONDS", "RF_WARMUP_SECONDS", "RF_DUMMY_KIB_S"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=stack-check.x");
    if std::env::var_os("CARGO_FEATURE_FIRMWARE").is_none() {
        return;
    }
    assert_eq!(std::env::var("TARGET").unwrap(), "thumbv7em-none-eabihf");
    for (name, default, min, max) in [
        ("RF_STATE_SECONDS", 20, 10, 600),
        ("RF_WARMUP_SECONDS", 60, 0, 3600),
        ("RF_DUMMY_KIB_S", 128, 2, 1024),
    ] {
        let value = std::env::var(name)
            .map(|v| v.parse::<u32>().expect(name))
            .unwrap_or(default);
        assert!((min..=max).contains(&value), "{name} outside {min}..={max}");
        println!("cargo:rustc-env={name}={value}");
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::copy("stack-check.x", out.join("stack-check.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    for arg in ["--nmagic", "-Tstack-check.x", "-Tlink.x", "-Tdefmt.x"] {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
}
