//! How values are written for people, without control characters and secrets.

use std::fmt::Write;
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::TimeZone;

const HIDDEN: &str = "***";
const SHORTEST_SECRET: usize = 4;

/// Writes text so that nothing in it can break a line or control a terminal.
pub fn escape(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() || deceives(character) {
            safe.extend(character.escape_default());
        } else {
            safe.push(character);
        }
    }
    safe
}

fn deceives(character: char) -> bool {
    matches!(character,
        '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// Quotes a word for a shell when it needs that.
pub fn quote(word: &str) -> String {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/._-+=:@,%".contains(&byte);
    if !word.is_empty() && word.bytes().all(is_plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["kB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let (mut whole, mut rest, mut unit) = (bytes, 0, 0);
    for (index, _) in UNITS.iter().enumerate() {
        rest = whole % 1000;
        whole /= 1000;
        unit = index;
        if whole < 1000 {
            break;
        }
    }
    if whole < 10 {
        format!("{whole}.{} {}", rest / 100, UNITS[unit])
    } else {
        format!("{whole} {}", UNITS[unit])
    }
}

pub fn duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, seconds) => format!("{seconds} s"),
        (0, minutes, seconds) => format!("{minutes} min {seconds} s"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}

/// Reads a duration such as `90`, `90s`, `2m` or `1h`.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let (number, unit) = match text.char_indices().last() {
        Some((at, 's')) => (&text[..at], 1),
        Some((at, 'm')) => (&text[..at], 60),
        Some((at, 'h')) => (&text[..at], 3600),
        _ => (text, 1),
    };
    let seconds = number.parse::<u64>().ok().and_then(|n| n.checked_mul(unit));
    match seconds {
        Some(seconds) if (1..=7 * 24 * 3600).contains(&seconds) => Ok(Duration::from_secs(seconds)),
        _ => Err("give a time from 1s to 168h, such as 90s, 5m or 1h".to_owned()),
    }
}

/// The date and time of a moment on the clock of this machine.
pub fn moment(seconds: i64) -> String {
    Timestamp::from_second(seconds).map_or_else(
        |_| "an unknown time".to_owned(),
        |time| {
            let zone = TimeZone::system();
            time.to_zoned_datetime(zone)
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        },
    )
}

/// The same moment as a name for files and volumes.
pub fn name_of_moment(seconds: i64) -> Option<String> {
    let time = Timestamp::from_second(seconds).ok()?;
    let zoned = time.to_zoned_datetime(TimeZone::system());
    Some(zoned.strftime("%Y%m%d-%H%M%S").to_string())
}

pub fn count(number: usize, word: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {word}{plural}")
}

/// Joins names the way a sentence does.
pub fn list<S: AsRef<str>>(names: &[S]) -> String {
    let mut text = String::new();
    for (index, name) in names.iter().enumerate() {
        let before = match index {
            0 => "",
            _ if index + 1 == names.len() => " and ",
            _ => ", ",
        };
        let _ = write!(text, "{before}{}", name.as_ref());
    }
    text
}

/// Values that must never be printed: the environment of the containers.
#[derive(Debug, Default, Clone)]
pub struct Secrets(Vec<String>);

impl Secrets {
    /// Remembers a value, and the user and password when it is an address.
    pub fn add(&mut self, value: &str) {
        for line in value.lines() {
            self.add_one(line.trim());
            if let Some((_, rest)) = line.split_once("://")
                && let Some((login, _)) = rest.rsplit_once('@')
            {
                login.split(':').for_each(|part| self.add_one(part));
            }
        }
        self.0.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        self.0.dedup();
    }

    fn add_one(&mut self, value: &str) {
        if value.len() >= SHORTEST_SECRET {
            self.0.push(value.to_owned());
            let quoted = value.escape_default().to_string();
            if quoted != value {
                self.0.push(quoted);
            }
        }
    }

    /// Hides every known value in text that another program wrote.
    pub fn hide(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for value in &self.0 {
            if text.contains(value.as_str()) {
                text = text.replace(value.as_str(), HIDDEN);
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_a_terminal_would_obey() {
        assert_eq!(escape("plain é"), "plain é");
        assert_eq!(escape("a\nb\u{1b}[31m"), "a\\nb\\u{1b}[31m");
        assert_eq!(
            escape("\u{202e}gpj.exe\u{200b}"),
            "\\u{202e}gpj.exe\\u{200b}"
        );
    }

    #[test]
    fn quotes_only_what_a_shell_would_change() {
        assert_eq!(quote("/srv/a-b_c.d"), "/srv/a-b_c.d");
        assert_eq!(quote("/srv/my photos"), "'/srv/my photos'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        assert_eq!(quote("~/x"), "'~/x'");
    }

    #[test]
    fn writes_sizes_and_times() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(4_140_000_000), "4.1 GB");
        assert_eq!(size(12_400_000), "12 MB");
        assert_eq!(size(u64::MAX), "18446 PB");
        assert_eq!(duration(Duration::from_secs(41)), "41 s");
        assert_eq!(duration(Duration::from_secs(200)), "3 min 20 s");
        assert_eq!(duration(Duration::from_mins(121)), "2 h 1 min");
        assert_eq!(count(1, "volume"), "1 volume");
        assert_eq!(count(0, "volume"), "0 volumes");
        assert_eq!(list(&["a", "b", "c"]), "a, b and c");
        assert_eq!(moment(i64::MAX), "an unknown time");
    }

    #[test]
    fn reads_durations() {
        assert_eq!(parse_duration("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_duration("1h"), Ok(Duration::from_secs(3600)));
        for wrong in [
            "",
            "s",
            "0",
            "-1",
            "1d",
            "169h",
            "99999999999999999999",
            "18446744073709551615h",
            "1é",
        ] {
            assert!(parse_duration(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn hides_values_in_every_form() {
        let mut secrets = Secrets::default();
        secrets.add("yes");
        secrets.add("hunter22");
        secrets.add("postgres://shop:pa55word@db/shop");
        secrets.add("tab\there\nsecond line");
        assert_eq!(secrets.hide("yes hunter22!"), "yes ***!");
        assert_eq!(
            secrets.hide("password pa55word refused"),
            "password *** refused"
        );
        assert_eq!(secrets.hide(r#"bad "tab\there""#), r#"bad "***""#);
        assert_eq!(secrets.hide("got second line"), "got ***");
    }
}
