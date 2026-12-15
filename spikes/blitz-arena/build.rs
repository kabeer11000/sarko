fn main() {
    // Snapshots hold raw code pointers: on Linux link a non-PIE executable so the image loads
    // at its linked address in every process (the /DYNAMICBASE:NO of .cargo/config.toml). Here,
    // not in rustflags: there it would also hit proc macros, which must link as shared objects.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-no-pie");
        // SpiderMonkey's allocations and page reservations go through src/js_sm/hooks/linux.rs.
        for f in ["malloc", "calloc", "realloc", "free", "malloc_usable_size", "memalign", "aligned_alloc", "posix_memalign", "strdup", "strndup", "mmap", "munmap", "exit"] {
            println!("cargo:rustc-link-arg=-Wl,--wrap={f}");
        }
        // The linker map locates SpiderMonkey's statics (src/js_sm/statics/linux.rs), as /MAP
        // does on Windows: <profile>/deps/<bin>.map, read from beside the exe.
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let deps = out.ancestors().nth(3).unwrap().join("deps");
        for bin in ["browser", "sarko_content", "sarko-host", "bench", "corpus"] {
            println!("cargo:rustc-link-arg-bin={bin}=-Wl,-Map={}", deps.join(format!("{}.map", bin.replace('-', "_"))).display());
        }
    }
    // Content process (tasks/sandbox.md). /FIXED: no .reloc section, so the image can only load
    // at its linked base (snapshots hold code pointers; an AppContainer token forces
    // relocation, which then fails loudly at spawn instead of later at revive).
    // /DELAYLOAD: the shared library links window, GPU and COM DLLs the content process never
    // calls; loaded eagerly, their init makes win32k calls, which the win32k lockdown refuses.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-arg-bin=sarko_content=/FIXED");
        for dll in ["user32", "gdi32", "d3d11", "dxgi", "opengl32", "dwrite", "ole32", "oleaut32", "shell32", "setupapi", "mfplat", "mfreadwrite", "combase", "crypt32", "dbghelp", "userenv", "dwmapi"] {
            println!("cargo:rustc-link-arg-bin=sarko_content=/DELAYLOAD:{dll}.dll");
        }
        println!("cargo:rustc-link-arg-bin=sarko_content=delayimp.lib");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
