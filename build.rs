fn main() {
    let q = "vendor/quickjs-ng";
    let mut b = cc::Build::new();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // quickjs-ng needs C11 atomics under MSVC (flags as in its CMakeLists.txt).
        b.flag("/std:c11").flag("/experimental:c11atomics");
    }
    b.file("csrc/shim.c")
        .file(format!("{q}/libregexp.c"))
        .file(format!("{q}/libunicode.c"))
        .file(format!("{q}/dtoa.c"))
        .include(q)
        .define("_GNU_SOURCE", None)
        .define("WIN32_LEAN_AND_MEAN", None)
        .define("_WIN32_WINNT", "0x0A00")
        .opt_level(2)
        .warnings(false)
        .compile("quickjs");
    println!("cargo:rerun-if-changed=csrc/shim.c");
    println!("cargo:rerun-if-changed={q}");
}
