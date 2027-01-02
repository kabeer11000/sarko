#!/usr/bin/env python3
"""Pick the static-servable testharness tests from an upstream WPT checkout.

Usage: select.py <wpt checkout> <MANIFEST.json> <out dir> [extra test list [interop labels.tsv]]
Writes <out>/MANIFEST.txt (one test URL per line, `\tlong` for timeout=long),
<out>/files.txt (every file to copy: tests plus the support files they reference) and
<out>/skipped.txt (per directory: tests left out and why) and <out>/MANIFEST-server.txt
(tests that need wptserve's Python handlers, `.headers` or `.sub.` but one plain-http host) and
<out>/MANIFEST-reftest.txt (reftests in REFTEST_DIRS, `<url>\t<flags>\t<json refs+fuzzy>`).
Run by scripts/wpt/import.sh.

"Static-servable" = runs off the plain file server in webstd/wpt.rs: no Python handlers,
no `.headers` files, no https/h2/multi-host, window global only (testdriver: sarko-testdriver-vendor.js). Everything
else waits for the wptserve mode (tasks/master-plan.md 5.2).
"""
import json, os, re, sys
from collections import Counter, defaultdict

# Directories imported (tasks/conformance.md "WPT coverage"). Prefix match on the test path.
DIRS = """
dom html/dom html/webappapis html/infrastructure html/semantics html/syntax html/editing
html/interaction html/user-activation
url encoding webidl console hr-time performance-timeline user-timing FileAPI IndexedDB
css/cssom css/cssom-view css/css-conditional/container-queries css/css-animations css/css-transitions uievents pointerevents intersection-observer resize-observer
webmessaging xhr compression WebCryptoAPI fetch streams shadow-dom custom-elements webstorage
selection editing input-events wasm/jsapi web-animations navigation-timing resource-timing
workers eventsource clipboard-apis media-source webaudio paint-timing
import-maps html/canvas cookies content-security-policy
""".split()
# Reftests (MANIFEST-reftest.txt, `--wpt-reftest`, tasks/reftest.md). Prefix match like DIRS.
REFTEST_DIRS = """
css/css-flexbox css/css-grid css/css-display css/css-position css/css-backgrounds css/css-borders
css/css-text css/css-fonts css/css-transforms css/css-images html/rendering
css/CSS2 css/css-ui css/css-overflow css/css-multicol css/css-tables css/css-pseudo css/selectors
css/css-counter-styles css/css-lists css/css-content css/css-box css/css-logical css/css-ruby
""".split()
# Left out on purpose: media files are large and media-elements is M4 (master-plan 5.1).
EXCLUDE = ["html/semantics/embedded-content/media-elements"]

SERVER_FLAGS = (".https.", ".h2.", ".www.")
# Runnable against a plain-http wptserve on one host (MANIFEST-server.txt, SARKO_WPT_SERVER).
SERVER_ONLY = {"server (.sub)", "server (.headers)", "server (.py handler)"}
WORKER_URLS = (".worker.html", ".sharedworker.html", ".serviceworker.html", "shadowrealm")
PY_REF = re.compile(r"""[\w\-/.]+\.py\b(?![\w-])""")
# Quoted paths in tests and support files: src="x.js", fetch('/a/b.json'), META: script=...
REF = re.compile(r"""(?:["'(=]|script=)\s*(/?[\w\-./]+\.(?:js|json|html|htm|xht|xhtml|css|txt|png|gif|jpg|jpeg|svg|wasm|xml|bmp|ico|webp|woff2?|ttf|otf|wav|ogg|mp3|mp4|webm|idl|bin|dat))\b""")
TEXT_EXT = (".js", ".html", ".htm", ".xht", ".xhtml", ".css", ".json", ".xml", ".svg", ".idl", ".txt")
MAX_SUPPORT = 2 << 20  # skip support files over 2 MB (media, big fonts)


def leaves(node, path=""):
    for k, v in node.items():
        p = f"{path}/{k}" if path else k
        if isinstance(v, dict):
            yield from leaves(v, p)
        else:
            yield p, v


def read(root, rel):
    try:
        with open(os.path.join(root, rel), "rb") as f:
            return f.read().decode("utf-8", "replace")
    except OSError:
        return ""


def resolve(base_dir, ref):
    p = ref.lstrip("/") if ref.startswith("/") else os.path.normpath(os.path.join(base_dir, ref))
    return p.replace("\\", "/")


