/// 一覧用の、1単位だけの経過時間
pub fn age(secs: i64) -> String {
    match secs {
        ..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        86400..31_536_000 => format!("{}d", secs / 86400),
        _ => format!("{}y", secs / 31_536_000),
    }
}

pub fn duration(secs: i64) -> String {
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_shows_the_largest_unit() {
        assert_eq!(age(-5), "now");
        assert_eq!(age(3_599), "59m");
        assert_eq!(age(86_400), "1d");
        assert_eq!(age(400 * 86_400), "1y");
    }

    #[test]
    fn duration_shows_up_to_two_units() {
        assert_eq!(duration(42), "42s");
        assert_eq!(duration(192), "3m 12s");
        assert_eq!(duration(3_900), "1h 5m");
    }
}
