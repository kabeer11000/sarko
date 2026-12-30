#!/usr/bin/env python3
"""Browser start-up timings (tasks/first-load.md, "Launch").

Usage: python -I scripts/startup-measure.py <browser.exe> --work <scratch dir> [--runs N]

Serves a few local pages, saves a session with them in a private profile (SARKO_PORTABLE=1,
SARKO_TELEMETRY=0, off-screen window), then measures launches of that profile:

A scratch dir on a hard disk makes `cold` show what a restore costs there.

`shown`: the first frame presented (tab strip and toolbar); `page`: the first with the restored
page. Builds before that split have only `page`.

  warm    start after the previous run exited
  cold    exe, snapshots, shader cache and font pack dropped from the file cache first
  again   close the window and start again as soon as it is gone (the old process still saving)
  fresh   empty profile, first run of the build (DXC extraction, no shader cache)

Columns are ms since process creation (from the log) except `closed->shown`, `closed->page`
(from the close message to the new process's frames) and `closed->exit` (to the old one gone). Only processes it started are messaged or
killed (WM_CLOSE to their own windows; no keyboard or mouse input).
"""
import argparse, ctypes, http.server, os, re, shutil, statistics, subprocess, sys, threading, time
from ctypes import wintypes

user32 = ctypes.windll.user32
kernel32 = ctypes.windll.kernel32
kernel32.CreateFileW.restype = wintypes.HANDLE
WM_CLOSE = 0x0010

STAGES = ["profile", "font pack", "prewarm", "window", "app", "renderer", "session"]


def page(n):
    rows = "".join(f"<tr><td>{i}</td><td><a href='#{i}'>row {i} of page {n}</a></td><td>lorem ipsum dolor sit amet, consectetur adipiscing elit</td></tr>" for i in range(1500))
    return ("<!doctype html><title>page %d</title><style>body{font:14px sans-serif}tr:nth-child(odd){background:#eee}td{padding:2px 8px}</style>"
            "<h1>Page %d</h1><table>%s</table><script>window.data=Array.from({length:20000},(_,i)=>({i,s:'v'+i}))</script>") % (n, n, rows)


