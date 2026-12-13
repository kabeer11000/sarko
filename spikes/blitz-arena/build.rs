fn main() {
    // QuickJS + the sarko C shim, shared with the root crate (see ../../build.rs).
    let q = "../../vendor/quickjs-ng";
    cc::Build::new()
        .file("../../csrc/shim.c")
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
    println!("cargo:rerun-if-changed=../../csrc/shim.c");
}
