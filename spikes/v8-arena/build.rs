// Compiles the C++ side of sarko's v8::PageAllocator (shim/) against the prebuilt
// rusty_v8 headers.
fn main() {
    println!("cargo:rerun-if-changed=shim/arena_page_allocator.cc");
    cc::Build::new()
        .cpp(true)
        .file("shim/arena_page_allocator.cc")
        .include("v8-crate/v8/include")
        .flag("/std:c++20")
        .flag("/EHsc")
        .flag("/Zc:__cplusplus")
        .warnings(false)
        .compile("sarko_v8_shim");
}
