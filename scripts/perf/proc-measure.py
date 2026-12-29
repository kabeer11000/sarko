#!/usr/bin/env python3
"""Memory and idle CPU of one process against a process per tab (tasks/process2.md).

Usage: python -I scripts/perf/proc-measure.py <browser.exe> --work <scratch dir> [--runs N]

Five local pages (spikes/blitz-arena/tests/bench) in the real window loop, off screen and
never activated (SARKO_WINDOW_POS), a private profile. After the pages have settled: memory of
the browser and its content processes, then their CPU time over 20 idle seconds. Only
processes it started are messaged (WM_CLOSE to their own windows) or killed. Windows only.
"""
import argparse, importlib.util, http.server, json, os, shutil, statistics, subprocess, sys, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("startup", os.path.join(HERE, "..", "startup-measure.py"))
startup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(startup)

PAGES = ["article.html", "cards.html", "table.html", "timers.html", "simple.html"]


def tree(pid):
    """(processes, private MB, private working set MB, working set MB, CPU seconds)."""
    ps = (f"$p = Get-CimInstance Win32_Process -Filter 'ProcessId={pid} or ParentProcessId={pid}';"
          "$p | ForEach-Object { $i = $_.ProcessId;"
          "$w = Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter \"IDProcess=$i\";"
          "@{priv=$_.PrivatePageCount; ws=$_.WorkingSetSize; pws=$w.WorkingSetPrivate; cpu=$_.KernelModeTime+$_.UserModeTime} } | ConvertTo-Json -Compress")
    out = json.loads(subprocess.check_output(["powershell", "-NoProfile", "-Command", ps], text=True))
    out = out if isinstance(out, list) else [out]
    mb = lambda k: sum(float(p[k] or 0) for p in out) / 1048576
    return len(out), mb("priv"), mb("pws"), mb("ws"), sum(float(p["cpu"]) for p in out) / 1e7


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("exe")
    ap.add_argument("--work", required=True)
    ap.add_argument("--runs", type=int, default=3)
    a = ap.parse_args()
    root = os.path.join(HERE, "..", "..", "spikes", "blitz-arena", "tests", "bench")

    class Files(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kw):
            super().__init__(*args, directory=root, **kw)

        def log_message(self, *args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Files)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    urls = [f"http://127.0.0.1:{server.server_port}/{p}" for p in PAGES]
    os.environ["SARKO_IDLE_SECS"] = "3600"  # every tab stays live: the cost of five open tabs
    rows = {"0": [], "1": []}
    for run in range(a.runs):
        for mode in rows:
            data = os.path.join(os.path.abspath(a.work), f"mem-{mode}")
            shutil.rmtree(data, ignore_errors=True)
            os.makedirs(data)
            os.environ["SARKO_PROCESS"] = mode
            b = startup.launch(os.path.abspath(a.exe), data, urls, settle=15)
            n, priv, pws, ws, cpu = tree(b.p.pid)
            time.sleep(20)
            cpu2 = tree(b.p.pid)[4]
            rows[mode].append((n, priv, pws, ws, (cpu2 - cpu) * 1000 / 20))
            print(f"run {run} {'process per tab' if mode == '1' else 'one process'}: {n} processes, "
                  f"private {priv:.0f} MB, private WS {pws:.0f} MB, WS {ws:.0f} MB, idle {rows[mode][-1][4]:.1f} ms CPU/s", flush=True)
            b.close()
            b.finish()
    print("\n| mode | processes | private MB | private working set MB | working set sum MB | idle CPU ms/s |\n|---|---|---|---|---|---|")
    for mode, rs in rows.items():
        m = [statistics.median(r[k] for r in rs) for k in range(5)]
        print(f"| {'process per tab' if mode == '1' else 'one process'} | {m[0]:.0f} | {m[1]:.0f} | {m[2]:.0f} | {m[3]:.0f} | {m[4]:.1f} |")
    server.shutdown()


if __name__ == "__main__":
    main()
