// Plain vendored quickjs-ng (0.18) baseline for the Octane subset: same driver as the Rust
// spike. Usage: ngbench <js-dir> name...
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "quickjs.h"

static char *slurp(const char *dir, const char *name)
{
    char path[1024];
    snprintf(path, sizeof path, "%s/%s.js", dir, name);
    FILE *f = fopen(path, "rb");
    if (!f) { perror(path); exit(1); }
    fseek(f, 0, SEEK_END);
    long n = ftell(f);
    fseek(f, 0, SEEK_SET);
    char *b = malloc(n + 1);
    fread(b, 1, n, f);
    b[n] = 0;
    fclose(f);
    return b;
}

static void run(JSContext *ctx, const char *src, char *out, size_t outlen)
{
    JSValue v = JS_Eval(ctx, src, strlen(src), "<b>", JS_EVAL_TYPE_GLOBAL);
    if (JS_IsException(v)) v = JS_GetException(ctx);
    const char *s = JS_ToCString(ctx, v);
    if (out) snprintf(out, outlen, "%s", s ? s : "?");
    JS_FreeCString(ctx, s);
    JS_FreeValue(ctx, v);
}

int main(int argc, char **argv)
{
    const char *driver =
        "var __r = []; BenchmarkSuite.RunSuites({ NotifyResult: function (n, s) { __r.push(s); },"
        " NotifyError: function (n, e) { __r.push('ERR ' + e); }, NotifyScore: function () {} });"
        " __r.join(' ')";
    for (int i = 2; i < argc; i++) {
        JSRuntime *rt = JS_NewRuntime();
        JSContext *ctx = JS_NewContext(rt);
        char res[256];
        run(ctx, "Object.defineProperty(globalThis, 'performance', { value: {}, writable: true, configurable: true });", 0, 0);
        char *base = slurp(argv[1], "base"), *b = slurp(argv[1], argv[i]);
        run(ctx, base, 0, 0);
        run(ctx, b, 0, 0);
        run(ctx, driver, res, sizeof res);
        printf("%s %s\n", argv[i], res);
        fflush(stdout);
        free(base); free(b);
        JS_FreeContext(ctx);
        JS_FreeRuntime(rt);
    }
    return 0;
}
