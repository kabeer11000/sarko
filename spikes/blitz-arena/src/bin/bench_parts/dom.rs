//! DOM bindings suite (bench `--only dom`): microbenchmarks of DOM calls from JS
//! (tests/bench/js/dom.html), median ms of 3 runs per case, lower is better. Run once with
//! `SARKO_BINDINGS` unset and once with `SARKO_BINDINGS=gen` to compare the bindings
//! (tasks/bindings.md); `SARKO_JS=quickjs` for QuickJS.

use super::*;

pub fn suite(app: &mut App) -> Value {
    eprintln!("bench: dom");
    let (res, errors, wall) = run_json_page(app, &fixture("js/dom.html"), Duration::from_secs(120));
    let bindings = std::env::var("SARKO_BINDINGS").unwrap_or_else(|_| "ops".into());
    if res.is_null() {
        return json!({ "error": "no result (timeout or script failure)", "js_errors": errors, "wall_ms": r2(wall) });
    }
    json!({ "engine": blitz_arena::js::engine_name(), "bindings": bindings, "results": res["results"], "errors": res["errors"], "js_errors": errors, "wall_ms": r2(wall) })
}

pub fn markdown(s: &mut String, d: &Value) {
    let _ = writeln!(s, "## DOM bindings (median ms of 3, lower is better; {}, bindings {})\n", f(&d["engine"]), f(&d["bindings"]));
    if let Some(e) = d.get("error") {
        let _ = writeln!(s, "error: {}\n", f(e));
        return;
    }
    let _ = writeln!(s, "| case | ms |\n|---|---|");
    for (k, v) in d["results"].as_object().into_iter().flatten() {
        let _ = writeln!(s, "| {k} | {} |", f(v));
    }
    let _ = writeln!(s, "\nerrors: {}, console errors: {}, wall {} ms\n", d["errors"], f(&d["js_errors"]), f(&d["wall_ms"]));
}
