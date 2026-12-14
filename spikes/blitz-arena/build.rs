fn main() {
    // QuickJS + the sarko C shim, shared with the root crate (see ../../build.rs).
    let q = "../../vendor/quickjs-ng";
    let mut b = cc::Build::new();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // SpiderMonkey builds (feature `spidermonkey`) are MSVC builds; quickjs-ng needs C11
        // atomics there (flags as in its CMakeLists.txt).
        b.flag("/std:c11").flag("/experimental:c11atomics");
    }
    b.file("../../csrc/shim.c")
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
    // Snapshots hold raw code pointers: on Linux link a non-PIE executable so the image loads
    // at its linked address in every process (the /DYNAMICBASE:NO of .cargo/config.toml). Here,
    // not in rustflags: there it would also hit proc macros, which must link as shared objects.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-no-pie");
    }
    println!("cargo:rerun-if-changed=../../csrc/shim.c");
}
