// Single translation unit: QuickJS plus a small C-typed API for Rust. Including
// quickjs.c gives the shim access to internals (Math.random state on revive).
#include "quickjs.c"

typedef struct { int kind; double num; const char *str; size_t len; } SkArg;
// kind: 0 undefined/null, 1 number, 2 string, 3 bool
typedef struct {
    int kind; double num; const char *str; size_t len; const double *list; size_t list_len;
} SkRet;
// kind: 0 undefined, 1 number, 2 string, 3 bool, 4 null, 5 int list, 6 throw TypeError(str),
// 7 global object of the realm (JSContext *) in num (iframes: same runtime only, else null)

extern void sarko_native(JSContext *ctx, int op, int argc, const SkArg *args, SkRet *ret);
extern void sarko_log(JSContext *ctx, int level, const char *msg, size_t len);
extern void sarko_ret_free(SkRet *ret);
// ES modules (host side): resolve a specifier, hand out prefetched source, queue import().
extern void sarko_module_resolve(JSContext *ctx, const char *base, const char *spec, SkRet *out);
extern void sarko_module_source(JSContext *ctx, const char *name, SkRet *out);
extern int sarko_module_dynamic(JSContext *ctx, const char *base, const char *spec);

#define SK_MAX_ARGS 8

// Watchdog: a single eval/call may run at most sk_budget_ns (js::with_time_limit, default
// 5 s) before it is interrupted, so a runaway page script cannot hang the browser. The
// handler lives in the exe image (stable address), so the pointer stored in the runtime
// survives hibernation.
static uint64_t sk_budget_ns = 5ull * 1000 * 1000 * 1000;
static uint64_t sk_deadline;

void sk_set_budget_ms(uint64_t ms) { sk_budget_ns = ms * 1000 * 1000; }

static int sk_interrupt(JSContext *ctx, void *opaque)
{
    return sk_deadline != 0 && js__hrtime_ns() > sk_deadline;
}

static void sk_arm(void) { sk_deadline = js__hrtime_ns() + sk_budget_ns; }

static void sk_report(JSContext *ctx)
{
    JSValue exc = JS_GetException(ctx);
    size_t len;
    const char *msg = JS_ToCStringLen(ctx, &len, exc);
    if (msg) {
        sarko_log(ctx, 2, msg, len);
        JS_FreeCString(ctx, msg);
    }
    if (JS_IsObject(exc)) {
        JSValue stack = JS_GetPropertyStr(ctx, exc, "stack");
        if (JS_IsString(stack)) {
            const char *s = JS_ToCStringLen(ctx, &len, stack);
            if (s) {
                sarko_log(ctx, 2, s, len);
                JS_FreeCString(ctx, s);
            }
        }
        JS_FreeValue(ctx, stack);
    }
    JS_FreeValue(ctx, exc);
}

// document.all (HTML IsHTMLDDA, Annex B): falsy and typeof "undefined", yet a distinct object.
// Scripts test `x !== document.all` (polymer-resin on YouTube); a plain undefined there makes
// every undefined binding look like an object.
static JSValue sk_htmldda(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    JSValue o = JS_NewObject(ctx);
    if (!JS_IsException(o))
        JS_SetIsHTMLDDA(ctx, o);
    return o;
}

