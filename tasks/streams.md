# Streams stream: WHATWG Streams Standard

Goal: https://streams.spec.whatwg.org/ at Firefox level, spec by spec (tasks/web-standards.md
"Spec discipline"), measured by the curated WPT (tests/wpt/MANIFEST.txt, `streams/` and
`fetch/`). Branch `streams` (worktree E:/Software/sarko-wt/streams), started 2026-12-14 from
master eaad1d8.

## What is in
Boot JS, four files evaluated in this order (spikes/blitz-arena/src/webstd/):
| file | contents |
|------|----------|
| streams.js | promise helpers, WebIDL conversions, queue-with-sizes, ByteLengthQueuingStrategy, CountQueuingStrategy, ReadableStream, ReadableStreamDefaultController, ReadableStreamDefaultReader, async iterator, ReadableStream.from, default tee, Fetch "read all bytes" |
| streams-bytes.js | ReadableByteStreamController (pull-into descriptors, read(view, {min})), ReadableStreamBYOBReader, ReadableStreamBYOBRequest, byte tee |
| streams-writable.js | WritableStream, WritableStreamDefaultWriter, WritableStreamDefaultController, ReadableStreamPipeTo |
| streams-transform.js | TransformStream, TransformStreamDefaultController |

Fetch wiring (webstd/fetch.js, split out of platform.js on 2026-12-14 with master's
Request/Response slot design: resSlots/rslot, INTERNAL, HI): `BodySource.stream()` returns a byte ReadableStream that
pulls network chunks; Response and Request keep the body stream in their slots (`body` /
`stream`; a Request also keeps the extracted bytes to send). `extractBody` (Fetch "extract a body": content type, disturbed /
locked check, keepalive), `consumeBody` (Fetch "consume body" through read requests), a shared
`bodyMixin` (arrayBuffer/blob/bytes/json/text, body, bodyUsed). Response.clone and
Request.clone tee the body (cloneForBranch2). `new Request(request)` moves the body through an
identity TransformStream (Fetch "create a proxy"), which disturbs the input. RequestInit.duplex
('half' required for stream bodies), forbidden methods (CONNECT/TRACE/TRACK).

## Design decisions
- Internal state: one record (plain object) per platform object, reachable only through the
  module-private WeakMap `slots`; algorithms take records (`rec.pub` is the page object). Brand
  checks look up the record kind. Promise-returning operations and promise attributes turn
  brand/conversion errors into rejections (WebIDL).
- Promises: original `Promise` and `Promise.prototype.then` captured at boot; "a promise
  resolved with x" is always a new promise (`new Promise(r => r(x))`), never `Promise.resolve`
  (which returns x itself and changes reaction timing: transform-streams/general
  "terminate() should abort writable immediately after readable.cancel()" depends on it).
  "Wait for all" (pipeTo abort) is hand-written, not Promise.all (page-visible then).
- Fetch reads use read requests with chunk/close/error steps (spec "read all bytes"), never
  promises of `{value, done}`, so a page that patches `Object.prototype.then` cannot inject
  chunks (response-stream-with-broken-then 6/6). The consume-body result promise is resolved
  with the final value only.
- The four parts share abstract operations through the hidden global `__sarko_streams`;
  webstd/fetch.js and web/worker.js delete it after boot, so pages cannot reach internals.
- WebIDL shape: classes with enumerable operations/attributes, `@@toStringTag`, lengths from
  required arguments (optional ones use `x = undefined`), controllers/BYOB request throw
  "Illegal constructor", `values === [Symbol.asyncIterator]`, async iterator prototype
  inherits %AsyncIteratorPrototype% with tag "ReadableStream AsyncIterator". conform.js marks
  everything reachable from the global as native (the async iterator prototype is not reachable;
  its next/return still print source).
- WebIDL async iterator `return()` sets the ongoing promise, so a following next() resolves
  after it (async-iterator "return(); next() [no awaiting]").
- Byte streams use ES2024 `ArrayBuffer.prototype.transfer` / `detached` (both engines have them);
  a failing transfer (non-detachable buffer) becomes the spec's TypeError.