# .headers lines that change nothing a test sees (fonts/ahem.css sets a charset and a cache
# lifetime; 1000+ CSS tests load it).
HARMLESS_HEADER = re.compile(r"(?i)^(cache-control:|content-type:\s*(text/css|font/|application/font))")


def needs_headers(root, p):
    if not os.path.exists(os.path.join(root, p + ".headers")):
        return False
    return not all(HARMLESS_HEADER.match(l) for l in read(root, p + ".headers").splitlines() if l.strip())


def static_reason(root, path, url, exts=(".html", ".htm")):
    """Why a test URL cannot run off the plain static server, or None. `exts`: the document
    types the mode loads (reftests also take XHTML: the HTML parser renders nearly all of it)."""
    name = url.split("?")[0]
    d = os.path.dirname(path)
    if name.endswith(WORKER_URLS) or "shadowrealm" in name:
        return "worker"
    if not name.endswith(exts):
        return "xhtml/svg"
    if any(f in os.path.basename(name) for f in SERVER_FLAGS):
        return "server (https/h2/www)"
    if ".sub." in os.path.basename(name):
        return "server (.sub)"
    if needs_headers(root, path):
        return "server (.headers)"
    src = read(root, path)
    if PY_REF.search(src):  # (templates only apply to .sub. files, handled above)
        return "server (.py handler)"
    # A file the test loads relies on its .headers (e.g. a charset for legacy encoding frames):
    # served without them the test only times out.
    if any(needs_headers(root, resolve(d, r)) for r in REF.findall(src) if "://" not in r and not r.startswith(("/resources/", "/common/"))):
        return "server (.headers)"
    return None


def select_reftests(root, items, skipped, interop):
    """Reftests in REFTEST_DIRS or with an Interop label (`interop`: set of URLs, from
    tests/wpt/interop/labels.tsv) that the static server can run: {url: (flags, refs, fuzzy)}.
    References that are reftests themselves (chains) are added with the `ref` flag, so the
    runner can follow them like wptrunner does."""
    nodes = {}
    for path, v in leaves(items):
        for url, refs, extra in v[1:]:
            nodes["/" + (url or path).lstrip("/")] = (path, refs, extra)
    out = {}
    for url, (path, refs, extra) in nodes.items():
        if not any(path == d or path.startswith(d + "/") for d in REFTEST_DIRS) and url not in interop:
            continue
        if not os.path.isfile(os.path.join(root, path)):
            skipped[os.path.dirname(path)]["reftest not checked out"] += 1
            continue
        reason = static_reason(root, path, url, (".html", ".htm", ".xht", ".xhtml"))
        if reason is None and any(static_reason(root, r.lstrip("/"), r, (".html", ".htm", ".xht", ".xhtml", ".svg")) for r, _ in refs):
            reason = "reference needs the server"
        if reason:
            skipped[os.path.dirname(path)]["reftest " + reason] += 1
            continue
        flags = ["long"] if extra.get("timeout") == "long" else []
        out[url] = (flags, refs, extra.get("fuzzy", []))
    todo = [r for _, refs, _ in out.values() for r, _ in refs]
    while todo:
        r = todo.pop()
        if r in out or r not in nodes:
            continue
        path, refs, extra = nodes[r]
        out[r] = (["ref"], refs, extra.get("fuzzy", []))
        todo.extend(x for x, _ in refs)
    return out