class Pages(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        n = int(re.sub(r"\D", "", self.path) or 0)
        body = page(n).encode()
        self.send_response(200)
        self.send_header("content-type", "text/html; charset=utf-8")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


def windows_of(pid):
    out = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(h, _):
        p = wintypes.DWORD()
        user32.GetWindowThreadProcessId(h, ctypes.byref(p))
        if p.value == pid and user32.IsWindowVisible(h):
            out.append(h)
        return True

    user32.EnumWindows(each, 0)
    return out


class Browser:
    def __init__(self, exe, data, args=()):
        env = dict(os.environ, SARKO_DATA=data, SARKO_PORTABLE="1", SARKO_TELEMETRY="0", SARKO_LOG="startup=debug", SARKO_WINDOW_POS="-4000,0")
        self.lines, self.t0 = [], time.perf_counter()
        self.p = subprocess.Popen([exe, *args], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        for raw in self.p.stderr:
            self.lines.append((time.perf_counter(), raw.decode("utf-8", "replace").rstrip()))

    def find(self, pattern):
        for t, line in list(self.lines):
            m = re.search(pattern, line)
            if m:
                return t, m
        return None

    def wait(self, pattern, timeout=40):
        end = time.perf_counter() + timeout
        while time.perf_counter() < end:
            hit = self.find(pattern)
            if hit:
                return hit
            if self.p.poll() is not None:
                self.reader.join(1)
                return self.find(pattern)
            time.sleep(0.005)
        return None

    def close(self):
        """Ask the window to close; returns when it is gone from the screen."""
        t = time.perf_counter()
        for h in windows_of(self.p.pid):
            user32.PostMessageW(h, WM_CLOSE, 0, 0)
        while windows_of(self.p.pid) and time.perf_counter() - t < 20:
            time.sleep(0.005)
        return t

    def finish(self):
        try:
            self.p.wait(30)
        except subprocess.TimeoutExpired:
            self.p.kill()
            self.p.wait()
            print("warning: killed a browser that did not exit", file=sys.stderr)

    def timings(self):
        r = {}
        for s in STAGES:
            hit = self.find(rf" {s} at (\d+) ms")
            if hit:
                r[s] = int(hit[1][1])
        for key, pat in [("shown", r"window frame (\d+) ms"), ("page", r"first frame (\d+) ms"), ("gpu", r"GPU renderer ready at (\d+) ms"), ("lock", r"stage lock wait(?: restart)?: (\d+) ms")]:
            hit = self.find(pat)
            if hit:
                r[key] = int(hit[1][1])
        for s in ["restore open", "wake tab"]:  # logged once the GPU is up
            hit = self.find(rf"stage {s}: (\d+) ms")
            if hit:
                r[s] = int(hit[1][1])
        return r


def drop_cache(path):
    """Opening with FILE_FLAG_NO_BUFFERING throws the file's clean pages out of the cache."""
    h = kernel32.CreateFileW(path, 0x80000000, 7, None, 3, 0x20000000, None)
    if h != wintypes.HANDLE(-1).value:
        kernel32.CloseHandle(wintypes.HANDLE(h))


def drop_all(*roots):
    for root in roots:
        if os.path.isfile(root):
            drop_cache(root)
        for d, _, files in os.walk(root):
            for f in files:
                drop_cache(os.path.join(d, f))


def launch(exe, data, args=(), settle=2.0):
    b = Browser(exe, data, args)
    if not b.wait(r"first frame \d+ ms"):
        b.p.kill()
        sys.exit("no first frame:\n" + "\n".join(l for _, l in b.lines[-30:]))
    b.wait(r"GPU renderer ready|no GPU window renderer", 15)
    time.sleep(settle)
    return b


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("exe")
    ap.add_argument("--work", required=True)
    ap.add_argument("--runs", type=int, default=5)
    a = ap.parse_args()
    exe = os.path.abspath(a.exe)
    work = os.path.abspath(a.work)
    data = os.path.join(work, "profile")
    shutil.rmtree(data, ignore_errors=True)
    os.makedirs(data)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Pages)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    urls = [f"http://127.0.0.1:{server.server_port}/p{n}" for n in range(1, 6)]

    b = launch(exe, data, urls, settle=6)
    b.close()
    b.finish()
    rows = {"warm": [], "cold": [], "again": [], "fresh": []}
    for _ in range(a.runs):
        b = launch(exe, data)
        rows["warm"].append(b.timings())
        b.close()
        b.finish()

        drop_all(exe, data)
        b = launch(exe, data)
        rows["cold"].append(b.timings())
        # again: b is the old instance
        closed = b.close()
        gone = []
        watch = threading.Thread(target=lambda: (b.p.wait(30), gone.append(time.perf_counter())), daemon=True)
        watch.start()
        n = launch(exe, data)
        r = n.timings()
        b.finish()
        watch.join()
        r["closed->exit"] = round((gone[0] - closed) * 1e3)
        for key, pat in [("closed->shown", r"window frame \d+ ms"), ("closed->page", r"first frame \d+ ms")]:
            hit = n.find(pat)
            r[key] = round((hit[0] - closed) * 1e3) if hit else None
        rows["again"].append(r)
        n.close()
        n.finish()

        empty = os.path.join(work, "fresh")
        shutil.rmtree(empty, ignore_errors=True)
        os.makedirs(empty)
        drop_all(exe)
        b = launch(exe, empty)
        rows["fresh"].append(b.timings())
        b.close()
        b.finish()

    keys = STAGES + ["restore open", "wake tab", "shown", "page", "gpu", "lock", "closed->shown", "closed->page", "closed->exit"]
    keys = [k for k in keys if any(r.get(k) is not None for rs in rows.values() for r in rs)]
    print("median of %d runs, ms" % a.runs)
    print("| launch | " + " | ".join(keys) + " |")
    print("|---" * (len(keys) + 1) + "|")
    for name, rs in rows.items():
        cells = []
        for k in keys:
            v = [r[k] for r in rs if r.get(k) is not None]
            cells.append(str(round(statistics.median(v))) if v else "-")
        print(f"| {name} | " + " | ".join(cells) + " |")
    server.shutdown()


if __name__ == "__main__":
    main()
