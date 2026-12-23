//! `browser --log-summary [days]` and the menu's "Copy diagnostics": errors and warnings of
//! the last days grouped by area and message template, with counts and first/last time, plus
//! the slowest timings the info lines reported. Short enough to paste into a bug report.

use std::collections::HashMap;
use std::path::Path;

struct Group {
    level: String,
    count: u64,
    first: String,
    last: String,
    example: String,
}

/// Parse "HH:MM:SS.mmm LEVEL area: message".
fn parse(line: &str) -> Option<(&str, &str, &str, &str)> {
    let (time, rest) = line.split_once(' ')?;
    let rest = rest.trim_start();
    let (level, rest) = rest.split_once(' ')?;
    let (area, msg) = rest.trim_start().split_once(": ")?;
    (time.len() == 12 && time.as_bytes()[2] == b':').then_some((time, level, area, msg))
}

/// Milliseconds a message reports ("first frame 312.5 ms" -> 312.5); the largest if several.
fn ms_in(msg: &str) -> Option<f64> {
    let w: Vec<&str> = msg.split_whitespace().collect();
    w.windows(2).filter(|p| p[1].trim_end_matches([',', ')', ';']) == "ms").filter_map(|p| p[0].trim_start_matches('(').parse::<f64>().ok()).reduce(f64::max)
}

/// The summary over the log files of the last `days` days in `dir` (`<profile>/logs`).
pub fn summary(dir: &Path, days: u32) -> String {
    let today = super::now_local().0;
    let mut files: Vec<(String, std::path::PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let day = name.strip_prefix("sarko-")?.get(..10)?.to_string();
            let age = days_between(&day, &today)?;
            (age < days as i64).then_some((format!("{day} {name}"), e.path()))
        })
        .collect();
    // Oldest first: rolled files (.4 .. .1) hold older lines than the day's current file.
    files.sort_by_key(|(k, _)| {
        let roll = k.rsplit('.').nth(1).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
        (k[..10].to_string(), std::cmp::Reverse(roll))
    });
    let mut groups: HashMap<(String, String), Group> = HashMap::new();
    let mut last_key: Option<(String, String)> = None;
    let mut slow: Vec<(f64, String)> = Vec::new();
    let mut lines = 0u64;
    for (key, path) in &files {
        let day = &key[..10];
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        for line in text.lines() {
            let Some((time, level, area, msg)) = parse(line) else { continue };
            lines += 1;
            let when = format!("{day} {}", &time[..8]);
            if let Some(n) = msg.strip_prefix("(repeated ").and_then(|m| m.strip_suffix(" times)")).and_then(|n| n.parse::<u64>().ok()) {
                if let Some(g) = last_key.as_ref().filter(|k| k.0 == area).and_then(|k| groups.get_mut(k)) {
                    g.count += n;
                    g.last = when;
                }
                continue;
            }
            if let Some(ms) = ms_in(msg) {
                slow.push((ms, format!("{when} {area}: {msg}")));
            }
            if level != "ERROR" && level != "WARN" {
                last_key = None;
                continue;
            }
            let template = super::tidy::signature(area, msg).unwrap_or_else(|| format!("{area}: {msg}"));
            let k = (area.to_string(), template);
            let g = groups.entry(k.clone()).or_insert_with(|| Group { level: level.to_string(), count: 0, first: when.clone(), last: String::new(), example: msg.chars().take(160).collect() });
            g.count += 1;
            g.last = when;
            last_key = Some(k);
        }
    }
    let mut out = format!("sarko {} log summary, last {days} day(s): {lines} lines in {} file(s) ({})\n", env!("CARGO_PKG_VERSION"), files.len(), dir.display());
    let mut v: Vec<_> = groups.into_iter().collect();
    v.sort_by(|a, b| (b.1.level == "ERROR").cmp(&(a.1.level == "ERROR")).then(b.1.count.cmp(&a.1.count)));
    if v.is_empty() {
        out += "no errors or warnings\n";
    }
    for ((a, _), g) in v.iter().take(60) {
        out += &format!("{:>6}x {:<5} {a}: {}\n        first {}  last {}\n", g.count, g.level, g.example, g.first, g.last);
    }
    if v.len() > 60 {
        out += &format!("... {} more groups\n", v.len() - 60);
    }
    slow.sort_by(|a, b| b.0.total_cmp(&a.0));
    if !slow.is_empty() {
        out += "slowest timings:\n";
        for (_, l) in slow.iter().take(10) {
            out += &format!("  {l}\n");
        }
    }
    out
}

/// Whole days from `a` to `b` (both YYYY-MM-DD), None if either does not parse.
fn days_between(a: &str, b: &str) -> Option<i64> {
    Some(days_from_civil(b)? - days_from_civil(a)?)
}

fn days_from_civil(d: &str) -> Option<i64> {
    let mut p = d.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (p.next()??, p.next()??, p.next()??);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146097 + doe - 719468)
}

#[cfg(test)]
mod tests {
    #[test]
    fn groups_and_timings() {
        let dir = std::env::temp_dir().join(format!("sarko-logsum-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let day = super::super::now_local().0;
        let text = "10:00:00.000 WARN  net: request failed: https://a.example/x status 503\n\
                    10:00:01.000 WARN  net: request failed: https://b.example/y status 502\n\
                    10:00:01.500 WARN  net: (repeated 3 times)\n\
                    10:00:02.000 INFO  startup: first frame 312.5 ms (cold)\n\
                    10:00:03.000 ERROR session: cannot write session.txt: denied\n";
        std::fs::write(dir.join(format!("sarko-{day}.log")), text).unwrap();
        let s = super::summary(&dir, 1);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(s.contains("     5x WARN  net: request failed: https://a.example/x status 503"), "{s}");
        assert!(s.find("ERROR session").unwrap() < s.find("WARN  net").unwrap(), "{s}");
        assert!(s.contains("startup: first frame 312.5 ms (cold)"), "{s}");
        assert_eq!(super::days_from_civil("1970-01-01"), Some(0));
        assert_eq!(super::days_between("2026-12-17", "2026-12-23"), Some(6));
    }
}
