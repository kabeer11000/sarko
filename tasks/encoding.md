# Encoding stream (WHATWG Encoding over encoding_rs), 2026-12-15

## What was done
- **Native ops 840..=849** (`spikes/blitz-arena/src/webstd/encoding.rs`, dispatcher arm in
  jsdom.rs): 840 label -> name (no replacement), 841 decode(id, label, bytes, flags 1 fatal /
  2 ignoreBOM / 4 stream / 8 BOM sniff), 842 new stream id, 843 drop stream, 844 UTF-8 encode,
  845 encodeInto prefix, 846 document character encoding. encoding_rs 0.8.44 is the version
  mozjs already links (Cargo.lock), added as a direct dependency of blitz-arena.
- **Binary arguments and results** (js.rs, js_sm/mod.rs): `Arg::Bytes` (an ArrayBuffer or any
  ArrayBufferView passed to `__n`: its bytes copied; detached = empty) and `Ret::Bytes` (a new
  Uint8Array). Before, typed arrays crossed as Latin-1 strings built in JS.
- **webstd/encoding.js**: TextDecoder (every encoding and label, fatal, ignoreBOM, streaming),
  TextEncoder (encode, encodeInto), TextDecoderStream, TextEncoderStream (TransformStream),
  `document.characterSet` / `charset` / `inputEncoding`. WebIDL details: brand checks
  (WeakMap), enumerable members, `Symbol.toStringTag`, AllowShared buffers of any realm.
  Short strings (< 64 code units) encode in JS (faster than the native call).
- **Streaming decoder state** lives in `JsState.text` (arena): an id per TextDecoder, created
  on the first `{stream: true}` call, dropped when the stream ends, on a fatal error, or by a
  FinalizationRegistry when the TextDecoder is collected. Workers reach the same dispatcher.
- **Document encoding** (engine.rs top-level load): HTML encoding sniffing: BOM, then the
  Content-Type charset, then a `<meta>` prescan of the first 1024 bytes (spec algorithm incl.
  `http-equiv`/`content`), then the fallback: windows-1252 for http(s) documents (no UTF-8
  sniffing, as Firefox; WPT encoding/sniffing.html), UTF-8 for file:, data:, about:. XML is
  UTF-8 unless labelled. Classic scripts: BOM, else their charset, else the document's.
- **Form submission** (forms/submit.rs): accept-charset (first known label) else the document
  encoding, output encoding applied; urlencoded, multipart and text/plain bodies encoded with
  it, unmappables as `&#N;`; hidden `_charset_` gets the encoding name. FormData stays UTF-8.
- **URL queries**: op 54 takes a flag to parse with the document's encoding (`<a>`/`<area>`
  decomposition in platform.js via `__sarko_docurl`); unmappables become `%26%23N%3B`.
  `new URL()` stays UTF-8. Elements of an inert document (createHTMLDocument) stay UTF-8.
- **iframes**: a form whose target names a frame navigates that frame (frames.rs
  `navigate_named`; an iframe without a document gets its about:blank one first, its stale
  load event suppressed). iframe documents honour a BOM (vendor/blitz-dom net.rs patch); the
  HTML tokenizer no longer drops a second U+FEFF (vendor/blitz-html patch). iframe documents
  are sniffed like the top one (charset header, `<meta>`, parent encoding; JSON/XML UTF-8)
  and handed to Blitz as UTF-8; their Resource Timing initiatorType is now `iframe`.
- **XHR** (webstd/fetch.js): `overrideMimeType`, responseText decoded with the override's or
  the response's charset (BOM sniffed). Response.text() now strips a UTF-8 BOM (op 841);
  urlencoded formData() keeps it (UTF-8 decode without BOM).
- **WPT static server** (webstd/wpt/serve.rs): HTML is served as `text/html` without a
  charset, like wptserve, so `<meta charset>` and the fallback apply.

## Numbers
WPT encoding/ (static manifest, SpiderMonkey, 6 jobs): before 3604/3729 listed subtests
(14.5k NOTRUN/failing behind timeouts); after **18382/18403 (99.9%)**, 0 regressions,
14509 new passes. Baseline tests/wpt/expect/encoding.txt updated.

