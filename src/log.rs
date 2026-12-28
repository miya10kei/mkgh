use std::{
    collections::VecDeque,
    io::{self, BufRead},
};

const TAIL_LINES: usize = 20;
const MAX_LINE_CHARS: usize = 500;
pub const ERROR_MARK: &str = "##[error]";

/// 最後のエラーまでの末尾を返す。その後ろには後片付けの出力しかない。
/// ログは数十MBになることがあるため、末尾の行だけを持ちながら読み進める
pub fn tail(mut log: impl BufRead) -> io::Result<Vec<String>> {
    let mut lines = VecDeque::with_capacity(TAIL_LINES);
    let mut until_error = None;
    let mut buffer = Vec::new();
    while log.read_until(b'\n', &mut buffer)? > 0 {
        let line = clean(&String::from_utf8_lossy(&buffer));
        buffer.clear();
        let is_error = line.starts_with(ERROR_MARK);
        if lines.len() == TAIL_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
        if is_error {
            until_error = Some(lines.clone());
        }
    }
    Ok(until_error.unwrap_or(lines).into())
}

/// 行頭の時刻と、色などの制御文字を取り除く
fn clean(line: &str) -> String {
    let line = line.trim_start_matches('\u{feff}').trim_end();
    let line = match line.split_once(' ') {
        Some((time, rest)) if crate::time::parse(time).is_some() => rest,
        _ if crate::time::parse(line).is_some() => "",
        _ => line,
    };
    let mut text = String::new();
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        match character {
            // `ESC [ 引数 英字`の形
            '\u{1b}' => {
                if characters.next() == Some('[') {
                    characters.by_ref().find(char::is_ascii_alphabetic);
                }
            }
            '\t' => text.push_str("    "),
            _ if character.is_control() => {}
            _ => text.push(character),
        }
    }
    match text.char_indices().nth(MAX_LINE_CHARS) {
        Some((end, _)) => text[..end].into(),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_ends_at_the_last_error() {
        let log = "\u{feff}2026-01-01T00:00:00.1234567Z start\n\
            2026-01-01T00:00:01.1234567Z \u{1b}[31;1mFAILED\u{1b}[0m\ttest\n\
            2026-01-01T00:00:02.1234567Z ##[error]Process completed with exit code 1.\n\
            2026-01-01T00:00:03.1234567Z Cleaning up orphan processes\n";
        assert_eq!(
            tail(log.as_bytes()).unwrap(),
            [
                "start",
                "FAILED    test",
                "##[error]Process completed with exit code 1."
            ]
        );
    }

    #[test]
    fn tail_keeps_only_the_last_lines() {
        let log: String = (0..100).map(|index| format!("line {index}\n")).collect();
        let lines = tail(log.as_bytes()).unwrap();
        assert_eq!(lines.len(), TAIL_LINES);
        assert_eq!(lines[TAIL_LINES - 1], "line 99");
    }
}