static JSValue sk_native(JSContext *ctx, JSValueConst this_val, int argc, JSValueConst *argv)
{
    SkArg args[SK_MAX_ARGS];
    const char *strs[SK_MAX_ARGS] = {0};
    int op = 0, n = argc - 1, i;
    JSValue result = JS_UNDEFINED;
    if (argc < 1 || JS_ToInt32(ctx, &op, argv[0]))
        return JS_EXCEPTION;
    if (n > SK_MAX_ARGS)
        n = SK_MAX_ARGS;
    for (i = 0; i < n; i++) {
        JSValueConst v = argv[i + 1];
        memset(&args[i], 0, sizeof(SkArg));
        if (JS_IsUndefined(v) || JS_IsNull(v)) {
            args[i].kind = 0;
        } else if (JS_IsBool(v)) {
            args[i].kind = 3;
            args[i].num = JS_ToBool(ctx, v);
        } else if (JS_IsNumber(v)) {
            args[i].kind = 1;
            JS_ToFloat64(ctx, &args[i].num, v);
        } else {
            strs[i] = JS_ToCStringLen(ctx, &args[i].len, v);
            if (!strs[i]) {
                result = JS_EXCEPTION;
                goto done;
            }
            args[i].kind = 2;
            args[i].str = strs[i];
        }
    }
    SkRet ret;
    memset(&ret, 0, sizeof ret);
    sarko_native(ctx, op, n, args, &ret);
    switch (ret.kind) {
    case 1: result = JS_NewFloat64(ctx, ret.num); break;
    case 2: result = JS_NewStringLen(ctx, ret.str, ret.len); break;
    case 3: result = JS_NewBool(ctx, ret.num != 0); break;
    case 4: result = JS_NULL; break;
    case 5:
        result = JS_NewArray(ctx);
        for (size_t k = 0; k < ret.list_len; k++)
            JS_SetPropertyUint32(ctx, result, (uint32_t)k, JS_NewFloat64(ctx, ret.list[k]));
        break;
    case 6: result = JS_ThrowTypeError(ctx, "%.*s", (int)ret.len, ret.str); break;
    case 7: {
        // Realms of one runtime share the heap: the other global is an ordinary value here.
        JSContext *other = (JSContext *)(uintptr_t)ret.num;
        result = other && JS_GetRuntime(other) == JS_GetRuntime(ctx) ? JS_GetGlobalObject(other) : JS_NULL;
        break;
    }
    default: break;
    }
    sarko_ret_free(&ret);
done:
    for (i = 0; i < n; i++)
        if (strs[i])
            JS_FreeCString(ctx, strs[i]);
    return result;
}

void sk_run_jobs(JSContext *ctx)
{
    JSContext *c;
    int r;
    while ((r = JS_ExecutePendingJob(JS_GetRuntime(ctx), &c)) != 0) {
        if (r < 0)
            sk_report(c);
    }
}

// ---- ES modules. The loader must be synchronous: the host prefetches the whole module
// graph (static and literal dynamic imports) before asking QuickJS to load an entry.
static char *sk_normalize(JSContext *ctx, const char *base, const char *name, void *opaque)
{
    SkRet r;
    char *out = NULL;
    memset(&r, 0, sizeof r);
    sarko_module_resolve(ctx, base, name, &r);
    if (r.kind == 2)
        out = js_strndup(ctx, r.str, r.len);
    else
        JS_ThrowTypeError(ctx, "cannot resolve module specifier '%s'", name);
    sarko_ret_free(&r);
    return out;
}

static JSModuleDef *sk_loader(JSContext *ctx, const char *name, void *opaque)
{
    SkRet r;
    JSModuleDef *m = NULL;
    memset(&r, 0, sizeof r);
    sarko_module_source(ctx, name, &r);
    if (r.kind != 2) {
        sarko_ret_free(&r);
        JS_ThrowReferenceError(ctx, "could not load module '%s'", name);
        return NULL;
    }
    char *buf = js_malloc(ctx, r.len + 1);
    if (buf) {
        memcpy(buf, r.str, r.len);
        buf[r.len] = 0;
        JSValue fn = JS_Eval(ctx, buf, r.len, name, JS_EVAL_TYPE_MODULE | JS_EVAL_FLAG_COMPILE_ONLY);
        js_free(ctx, buf);
        if (!JS_IsException(fn)) {
            m = JS_VALUE_GET_PTR(fn);
            JSValue meta = JS_GetImportMeta(ctx, m);
            if (JS_IsObject(meta))
                JS_DefinePropertyValueStr(ctx, meta, "url", JS_NewString(ctx, name), JS_PROP_C_W_E);
            JS_FreeValue(ctx, meta);
            JS_FreeValue(ctx, fn);
        }
    }
    sarko_ret_free(&r);
    return m;
}

// import(): park the token in globalThis.__sarko_imports[id] until the host has fetched the
// graph and calls sk_finish_import.
static void sk_dynamic_import(JSContext *ctx, const char *base, const char *spec, JSValue token,
                              JSValueConst attrs, void *opaque)
{
    int id = sarko_module_dynamic(ctx, base, spec);
    if (id <= 0) {
        JS_ThrowTypeError(ctx, "cannot import '%s'", spec);
        JS_FinishDynamicImport(ctx, token, JS_EXCEPTION, JS_GetException(ctx));
        return;
    }
    JSValue global = JS_GetGlobalObject(ctx);
    JSValue tab = JS_GetPropertyStr(ctx, global, "__sarko_imports");
    if (!JS_IsObject(tab)) {
        JS_FreeValue(ctx, tab);
        tab = JS_NewObject(ctx);
        JS_DefinePropertyValueStr(ctx, global, "__sarko_imports", JS_DupValue(ctx, tab), JS_PROP_CONFIGURABLE | JS_PROP_WRITABLE);
    }
    JS_SetPropertyUint32(ctx, tab, (uint32_t)id, token);
    JS_FreeValue(ctx, tab);
    JS_FreeValue(ctx, global);
}

