use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{
    ACCENT, LINKED, MUTED, SELECTED, bordered, draw_message, flow, pull_state, status_icon,
};
use crate::{
    format::{age, duration},
    log::ERROR_MARK,
    model::{Check, Detail, File, PullDetail, Review, Run, RunDetail, Status},
    page::{Action, Page},
    time,
};

/// これより長い本文と、これより多い成功したチェックは、折りたたむ
const FOLDED_BODY_LINES: usize = 10;
const FOLDED_CHECKS: usize = 5;

struct Item {
    line: Line<'static>,
    action: Option<Action>,
}

struct Writer<'a> {
    page: &'a Page,
    width: usize,
    now: i64,
    items: Vec<Item>,
}

pub fn draw(frame: &mut Frame, page: &mut Page, area: Rect) {
    let title = Line::from(vec![
        format!(" {} ", page.repo()).fg(MUTED),
        format!("> {} ", page.title).fg(ACCENT).bold(),
    ]);
    let block = bordered(ACCENT).title(title);
    let inner = block.inner(area);
    let mut writer = Writer {
        page,
        width: inner.width.into(),
        now: time::now(),
        items: Vec::new(),
    };
    match &page.detail {
        None => return draw_message(frame, block, area, "読み込み中…"),
        Some(Detail::PullRequest(detail)) => writer.pull(detail),
        Some(Detail::Run(detail)) => writer.run(detail),
    }
    let mut items = writer.items;

    page.actions = items
        .iter()
        .filter_map(|item| item.action.clone())
        .collect();
    if page.cursor_index().is_none() {
        page.cursor = page.actions.first().cloned();
    }
    let cursor = items
        .iter()
        .position(|item| item.action.is_some() && item.action == page.cursor);
    let height = usize::from(inner.height);
    if let Some(cursor) = cursor {
        items[cursor].line.style = Style::new().bg(SELECTED);
        if std::mem::take(&mut page.is_cursor_moved) {
            // 先頭の項目では、その上の見出しまで見せる
            let is_first = page.cursor_index() == Some(0);
            let top = if is_first && cursor < height {
                0
            } else {
                cursor
            };
            page.scroll = page.scroll.clamp((cursor + 1).saturating_sub(height), top);
        }
    }
    page.scroll = page.scroll.min(items.len().saturating_sub(height));
    let lines: Vec<_> = items
        .into_iter()
        .skip(page.scroll)
        .take(height)
        .map(|item| item.line)
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

impl Writer<'_> {
    fn pull(&mut self, detail: &PullDetail) {
        let pull = &detail.pull;
        self.title(&pull.title);
        self.summary(vec![
            vec![pull_state(pull, false), "  ".into()],
            vec![pull.author.clone().into(), "  ".into()],
            vec![format!("{} → {}  ", pull.key.branch, detail.base).fg(MUTED)],
            vec![
                format!("+{}", detail.additions).fg(Color::Green),
                format!(" -{}  ", detail.deletions).fg(Color::Red),
            ],
            vec![age(self.now - pull.last_event_at()).fg(MUTED)],
        ]);

        self.heading("本文".into());
        self.body(&detail.body);

        self.heading("レビュー".into());
        if detail.reviews.is_empty() {
            self.text("なし".fg(MUTED));
        }
        for (name, review) in &detail.reviews {
            let (icon, text, color) = match review {
                Review::Approved => ("✓", "approved", Color::Green),
                Review::ChangesRequested => ("✗", "changes", Color::Red),
                Review::Required => ("○", "waiting", Color::Yellow),
            };
            self.row(icon.fg(color), name.clone().into(), text.fg(color), None);
        }

        self.checks(&detail.checks);
        if pull.key.merge.is_some() {
            self.heading(format!("マージ後の実行 {}", detail.merge_runs.len()));
            if detail.merge_runs.is_empty() {
                self.text("マージで起動した実行はありません".fg(MUTED));
            }
            for run in &detail.merge_runs {
                self.merge_run(run);
            }
        }

        self.heading(format!("変更ファイル {}", detail.file_count));
        for file in &detail.files {
            self.file(file);
        }
        let hidden = (detail.file_count as usize).saturating_sub(detail.files.len());
        if hidden > 0 {
            self.text(format!("…他 {hidden}件").fg(MUTED));
        }
    }

    fn body(&mut self, body: &str) {
        let body = without_comments(body);
        let mut lines: Vec<String> = body
            .trim()
            .lines()
            .flat_map(|line| wrap(line.trim_end(), self.width))
            .collect();
        // コメントを取り除いた跡の、続いた空行を詰める
        lines.dedup_by(|next, line| next.is_empty() && line.is_empty());
        if lines.is_empty() {
            self.text("なし".fg(MUTED));
        }
        let is_long = lines.len() > FOLDED_BODY_LINES;
        let is_open = self.page.opened.contains(&Action::Body);
        let shown = if is_long && !is_open {
            FOLDED_BODY_LINES
        } else {
            lines.len()
        };
        let hidden = lines.len() - shown;
        for line in lines.into_iter().take(shown) {
            self.text(line.into());
        }
        if is_long {
            let text = if is_open {
                "▲ 本文をたたむ".into()
            } else {
                format!("▼ 本文の続き {hidden}行")
            };
            self.push(Line::from(text.fg(MUTED)), Some(Action::Body));
        }
    }

    fn checks(&mut self, checks: &[Check]) {
        let is_passed = |check: &&Check| matches!(check.status, Status::Success | Status::Skipped);
        let passed = checks.iter().filter(is_passed).count();
        let succeeded = checks
            .iter()
            .filter(|check| check.status == Status::Success);
        let skipped = checks
            .iter()
            .filter(|check| check.status == Status::Skipped);
        let total = checks.len() - skipped.count();
        self.heading(format!("チェック {}/{total}", succeeded.count()));
        if checks.is_empty() {
            self.text("なし".fg(MUTED));
        }
        let is_open = self.page.opened.contains(&Action::PassedChecks);
        let is_folded = passed > FOLDED_CHECKS && !is_open;
        for check in checks {
            if is_folded && is_passed(&check) {
                continue;
            }
            let elapsed = check.span.elapsed(self.now);
            let action = Action::Check(check.name.clone());
            self.status_row(check.status, check.name.clone(), elapsed, Some(action));
        }
        if passed > FOLDED_CHECKS {
            let text = if is_open {
                "▲ 成功したチェックをたたむ".into()
            } else {
                format!("▼ 成功・スキップ {passed}件")
            };
            self.push(Line::from(text.fg(MUTED)), Some(Action::PassedChecks));
        }
    }

    fn merge_run(&mut self, run: &Run) {
        let name = format!("{}  {} ({})", run.workflow, run.branch, run.event);
        let elapsed = Some(run.elapsed(self.now));
        self.status_row(run.status, name, elapsed, Some(Action::Run(run.id)));
    }

    fn file(&mut self, file: &File) {
        let color = match file.change {
            'A' => Color::Green,
            'D' => Color::Red,
            _ => Color::Yellow,
        };
        let count = format!("+{} -{}", file.additions, file.deletions);
        let action = Action::File(file.path.clone());
        let change = file.change.to_string().fg(color);
        let room = self.width.saturating_sub(count.width() + 3);
        let path = keep_end(&file.path, room);
        self.row(change, path.into(), count.fg(MUTED), Some(action));
    }

    fn run(&mut self, detail: &RunDetail) {
        let run = &detail.run;
        let (icon, color) = status_icon(run.status);
        self.title(&run.title);
        self.summary(vec![
            vec![format!("{icon} {}  ", run.workflow).fg(color)],
            vec![format!("{} ({})  ", run.branch, run.event).fg(MUTED)],
            vec![format!("{}  ", run.actor).fg(MUTED)],
            vec![format!("{}  ", duration(run.elapsed(self.now))).into()],
            vec![age(self.now - run.created_at).fg(MUTED)],
        ]);

        self.heading(format!("ジョブ {}", detail.jobs.len()));
        for job in &detail.jobs {
            let action = Action::Job(job.id);
            let is_open = self.page.opened.contains(&action);
            let elapsed = job.span.elapsed(self.now);
            self.status_row(job.status, job.name.clone(), elapsed, Some(action));
            for step in job.steps.iter().filter(|_| is_open) {
                let elapsed = step.span.elapsed(self.now).map(duration);
                let (icon, color) = status_icon(step.status);
                let elapsed = elapsed.unwrap_or_default().fg(MUTED);
                let icon = format!("  {icon}").fg(color);
                self.row(icon, step.name.clone().into(), elapsed, None);
            }
        }

        let log_job = detail
            .jobs
            .iter()
            .find(|job| Some(job.id) == self.page.log_job);
        if let Some(job) = log_job {
            self.heading(format!("失敗ログの末尾: {}", job.name));
            match &self.page.log {
                None => self.text("読み込み中…".fg(MUTED)),
                Some(lines) => lines.iter().for_each(|line| self.log_line(line)),
            }
        }
    }

    fn log_line(&mut self, line: &str) {
        let (text, color) = match line.strip_prefix(ERROR_MARK) {
            Some(text) => (text, Color::Red),
            None => (line, Color::Reset),
        };
        for line in wrap(text, self.width) {
            self.text(line.fg(color));
        }
    }

    fn title(&mut self, title: &str) {
        for line in wrap(title, self.width) {
            self.text(line.bold());
        }
    }

    fn summary(&mut self, groups: Vec<Vec<Span<'static>>>) {
        for line in flow(groups, self.width) {
            self.push(line, None);
        }
    }

    fn heading(&mut self, text: String) {
        let rule = "─".repeat(self.width.saturating_sub(text.width() + 4));
        let line = vec![
            "── ".fg(MUTED),
            text.fg(LINKED),
            format!(" {rule}").fg(MUTED),
        ];
        self.push(Line::from(line), None);
    }

    fn text(&mut self, text: Span<'static>) {
        self.push(Line::from(text), None);
    }

    fn status_row(
        &mut self,
        status: Status,
        name: String,
        elapsed: Option<i64>,
        action: Option<Action>,
    ) {
        let (icon, color) = status_icon(status);
        let elapsed = elapsed.map(duration).unwrap_or_default();
        self.row(icon.fg(color), name.into(), elapsed.into(), action);
    }

    /// 右端の列をそろえ、収まらない名前は縮める
    fn row(
        &mut self,
        icon: Span<'static>,
        name: Span<'static>,
        right: Span<'static>,
        action: Option<Action>,
    ) {
        let room = self.width.saturating_sub(icon.width() + right.width() + 2);
        let mut text = name.content.into_owned();
        if text.width() > room {
            text = wrap(&text, room.saturating_sub(1)).swap_remove(0) + "…";
        }
        let gap = " ".repeat(room.saturating_sub(text.width()) + 1);
        self.push(
            Line::from(vec![icon, " ".into(), text.into(), gap.into(), right]),
            action,
        );
    }

    fn push(&mut self, line: Line<'static>, action: Option<Action>) {
        self.items.push(Item { line, action });
    }
}

