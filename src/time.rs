use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// GitHubが返す`2026-01-02T03:04:05Z`形式の時刻を、UNIX時間（秒）にする
pub fn parse(text: &str) -> Option<i64> {
    let (date, time) = text.strip_suffix('Z')?.split_once('T')?;
    let [year, month, day] = numbers(date, '-')?;
    let [hour, minute, second] = numbers(time.split('.').next()?, ':')?;
    // 3月を年の始まりとみなすと、うるう日が年末に来て日数を式で求められる
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = 365 * year + year / 4 - year / 100 + year / 400 + day_of_year - 719_468;
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

fn numbers(text: &str, separator: char) -> Option<[i64; 3]> {
    let mut parts = text.split(separator).map(|part| part.parse().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_converts_to_unix_time() {
        assert_eq!(parse("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse("2024-02-29T12:34:56Z"), Some(1_709_210_096));
        assert_eq!(parse("2026-12-28T13:22:20Z"), Some(1_798_464_140));
        assert_eq!(parse("2026-12-28T13:22:20.123Z"), Some(1_798_464_140));
    }

    #[test]
    fn parse_rejects_other_formats() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("2026-12-28"), None);
        assert_eq!(parse("2026-12-28T13:22:20+09:00"), None);
    }
}
