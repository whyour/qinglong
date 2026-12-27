fn main() {
    println!(
        "cargo:rustc-env=QL_RUST_TARGET={}",
        std::env::var("TARGET").expect("Cargo target")
    );
}
