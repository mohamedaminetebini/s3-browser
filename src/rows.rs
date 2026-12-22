//! Turning a listing into the rows on screen.
use rune_kit::SortDir;
use s3_speed::Entry;

pub fn is_folder(e: &Entry) -> bool {
    e.key.ends_with('/')
}

/// Positions in `entries` to show, in order: matching the filter, folders first.
pub fn arrange(entries: &[Entry], prefix: &str, filter: &str, column: &str, dir: SortDir) -> Vec<u32> {
    let filter = filter.trim().to_lowercase();
    let mut shown: Vec<u32> = (0..entries.len() as u32)
        .filter(|i| {
            let name = &entries[*i as usize].key[prefix.len()..];
            // The folder itself can exist as an empty object.
            !name.is_empty() && (filter.is_empty() || name.to_lowercase().contains(&filter))
        })
        .collect();
    shown.sort_by(|a, b| {
        let (a, b) = (&entries[*a as usize], &entries[*b as usize]);
        let by_column = match column {
            "size" => a.size.cmp(&b.size),
            "modified" => a.modified.cmp(&b.modified),
            _ => a.key.cmp(&b.key),
        };
        is_folder(b).cmp(&is_folder(a)).then(dir.apply(by_column)).then_with(|| a.key.cmp(&b.key))
    });
    shown
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 would print as 1024.0.
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `2026-12-22 15:04` in UTC.
pub fn date(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days: years start in March, so leap days come last.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", rest / 3600, rest % 3600 / 60)
}

pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
