# Next round plan (written 2026-12-23, resume here)

Start here after a restart. Read in order: this file, tasks/handoff.md (top entry),
tasks/backlog.md ("Owner reports, 2026-12-23"), tasks/port-survey.md (full port details).

## State at pause
- Last release: alpha-20261223-2 (commit 8dfc24d7), regular "Latest" release on GitHub, logo included.
- Local master is ahead of origin with e98b5382 (one browser per profile, test runs get a
  temp profile) and a8eb2844 (port survey). Not pushed: push only on request.
- Build VM i-04763c7be2e676b8c is STOPPED (shut down from inside 2026-12-23 12:12; only the
  100 GB EBS disk is billed). Start it with `aws ec2 start-instances --instance-ids
  i-04763c7be2e676b8c` (needs `aws login`); its public IP changes, so update the `sarko-linux` ssh entry.
  Its NVMe scratch is wiped on stop: the first build there is cold.
- VM cross builds (cargo xwin) crash on Reddit since 1af3d60b (usvg parse -> arena_alloc,
  "live world slot 3"); native builds are clean. Don't use VM builds for site runs until fixed.
- Disk: C: about 25 GB free (floor), E: about 29 GB. Free space before starting more agents:
  sccache (C:/sarko-build/sccache, 8 GB), finished target dirs, C:/ref clones (185 MB).
- Reference sources (partial clones): C:/ref/servo (components only), C:/ref/ladybird
  (Libraries/LibWeb only), E:/Software/ref/zeroweb.

## Agents running at pause (check their branches first)
| stream | worktree / branch | task | notes file |
|---|---|---|---|
| typing | C:/sarko-wt/typing, branch typing | Instagram treats typing as shortcuts; key-to-paint latency | tasks/typing.md |
| revive-quality | C:/sarko-wt/revive-quality, branch revive-quality | hibernate/wake lag on real sites; page glitches after revive; TOP: snapshot identity check so a tab can never revive another tab's snapshot | tasks/revive-quality.md |

If they did not report, inspect `git log master..<branch>` and the uncommitted diff in the worktree
before resuming or restarting them.

## Parked work (resume or drop deliberately)
- caches: shadow-DOM style scoping, 399e1873 (WIP) on branch caches. Lit-Complex 282 -> 129 ms,
  WPT css-shadow 102 -> 156, but Reddit memory +13% (budget 10%) and one access violation in the
  devtools pump. Next steps in tasks/caches.md section 5b.
- perf-load: font-load recascade fix, uncommitted in C:/sarko-wt/perf-load (vendor/blitz-dom
  document.rs, vendor/stylo invalidation/{mod.rs,font_metrics.rs}). Guardian style 482 -> 238 ms.
  Blocked on a GitHub idle A/B (35 -> 82 ms/s in a noisy run). tasks/perf-load.md item 14.
- tab-economy: lazy interfaces on branch tab-economy-lazy-wip (0d2b7a95). Arena -6 MB/tab, but
  --jsrevive fails (child audit 165 heap pointers). tasks/tab-economy.md "Round 5c".
- youtube: WebGL items in `git stash` on branch youtube (needs bench: MAX_TEXTURE_SIZE changes
  renderer device limits). tasks/youtube.md "WebGL items: stashed".
- recaptcha: Web Locks, scheduler.postTask, Trusted Types next; Turnstile still fails
  (challenge-demo zones rate-limit this IP: wait before testing again). aws-lc-rs for
  X25519MLKEM768/ECH-GREASE is an owner decision (C dependency, binary size). tasks/recaptcha.md.
- instagram: logged-in session not verified past 2FA (owner enters the code once).

## 2026-12-23 16:45 owner pause
- Owner paused all streams except release-ux; next release ships when release-ux finishes,
  then wait for the owner. Paused streams (resume later, owner: "the parked ones are also to
  be done"): compositor-layers (H0 started, eeff417e), workspace (table DOM APIs in progress,
  Google sign-in not yet tried), wpt-push (baseline + JS-only fixes), and the parked list below
  (caches shadow scoping, perf-load font recascade, tab-economy lazy interfaces, youtube WebGL).
- Never trim sccache or active target dirs (owner feedback); queue builds instead.

