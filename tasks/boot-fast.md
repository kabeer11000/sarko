# Stream: boot-fast (new documents and reloads: JS setup and compile cost)

Goal: cut the per-document JS setup (jsdom::ensure_ctx: SpiderMonkey world, realm, ~450 KB of
boot scripts) and the per-load compile cost of page scripts. Follows tasks/reload-cache.md
("JS dominates reloads").

## Measuring
- `bench --only boot` (bench_parts/boot.rs): per page one child process loads the page, then
  reloads it (each load is a new document: new arena, new JS world). Reports the median boot
  of the reloads, the first load apart (process warm-up), docs booted per load, all JS of the
  load, paint, arena MB, and the median of every boot step. Pages: `simple` (local fixture,
  no scripts), example, wikipedia (from sites.txt; skipped with `--no-net`).
- `SARKO_BOOT_PROFILE=1 browser ...`: one `[boot]` line per document with every step.
- Steps (boot.rs `Laps`, laps in ensure_ctx; `js-init` / `self-hosted` timed inside
  js_sm/world.rs::create): js-init (JS_Init + JS_NewContext), self-hosted
  (InitSelfHostedCode), context (global + natives), then one step per boot script / install.
- `SARKO_BOOT_CACHE=0|nosh|nost`: both caches off / self-hosted cache off / script cache off
  (A/B without a rebuild).

## Findings (before)
- A page without scripts does not boot JS at all (`simple`: 0 docs booted, 0.29 MB arena).
  reload-cache.md's "script-less page spends 80-125 ms" was example.com, which now carries a
  Cloudflare `<script src=/s.js>`.
- example.com boot, median of 8 reloads, this PC: **63 ms** (82 ms under load):
  conform.js 17.8 (!), self-hosted 9.3, platform 7.5, webstd 4.7, prelude 3.2, events 2.8,
  forms 2.6, streams* 5.9, web 2.1, media 1.8, fetch 1.6, anim 1.2, rest < 1 each.
- conform.js (7 KB) walked the whole global object graph (depth 4) at every boot to collect
  "platform functions" for Function.prototype.toString.

## What was done
1. **conform.js**: the walk is gone. `__sarko_platform_fn(f)` (js_sm/mod.rs native) asks
   SpiderMonkey for the function's script filename: boot scripts are evaluated as
   `sarko:<name>`; code they compile for the page (event handler attributes via
   `new Function`, string timers and `javascript:` URLs via eval) gets SpiderMonkey's
   introduced filename `sarko:<name> line N > Function|eval` (FormatIntroducedFilename,
   vm/JSScript.cpp) and stays page code. Natives were native already. Semantics change: every
   function a boot script defines counts as platform (before: only those reachable from the
   global within depth 4 at boot), which is closer to "platform object". 17.8 -> 2.3 ms.
2. **Self-hosted code cache** (js_sm/world.rs): the first world of a process passes a writer to
   `JS::InitSelfHostedCode` and keeps the XDR (system heap, `SELF_HOSTED`); later worlds pass
   it as the cache. SpiderMonkey borrows that buffer for the runtime's life (borrowBuffer +
   usePinnedBytecode, SelfHosting.cpp), so each world gets its own copy in its arena: the
   stencil points only into the tab, also after a cross-process revive. 9.3 -> 0.8 ms.
3. **Script stencil cache** (js_sm/stencil.rs): `js::eval` of a boot script (`sarko:*`,
   >= 4 KB) or a page script (>= 16 KB) compiles to a stencil
   (`CompileGlobalScriptToStencil_C` on a FrontendContext), encodes it with
   `JS::EncodeStencil` (bound by its mangled name: mozjs_sys's bindgen blocklists it because
   of `TranscodeBuffer`; the buffer is a hand-laid `mozilla::Vector<uint8_t>`: begin =
   sizeof(T) when empty, length, capacity, DEBUG-only word), keeps the bytes on the system
   heap keyed by name + source hash (fixed-key SipHash), instantiates and runs it. Later
   documents `DecodeStencil` (copies; borrowBuffer off) inside their arena: stencil,
   ScriptSource (source text kept: lazy functions compile from it) and scripts are arena
   memory exactly as after a parse. 64 MB cap per process (cleared when full). Parse errors
   fall back to `Evaluate` (which reports them).
4. **XDR build id** (js_sm/world.rs): XDR stamps a build id through `JS::SetProcessBuildIdOp`;
   unset, encoding calls a null pointer. Set before world.rs takes the pristine statics, so
   every world has it (a function pointer into the exe image). Constant id: the XDR never
   outlives the process.

## Numbers (this PC, release, median of 8 reloads; same session, idle machine)

| page | boot before | boot after | first load before | after | arena MB before | after |
|---|---|---|---|---|---|---|
| simple (no scripts) | 0 | 0 | 0 | 0 | 0.29 | 0.29 |
| example.com | 63.1 | **17.6** | 175 | 45.6 | 13.2 | **10.4** |
| wikipedia | 65.9 | **30.5** | 69.5 | 68.8 | 40.2 | 39.0 |

