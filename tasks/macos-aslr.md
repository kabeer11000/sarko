> Superseded 2026-12-24 by tasks/aslr.md (ASLR stays on; rebase-on-revive with a recorded table).

# macOS: stable code addresses for hibernated arenas

## Problem
Snapshots contain raw pointers into the executable image (vtables, C function pointers in
the JS heap). On Windows the exe is linked without ASLR. Apple Silicon requires PIE
executables and applies ASLR, so the image moves on every launch and those pointers break.

## What research found (2026-12-13; unverified on hardware here)
- `posix_spawn` accepts a private attribute flag `_POSIX_SPAWN_DISABLE_ASLR` (0x0100), the
  one lldb/gdb use to launch targets without ASLR.
- Reported working on Apple Silicon: Jakub Konka's hot-code-reloading post (M1, macOS 12)
  says the child "will now be put at its static addressing (if possible)"; Zig's std exposes
  the flag. Chromium developers used it on macOS 26 (arm64) in an Apple forum thread, without
  confirming the effect.
- Older docs (Memory Pool System) confirm it on Intel macOS and warn it is undocumented and
  may break in future releases.
- Not found: interaction with hardened runtime / notarisation, and whether the dyld shared
  cache slide changes per process or per boot.

Sources:
- https://www.jakubkonka.com/2022/03/16/hcs-zig.html
- https://developer.apple.com/forums/thread/821081
- https://memory-pool-system.readthedocs.io/en/latest/guide/debug.html
- https://reverse.put.as/2011/08/11/how-gdb-disables-aslr-in-mac-os-x-lion/

## Design (fits the Stage 2 process model)
1. **Primary: spawn content processes with ASLR disabled.** The host (or Panes glue) starts
   every sarko content process with `_POSIX_SPAWN_DISABLE_ASLR`; the content binary then
   loads at its static vmaddr with slide 0, matching the Windows no-ASLR model. Only content
   processes; the host/browser process keeps ASLR.
2. Arena slots: `mmap(MAP_FIXED)` overwrites silently on macOS, so reserve with
   `mach_vm_allocate(VM_FLAGS_FIXED)` (fails if occupied), then revive with
   `mmap(fd, MAP_PRIVATE | MAP_FIXED)` over the reservation (copy-on-write, lazy paging).
3. Invariant stays: arena may point into our image and pinned regions only, never into the
   dyld shared cache (system libraries). Port `Arena::audit` with `mach_vm_region_recurse` +
   `dladdr` for names.
4. Snapshot header records image slide (must be 0) and a build id; revive refuses otherwise
   and the tab reloads from its URL.

## Risks and compensations
- Private flag could stop working in a future macOS. Detect at startup (child reports its
  slide); if non-zero, disable hibernation-to-disk on that system (tabs still work, they
  reload instead of reviving).
- ASLR off in a process running untrusted JS weakens exploit mitigation. Compensate with the
  Seatbelt sandbox for content processes, no JIT write+exec pages outside the arena code range,
  and keeping the host process (which holds profile secrets) fully ASLR'd.
- Hardened runtime / notarisation: unknown; the experiment checks an ad-hoc signed
  hardened-runtime binary.

## Alternatives considered
- Relocate on revive (rebase every code pointer by the slide delta): needs an exact map of
  where code pointers live inside third-party engines (Stylo vtables, V8 heaps). Conservative
  scanning would touch every page (kills lazy revive) and risks false positives. Rejected.
- Custom loader mapping the engine image at a fixed address: fights code-signing and library
  validation on Apple Silicon. Rejected.
- Run content in a Virtualization.framework VM: full control and VM snapshots, but heavy.
  Last resort.

## Experiment to run on a Mac
`spikes/macos-aslr/aslr_check.c` (instructions at the top). It spawns itself twice with ASLR on
and twice with the flag, printing image address, slide, a shared-cache address, and testing a
fixed-address copy-on-write file mapping; then repeats under the hardened runtime.
Pass condition: with the flag, `main` and `slide` identical across children (slide 0), and the
fixed COW map works.
