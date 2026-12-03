fn main() {
    println!("cargo:rerun-if-env-changed=U5_MATRIX_PATHS");
    println!("cargo:rerun-if-env-changed=CONFIG_TEST_ID");
    println!(
        "cargo:rustc-env=CONFIG_TEST_ID={}",
        std::env::var("CONFIG_TEST_ID").unwrap_or_else(|_| "manual".into())
    );
    println!("cargo:rustc-link-arg-bins=--nmagic");
    println!("cargo:rustc-link-arg-bins=-Tlink.x");
    println!("cargo:rustc-link-arg-bins=-Tdefmt.x");
}
