#!/usr/bin/env python3
"""Upstream wptserve for the Python handlers only.

Usage: pyserve.py <wpt checkout> <port>
The runner's file server (webstd/wpt/serve.rs) keeps its own origin and passes `.py` requests
here when SARKO_WPT_PY=<port> is set. No hosts file, TLS or config: the checkout needs tools/
and the `.py` handlers at the commit in tests/wpt/UPSTREAM.
"""
import os
import sys

root = os.path.abspath(sys.argv[1])
sys.path[:0] = [root, os.path.join(root, "tools"), os.path.join(root, "tools", "wptserve")]
third = os.path.join(root, "tools", "third_party")
sys.path[:0] = [os.path.join(third, d) for d in os.listdir(third)] + [
    os.path.join(third, d, "src") for d in ("h2", "hpack", "hyperframe", "pywebsocket3")]

import localpaths  # noqa: E402,F401  (tools/localpaths.py: handlers import from the checkout)
from wptserve.server import WebTestHttpd  # noqa: E402

WebTestHttpd(host="127.0.0.1", port=int(sys.argv[2]), doc_root=root).start()
while True:
    import time
    time.sleep(3600)
