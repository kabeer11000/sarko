//! `WebAssembly.compileStreaming` / `instantiateStreaming`, natively: resolve the source,
//! check the Response, read `arrayBuffer()`, then `WebAssembly.compile` / `instantiate`.
//! https://webassembly.github.io/spec/web-api/#compile-a-potential-webassembly-response
//! Not SpiderMonkey's consume-stream hook: its internal job queue waits for a pending stream
//! before running any job, and the bytes arrive through jobs (deadlock).
//! ponytail: the whole body is read before compiling; needs our own job queue to stream.
//!
//! Hibernation: functions and promises live in the tab arena; the natives are exe statics.

use super::{new_string, throw_type, to_string};
use mozjs::jsapi::{CallArgs, HandleObject, HandleValueArray, JSContext, JSNative, JSObject, Value};
use mozjs::jsval::{ObjectValue, StringValue, UndefinedValue};
use mozjs::rooted;
use std::ffi::CStr;

/// Once per realm: replace the engine's two functions (which only throw without a hook).
pub(super) unsafe fn install(cx: *mut JSContext, global: HandleObject) {
    unsafe {
        let mut v = UndefinedValue();
        if !property(cx, global, c"WebAssembly", &mut v) || !v.is_object() {
            return;
        }
        rooted!(in(cx) let wasm = v.to_object());
        mozjs::jsapi::JS_DefineFunction(cx, wasm.handle().into(), c"compileStreaming".as_ptr(), Some(compile_streaming), 1, 0);
        mozjs::jsapi::JS_DefineFunction(cx, wasm.handle().into(), c"instantiateStreaming".as_ptr(), Some(instantiate_streaming), 1, 0);
    }
}

unsafe fn property(cx: *mut JSContext, obj: HandleObject, name: &CStr, out: &mut Value) -> bool {
    unsafe {
        rooted!(in(cx) let mut v = UndefinedValue());
        let ok = mozjs::jsapi::JS_GetProperty(cx, obj, name.as_ptr(), v.handle_mut().into());
        *out = v.get();
        ok
    }
}

/// `obj.name(...args)`; false leaves the exception pending.
unsafe fn call(cx: *mut JSContext, obj: HandleObject, name: &CStr, args: &[Value], out: &mut Value) -> bool {
    unsafe {
        let args = HandleValueArray { length_: args.len(), elements_: args.as_ptr() };
        rooted!(in(cx) let mut r = UndefinedValue());
        let ok = mozjs::jsapi::JS_CallFunctionName(cx, obj, name.as_ptr(), &args, r.handle_mut().into());
        *out = r.get();
        ok
    }
}

/// A function whose reserved slot 0 holds `data`.
unsafe fn function(cx: *mut JSContext, native: JSNative, data: Value) -> *mut JSObject {
    unsafe {
        rooted!(in(cx) let data = data);
        let f = mozjs::jsapi::NewFunctionWithReserved(cx, native, 1, 0, std::ptr::null());
        if f.is_null() {
            return std::ptr::null_mut();
        }
        let o = mozjs::jsapi::JS_GetFunctionObject(f);
        mozjs::jsapi::SetFunctionNativeReserved(o, 0, &data.get());
        o
    }
}

/// `Promise.resolve(source).then(read).then(last)`.
unsafe fn streaming(cx: *mut JSContext, args: &CallArgs, last: JSNative) -> bool {
    unsafe {
        rooted!(in(cx) let finish = function(cx, last, args.get(1).get()));
        rooted!(in(cx) let read = function(cx, Some(read), UndefinedValue()));
        rooted!(in(cx) let source = mozjs::jsapi::JS::CallOriginalPromiseResolve(cx, args.get(0).into()));
        if finish.get().is_null() || read.get().is_null() || source.get().is_null() {
            return false;
        }
        let none = HandleObject::null();
        rooted!(in(cx) let bytes = mozjs::jsapi::JS::CallOriginalPromiseThen(cx, source.handle().into(), read.handle().into(), none));
        if bytes.get().is_null() {
            return false;
        }
        let done = mozjs::jsapi::JS::CallOriginalPromiseThen(cx, bytes.handle().into(), finish.handle().into(), none);
        if done.is_null() {
            return false;
        }
        args.rval().set(ObjectValue(done));
        true
    }
}

// Safety (all natives below): SpiderMonkey calls them with a valid argument vector, and each
// callee was made by `function`, so reserved slot 0 is what `streaming` stored.

unsafe extern "C" fn compile_streaming(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe { streaming(cx, &CallArgs::from_vp(vp, argc), Some(compile)) }
}

unsafe extern "C" fn instantiate_streaming(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe { streaming(cx, &CallArgs::from_vp(vp, argc), Some(instantiate)) }
}

/// The spec's checks on the response, then the promise of its bytes.
unsafe extern "C" fn read(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let response = args.get(0);
        let mut v = UndefinedValue();
        if !response.is_object() {
            throw_type(cx, "WebAssembly streaming needs a Response");
            return false;
        }
        rooted!(in(cx) let response = response.to_object());
        if !property(cx, response.handle().into(), c"headers", &mut v) {
            return false;
        }
        if !v.is_object() {
            throw_type(cx, "WebAssembly streaming needs a Response");
            return false;
        }
        rooted!(in(cx) let headers = v.to_object());
        rooted!(in(cx) let name = StringValue(&*new_string(cx, "content-type")));
        if !call(cx, headers.handle().into(), c"get", &[name.get()], &mut v) {
            return false;
        }
        rooted!(in(cx) let mime = v);
        let mime = if mime.get().is_string() {
            let Some(s) = to_string(cx, mime.handle().into()) else { return false };
            s
        } else {
            String::new()
        };
        if !mime.trim().eq_ignore_ascii_case("application/wasm") {
            throw_type(cx, "Response has unsupported MIME type, expected 'application/wasm'");
            return false;
        }
        if !property(cx, response.handle().into(), c"ok", &mut v) {
            return false;
        }
        if !v.is_boolean() || !v.to_boolean() {
            throw_type(cx, "Response does not have an ok status");
            return false;
        }
        if !call(cx, response.handle().into(), c"arrayBuffer", &[], &mut v) {
            return false;
        }
        args.rval().set(v);
        true
    }
}

/// `WebAssembly.<name>(...rest)` with the current realm's namespace.
unsafe fn wasm_call(cx: *mut JSContext, name: &CStr, rest: &[Value], args: &CallArgs) -> bool {
    unsafe {
        rooted!(in(cx) let global = mozjs::jsapi::CurrentGlobalOrNull(cx));
        let mut v = UndefinedValue();
        if !property(cx, global.handle().into(), c"WebAssembly", &mut v) || !v.is_object() {
            return false;
        }
        rooted!(in(cx) let wasm = v.to_object());
        if !call(cx, wasm.handle().into(), name, rest, &mut v) {
            return false;
        }
        args.rval().set(v);
        true
    }
}

unsafe extern "C" fn compile(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        wasm_call(cx, c"compile", &[args.get(0).get()], &args)
    }
}

unsafe extern "C" fn instantiate(cx: *mut JSContext, argc: u32, vp: *mut Value) -> bool {
    unsafe {
        let args = CallArgs::from_vp(vp, argc);
        let imports = *mozjs::jsapi::GetFunctionNativeReserved(args.callee(), 0);
        let n = if imports.is_undefined() { 1 } else { 2 };
        wasm_call(cx, c"instantiate", &[args.get(0).get(), imports][..n], &args)
    }
}
