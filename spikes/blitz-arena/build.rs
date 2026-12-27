fn main() {
    // Snapshots hold raw code pointers: on Linux link a non-PIE executable so the image loads
    // at its linked address in every process (Windows uses ASLR plus rebase, tasks/aslr.md). Here,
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
    // Content process (tasks/sandbox.md). ASLR like every exe (snapshots rebase, tasks/aslr.md).
    // /DELAYLOAD: the shared library links window, GPU and COM DLLs the content process never
    // calls; loaded eagerly, their init makes win32k calls, which the win32k lockdown refuses.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        for dll in ["user32", "gdi32", "d3d11", "dxgi", "opengl32", "dwrite", "ole32", "oleaut32", "shell32", "setupapi", "mfplat", "mfreadwrite", "combase", "crypt32", "dbghelp", "userenv", "dwmapi", "dcomp"] {
            // browser.exe --content is the content process of process-per-tab mode.
            for bin in ["browser", "sarko_content"] {
                println!("cargo:rustc-link-arg-bin={bin}=/DELAYLOAD:{dll}.dll");
            }
        }
        println!("cargo:rustc-link-arg-bin=browser=delayimp.lib");
        println!("cargo:rustc-link-arg-bin=sarko_content=delayimp.lib");
    }
    // D3D12's shader compiler compiled into the exe (render.rs Gpu::dxc_file writes it to the
    // data folder at first use), so a release is one file. From DXC_DLL, else the newest
    // Windows SDK. Without one, builds still work: D3D12 then needs dxcompiler.dll beside the
    // exe, else Vulkan goes first.
    println!("cargo:rustc-check-cfg=cfg(sarko_dxc)");
    println!("cargo:rerun-if-env-changed=DXC_DLL");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let sdk = std::path::Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
        // Newest Windows SDK copy of an x64 tool (dxcompiler.dll, rc.exe).
        let newest = |file: &str| {
            let mut v: Vec<_> = std::fs::read_dir(sdk).ok()?.filter_map(|e| e.ok()).map(|e| e.path().join("x64").join(file)).filter(|p| p.is_file()).collect();
            // 10.0.N.0 folder names: compare the build numbers, not the strings.
            v.sort_by_key(|p| p.parent().and_then(|x| x.parent()).and_then(|d| d.file_name()).map(|n| n.to_string_lossy().split('.').map(|x| x.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>()));
            v.pop()
        };
        if let Some(dll) = std::env::var_os("DXC_DLL").map(std::path::PathBuf::from).or_else(|| newest("dxcompiler.dll")) {
            println!("cargo:rustc-cfg=sarko_dxc");
            println!("cargo:rustc-env=SARKO_DXC_DLL={}", dll.display());
            println!("cargo:rerun-if-changed={}", dll.display());
        }
        // App icon (assets/logo.svg rendered to assets/logo.ico) as resource 1 of the browser and
        // the embedding host: Explorer and the taskbar show it, and bin/browser.rs sets it on
        // the window. Skipped without the SDK's rc.exe (cross builds).
        let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets").join("logo.ico");
        println!("cargo:rerun-if-changed={}", ico.display());
        if let Some(rc) = newest("rc.exe") {
            let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
            let (rc_file, res) = (out.join("sarko.rc"), out.join("sarko.res"));
            let _ = std::fs::write(&rc_file, format!("1 ICON \"{}\"\n", ico.display().to_string().replace('\\', "\\\\")));
            let ok = std::process::Command::new(rc).args(["/nologo", "/fo"]).arg(&res).arg(&rc_file).status().is_ok_and(|s| s.success());
            if ok {
                for bin in ["browser", "sarko-host"] {
                    println!("cargo:rustc-link-arg-bin={bin}={}", res.display());
                }
            } else {
                println!("cargo:warning=rc.exe failed: no app icon in this build");
            }
        }
    }
    // Chrome DevTools front end for F12 (src/devtools/frontend.rs): the pinned archive that
    // scripts/fetch-devtools.sh downloads, embedded as is. A release never ships without it.
    println!("cargo:rustc-check-cfg=cfg(sarko_devtools_ui)");
    println!("cargo:rerun-if-env-changed=SARKO_RELEASE_TAG");
    let ui = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.fetched/devtools/chii.tgz");
    println!("cargo:rerun-if-changed={}", ui.display());
    if ui.is_file() {
        println!("cargo:rustc-cfg=sarko_devtools_ui");
        println!("cargo:rustc-env=SARKO_DEVTOOLS_TGZ={}", ui.display());
    } else if std::env::var_os("SARKO_RELEASE_TAG").is_some() {
        panic!("DevTools front end missing: run scripts/fetch-devtools.sh");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