static void sk_install_modules(JSRuntime *rt)
{
    JS_SetModuleLoaderFunc(rt, sk_normalize, sk_loader, NULL);
    JS_SetDynamicImportFunc(rt, sk_dynamic_import, NULL);
}

static void sk_report_rejection(JSContext *ctx, JSValue p)
{
    if (JS_IsPromise(p) && JS_PromiseState(ctx, p) == JS_PROMISE_REJECTED) {
        JS_Throw(ctx, JS_PromiseResult(ctx, p));
        sk_report(ctx);
    }
}

// Load + link + evaluate the module `name` (already prefetched). 0 ok, -1 failed (reported).
int sk_load_module(JSContext *ctx, const char *base, const char *name)
{
    JS_UpdateStackTop(JS_GetRuntime(ctx));
    sk_arm();
    JSValue p = JS_LoadModule(ctx, base, name, JS_UNDEFINED);
    if (JS_IsException(p)) {
        sk_report(ctx);
        return -1;
    }
    sk_run_jobs(ctx);
    int ok = JS_IsPromise(p) && JS_PromiseState(ctx, p) == JS_PROMISE_REJECTED ? -1 : 0;
    sk_report_rejection(ctx, p);
    JS_FreeValue(ctx, p);
    return ok;
}

// Settle a parked import() once its graph is prefetched (or failed: loading then rejects).
void sk_finish_import(JSContext *ctx, int id, const char *base, const char *spec)
{
    JS_UpdateStackTop(JS_GetRuntime(ctx));
    sk_arm();
    JSValue global = JS_GetGlobalObject(ctx);
    JSValue tab = JS_GetPropertyStr(ctx, global, "__sarko_imports");
    JSValue token = JS_IsObject(tab) ? JS_GetPropertyUint32(ctx, tab, (uint32_t)id) : JS_UNDEFINED;
    if (JS_IsObject(token)) {
        JSAtom key = JS_NewAtomUInt32(ctx, (uint32_t)id);
        JS_DeleteProperty(ctx, tab, key, 0);
        JS_FreeAtom(ctx, key);
        JSValue p = JS_LoadModule(ctx, base, spec, JS_UNDEFINED);
        if (JS_IsException(p))
            JS_FinishDynamicImport(ctx, token, JS_EXCEPTION, JS_GetException(ctx));
        else
            JS_FinishDynamicImport(ctx, token, p, JS_UNDEFINED);
    } else {
        JS_FreeValue(ctx, token);
    }
    JS_FreeValue(ctx, tab);
    JS_FreeValue(ctx, global);
    sk_run_jobs(ctx);
}

JSContext *sk_new(const JSMallocFunctions *mf, void *opaque, void *page)
{
    JSRuntime *rt = JS_NewRuntime2(mf, opaque);
    if (!rt)
        return NULL;
    JS_SetMaxStackSize(rt, 4 * 1024 * 1024);
    JS_SetInterruptHandler(rt, sk_interrupt, NULL);
    sk_install_modules(rt);
    JSContext *ctx = JS_NewContext(rt);
    if (!ctx) {
        JS_FreeRuntime(rt);
        return NULL;
    }
    JS_SetContextOpaque(ctx, page);
    JSValue global = JS_GetGlobalObject(ctx);
    JS_SetPropertyStr(ctx, global, "__n", JS_NewCFunction(ctx, sk_native, "__n", 1));
    JS_SetPropertyStr(ctx, global, "__sarko_htmldda", JS_NewCFunction(ctx, sk_htmldda, "__sarko_htmldda", 0));
    JS_FreeValue(ctx, global);
    return ctx;
}

// Returns 0 on success, -1 if the script threw (already reported).
int sk_eval(JSContext *ctx, const char *src, size_t len, const char *file)
{
    JS_UpdateStackTop(JS_GetRuntime(ctx));
    sk_arm();
    JSValue v = JS_Eval(ctx, src, len, file, JS_EVAL_TYPE_GLOBAL);
    int ok = 0;
    if (JS_IsException(v)) {
        sk_report(ctx);
        ok = -1;
    }
    JS_FreeValue(ctx, v);
    sk_run_jobs(ctx);
    return ok;
}

