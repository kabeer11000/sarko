fn main() {
    // Snapshots hold raw code pointers: on Linux link a non-PIE executable so the image loads
    // at its linked address in every process (Windows uses ASLR plus rebase, tasks/aslr.md). Here,
    // not in rustflags: there it would also hit proc macros, which must link as shared objects.
    // The root crate's test exe revives arenas across processes, so it needs this too.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-no-pie");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
