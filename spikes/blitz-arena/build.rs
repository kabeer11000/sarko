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
        if std::env::var_os("CARGO_FEATURE_SPIDERMONKEY").is_some() {
            // SpiderMonkey's allocations and page reservations go through src/js_sm/hooks/linux.rs.
            for f in ["malloc", "calloc", "realloc", "free", "malloc_usable_size", "memalign", "aligned_alloc", "posix_memalign", "strdup", "strndup", "mmap", "munmap", "exit"] {
                println!("cargo:rustc-link-arg=-Wl,--wrap={f}");
            }
            // The linker map locates SpiderMonkey's statics (src/js_sm/statics/linux.rs), as
            // /MAP does on Windows: <profile>/deps/<bin>.map, read from beside the exe.
            let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
            let deps = out.ancestors().nth(3).unwrap().join("deps");
            for bin in ["browser", "sarko_content", "sarko-host", "bench", "corpus"] {
                println!("cargo:rustc-link-arg-bin={bin}=-Wl,-Map={}", deps.join(format!("{}.map", bin.replace('-', "_"))).display());
            }
        }
    }
    println!("cargo:rerun-if-changed=../../csrc/shim.c");
}
