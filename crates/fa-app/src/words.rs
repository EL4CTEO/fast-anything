//! Numbers and lists as people read them.

/// `37%`
pub fn percent(share: f64) -> String {
    format!("{}%", (share * 100.0).round())
}

/// `37.4%`
pub fn percent_1(share: f64) -> String {
    format!("{:.1}%", share * 100.0)
}

/// `1,234,567`
pub fn count(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (at, digit) in digits.char_indices() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `a`, `a and b`, `a, b and c`
pub fn list<S: AsRef<str>>(names: &[S]) -> String {
    match names {
        [] => String::new(),
        [one] => one.as_ref().to_string(),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", rest.join(", "), last.as_ref())
        }
    }
}

/// `1.23 s`, `4.5 ms`, `6.7 µs`
pub fn seconds(s: f64) -> String {
    if s >= 1.0 {
        format!("{s:.2} s")
    } else if s >= 0.001 {
        format!("{:.1} ms", s * 1e3)
    } else {
        format!("{:.1} µs", s * 1e6)
    }
}

/// `2.35×`
pub fn times(ratio: f64) -> String {
    if ratio >= 10.0 { format!("{ratio:.0}×") } else { format!("{ratio:.2}×") }
}

/// `1 problem`, `3 problems`
pub fn plural(number: usize, name: &str) -> String {
    format!("{} {name}{}", count(number as u64), if number == 1 { "" } else { "s" })
}

/// How long ago a run was saved, or its date when that is more than a month.
pub fn age(created: &str) -> String {
    let parts: Vec<i64> = created.split(|c: char| !c.is_ascii_digit()).filter_map(|part| part.parse().ok()).collect();
    let [year, month, day, hour, minute, second, ..] = parts[..] else { return String::new() };
    // Days since 1970, with years that start in March so that a leap day comes last.
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day - 719_469;
    let then = ((days * 24 + hour) * 60 + minute) * 60 + second;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let past = i64::try_from(now).unwrap_or(i64::MAX) - then;
    match past {
        ..60 => "just now".into(),
        60..3600 => format!("{} min ago", past / 60),
        3600..86_400 => format!("{} h ago", past / 3600),
        86_400..172_800 => "1 day ago".into(),
        172_800..2_678_400 => format!("{} days ago", past / 86_400),
        _ => created.chars().take(10).collect(),
    }
}

/// Now, as `2027-01-31T09:05:07.123Z`.
pub fn now() -> String {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    date(since.as_secs(), since.subsec_millis())
}

fn date(seconds: u64, millis: u32) -> String {
    let (days, rest) = (seconds / 86400, seconds % 86400);
    // Years from March, so that the leap day is the last of its year (Howard Hinnant's civil_from_days).
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let (day, month) = (day - (153 * shifted + 2) / 5 + 1, if shifted < 10 { shifted + 3 } else { shifted - 9 });
    let year = era * 400 + year + u64::from(month <= 2);
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// `nested-loop` as `nested loop`
pub fn plain(kind: &str) -> String {
    kind.replace('-', " ")
}

/// `text` without characters that could move the cursor or hide a part of it.
pub fn clean(text: &str) -> String {
    let harmful = |c: char| {
        (c.is_control() && !matches!(c, '\n' | '\t')) || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.chars().filter(|c| !harmful(*c)).collect()
}

/// The name that `word` was most likely meant to be: one or two letters away, two switched ones counted once.
pub fn closest<'a>(word: &str, names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let word: Vec<char> = word.to_lowercase().chars().collect();
    let away = |name: &str| {
        let name: Vec<char> = name.chars().collect();
        let mut rows = vec![(0..=name.len()).collect::<Vec<usize>>()];
        for i in 1..=word.len() {
            let mut row = vec![i];
            for j in 1..=name.len() {
                let same = word[i - 1] == name[j - 1];
                let mut best = (rows[i - 1][j] + 1).min(row[j - 1] + 1).min(rows[i - 1][j - 1] + usize::from(!same));
                if i > 1 && j > 1 && word[i - 1] == name[j - 2] && word[i - 2] == name[j - 1] {
                    best = best.min(rows[i - 2][j - 2] + 1);
                }
                row.push(best);
            }
            rows.push(row);
        }
        rows[word.len()][name.len()]
    };
    // Two letters of four are another word.
    let most = if word.len() < 5 { 1 } else { 2 };
    names.into_iter().map(|name| (away(name), name)).filter(|(far, _)| *far <= most).min().map(|(_, name)| name)
}

/// `text` with an upper case first letter. A file that comes first keeps its name.
pub fn sentence(text: &str) -> String {
    if text.split(' ').next().is_some_and(|word| word.trim_end_matches(['.', ':', ',']).contains(['.', '/', '\\'])) {
        return text.into();
    }
    let mut letters = text.chars();
    letters.next().map_or(String::new(), |first| first.to_uppercase().collect::<String>() + letters.as_str())
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_and_lists() {
        assert_eq!(super::count(1_234_567), "1,234,567");
        assert_eq!(super::count(999), "999");
        assert_eq!(super::list(&["a", "b", "c"]), "a, b and c");
        assert_eq!(super::percent(0.946), "95%");
    }

    #[test]
    fn a_file_keeps_its_name_at_the_start_of_a_sentence() {
        assert_eq!(super::sentence("fast.toml is already there."), "fast.toml is already there.");
        assert_eq!(super::sentence("stopped."), "Stopped.");
    }

    #[test]
    fn a_slip_of_the_keyboard_is_understood() {
        let names = ["find", "explain", "compare", "check", "report"];
        let meant = |word: &str| super::closest(word, names);
        assert_eq!((meant("chek"), meant("fnid"), meant("expalin")), (Some("check"), Some("find"), Some("explain")));
        assert_eq!((meant("run"), meant("deploy"), meant("")), (None, None, None));
        assert_eq!(super::seconds(0.0123), "12.3 ms");
        assert_eq!(super::times(12.3), "12×");
    }

    #[test]
    fn dates() {
        assert_eq!(super::date(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(super::date(951_827_696, 7), "2000-02-29T12:34:56.007Z");
        assert_eq!(super::date(1_798_761_599, 999), "2026-12-31T23:59:59.999Z");
    }
}
