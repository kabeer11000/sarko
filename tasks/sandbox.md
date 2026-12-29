# Sandbox stream (master-plan M3 "sandbox" row, 8.5)

Owner files: `spikes/blitz-arena/src/ipc/win.rs`, `ipc/linux_sandbox.rs`, the content-exe link
flags in `spikes/blitz-arena/build.rs`. Process model background: tasks/process-model.md.

## 1. Status audit (2026-12-15, master f9803eb, before this stream)

What `SARKO_PROCESS=1` (browser) / `sarko_content --selftest` does today:
- Opt-in (proc_mode.rs `content_exe()`; process-model.md's "default" header was stale).
- Content process: one tab, CPU raster (vello_cpu) into a shared section, the broker composes
  it under the chrome. No GPU in process mode (`SARKO_RENDER=gpu` in the content process is a
  diagnostic: 1.5-2 s init per process).
- Brokered: network (every fetch through the broker's `net.rs`: cookies, proxy, UA), input
  (pointer, wheel, keys, text), OS drag and drop (`OsDrag`/`DragOp`), new-tab requests.
- Not brokered (gaps for the process stream): HTTP auth prompt, downloads, file pickers,
  clipboard (job blocks it; now a process-local clipboard, see section 2), IME, media playback,
  GPU presentation; sarko-host is not on process mode.
- Storage gap (process/storage streams): localStorage/IndexedDB and `document.cookie` writes
  run in the content process against its own `data_dir()` and its own cookie jar. The
  broker's jar never sees `document.cookie` writes, and a sandboxed process cannot write the
  profile (low integrity / AppContainer / Landlock): storage does not persist in process mode.
  Needs a storage broker (message pair per area) before process mode can be the default.
- Windows sandbox on master: restricted token at low integrity + job object (1 process, kill
  on close, UI limits, 2-4 GiB). AppContainer failed: Windows relocates the exe (SpiderMonkey
  map mismatch, exit 0x65). `limited` (restricting SIDs) died in DLL init (0xc0000142).
  Snapshots were written by the content process itself (needs write access to the tab folder,
  hence LocalLow + low label).
- Linux sandbox on master: `PR_SET_NO_NEW_PRIVS`, seccomp filter for non-AF_UNIX `socket()`,
  `PR_SET_PDEATHSIG`. No file system or process confinement.

Probe on master (`SARKO_PROBE=1 sarko_content --selftest`, E: exFAT data, release build):

| | none | restricted | appcontainer |
|---|---|---|---|
| write profile | ALLOWED | denied | (exits 0x65 at first JS: exe relocated) |
| list Documents | ALLOWED | **ALLOWED** | |
| write %TEMP% (on E:) | ALLOWED | ALLOWED (exFAT: no ACLs) | |
| tcp connect | ALLOWED | **ALLOWED** | |
| exe base | 0x140000000 | 0x140000000 | relocated |
| selftest | PASS | PASS | fails |

Gap list (what this stream closes, in order):
1. Windows: a token that blocks reads of user files and the network (AppContainer) while the
   exe stays at its linked base.
2. Windows: snapshot I/O through broker-opened handles (no file system access needed).
3. Windows: mitigations (win32k lockdown, strict handles, extension points, child processes).
4. Probe: registry, DNS, process creation, signals (Linux).
5. Linux: namespaces, Landlock, seccomp allowlist; snapshot descriptors from the broker.
6. Process mode as default: blocked by the storage/auth/download/media gaps above and GPU
   presentation (section 4).

## 2. Windows content-process sandbox (done)

Level `appcontainer` (default for `sarko_content --selftest` and `SARKO_PROCESS=1`;
`SARKO_SANDBOX=restricted|none` for diagnostics). Code: `ipc/win.rs` `spawn`.

1. **AppContainer at the linked base.** Any process created with an AppContainer (lowbox)
   token gets every image relocated: `/DYNAMICBASE:NO`, `FORCE_RELOCATE_IMAGES_ALWAYS_OFF`,
   bottom-up/high-entropy ASLR off do not help; a `/FIXED` image (no `.reloc`) then fails at
   `CreateProcess` with error 623 "Illegal System DLL Relocation", at 0x140000000 and at
   0xD0000000000 alike. Same with a lowbox token from `NtCreateLowBoxToken` passed to
   `CreateProcessAsUserW`. What works: create the process suspended with the broker's own token
   (the kernel maps the exe at its base), then install the lowbox token with
   `NtSetInformationProcess(ProcessAccessToken)` before the first instruction runs. No
   privilege needed (the lowbox token is derived from the restricted token, itself a filtered
   copy of ours); verified from a medium-integrity, non-elevated shell. The lowbox token has no
   capabilities and is built from the restricted token (deny-only groups, no privileges).
   The profile (`sarko.content`) is created once per broker; spawns only derive the SID.
2. **/FIXED** on `sarko_content` (build.rs): no `.reloc`, so if anything ever relocates the exe
   again, the spawn fails loudly instead of a revive failing later.
3. **Snapshots through broker handles.** The broker opens the snapshot files (`Content::
   hibernate` / `Content::revive` in broker.rs) and duplicates the handle into the child
   (`Child::send_file`); the content process has no file system access of its own.
   `Hibernate` writes a fresh temp file the broker renames after the process exits, or, for a
   tab revived from a snapshot, rewrites only what changed in place (`Arena::hibernate_kept`,
   `Hibernated::revive_from_rw`; the incremental rewrite path-based hibernation already had).
   Snapshots now live in the profile, not in LocalLow; no low-integrity labels.
4. **Mitigations** (process creation attribute): win32k system calls disabled, heap terminate,
   strict handle checks, extension points disabled, non-system fonts disabled, no images from
   remote shares or with a low label, child processes blocked (AppContainer level; with the
   restricted token this policy makes DLL init fail, 0xc0000142, so `restricted` relies on the
   job's one-process limit). Plus the job object: 1 process, kill on close, die on unhandled
   exception, 4 GiB (browser) / 2 GiB (harness), all UI limits.
5. **win32k lockdown** needs a content exe that does not load user32/gdi32 at start: it
   delay-loads user32, gdi32, d3d11, dxgi, opengl32, dwrite, ole32, oleaut32, shell32, setupapi,
   mfplat, mfreadwrite, combase, crypt32, dbghelp, userenv (`/DELAYLOAD`, build.rs). Without
   that the process dies in DLL init (0xc0000142). The content process now uses the
   process-local clipboard (`input::use_fake_clipboard`): the OS clipboard is blocked by the job
   and a user32 load would fault under the lockdown. `SARKO_RENDER=gpu` (diagnostic GPU raster in
   the content process) turns the lockdown off for that spawn.
6. The container must read a few files beside the exe (ipc/win_grant.rs, called by
   `Content::spawn`): the exe (RX), its `.smlayout` and linker map (R), granted per file and
   only when missing (ACL read with GetNamedSecurityInfoW; no-op on exFAT, and where ALL
   APPLICATION PACKAGES can already read, e.g. Program Files). Never the folder: until
   2026-12-29 it was granted inheritably, which exposed every file beside a portable exe
   (with SARKO_PORTABLE, the profile and its cookies) and rewrote 15 GB of ACLs in a build
   folder. That ACE is removed from the exe's folder (and `deps/`) when process mode runs:
   only an explicit, inheritable RX for sarko's own AppContainer SID, which nothing else
   writes. Folders of copies that never run again keep it
   (`icacls <dir> /remove:g *<sid of sarko.content>`).
   `sarko_content --selftest` proves a sandboxed process can neither read a file beside the
   exe nor list its folder, starting from a folder that carries the old grant.

Probe (`SARKO_PROBE=1 sarko_content --selftest`, release, E: exFAT data and TEMP):

| | none | restricted | **appcontainer** |
|---|---|---|---|
| write home (C:\Users\...) | ALLOWED | denied | denied |
| list home / Documents | ALLOWED | ALLOWED | denied |
| write %TEMP% (E:, exFAT) | ALLOWED | ALLOWED | ALLOWED (exFAT has no ACLs) |
| TCP connect / DNS | ALLOWED | ALLOWED | denied |
| start a process | ALLOWED | denied | denied |
| read HKCU\Environment | ALLOWED | ALLOWED | ALLOWED (Windows grants AppContainers read there) |
| write HKCU | ALLOWED | denied | denied |
| exe at linked base | 0x140000000 | 0x140000000 | 0x140000000 |
| selftest (3 tabs, cold + 5 warm cross-process revives pixel-identical, crash isolation) | PASS | PASS | PASS |

Numbers (same machine, back to back, release, loaded desktop; master = restricted level):

| | master (restricted) run 1 / 2 | branch (appcontainer) run 1 / 2 |
|---|---|---|
| warm revive to live, median | 4.26 / 3.58 ms | 3.96 / 3.74 ms |
| warm revive to first frame | 29.6 / 28.6 ms | 31.5 / 29.1 ms |
| warm re-hibernate (Wikipedia, 5 rounds) median | 7.0 / 5.2 ms | 7.5 / 6.0 ms |
| cold revive: spawn -> ready | 57 / 55 ms | 63 / 94 ms (before caching the profile creation) |
| fresh tab first frame median | 71 / 85 ms | 79 / 91 ms |

Without the in-place rewrite (first version, full snapshot into a new file every time) warm
re-hibernate was 29-36 ms: that is why `hibernate_kept` exists. `bench --quick --only hib`
(in-process, touches the refactored `hibernate_inner`): no consistent change; this machine's
run-to-run noise on it was 10x on hibernate_ms and up to 5x on sub-ms revive numbers (both
"disk" columns were on E: because TEMP pointed there).

What cannot be locked down on Windows, and why:
- **Dynamic code** (`PROHIBIT_DYNAMIC_CODE` / ACG): SpiderMonkey's JIT writes executable code,
  and revived snapshots carry JIT code that runs from the copy-on-write file view.
- **CFG**: the exe is not built with `/guard:cf` (and JIT code would need registering).
- **Block non-Microsoft binaries**: the exe itself and the VC++ runtime are not MS-signed.
- **exFAT**: no ACLs, so the AppContainer can read and write anything on E:. Profiles and
  snapshots must be on NTFS for the file part of the sandbox to mean anything.
- **Fonts**: the content process maps `C:\Windows\Fonts` itself (readable by all AppContainers).
- **HKCU\Environment** and other keys Windows opens to ALL APPLICATION PACKAGES stay readable.
- The process is created with the broker's token and switched before it runs: the process
  object's DACL is the broker's default (the user can open it), as with any child.

## 3. Linux content-process sandbox (done)

Code: `ipc/linux_sandbox.rs` (+ `unix.rs` spawn and descriptor passing). Every level but
`none` gets the same confinement.

- **Namespaces at spawn** (`pre_exec`): `unshare(USER | PID | NET | IPC)` then a fork, so the
  content process is PID 1 of its own PID namespace (a PID namespace only applies to children,
  and threads cannot be created while `pid_for_children` differs). The intermediate process
  closes every descriptor but stderr, waits and passes the exit status on (128 + signal);
  `PDEATHSIG` chains broker -> waiter -> content. No uid map: Ubuntu 24.04's AppArmor
  (`apparmor_restrict_unprivileged_userns=1`) refuses writing it, and combined `unshare` of
  user + net/pid namespaces works anyway (tested on the VM). Without a mapping the process
  cannot create files at all (EOVERFLOW), another reason snapshots come from the broker.
  If the kernel refuses user namespaces, the spawn continues without them (Landlock and seccomp
  still apply) and the probe says "no namespaces".
- **Landlock** (ABI 8 on the VM's 7.0 kernel) once init is done: read/execute only below
  /usr, /lib, /lib64, /etc, /proc, /sys, /dev and the exe file (not its folder, since
  2026-12-29; not built or run on Linux since); no writes anywhere; TCP
  bind/connect denied (ABI 4+); signals and abstract unix sockets scoped to the sandbox (ABI 6+);
  `LANDLOCK_RESTRICT_SELF_TSYNC` (ABI 8) applies it to every thread. Init (fonts, statics,
  SpiderMonkey's layout cache beside the exe) runs before, which keeps the per-exe layout cache
  writable at first start.
- **seccomp-bpf allowlist** (TSYNC): 81 system calls plus `clone` only with `CLONE_THREAD`,
  `clone3` -> ENOSYS (glibc falls back to clone), anything else ENOSYS, foreign ABIs killed. No
  socket, execve, ptrace, process_vm_*, mount, unshare/setns, bpf, perf_event_open, keyctl,
  userfaultfd, io_uring. The list came from `strace -f` over the content selftest; under the
  filter only `mkdir` (page storage, see the storage gap) and `clone3` were refused.
- **Descriptors**: a `SOCK_DGRAM` socketpair per process (`SARKO_FILE_FD`), `SCM_RIGHTS`.
- Memory: `Child::memory` reads the content process (the waiter's child) for statm.

Probe on the VM (Ubuntu 24.04, kernel 7.0.0-1021-aws, release, NVMe):

| | none | sandboxed |
|---|---|---|
| write / list home | ALLOWED / ALLOWED | denied / denied |
| write temp | ALLOWED | denied |
| TCP connect / DNS | ALLOWED / ALLOWED | denied / denied |
| start a process | ALLOWED | denied |
| signal other processes (`kill(-1, 0)`) | ALLOWED | denied |
| selftest (cold + 5 warm cross-process revives pixel-identical, crash isolation) | PASS | PASS |
| warm revive to live / first frame, median | 1.53-1.67 / 15.1-15.5 ms | 1.46-1.57 / 15.0-15.3 ms |
| warm re-hibernate (Wikipedia) | 2.8-3.3 ms | 2.9-3.2 ms |
| cold revive spawn -> ready | 10.5-10.7 ms | 8.8-8.9 ms |

The sandbox costs nothing measurable on Linux. `browser` does not link on Linux at this
commit (Windows-only chrome symbols: `RegGetValueW`, `DwmSetWindowAttribute`, ...; not touched
here), so the Linux proof is `sarko_content --selftest`, the same broker/tab code the browser
uses.

What cannot be locked down on Linux:
- `ioctl`, `prctl`, `madvise`, `mprotect` with PROT_EXEC are allowed without argument
  filtering (JIT, thread names, glibc). `mmap`/`mprotect` executable is required by the JIT.
- Read access to /etc, /proc, /sys, /dev stays (glibc, CPU detection, fonts config). /proc is
  the host's mount (no mount namespace), so other processes are visible by number but not
  signalable or traceable.
- The SpiderMonkey layout cache is written at init, before the lockdown.

## 4. Process mode as default (not done: blockers)

Updated by the process2 stream (tasks/process2.md): storage (localStorage, IndexedDB,
cookies), GPU presentation (scenes rastered by the broker), clipboard, file pickers, downloads
and the HTTP auth prompt are brokered, each checked by `browser --selftest --process`, and
`bench --only proc` has in-process vs process columns. What still blocks the default is
listed in process2.md section 5 (media playback first; sarko-host is the embed-proc stream).

## How to reproduce

    # Windows (fetched from the VM; data on E:)
    SARKO_PROBE=1 sarko_content.exe --selftest [--sandbox appcontainer|restricted|none] --data E:\...\ct
    SARKO_PROCESS=1 browser.exe --selftest --process
    # Linux (VM)
    cargo build -p blitz-arena --release --bin sarko_content
    SARKO_PROBE=1 target/release/sarko_content --selftest [--sandbox none] --data /mnt/nvme/...
    strace -f -qq -Z -o st.txt target/release/sarko_content --selftest   # refused syscalls

## Open / next

- Snapshot keyed MAC (8.5 "untrusted input parsing"): not done, needs the owner's approval.
- Broker-provided font sections would remove the last file reads (fonts) on both OSes.
- Linux: a mount namespace with only the needed folders would hide /proc's other processes.
- Windows: the restricted level could also get the child-process policy if a less restricted
  token is used during DLL init (Chrome's initial-token approach); AppContainer makes it moot.