/// 全角文字の幅を数えて折り返す。空行も1行として返す
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for character in text.chars().filter(|character| !character.is_control()) {
        let character_width = character.width().unwrap_or(0);
        if used + character_width > width && used > 0 {
            lines.push(String::new());
            used = 0;
        }
        used += character_width;
        lines
            .last_mut()
            .expect("starts with a line")
            .push(character);
    }
    lines
}

/// 収まらないパスは、見分けにくくならないよう、先頭を縮めてファイル名を残す
fn keep_end(path: &str, width: usize) -> String {
    if path.width() <= width {
        return path.into();
    }
    let mut start = path.len();
    let mut used = 1;
    for (index, character) in path.char_indices().rev() {
        used += character.width().unwrap_or(0);
        if used > width {
            break;
        }
        start = index;
    }
    format!("…{}", &path[start..])
}

/// PRのテンプレートに含まれる、GitHubの画面には出ない説明を取り除く
fn without_comments(body: &str) -> String {
    let mut text = String::new();
    let mut rest = body;
    while let Some((before, after)) = rest.split_once("<!--") {
        text.push_str(before);
        rest = after.split_once("-->").map_or("", |(_, after)| after);
    }
    text + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_counts_wide_characters() {
        assert_eq!(wrap("あいう", 4), ["あい", "う"]);
        assert_eq!(wrap("", 4), [""]);
        assert_eq!(wrap("あ", 1), ["あ"]);
    }

    #[test]
    fn keep_end_leaves_the_file_name() {
        assert_eq!(keep_end("src/ui/page.rs", 14), "src/ui/page.rs");
        assert_eq!(keep_end("src/ui/page.rs", 8), "…page.rs");
        assert_eq!(keep_end("src/日本.rs", 8), "…日本.rs");
    }

    #[test]
    fn without_comments_removes_hidden_text() {
        assert_eq!(without_comments("a<!-- b\nc -->d<!--e"), "ad");
        assert_eq!(without_comments("plain"), "plain");
    }
}
