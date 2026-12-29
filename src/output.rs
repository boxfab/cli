use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::error::BoxFabError;

/// Emits pretty-printed JSON to stdout.
pub fn print_json<T: Serialize>(value: &T) -> Result<(), BoxFabError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| BoxFabError::Decode(format!("failed to serialize output JSON: {err}")))?;
    println!("{text}");
    Ok(())
}

/// Prints a crisp aligned ASCII table to stdout.
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
    }

    let format_row = |cells: &[String]| -> String {
        let mut line = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                line.push_str("  ");
            }
            let width = widths.get(i).copied().unwrap_or(0);
            let is_last = i + 1 == cells.len();
            if is_last {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<width$}"));
            }
        }
        line
    };

    let header_cells: Vec<String> = headers.iter().map(|h| (*h).to_owned()).collect();
    println!("{}", format_row(&header_cells));

    let sep_cells: Vec<String> = widths.iter().map(|&w| "-".repeat(w.max(2))).collect();
    println!("{}", format_row(&sep_cells));

    for row in rows {
        println!("{}", format_row(row));
    }
}

/// Prints an aligned two-column key/value summary to stdout.
pub fn print_kv(entries: &[(&str, String)]) {
    let width = entries
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(0);
    for (k, v) in entries {
        println!("{k:<width$}  {v}");
    }
}

/// Formats a Unix timestamp (seconds) as UTC `YYYY-MM-DD HH:MM:SSZ`.
pub fn format_unix_ts(ts: i64) -> String {
    if ts <= 0 {
        return "-".to_owned();
    }
    DateTime::<Utc>::from_timestamp(ts, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%SZ").to_string())
        .unwrap_or_else(|| ts.to_string())
}

/// Formats a byte count into human-friendly IEC units (`B`, `KiB`, `MiB`, `GiB`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats milli-vCPU units cleanly (e.g. `2000` -> `"2"`, `500` -> `"0.5"`).
pub fn format_vcpu(vcpu_milli: u32) -> String {
    if vcpu_milli.is_multiple_of(1000) {
        format!("{}", vcpu_milli / 1000)
    } else {
        format!("{:.2}", f64::from(vcpu_milli) / 1000.0)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

/// Formats a duration in milliseconds concisely.
pub fn format_duration_ms(ms: u64) -> String {
    if ms >= 60_000 {
        let secs = ms / 1000;
        format!("{}m {}s", secs / 60, secs % 60)
    } else if ms >= 1000 {
        format!("{:.2}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}