- pipeTo writes each chunk in a microtask after the read (`currentWrite` is a promise for the
  queued write), so `enqueue()` never runs the sink's write algorithm synchronously
  (piping/general-addition; the spec's pipe loop is "in parallel", Chromium does the same).
- Response bodies with a content type from extraction (FormData multipart, Blob type, ...) set
  it on the Response headers; Request uses master's `bodyType` instead, because forms.js picks
  the multipart boundary when the request is sent.
- Split into four files (CLAUDE.md file-size rule), one per spec section.

## Deviations / shortcuts
- `// ponytail:` BodySource.stream(): cancel() does not abort the network request.
- `// ponytail:` fetch() with a ReadableStream request body reads it fully, then sends (no
  streaming upload).
- WritableStreamDefaultController.signal in workers (no AbortController there yet): a plain
  object that records aborted/reason, no 'abort' event (`// ponytail:` in streams-writable.js).
- pipeTo's AbortSignal hookup uses addEventListener('abort') (the spec adds internal abort steps).
- Worker fetch (web/worker.js) still returns its text-only stub response (no body stream).
- forms.js `Blob.prototype.stream()` still returns a reader-like object; should be
  `new ReadableStream({ type: 'bytes', ... })` (forms stream owns forms.js).

## WPT (SARKO_BOOT_JS_DIR override on target-agents/lead release binary, 2026-12-14)
| step | streams/ SM | streams/ QJS | fetch/ SM | fetch/ QJS |
|------|------|------|------|------|
| baseline (eaad1d8) | 17/629 | 39/629 | 361/847 | 361/847 |
| readable/writable/transform/pipe | 591/688 | 591/688 | 368/859 | - |
| + byte streams | 688/688 | 688/688 | - | - |
| + fetch body wiring | 688/688 | 688/688 | 605/859 | 605/859 |
| master 114d108 (Headers stream) | 17/629 | - | 590/847 | - |
| + merge of master 114d108 | 688/688 | 688/688 | 722/859 | 722/859 |
| master 8cba099/3b5e53e (slots, header lists) | - | - | 644/847 | - |
| + merge, webstd/fetch.js split; VM build a054f9b (curated manifest incl. 40 new files) | 1159/1164 | 1159/1164 | 777/859 | 777/859 |

Rest of the streams suite (40 files added to MANIFEST.txt on this branch, run through a local
copy of the WPT server, `.verify/streams-boot/srv/`, until the main tree has them): 470/475 on
both engines, plus readable-streams/patched-global whose harness never finishes (prelude Event,
below). Failures: enqueue-with-detached-buffer 0/1 (events.js structuredClone transfer),
non-transferable-buffers 0/4 (WebAssembly.Memory unavailable). With the merge the curated
`--wpt streams/` should read 1158/1163 plus patched-global.
(Totals grow when a file that failed to load now runs all its subtests.) No fetch file lost a
subtest. Fetch gains include data: URLs 24->73 and base64 34->81 (Response bodies now decode
through the stream), Request/Response disturbed/clone/init-stream, broken-then.
Remaining fetch failures in body areas: formData() (not implemented), Response.redirect,
response type "default", tests that need wptserve (.py handlers) or ../resources/data.json
(not fetched by tests/wpt/fetch.sh).

Other gates with the override (both engines): `--selftest --jstest` 44/44 PASS, `--media`
16/16 PASS (child 5/5), `--jsrevive` PASS (jstest and media rerun after the master merge). Tab snapshot after --jstest: SM 18.0-19.4 MB with
streams vs 17.9-19.4 MB without (run-to-run noise is larger than the difference), QJS 8.2 vs
7.7 MB.

## How to reproduce (no build)
A binary built from this branch evaluates every file; run it from the worktree root
(`browser --selftest --wpt streams/`), or point an older binary at the sources with
`SARKO_BOOT_JS_DIR=<worktree>/spikes/blitz-arena/src`. Binaries from before the boot-order
change need the scratch tree of `.verify/streams-boot/run.sh` (main tree, untracked), which
appends streams*.js to events.js and fetch.js to headers.js.

Gates on the VM-built exe (a054f9b, run from the worktree root, both engines): `--jstest` 44/44,
`--media` 16/16 (one SpiderMonkey run failed "paused tab: currentTime 2.5" in the child, two
reruns passed: timing flake), WPT as in the table; the 5 streams failures are the two files
listed under "Found outside streams".

## Boot order (Rust, done on this branch 2026-12-14)
- jsdom.rs ensure_ctx: events.js, streams.js, streams-bytes.js, streams-writable.js,
  streams-transform.js, headers.js, fetch.js, platform.js, ...
- web/worker.rs boot(): encoding.js, then the four streams files, then worker.js (which
  deletes the internals handle). The streams files only need Promise, WeakMap,
  ArrayBuffer.prototype.transfer and optionally DOMException/AbortController/structuredClone.

## Found outside streams (not fixed here; owners' files)
- prelude.js `Event` constructor assigns `this.type`, so a page getter on
  `Object.prototype.type` makes every `new Event()` throw (streams/readable-streams/patched-global
  cleanup times out). Define own data properties instead of assigning.
- events.js `structuredClone(buf, { transfer: [buf] })` does not detach `buf`
  (readable-byte-streams/enqueue-with-detached-buffer); use `buf.transfer()` for transferred
  ArrayBuffers.
- `new WebAssembly.Memory({ initial: 1 })` throws the string "out of memory" on SpiderMonkey in
  the tab (readable-byte-streams/non-transferable-buffers); QuickJS has no WebAssembly.
- platform.js: the fetch part moved to webstd/fetch.js (done); platform.js is still 945 lines.

## What remains
- streams/idlharness.any.js: needs /resources/WebIDLParser.js (a wptserve alias of
  resources/webidl2/lib/webidl2.js) and interfaces/{streams,dom}.idl in tests/wpt.
- Transferable streams (postMessage of ReadableStream/WritableStream/TransformStream).
- ReadableStream in workers' fetch, Blob.stream() (forms.js), TextEncoderStream /
  TextDecoderStream, CompressionStream (Encoding / Compression specs, build on these classes).
- Streaming request upload; cancel aborting the network fetch.