## Owner complaints to fix (priority order)
1. Tabs showing another tab's content after crash/restart. Cause found and fixed in e98b5382
   (test runs wrote the owner's slot-N.snap). Engine defence in progress (revive-quality).
   Owner profile %LOCALAPPDATA%/sarko-blitz has 40+ orphan slot-N.snap from 12-13: the
   orphan cleanup should remove them; do not delete the owner's files by hand without asking.
2. Unexplained crash in daily use ("something leaks and breaks then crashes"). Ask the owner for
   the newest entry of %LOCALAPPDATA%/sarko-blitz/crash.log when it happens again.
3. Typing: shortcuts fire in inputs, laggy typing (typing agent).
4. General jank in scrolling and interaction.
5. SVG animations slow.
6. Hibernate slightly laggy, pages slightly broken after revive (revive-quality agent).
7. IconKitchen still broken.

## Work plan for the next round (each = one agent, own worktree, rules in tasks/agent-common.md)

### A. Native SVG rendering (fixes slow SVG animations) -- from Ladybird
- Today: Blitz (like Servo) serializes inline `<svg>` and re-parses with usvg/resvg on any
  mutation (vendor/blitz-dom/src/node/svg.rs, util.rs parse_svg; sp-bloom added a parse cache).
- Step 1 (small, days): cache the usvg tree per subtree; animate root transform/opacity as a
  layer without a re-parse; measure on an SVG spinner page and IconKitchen.
- Step 2 (large, weeks): SVG elements as layout nodes painted directly with vello.
  References: Ladybird `C:/ref/ladybird/Libraries/LibWeb/Rust/src/layout/svg_formatting_context.rs`
  and `Rust/src/svg/` (12k lines: geometry, paint servers, markers, filters, use_element, text).
- Step 3: SMIL via Web Animations. Reference: Ladybird `Rust/src/svg/animation.rs` (2,230),
  `attribute_parser.rs`, `path_parser.rs` (1,212); sarko side `spikes/blitz-arena/src/anim/`.
- License: BSD-2, keep the copyright line in copied algorithm code.

### B. Incremental layout and paint (fixes general jank) -- design from Ladybird
- References (design, not code drops): Ladybird `Rust/src/layout/partial_relayout.rs`,
  `memo_invalidations.rs`, `fc_run_cache.rs`, `parallel_layout.rs`, `paint_stage.rs`;
  Servo `components/layout/display_list/stacking_context.rs` (1,650) for scroll-tree separation.
- First measure: profile scroll and typing frames on Reddit/YouTube/GitHub (bench suite
  "load/render"), find full-document restyle/relayout/repaint per small change, then fix the top one.
- Also open: tasks/compositor.md items (async scroll, tiles, compositor animations).

### C. Table layout (fixes "pages break slightly") -- Ladybird as the spec reference
- Today: vendor/blitz-dom/src/layout/table.rs (862 lines) maps tables onto a taffy grid, with no
  anonymous table boxes and collapsed borders as one uniform gap.
- References: Ladybird `Rust/src/layout/table_formatting_context.rs` (4,142) and
  `tree_plan/table_fixup.rs` (673), BSD-2 (preferred); Servo `components/layout/table/`
  (layout.rs 3,154, construct.rs 1,426), MPL, same Stylo types.
- Gate: CSS2/tables reftests (about 250, tasks/wpt-css2.md), Wikipedia infoboxes, HN.
- Effort 3-4 weeks.

### D. XPath -- from Servo (quick win, tests the MPL vendoring setup)
- Servo `C:/ref/servo/components/xpath` (3.2k lines), depends only on markup5ever 0.40 (in use).
- Vendor as `vendor/servo-xpath` with MPL headers; `document.evaluate`, XPathResult,
  XPathEvaluator. WPT domxpath. 2-3 days. No hazards found.

### E. WebCrypto beyond AES-GCM -- from Servo
- Today: spikes/blitz-arena/src/webstd/crypto.{js,rs} (AES-GCM only, ops 1220-1229).
- Servo `components/script/dom/subtlecrypto/` per-algorithm files on RustCrypto crates: HMAC,
  AES-CBC/CTR/KW, PBKDF2, HKDF, ECDSA/ECDH, RSA, Ed25519/X25519, wrapKey, CryptoKey structured clone.
  Write argument validation ourselves. 1.5-2 weeks. WPT WebCryptoAPI (30/42 today).

### F. Web Audio (bot checks fingerprint OfflineAudioContext) -- Servo or Ladybird
- Servo `components/media/audio` (8,227 lines, pure Rust) or Ladybird `Rust/src/web_audio` (7,541, BSD-2).
- First: OfflineAudioContext + Oscillator + Gain + DynamicsCompressor + Analyser (about 1 week).
- Hazards: render thread started under `arena::outside`; graph state outside the arena,
  rebuilt on revive (context suspended across hibernation).

### H. Compositor layers: DirectComposition, Core Animation, Wayland, embedders
- Full design and steps H0-H6 in tasks/compositor-layers.md. One layer list (textures + video
  frames + transforms/offsets/damage) is the renderer output; backends: fallback composite (all
  platforms), DirectComposition (Windows DX12), Core Animation (macOS, later), Wayland
  subsurfaces (Linux, later), and embedders (canvas host composites the same layers).
- Started 2026-12-23 with H0-H2 (layer list, DComp tree, video on its own layer/overlay).

### G. Smaller items
- CSP via the `content-security-policy` crate (MIT/Apache), about 1 week.
- HSTS + cookie rules from Servo with ZeroWeb row 6, 3-5 days (preload list is a lazy static:
  must not first load inside an arena).
- IndexedDB on SQLite from Servo, replacing idb.js (357 lines), 2-3 weeks, SQLite outside arenas.
- Inline box edges: references Servo `layout/flow/inline/mod.rs` (3,670), Ladybird
  `inline_formatting_context.rs` (6,246).
- Float placement tests: Servo `layout/tests/floats.rs` (853) as tests for taffy's float code.
- Typing/focus reference: Ladybird `Page/EventHandler.cpp` (4,773); Servo
  `script/dom/document/document_event_handler.rs:2104 handle_keyboard_event`, `focus.rs`.
- Avoid: Servo's script DOM, layout, renderer, WebIDL codegen wholesale, its WebGL, GStreamer
  media, WebRTC (use str0m), service workers, devtools.

## Suggested order
1. Merge typing + revive-quality when gated.
2. Push master (on request) and cut a release (on request).
3. Start A step 1 (SVG cache) and B measurement in parallel; D (XPath) as a quick third if disk allows.
4. Then C (tables), E (WebCrypto), F (Web Audio).