After, example.com steps: platform 3.2, conform 2.3, webstd 1.9, events 1.4, prelude 1.2,
streams 1.0, forms 1.0, self-hosted 0.8, web 0.7, media 0.6, rest < 0.4 each.
wikipedia's extra (web 4.9, webstd 5.2, anim 2.3) is document-dependent work those installs
do on a big page, not boot parsing.
Arena per document is smaller: a parse leaves frontend memory committed in the arena; a
decode does not.

Reload suite (`bench --only reload`, median of 3, base then new on the same machine; the
machine's disk was saturated by other work, 130%+ disk time, so network/paint columns are
noisy; the JS column is the signal):

| scenario | JS ms before | after | paint before | after |
|---|---|---|---|---|
| example/reload | 83.5 | **21.2** | 138 | 135 |
| example/hard | 92.2 | **21.9** | 238 | 135 |
| example/revisit | 80.7 | **21.7** | 20.1 | 20.5 |
| example/newproc | 71.5 | 61.2 | 32.8 | 32.9 |
| wikipedia/reload | 92.5 | 72.4 | 379 | 406 |
| wikipedia/revisit | 103 | 50.3 | 355 | 305 |
| mdn/reload | 268 | 257 | 387 | (4070: disk stall) |

heavy (1.3 MB of script, mostly run time, not parse) stayed inside the noise: four
interleaved heavy-only runs (`--only reload --no-net`) gave reload JS 574 / 673 ms before and
602 / 447 ms after. Needs a quiet machine to call.

Hibernation suite (`--only hib --quick --no-c --no-net`, before -> after): arena MB article
25.2 -> 23.4, cards 24.0 -> 21.2, table 60.5 -> 57.8, timers 13.3 -> 10.5; snapshot MB timers
8.88 -> 6.25, cards 19.1 -> 16.4; hibernate / revive times within noise.

Reports: .verify/bench/20261214-212648Z / 212915Z (boot before / after), 214128Z / 215137Z
(reload), 221316Z / 221322Z (hib).

## Set-up during the document request (2027-01-01, src/preboot.rs)
`open_document` sends the request, then makes the next document's arena and runs the boot
scripts there on an empty document of the requested URL. `document_arrived` takes that arena and
puts the parsed document in (`attach`: reflectors forgotten, visibility, time origin, navigation
timing). A spare content process does it while idle, 500 ms after the broker last wrote to it, for
a secure page of the current view; the first document of its tab then waits for nothing. Cost: the
one spare holds 36 instead of 10 MB private. Dropped before a revive (slot), on a DevTools command.
Also dropped when the response is not as secure as the request (isSecureContext), the viewport changed, the request failed or
became a download, or the page has no `<script` (it stays free of a script heap). Not with an
embedder, service workers, or scripts off; form posts set up as before. `SARKO_PREBOOT=0` = off.

Replayed sites with `SARKO_REPLAY_LATENCY=100` (new: ms before every replayed response), median
of 4 alternating runs, ms, off -> on:

| site | first paint | load |
|---|---|---|
| wikipedia | 384 -> 273 | 719 -> 554 |
| github | 625 -> 383 | 1280 -> 1145 |
| guardian | 581 -> 640 (noise) | 1375 -> 1415 (noise) |

First document of a new tab (set up in the spare), off -> on, medians of 4 (mdn 6):

| site | load, no latency | load, 100 ms latency |
|---|---|---|
| wikipedia | 288 -> 172 | 533 -> 446 |
| github | 769 -> 660 | 1047 -> 975 |
| mdn | 330 -> 209 | not measured |
| guardian | 903 -> 837 (6 runs) | 1221 -> 1228 (12 runs, equal) |

ponytail: later navigations in the same tab still set up during the request (~45 ms, on the tab's
thread), so a document that answers sooner waits for the rest. Upgrade: set up in an idle tab too
(26 MB each) or in slices.

Found on the way: rendering steps (animation frames, observers, paint timing) ran while first
paint was still held for stylesheets, so first-contentful-paint was reported too early and the
unstyled page was laid out (`App::renders`). First-paint numbers of pages with scripts measured
before this may be too low. A navigation that ended between two `State` messages (quick download)
left the tab loading forever in process mode (`Proc::unanswered`).

Checks: `--forms` (/boot, /boot-away: what the first script sees, also after a redirect to
another origin), `--process` (download), `--chrome` (error page).

## Hazards (CLAUDE.md invariant 5)
Recorded in tasks/blitz-statics.md: `SELF_HOSTED` and the stencil `CACHE` are process-global
caches on the system heap; arenas only ever receive copies; nothing in an arena points into
them; a revived tab does not need them (cross-process revive passes). `SetProcessBuildIdOp`
writes a SpiderMonkey static before the pristine statics are taken (an exe-image pointer).

