//! Links clang's runtime on macOS, which the bundled ONNX Runtime needs.

fn main() {
    // The static ONNX Runtime CoreML objects use compiler-rt availability helpers.
    // Rust's linker invocation does not automatically include clang's runtime.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let output = std::process::Command::new("clang")
            .arg("--print-runtime-dir")
            .output()
            .expect("Apple command line tools are required");
        assert!(output.status.success(), "cannot locate clang runtime");
        let path = String::from_utf8(output.stdout).unwrap();
        println!("cargo:rustc-link-search=native={}", path.trim());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }
}