// Calls global function `name(a, s)`. Returns the numeric result (or 0).
double sk_call(JSContext *ctx, const char *name, double a, const char *s, size_t slen)
{
    JS_UpdateStackTop(JS_GetRuntime(ctx));
    JSValue global = JS_GetGlobalObject(ctx);
    JSValue fn = JS_GetPropertyStr(ctx, global, name);
    double out = 0;
    sk_arm();
    if (JS_IsFunction(ctx, fn)) {
        JSValue argv[2] = { JS_NewFloat64(ctx, a), s ? JS_NewStringLen(ctx, s, slen) : JS_UNDEFINED };
        JSValue r = JS_Call(ctx, fn, global, 2, argv);
        if (JS_IsException(r))
            sk_report(ctx);
        else if (JS_IsNumber(r) || JS_IsBool(r))
            JS_ToFloat64(ctx, &out, r);
        JS_FreeValue(ctx, r);
        JS_FreeValue(ctx, argv[1]);
    }
    JS_FreeValue(ctx, fn);
    JS_FreeValue(ctx, global);
    sk_run_jobs(ctx);
    return out;
}

// iframes: a new realm (global + intrinsics) on `parent`'s runtime, so frames of one tab can
// hold references to each other's objects (same-origin access) and share one GC heap.
JSContext *sk_new_realm(JSContext *parent, void *page)
{
    JSContext *ctx = JS_NewContext(JS_GetRuntime(parent));
    if (!ctx)
        return NULL;
    JS_SetContextOpaque(ctx, page);
    JSValue global = JS_GetGlobalObject(ctx);
    JS_SetPropertyStr(ctx, global, "__n", JS_NewCFunction(ctx, sk_native, "__n", 1));
    JS_SetPropertyStr(ctx, global, "__sarko_htmldda", JS_NewCFunction(ctx, sk_htmldda, "__sarko_htmldda", 0));
    JS_FreeValue(ctx, global);
    return ctx;
}

// iframes: the frame's document is gone. Functions of the realm may still be referenced
// (and keep the context alive until the GC collects them); their native calls now see no
// page (sarko_native throws).
void sk_free_realm(JSContext *ctx)
{
    JS_SetContextOpaque(ctx, NULL);
    JS_FreeContext(ctx);
}

// Calls global function `name(a, buf)` with a fresh ArrayBuffer holding a copy of `p[0..len]`
// (binary payloads such as response body chunks; allocated by the context, so in the
// tab's arena). Returns the numeric result (or 0).
double sk_call_bytes(JSContext *ctx, const char *name, double a, const uint8_t *p, size_t len)
{
    JS_UpdateStackTop(JS_GetRuntime(ctx));
    JSValue global = JS_GetGlobalObject(ctx);
    JSValue fn = JS_GetPropertyStr(ctx, global, name);
    double out = 0;
    sk_arm();
    if (JS_IsFunction(ctx, fn)) {
        JSValue argv[2] = { JS_NewFloat64(ctx, a), JS_NewArrayBufferCopy(ctx, p, len) };
        JSValue r = JS_Call(ctx, fn, global, 2, argv);
        if (JS_IsException(r))
            sk_report(ctx);
        else if (JS_IsNumber(r) || JS_IsBool(r))
            JS_ToFloat64(ctx, &out, r);
        JS_FreeValue(ctx, r);
        JS_FreeValue(ctx, argv[1]);
    }
    JS_FreeValue(ctx, fn);
    JS_FreeValue(ctx, global);
    sk_run_jobs(ctx);
    return out;
}

void *sk_page(JSContext *ctx)
{
    return JS_GetContextOpaque(ctx);
}

// After a revive: a fresh process must not replay the snapshot's random sequence.
void sk_revived(JSContext *ctx)
{
    JSRuntime *rt = JS_GetRuntime(ctx);
    JS_SetInterruptHandler(rt, sk_interrupt, NULL);
    sk_install_modules(rt);
    JS_UpdateStackTop(rt);
    if (js_random_bytes(rt, &ctx->random_state, sizeof(ctx->random_state)) || ctx->random_state == 0)
        ctx->random_state ^= (uint64_t)(uintptr_t)&rt ^ 0x9E3779B97F4A7C15ull;
}

size_t sk_heap_size(JSContext *ctx)
{
    return JS_GetRuntime(ctx)->malloc_state.malloc_size;
}
