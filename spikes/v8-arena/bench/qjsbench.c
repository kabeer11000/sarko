// QuickJS (vendored quickjs-ng) side of the S3.2 V8-vs-QuickJS benchmark. The V8 side is
// `v8-arena bench` (src/bench.rs); both run the same scripts and the same steps.
// Usage: qjsbench <js-dir> <workload>
//   workloads: octane:<name> three-compile three-run react-load react-first react-warm
// Prints: RESULT <workload> <value> <unit> heap_kb=<JS heap after> peak_ws_kb=<process peak>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>
#include <psapi.h>
#include "quickjs.h"

static const char *dir;

static char *slurp(const char *name)
{
    char path[1024];
    snprintf(path, sizeof path, "%s/%s", dir, name);
    FILE *f = fopen(path, "rb");
    if (!f) { perror(path); exit(1); }
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    char *b = malloc(n + 1);
    if (fread(b, 1, n, f) != (size_t)n) { perror(path); exit(1); }
    b[n] = 0;
    fclose(f);
    return b;
}

static char *cat(const char *a, const char *b)
{
    size_t la = strlen(a), lb = strlen(b);
    char *r = malloc(la + lb + 2);
    memcpy(r, a, la);
    r[la] = '\n';
    memcpy(r + la + 1, b, lb + 1);
    return r;
}

static double now_ms(void)
{
    LARGE_INTEGER f, c;
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1000.0 / (double)f.QuadPart;
}

static JSContext *ctx;

static void eval(const char *src, char *out, size_t outlen)
{
    JSValue v = JS_Eval(ctx, src, strlen(src), "<b>", JS_EVAL_TYPE_GLOBAL);
    if (JS_IsException(v)) {
        JSValue e = JS_GetException(ctx);
        const char *s = JS_ToCString(ctx, e);
        fprintf(stderr, "exception: %s\n", s ? s : "?");
        exit(2);
    }
    if (out) {
        const char *s = JS_ToCString(ctx, v);
        snprintf(out, outlen, "%s", s ? s : "?");
        JS_FreeCString(ctx, s);
    }
    JS_FreeValue(ctx, v);
}

static const char *PRELUDE =
    "globalThis.self = globalThis; globalThis.console = { log() {}, warn() {}, error() {}, info() {} }; 0";

static const char *OCTANE_DRIVER =
    "var __r = []; BenchmarkSuite.RunSuites({ NotifyResult: function (n, s) { __r.push(s); },"
    " NotifyError: function (n, e) { throw new Error(n + ': ' + e); }, NotifyScore: function () {} });"
    " __r.join(' ')";

static const char *REACT_APP =
    "function App(n) {\n"
    "  var rows = [];\n"
    "  for (var i = 0; i < n; i++)\n"
    "    rows.push(React.createElement('tr', { key: i, className: i % 2 ? 'odd' : 'even' },\n"
    "      React.createElement('td', null, 'Row ' + i),\n"
    "      React.createElement('td', { style: { width: i % 50 } }, String(i * i))));\n"
    "  return React.createElement('table', null, React.createElement('tbody', null, rows));\n"
    "}\n";

int main(int argc, char **argv)
{
    if (argc < 3) { fprintf(stderr, "usage: qjsbench <js-dir> <workload>\n"); return 1; }
    dir = argv[1];
    const char *w = argv[2];
    JSRuntime *rt = JS_NewRuntime();
    JS_SetMaxStackSize(rt, 8 << 20);
    ctx = JS_NewContext(rt);
    eval(PRELUDE, 0, 0);
    double value = 0;
    const char *unit = "ms";
    char res[256];
    if (!strncmp(w, "octane:", 7)) {
        char name[128];
        snprintf(name, sizeof name, "%s.js", w + 7);
        eval("Object.defineProperty(globalThis, 'performance', { value: {}, writable: true, configurable: true });", 0, 0);
        eval(slurp("base.js"), 0, 0);
        eval(slurp(name), 0, 0);
        eval(OCTANE_DRIVER, res, sizeof res);
        value = atof(res);
        unit = "score";
    } else if (!strcmp(w, "three-compile")) {
        char *src = slurp("three.js");
        JSValue s = JS_NewString(ctx, src);
        JS_SetPropertyStr(ctx, JS_GetGlobalObject(ctx), "SRC", s);
        double t = now_ms();
        eval("new Function(SRC), 0", 0, 0);
        value = now_ms() - t;
    } else if (!strcmp(w, "three-run")) {
        char *src = slurp("three.js");
        double t = now_ms();
        eval(src, 0, 0);
        value = now_ms() - t;
    } else {
        char *react = cat(cat(slurp("react.js"), slurp("react-dom-server.js")), REACT_APP);
        double t = now_ms();
        eval(react, 0, 0);
        value = now_ms() - t;
        if (!strcmp(w, "react-first")) {
            t = now_ms();
            eval("ReactDOMServer.renderToString(App(1000)).length", 0, 0);
            value = now_ms() - t;
        } else if (!strcmp(w, "react-warm")) {
            for (int i = 0; i < 10; i++) eval("ReactDOMServer.renderToString(App(1000)).length", 0, 0);
            t = now_ms();
            eval("var n = 0; for (var k = 0; k < 30; k++) n += ReactDOMServer.renderToString(App(1000)).length; n", 0, 0);
            value = now_ms() - t;
        } else if (strcmp(w, "react-load")) {
            fprintf(stderr, "unknown workload %s\n", w);
            return 1;
        }
    }
    JSMemoryUsage mu;
    JS_ComputeMemoryUsage(rt, &mu);
    PROCESS_MEMORY_COUNTERS pmc;
    GetProcessMemoryInfo(GetCurrentProcess(), &pmc, sizeof pmc);
    printf("RESULT %s %.2f %s heap_kb=%lld peak_ws_kb=%llu\n", w, value, unit, (long long)(mu.malloc_size / 1024),
           (unsigned long long)(pmc.PeakWorkingSetSize / 1024));
    return 0;
}