def main():
    root, manifest, out = sys.argv[1:4]
    items = json.load(open(manifest))["items"]["testharness"]
    tests, server, skipped = [], [], defaultdict(Counter)
    for path, v in leaves(items):
        if not any(path == d or path.startswith(d + "/") for d in DIRS) or any(path.startswith(e) for e in EXCLUDE):
            continue
        d = os.path.dirname(path)
        for url, extra in v[1:]:
            url = url or path
            reason = static_reason(root, path, url)
            if reason:
                skipped[d][reason] += 1
                if reason in SERVER_ONLY:
                    server.append((url, extra.get("timeout") == "long"))
            else:
                tests.append((url, extra.get("timeout") == "long", path))

    # Optional 5th argument: tests/wpt/interop/labels.tsv (Interop-labelled reftests join in).
    interop = set()
    if len(sys.argv) > 5:
        interop = {l.rstrip("\n").split("\t")[1] for l in open(sys.argv[5], encoding="utf-8") if not l.startswith("#")}
    reftests = select_reftests(root, json.load(open(manifest))["items"]["reftest"], skipped, interop)

    # Support files: what tests reference, transitively through text files.
    files, todo = set(), [p for _, _, p in tests] + sorted({p.lstrip("/").split("?")[0] for u, (_, refs, _) in reftests.items() for p in [u] + [r for r, _ in refs]})
    # Optional 4th argument: hand-picked extra test URLs (tests/wpt/sarko-manifest-extra.txt);
    # their files are imported like selected tests (.any.html / .window.html map to the .js).
    if len(sys.argv) > 4:
        for line in open(sys.argv[4], encoding="utf-8"):
            u = line.split(chr(9))[0].split("?")[0].strip()
            if u and not u.startswith("#"):
                todo.append(u[:-5] + ".js" if u.endswith((".any.html", ".window.html")) else u)
    files.update(todo)
    while todo:
        f = todo.pop()
        if not f.endswith(TEXT_EXT):
            continue
        base = os.path.dirname(f)
        for ref in REF.findall(read(root, f)):
            if "://" in ref:
                continue
            p = resolve(base, ref)
            full = os.path.join(root, p)
            if p in files or p.startswith("..") or not os.path.isfile(full) or os.path.getsize(full) > MAX_SUPPORT:
                continue
            files.add(p)
            todo.append(p)
    for always in ["resources/testharness.js", "resources/idlharness.js", "resources/webidl2/lib/webidl2.js"]:
        files.add(always)
    # Ours is tests/wpt/sarko-testharnessreport.js (and the VM copy may be swapped for it).
    # idlharness fetches /interfaces/<name>.idl by computed names the reference scan cannot see.
    files.update("interfaces/" + f for f in os.listdir(os.path.join(root, "interfaces")) if f.endswith(".idl"))
    files.discard("resources/testharnessreport.js")
    files.discard("resources/testdriver-vendor.js")  # ours: tests/wpt/sarko-testdriver-vendor.js

    os.makedirs(out, exist_ok=True)
    with open(os.path.join(out, "MANIFEST.txt"), "w", newline="\n") as f:
        f.write("# web-platform-tests run by `browser --selftest --wpt [filter]` (tasks/conformance.md).\n")
        f.write("# Generated by scripts/wpt/import.sh; do not edit. `<url>[\\tlong]` per line.\n")
        for url, long_, _ in sorted(tests):
            f.write(url + ("\tlong" if long_ else "") + "\n")
    with open(os.path.join(out, "MANIFEST-server.txt"), "w", newline="\n") as f:
        f.write("# web-platform-tests that need wptserve (SARKO_WPT_SERVER, scripts/wpt/wptserve.sh). Generated.\n")
        for url, long_ in sorted(server):
            f.write(url + ("\tlong" if long_ else "") + "\n")
    with open(os.path.join(out, "MANIFEST-reftest.txt"), "w", newline="\n") as f:
        f.write("# Reftests run by `browser --selftest --wpt --wpt-reftest` (tasks/reftest.md). Generated.\n")
        f.write("# <url>\\t<flags: long; ref = only a reference in a chain>\\t{refs: [[url, ==|!=]], fuzzy: upstream's}\n")
        for url in sorted(reftests):
            flags, refs, fuzzy = reftests[url]
            f.write(f"{url}\t{','.join(flags)}\t{json.dumps({'refs': refs, 'fuzzy': fuzzy}, separators=(',', ':'))}\n")
    with open(os.path.join(out, "files.txt"), "w", newline="\n") as f:
        # Extra-list entries for our own suites (sarko-webgl/, sarko-webgpu/) are not upstream.
        f.write("\n".join(sorted(p for p in files if os.path.isfile(os.path.join(root, p)))) + "\n")
    with open(os.path.join(out, "skipped.txt"), "w", newline="\n") as f:
        f.write("# Tests not run by the static runner, per directory and reason (generated).\n")
        for d in sorted(skipped):
            f.write(d + "\t" + ", ".join(f"{r} {n}" for r, n in sorted(skipped[d].items())) + "\n")
    total_skip = sum(sum(c.values()) for c in skipped.values())
    print(f"{len(reftests)} reftest nodes,", file=sys.stderr)
    print(f"{len(tests)} test urls, {len(files)} files, {total_skip} skipped", file=sys.stderr)


if __name__ == "__main__":
    main()
