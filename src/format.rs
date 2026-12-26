//! Turns values into the short strings shown in the menu.

use chrono::{DateTime, Local, Utc};

/// Compact age for the menu bar: "now", "7m", "3h", "2d", "5w", "1y".
pub fn short_age(date: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let minutes = (now - date).num_minutes().max(0);
    match minutes {
        0 => "now".into(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..20160 => format!("{}d", minutes / 1440),
        20160..525600 => format!("{}w", minutes / 10080),
        _ => format!("{}y", minutes / 525600),
    }
}

pub fn age(date: DateTime<Utc>, now: DateTime<Utc>) -> String {
    match short_age(date, now).as_str() {
        "now" => "just now".into(),
        short => format!("{short} ago"),
    }
}

/// Local wall-clock time: "Today at 1:40 AM", "Fri, Dec 25 at 9:57 AM".
pub fn local_time(date: DateTime<Utc>) -> String {
    let date = date.with_timezone(&Local);
    let days = (Local::now().date_naive() - date.date_naive()).num_days();
    let day = match days {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..300 => date.format("%a, %b %-d").to_string(),
        _ => date.format("%b %-d, %Y").to_string(),
    };
    format!("{day} at {}", date.format("%-I:%M %p"))
}

pub fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn count(n: u64, noun: &str) -> String {
    format!("{} {noun}{}", number(n), if n == 1 { "" } else { "s" })
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.into();
    }
    let kept: String = s.chars().take(max - 1).collect();
    format!("{}…", kept.trim_end())
}

/// Breaks text between words into at most `max_lines` lines of `width` characters.
pub fn wrap(s: &str, width: usize, max_lines: usize) -> String {
    let mut lines: Vec<String> = vec![];
    for word in s.split_whitespace() {
        let full = lines.len() == max_lines;
        match lines.last_mut() {
            // The last line takes everything left over, and is truncated below.
            Some(line) if full || line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.into()),
        }
    }
    let lines: Vec<String> = lines.iter().map(|l| truncate(l, width)).collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn ages() {
        let now = Utc::now();
        let ago = |d: Duration| short_age(now - d, now);
        assert_eq!(ago(Duration::seconds(-90)), "now"); // clock skew
        assert_eq!(ago(Duration::seconds(59)), "now");
        assert_eq!(ago(Duration::minutes(59)), "59m");
        assert_eq!(ago(Duration::hours(23)), "23h");
        assert_eq!(ago(Duration::days(13)), "13d");
        assert_eq!(ago(Duration::days(14)), "2w");
        assert_eq!(ago(Duration::days(800)), "2y");
    }

    #[test]
    fn wrapping() {
        assert_eq!(wrap("", 9, 2), "");
        assert_eq!(wrap("one two", 9, 2), "one two");
        assert_eq!(wrap("one two three", 9, 2), "one two\nthree");
        assert_eq!(wrap("one two three four five", 9, 2), "one two\nthree fo…");
        assert_eq!(wrap("unbreakable", 9, 2), "unbreaka…");
    }

    #[test]
    fn numbers_and_truncation() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1234567), "1,234,567");
        assert_eq!(count(1, "file"), "1 file");
        assert_eq!(truncate("héllo", 5), "héllo");
        assert_eq!(truncate("héllo wörld", 7), "héllo…");
    }
}