Server mode (wptserve, MANIFEST-server.txt encoding/ legacy single/multi-byte tests):
- encode-href (230 files) + misc (bom-handling, encodeInto, json-document-utf8,
  big5-enc-ascii, eucjp-decode-errors, unsupported-labels): **216659/216730**.
- encode-form (576 files): **538292/542655 (99.2%)**; every miss is a TIMEOUT of a big5
  `csbig5` variant under 6 parallel jobs (they pass alone).
- decode (385 files, iframes of 850 KB / 17k spans with a charset header): pass when run alone
  (12 s each, e.g. euckr-decode-ksc_5601 ?1-1000 1000/1000); under parallel jobs on the
  desktop most time out at 70 s, and a reused worker is slower on the second big document.
  A full run did not finish in 30 min; not a decoder problem (layout/DOM of huge documents).
- Left: encodeInto into SharedArrayBuffer (no SAB without COOP/COEP), eucjp-decode-errors
  (the parent's load event fires before its iframe loaded), unsupported-labels (200 iframes
  at once crash a worker).

Throughput (bench `--only dom`, median ms of 3, release, local desktop; 2-3 runs each,
noisy machine):
| case | before (master) | after |
|---|---|---|
| text_decode_1mb (1 MiB UTF-8, 20x) | 164-272 | 20-28 |
| text_decode_stream (1 MiB in 4 KiB chunks, 5x) | 52-99 | 8-9 |
| text_decode_small (40 bytes, 50k) | 80-131 | 43-55 |
| text_decode_sjis (1 MiB Shift_JIS, 20x) | unsupported | 93-114 |
| text_encode_1mb (1M chars, 20x) | 82-112 | 69-82 |
| text_encode_small (37 chars, 50k) | 14-17 | 15-16 |

Gates: `--jstest` all PASS, `--jsrevive` PASS, `--forms` 43/0, `--selftest` pixel-identical
(example.com, HN, Wikipedia), `--iframes` 7/0. dom/ + url/ compare: 0 regressions (an earlier
run listed event-listener-not-fully-active-navigated and Node-parentNode, which fail the same
way with the master exe; timing-dependent).

## Decisions
- Native for everything except short-string encode: the decode paths are 3-8x faster than
  the old JS decoder / Latin-1 bridge; per-call overhead only matters for tiny encodes.
- No UTF-8 sniffing for HTTP documents (spec, Firefox). Risk: unlabelled UTF-8 pages show
  mojibake; rare on today's web.
- Decoder state keyed by id in JsState instead of JS objects: encoding_rs decoders are Rust
  state; ids keep them in the arena and hibernation-safe.

## What remains
- iframe documents are sniffed (engine.rs: requests with a document Accept header, sent by
  vendor/blitz-dom), but their `document.characterSet` still reports UTF-8 and their forms
  submit in UTF-8 (the frame Root never learns its encoding). utf-32.html /
  utf-32-from-win1252.html also need `document.contentType` and XML iframe documents.
- remove-only-one-bom and the navigated-iframe dom/events tests are timing-dependent under
  parallel jobs (pass alone; 5/5 runs).
- No "change the encoding" re-parse for a `<meta>` after 1024 bytes; no chardetng guess.
- streams/realms.window.html, invalid-realm (detached realm natives do nothing; decode throws),
  idlharness (needs /interfaces/encoding.idl imported), iso2022jp-encode-form-errors-stateful
  (data: URL form target + postMessage).
- Module scripts and worker scripts are decoded as UTF-8 regardless (correct for modules).

## Reproduce
```
browser.exe --selftest --wpt encoding/ --wpt-jobs 6          (SARKO_WPT_OUT=run.json)
python -I scripts/wpt/report.py compare run.json
scripts/wpt/wptserve.sh &  SARKO_WPT_SERVER=http://127.0.0.1:8000 browser.exe --selftest --wpt encoding/
bench.exe --only dom                                         (text_* cases)
blitz_arena-<hash>.exe encoding encodings                    (unit tests: sniffing, form encodings)
```