## Gates
Final build (b81d2f3), this PC:
jstest all PASS; jsrevive (SARKO_SM_AUDIT=1) PASS, audit 0; selftest pixel-identical; cache
22/22; forms 43/43; dnd 36/36; media 16/16; iframes 7/7; SARKO_PROCESS=1 --process PASS;
interaction PASS; anim 29/29. Full WPT 7997/8360, identical per file to the baseline build.
Not run: `cargo test -p sarko` (root crate untouched), sarko-host --selftest (embed untouched),
Linux build (EncodeStencil's Itanium name taken from the Linux libjs_static.a, not linked yet).

## Deferred

### Tab template snapshots (master-plan 7.4)
Not done: with the caches, boot is ~17 ms on example.com (the target for script-less pages is
already met at 0 ms: they never boot). What a template needs, found while measuring:
- Snapshots are slot-bound (absolute pointers; `Hibernated::map` refuses another slot), so a
  template serves one slot. Options: a template file per slot (made at idle, the first boot
  in that slot pays), or a pre-booted spare arena per process (RAM + an idle-time boot).
- The boot needs a Root: natives dispatch to the host `p`, and ensure_ctx runs after the
  document is parsed into the arena. A template boot needs a placeholder Root/document and a
  per-document attach step that swaps `root.doc` and resets what boot scripts captured per
  document: prelude.js `perfStart` (timeOrigin), `readyState`, the `wrappers` map (ids of the
  placeholder's nodes), `location`/history state installed by forms.js, `__sarko_ua` is per
  process (fine), Math.random seed (`ResetRealmMathRandomSeed`, as on revive), crypto via
  natives (fine).
- Expected gain now: ~17 -> ~3-8 ms (revive of a ~10 MB arena) per document, at the cost of
  the above plus template invalidation (exe build id; boot JS hash with SARKO_BOOT_JS_DIR).

### Disk XDR cache (new processes, process-per-tab mode)
The caches are per process: the first document of a process pays the parse (first load
175 -> 46 ms). A disk copy (`<profile>/js/<hash>`, header = exe build id, written outside
arenas) would make content processes start warm. Needs the real build id in
`xdr_build_id` (arena::build_id is private today).

### Lazy boot modules
Remaining script steps are small after the cache (streams-bytes/writable/transform 0.8 ms
together, media 0.6, dnd 0.1); lazy installation would save < 2 ms and needs getter stubs
for every global name. Not worth it now.

### Flaky world audit (pre-existing, not this stream)
`--jsrevive` with SARKO_SM_AUDIT=1 sometimes reports `heap pointer at <irregexp
CaseFolding::IgnoreSet + 0xc8> = 0x110000`: that word is the ICU UnicodeSet inline list
terminator (UNICODESET_HIGH), data, flagged when 0x110000 happens to be mapped private memory.
Seen on the baseline build too (1 of 1 runs); new build 1 hit in 4 runs.
Fix belongs in js_sm/statics.rs audit (skip values below the lowest private mapping a real
pointer can have, or this symbol).

## Tried and reverted: conform-last's argument and brand checks as natives (2027-01-02)
`required` / `brand` replaced by one native pass (js_sm/conform.rs), each check a function with
the original and the interface in its two reserved slots. Behaviour matched (25,339 recorded
facts: names, lengths, descriptors, toString, thrown and rejected errors; only own-key order of
`length`/`name` differed, and the `call`/`apply` the JS version leaves on aliases went away).
Reverted: the boot saving is under 3 ms and every checked member gets much slower.

Same binary, old JS via SARKO_BOOT_JS_DIR, release, `bench --only boot`, median of 3
alternating pairs, noisy machine, ms:

| page | conform-last before | after | whole boot before | after | arena MB before | after |
|---|---|---|---|---|---|---|
| example | 15.6 | 13.0 | 56.6 | 56.0 | 18.8 | 17.7 |
| wikipedia | 13.7 | 12.9 | 54.6 | 52.9 | 48.4 | 48.4 |

ns per call (100k calls, best of 3, two runs): classList.contains 119 -> 299, children 30 ->
119, getBoundingClientRect 400 -> 560, offsetWidth 390 -> 506, history.state 24 -> 108,
performance.now 153 -> 220. Members without a wrapper did not change. A JS wrapper inlines; a
native that calls back into JS (JS::Call) cannot. What would remove both costs: the check
inside the function itself (generated bindings, or inline as prelude's argChecked).

## Reproduce
```
bench --only boot [--quick]
bench --only reload
SARKO_BOOT_PROFILE=1 browser https://example.com/
SARKO_BOOT_CACHE=0 bench --only boot      # caches off (A/B)
```

## What set-up writes to the document (2027-01-01)

`webstd/selection.js` inserts the document's doctype while it boots; made ahead, it went into the
placeholder and the page had none (selection/addRange-36 1624 -> 1176, dom/idlharness -70).
`attach` inserts it again (`__sarko_doctype`). A boot script that writes to the document needs the same.

Also found: a `<link>` removed and inserted again never got a second `load` event once a script
context existed at its first load (`BaseDocument::sarko_sheet_requests`).

WPT with and without (`SARKO_PREBOOT=0`), Windows, no wptserve: dom, ranges, events, selection
31206 / 31205; custom-elements, shadow-dom, html/dom 83859 / 83861; cssom, cssom-view, web-animations
10301 / 10295. What still differs: two render-blocking subtests (html/dom/render-blocking/
{parser,script}-inserted-style-element) that failed in all of 4 further runs of both modes, and timing tests
that flip in both directions.
