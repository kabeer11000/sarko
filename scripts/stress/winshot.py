"""Passive window reader for one PID: JSON lines on stdin, JSON lines on stdout. No input is sent.
{"op":"shot","pid":N,"png":path|null} -> {"w","h","pts":[[r,g,b]..],"title","dialog"}
{"op":"dialog","pid":N,"close":bool} -> {"text"}  (message boxes of that PID only)"""
import base64, ctypes as C, json, sys
from ctypes import wintypes as W
from PIL import Image
u, g = C.WinDLL("user32"), C.WinDLL("gdi32")
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
for f, r, a in [(u.GetWindowDC, W.HDC, [W.HWND]), (g.CreateCompatibleDC, W.HDC, [W.HDC]), (g.SelectObject, W.HGDIOBJ, [W.HDC, W.HGDIOBJ]),
                (g.DeleteObject, W.BOOL, [W.HGDIOBJ]), (g.DeleteDC, W.BOOL, [W.HDC]), (u.ReleaseDC, C.c_int, [W.HWND, W.HDC]),
                (u.PrintWindow, W.BOOL, [W.HWND, W.HDC, W.UINT]), (g.CreateDIBSection, W.HBITMAP, [W.HDC, C.c_void_p, W.UINT, C.POINTER(C.c_void_p), W.HANDLE, W.DWORD])]:
    f.restype, f.argtypes = r, a
ENUM = C.WINFUNCTYPE(W.BOOL, W.HWND, W.LPARAM)

def text(h):
    b = C.create_unicode_buffer(2048); u.GetWindowTextW(h, b, 2048); return b.value

def cls(h):
    b = C.create_unicode_buffer(256); u.GetClassNameW(h, b, 256); return b.value

def windows(pid):
    out = []
    def cb(h, _):
        p = W.DWORD(); u.GetWindowThreadProcessId(h, C.byref(p))
        if p.value == pid and u.IsWindowVisible(h): out.append(h)
        return True
    u.EnumWindows(ENUM(cb), 0); return out

def dialog(pid, close):
    for h in windows(pid):
        if cls(h) == "#32770":
            parts = []
            def cb(c, _):
                b = C.create_unicode_buffer(4096); u.SendMessageTimeoutW(c, 0x0D, 4096, b, 2, 500, None); parts.append(b.value); return True
            u.EnumChildWindows(h, ENUM(cb), 0)
            if close: u.PostMessageW(h, 0x0010, 0, 0)  # WM_CLOSE to our own message box
            return " | ".join(x for x in parts if x) or text(h)
    return None

def shot(pid, png, thumb=None, content=None):
    """thumb=[w,h]: capture the client area only (its bottom content=[w,h] pixels: the page, without
    the browser chrome) and return it downscaled as base64 RGB in "thumb" (scripts/smoke/live.mjs)."""
    hs = [h for h in windows(pid) if cls(h) != "#32770"]
    best, area = None, 0
    for h in hs:
        r = W.RECT(); u.GetClientRect(h, C.byref(r))
        if r.right * r.bottom > area: best, area = h, r.right * r.bottom
    if not best: return {"error": "no window"}
    r = W.RECT(); (u.GetClientRect if thumb else u.GetWindowRect)(best, C.byref(r)); w, h = r.right - r.left, r.bottom - r.top
    dc = u.GetWindowDC(best); mem = g.CreateCompatibleDC(dc)
    hdr = (C.c_int32 * 11)(40, w, -h, 1 | (32 << 16)); bits = C.c_void_p()
    bmp = g.CreateDIBSection(dc, hdr, 0, C.byref(bits), None, 0); old = g.SelectObject(mem, bmp)
    ok = u.PrintWindow(best, mem, 3 if thumb else 2); raw = C.string_at(bits, w * h * 4)
    g.SelectObject(mem, old); g.DeleteObject(bmp); g.DeleteDC(mem); u.ReleaseDC(best, dc)
    if thumb:
        img = Image.frombuffer("RGB", (w, h), raw, "raw", "BGRX", 0, 1)
        cw, ch = content or (w, h)
        img = img.crop((0, max(0, h - ch), min(w, cw), h))
        if png: img.save(png)
        return {"ok": bool(ok), "thumb": base64.b64encode(img.resize(tuple(thumb), Image.BOX).tobytes()).decode()}
    if png: Image.frombuffer("RGB", (w, h), raw, "raw", "BGRX", 0, 1).save(png)
    pts = []
    for fy in (.3, .4, .5, .6, .7):       # the pages keep these points free of moving content
        for fx in (.05, .15, .25, .35, .45):
            o = (int(h * fy) * w + int(w * fx)) * 4; pts.append([raw[o + 2], raw[o + 1], raw[o]])
    return {"ok": bool(ok), "w": w, "h": h, "pts": pts, "title": text(best)}

def cap(pid, mb):
    """Limit the commit of our own process (a job object): allocation failures as on a full machine."""
    k = C.WinDLL("kernel32", use_last_error=True)
    k.CreateJobObjectW.restype = k.OpenProcess.restype = W.HANDLE
    k.CreateJobObjectW.argtypes = [C.c_void_p, W.LPCWSTR]; k.OpenProcess.argtypes = [W.DWORD, W.BOOL, W.DWORD]
    k.SetInformationJobObject.argtypes = [W.HANDLE, C.c_int, C.c_void_p, W.DWORD]; k.AssignProcessToJobObject.argtypes = [W.HANDLE, W.HANDLE]
    b = C.create_string_buffer(144)  # JOBOBJECT_EXTENDED_LIMIT_INFORMATION (x64)
    C.c_uint32.from_buffer(b, 16).value = 0x100  # LimitFlags: PROCESS_MEMORY
    C.c_size_t.from_buffer(b, 112).value = mb << 20  # ProcessMemoryLimit
    j = k.CreateJobObjectW(None, None)
    if not k.SetInformationJobObject(j, 9, b, 144) or not k.AssignProcessToJobObject(j, k.OpenProcess(0x1F0FFF, False, pid)): return {"error": C.get_last_error()}
    return {"capped": mb}

for line in sys.stdin:
    q = json.loads(line)
    try: r = cap(q["pid"], q["mb"]) if q["op"] == "cap" else shot(q["pid"], q.get("png"), q.get("thumb"), q.get("content")) if q["op"] == "shot" else {"text": dialog(q["pid"], q.get("close"))}
    except Exception as e: r = {"error": repr(e)}
    print(json.dumps(r), flush=True)
