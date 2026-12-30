mod page;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
};

use self::page::wrap;
use crate::{
    app::{App, Finder, Panel},
    format::{age, duration},
    model::{PullRequest, Repo, Review, Run, Status},
    time,
};

const ACCENT: Color = Color::Cyan;
const MUTED: Color = Color::DarkGray;
const SELECTED: Color = Color::Indexed(237);
const LINKED: Color = Color::Magenta;
/// 高さがなくても、これ以上の幅があれば、PRとActionsを横に並べる
const COLUMNS_WIDTH: u16 = 100;
/// これより低いと、PRとActionsを上下に並べない
const STACK_HEIGHT: u16 = 14;
/// これより高ければ、キーの説明を3行まで折り返す
const TALL_HEIGHT: u16 = 28;
/// これより狭い一覧は、高さがあれば1件を2行で表示する
const TWO_LINE_WIDTH: u16 = 70;
const TWO_LINE_HEIGHT: u16 = 11;
const HELP: [(&str, &str); 21] = [
    ("↑↓ jk, g G", "移動"),
    ("PgUp PgDn", "10行ずつ移動（詳細では画面のスクロール）"),
    ("Enter →", "リポジトリや詳細を開く、項目の開閉"),
    ("Esc ←", "1つ前の画面に戻る（絞り込み中は先に解除）"),
    ("[ ]", "前後のリポジトリへ切り替え"),
    ("Tab", "PRとActionsの切り替え"),
    ("Backspace", "PRの選択を解除して、全実行を表示"),
    ("m", "CDまで完了したマージ済みPRの表示を切り替え"),
    ("/", "絞り込み"),
    ("a", "リポジトリを探して登録"),
    ("D", "リポジトリの登録を解除"),
    ("o", "ブラウザで開く"),
    ("y", "URLをコピー"),
    ("r", "今すぐ更新"),
    ("q Ctrl+C", "終了"),
    ("", ""),
    ("リポジトリのCI", "デフォルトブランチの最新コミットの状態"),
    ("MINE / REVIEW", "自分のPR / 自分へのレビュー依頼の数"),
    ("mergedのCI", "マージコミットの状態（デプロイを含む）"),
    ("Actions", "PRを選ぶと、そのPRの実行だけになる"),
    ("", "何かキーを押すと閉じる"),
];

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    let mut footer_lines = flow(footer(app), area.width.into());
    footer_lines.truncate(if area.height > TALL_HEIGHT { 3 } else { 1 });
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(footer_lines.len() as u16),
    ])
    .areas(area);
    draw_header(frame, app, header);
    if let Some(page) = app.pages.last_mut() {
        page::draw(frame, page, body);
    } else {
        for (panel, area) in layout(body, app.focus) {
            match panel {
                Panel::Repos => draw_repos(frame, app, area),
                Panel::Pulls => draw_pulls(frame, app, area),
                Panel::Runs => draw_runs(frame, app, area),
            }
        }
    }
    frame.render_widget(Text::from(footer_lines), footer);
    if let Some(finder) = &app.finder {
        draw_finder(frame, app, finder, body);
    }
    if app.is_help_open {
        draw_help(frame, body);
    }
}

fn layout(area: Rect, focus: Panel) -> Vec<(Panel, Rect)> {
    let halves = [Constraint::Percentage(50); 2];
    let [pulls, runs] = if focus == Panel::Repos {
        return vec![(focus, area)];
    } else if area.height >= STACK_HEIGHT {
        Layout::vertical(halves).areas(area)
    } else if area.width >= COLUMNS_WIDTH {
        Layout::horizontal(halves).areas(area)
    } else {
        return vec![(focus, area)];
    };
    vec![(Panel::Pulls, pulls), (Panel::Runs, runs)]
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let mut spans = vec![" mkgh ".fg(Color::Black).bg(ACCENT).bold()];
    if let Some(name) = app.open_repo() {
        spans.push(" ".into());
        if let Some(status) = app.selected_repo().and_then(|repo| repo.status) {
            let (icon, color) = status_icon(status);
            spans.push(format!("{icon} ").fg(color));
        }
        spans.push(name.bold());
        if let Some((position, count)) = app.repo_position() {
            spans.push(format!(" {position}/{count} ").fg(MUTED));
        }
        spans.push(" 全体:".fg(MUTED));
    }
    if let Some(repos) = &app.repos {
        let mine: u32 = repos.iter().map(|repo| repo.my_pulls).sum();
        let reviews: usize = repos.iter().map(|repo| repo.review_requests.len()).sum();
        let count = |status| {
            let repos = repos.iter().filter(|repo| repo.status == Some(status));
            repos.count()
        };
        spans.push(format!(" 自分のPR {mine} ").into());
        let color = if reviews > 0 { LINKED } else { Color::Reset };
        spans.push(format!(" レビュー依頼 {reviews} ").fg(color));
        for status in [Status::Failure, Status::Running] {
            if count(status) > 0 {
                let (icon, color) = status_icon(status);
                spans.push(format!(" {icon} {} ", count(status)).fg(color));
            }
        }
        if app.other_reviews > 0 {
            let text = format!("(未登録のリポジトリに+{}) ", app.other_reviews);
            spans.push(text.fg(MUTED));
        }
    } else if app.failure.is_none() {
        spans.push(" 読み込み中… ".fg(MUTED));
    }
    frame.render_widget(Line::from(spans), area);
}

/// 入力中の文字、知らせ、エラー、キーの説明のうち、今必要な1つ
fn footer(app: &App) -> Vec<Vec<Span<'static>>> {
    let message = |text: &str, color| {
        let words = text.split_inclusive(' ').map(str::to_owned);
        words.map(|word| vec![word.fg(color)]).collect()
    };
    if app.is_typing {
        let filter = app.filter(app.focus).to_owned();
        return vec![vec![" / ".fg(ACCENT), filter.into(), "█".fg(ACCENT)]];
    }
    if let Some(notice) = &app.notice {
        return message(&format!(" {notice}"), Color::Yellow);
    }
    if let Some((_, text)) = &app.failure {
        return message(&format!(" {text}"), Color::Red);
    }
    let keys: &[(&str, &str)] = if app.finder.is_some() {
        &[
            ("文字", "検索"),
            ("↑↓", "移動"),
            ("Enter", "登録/解除"),
            ("Esc", "閉じる"),
        ]
    } else if !app.pages.is_empty() {
        &[
            ("↑↓", "移動"),
            ("Enter", "開く/開閉"),
            ("PgUp PgDn", "スクロール"),
            ("G", "末尾"),
            ("Esc", "戻る"),
            ("o", "ブラウザ"),
            ("y", "URLをコピー"),
            ("r", "更新"),
        ]
    } else if app.focus == Panel::Repos {
        &[
            ("?", "ヘルプ"),
            ("↑↓", "移動"),
            ("Enter", "開く"),
            ("a", "登録"),
            ("D", "解除"),
            ("/", "絞り込み"),
            ("o", "ブラウザ"),
            ("r", "更新"),
            ("q", "終了"),
        ]
    } else {
        &[
            ("?", "ヘルプ"),
            ("↑↓", "選択"),
            ("Enter", "詳細"),
            ("Esc", "一覧へ"),
            ("[ ]", "前後のリポジトリ"),
            ("Tab", "切替"),
            ("/", "絞り込み"),
            ("o", "ブラウザ"),
            ("r", "更新"),
            ("q", "終了"),
        ]
    };
    // PRを選んでいる間だけ効くキーなので、選んだときに出す
    let clear = (app.focus != Panel::Repos && app.pages.is_empty() && app.pull.is_some())
        .then_some(&("Backspace", "選択解除"));
    let keys = clear.into_iter().chain(keys).map(|(key, action)| {
        vec![
            format!(" {key} ").fg(ACCENT),
            format!("{action} ").fg(MUTED),
        ]
    });
    keys.collect()
}

/// まとまりの途中では改行せずに、幅に収まるよう並べる
fn flow(groups: Vec<Vec<Span<'static>>>, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![Line::default()];
    for group in groups {
        let group_width: usize = group.iter().map(Span::width).sum();
        let line = lines.last().expect("starts with a line");
        if line.width() > 0 && line.width() + group_width > width {
            lines.push(Line::default());
        }
        let line = lines.last_mut().expect("starts with a line");
        line.spans.extend(group);
    }
    lines
}

fn draw_repos(frame: &mut Frame, app: &App, area: Rect) {
    let block = panel(
        app,
        Panel::Repos,
        "Repositories",
        count(app.visible_repos()),
        None,
    );
    let Some(repos) = app.visible_repos() else {
        draw_message(frame, block, area, "読み込み中…");
        return;
    };
    if repos.is_empty() {
        draw_message(frame, block, area, "aキーでリポジトリを登録してください");
        return;
    }
    let now = time::now();
    let rows = repos
        .iter()
        .map(|repo| repo_row(repo, app.names.contains(&repo.name), now));
    // 広い画面で名前と数字が離れないよう、最も長い名前の幅に合わせる
    let name_width = repos
        .iter()
        .map(|repo| repo.name.len() + if app.names.contains(&repo.name) { 0 } else { 7 })
        .max();
    let widths = [
        Constraint::Length(2),
        Constraint::Max(name_width.unwrap_or(0).max(24) as u16 + 2),
        Constraint::Length(4),
        Constraint::Length(4),
        Constraint::Length(6),
        Constraint::Length(4),
    ];
    let header = ["CI", "REPOSITORY", "  PR", "MINE", "REVIEW", "PUSH"];
    let cursor = repos
        .iter()
        .position(|repo| Some(&repo.name) == app.repo.as_ref());
    draw_table(frame, block, area, header, rows, widths, cursor);
}

fn repo_row(repo: &Repo, is_registered: bool, now: i64) -> Row<'_> {
    let (owner, name) = repo.name.split_once('/').unwrap_or(("", &repo.name));
    let count = |count: usize, style: Style| match count {
        0 => right("·".fg(MUTED)),
        count => right(Span::styled(count.to_string(), style)),
    };
    let my_color = repo
        .my_status
        .map_or(Color::Reset, |status| status_icon(status).1);
    Row::new([
        // `Cell::default()`は幅が0列分になり、後ろの列がずれる
        repo.status.map_or_else(|| Cell::from(""), status_cell),
        Cell::from(Line::from(if repo.is_missing {
            vec![name.fg(MUTED), " 見つかりません".fg(Color::Red)]
        } else if is_registered {
            vec![name.into(), format!(" {owner}").fg(MUTED)]
        } else {
            vec![name.into(), format!(" {owner} 未登録").fg(MUTED)]
        })),
        count(repo.open_pulls as usize, Style::new()),
        count(repo.my_pulls as usize, Style::new().fg(my_color).bold()),
        count(repo.review_requests.len(), Style::new().fg(LINKED).bold()),
        if repo.is_missing {
            Cell::from("")
        } else {
            right(age(now - repo.pushed_at).fg(MUTED))
        },
    ])
}

fn draw_pulls(frame: &mut Frame, app: &App, area: Rect) {
    let pulls = app.visible_pulls();
    let merged = pulls.iter().flatten();
    let merged = merged.filter(|pull| pull.key.merge.is_some()).count();
    let open = pulls.as_ref().map(|pulls| pulls.len() - merged);
    let hidden = if app.shows_completed {
        0
    } else {
        app.completed_count()
    };
    let suffix = match (merged, hidden) {
        (0, 0) => None,
        (_, 0) => Some(format!("+{merged} merged ")),
        (_, _) => Some(format!("+{merged} merged (完了{hidden}件はm) ")),
    };
    let suffix = suffix.map(|suffix| suffix.fg(MUTED));
    let block = panel(app, Panel::Pulls, "Pull requests", open, suffix);
    let Some(pulls) = pulls else {
        draw_message(frame, block, area, pending(app));
        return;
    };
    if pulls.is_empty() {
        draw_message(frame, block, area, empty(app, "PRはありません"));
        return;
    }
    let now = time::now();
    let cursor = pulls
        .iter()
        .position(|pull| Some(pull.key.number) == app.pull);
    if has_two_lines(area) {
        let rows = pulls
            .iter()
            .map(|pull| tall_pull_row(pull, app.is_review_requested(pull), now));
        draw_tall_table(frame, block, area, rows, cursor);
        return;
    }
    let rows = pulls
        .iter()
        .map(|pull| pull_row(pull, app.is_review_requested(pull), now));
    let author_width = if area.width >= 80 { 14 } else { 8 };
    let widths = [
        Constraint::Length(7),
        Constraint::Length(8),
        Constraint::Length(6),
        Constraint::Min(8),
        Constraint::Length(author_width),
        Constraint::Length(4),
    ];
    let header = ["CI", "STATE", "     #", "TITLE", "AUTHOR", " UPD"];
    draw_table(frame, block, area, header, rows, widths, cursor);
}

fn pull_row(pull: &PullRequest, is_review_requested: bool, now: i64) -> Row<'_> {
    let checks = match pull.checks.status() {
        Some(status) => {
            let (icon, color) = status_icon(status);
            format!("{icon} {}", pull_checks(pull)).fg(color)
        }
        None => "·".fg(MUTED),
    };
    Row::new([
        Cell::from(checks),
        Cell::from(pull_state(pull, is_review_requested)),
        right(pull.key.number.to_string().fg(MUTED)),
        Cell::from(&*pull.title),
        Cell::from(pull_author(pull)),
        right(age(now - pull.last_event_at()).fg(MUTED)),
    ])
}

fn tall_pull_row(pull: &PullRequest, is_review_requested: bool, now: i64) -> Row<'_> {
    let (icon, color) = pull.checks.status().map_or(("·", MUTED), status_icon);
    let checks = match pull.checks.total() {
        0 => "  ".into(),
        _ => format!("  {} ", pull_checks(pull)).fg(color),
    };
    two_line_row(
        vec![icon.fg(color), " ".into(), (&*pull.title).into()],
        format!("#{}", pull.key.number).fg(MUTED),
        vec![
            checks,
            pull_state(pull, is_review_requested),
            "  ".into(),
            pull_author(pull),
        ],
        age(now - pull.last_event_at()).fg(MUTED),
    )
}

fn pull_checks(pull: &PullRequest) -> String {
    format!("{}/{}", pull.checks.passed, pull.checks.total())
}

fn pull_author(pull: &PullRequest) -> Span<'_> {
    let author = Span::raw(&*pull.author);
    if pull.is_mine {
        author.fg(ACCENT).bold()
    } else {
        author.fg(MUTED)
    }
}

/// 自分がすべきこと、マージできない理由の順に、1つだけ出す
fn pull_state(pull: &PullRequest, is_review_requested: bool) -> Span<'static> {
    if pull.key.merge.is_some() {
        "merged".fg(Color::Blue)
    } else if is_review_requested {
        "review!".fg(LINKED).bold()
    } else if pull.is_conflicting {
        "conflict".fg(Color::Red)
    } else if pull.is_draft {
        "draft".fg(MUTED)
    } else {
        match pull.review {
            Some(Review::ChangesRequested) => "changes".fg(Color::Red),
            Some(Review::Approved) => "approved".fg(Color::Green),
            Some(Review::Required) => "waiting".fg(Color::Yellow),
            None => "open".into(),
        }
    }
}

fn draw_runs(frame: &mut Frame, app: &App, area: Rect) {
    let link = app.selected_pull().map(|pull| {
        let suffix = match pull.key.merge {
            Some(_) => "のマージ後",
            None => "",
        };
        format!("PR #{}{suffix} ", pull.key.number).fg(LINKED)
    });
    let block = panel(app, Panel::Runs, "Actions", count(app.visible_runs()), link);
    let Some(runs) = app.visible_runs() else {
        draw_message(frame, block, area, pending(app));
        return;
    };
    if runs.is_empty() {
        draw_message(frame, block, area, empty(app, "実行はありません"));
        return;
    }
    let now = time::now();
    let cursor = runs.iter().position(|run| Some(run.id) == app.run);
    if has_two_lines(area) {
        let rows = runs.iter().map(|run| tall_run_row(run, now));
        draw_tall_table(frame, block, area, rows, cursor);
        return;
    }
    let rows = runs.iter().map(|run| run_row(run, now));
    let widths = [
        Constraint::Length(1),
        Constraint::Fill(2),
        Constraint::Fill(3),
        Constraint::Fill(2),
        Constraint::Length(7),
        Constraint::Length(4),
    ];
    let header = ["", "WORKFLOW", "TITLE", "BRANCH", "   TIME", " AGE"];
    draw_table(frame, block, area, header, rows, widths, cursor);
}

fn run_row(run: &Run, now: i64) -> Row<'_> {
    Row::new([
        status_cell(run.status),
        Cell::from(&*run.workflow),
        Cell::from(Span::raw(&*run.title).fg(MUTED)),
        Cell::from(&*run.branch),
        right(duration(run.elapsed(now)).into()),
        right(age(now - run.created_at).fg(MUTED)),
    ])
}

fn tall_run_row(run: &Run, now: i64) -> Row<'_> {
    let (icon, color) = status_icon(run.status);
    two_line_row(
        vec![icon.fg(color), " ".into(), (&*run.workflow).into()],
        duration(run.elapsed(now)).into(),
        vec![
            "  ".into(),
            (&*run.branch).into(),
            "  ".into(),
            Span::raw(&*run.title).fg(MUTED),
        ],
        age(now - run.created_at).fg(MUTED),
    )
}

fn has_two_lines(area: Rect) -> bool {
    area.width < TWO_LINE_WIDTH && area.height >= TWO_LINE_HEIGHT
}

fn two_line_row<'a>(
    top: Vec<Span<'a>>,
    top_right: Span<'a>,
    bottom: Vec<Span<'a>>,
    bottom_right: Span<'a>,
) -> Row<'a> {
    let right = Text::from(vec![Line::from(top_right), Line::from(bottom_right)]);
    let left = Text::from(vec![Line::from(top), Line::from(bottom)]);
    Row::new([Cell::from(left), Cell::from(right.right_aligned())]).height(2)
}

fn draw_tall_table<'a>(
    frame: &mut Frame,
    block: Block,
    area: Rect,
    rows: impl Iterator<Item = Row<'a>>,
    cursor: Option<usize>,
) {
    let table = Table::new(rows, [Constraint::Min(0), Constraint::Length(7)])
        .row_highlight_style(Style::new().bg(SELECTED))
        .block(block);
    frame.render_stateful_widget(table, area, &mut TableState::new().with_selected(cursor));
}

fn draw_finder(frame: &mut Frame, app: &App, finder: &Finder, body: Rect) {
    let area = popup(body, 100, 30);
    let title = vec![
        " リポジトリの登録 ".fg(ACCENT).bold(),
        "/".fg(ACCENT),
        finder.text.as_str().into(),
        "█ ".fg(ACCENT),
    ];
    let block = bordered(ACCENT).title(Line::from(title));
    frame.render_widget(Clear, area);
    let found = app.found();
    if found.is_empty() {
        draw_message(frame, block, area, "一致するリポジトリはまだありません");
        return;
    }
    let now = time::now();
    let rows = found.iter().map(|candidate| {
        let is_added = app.names.contains(&candidate.name);
        Row::new([
            Cell::from(if is_added { "✓" } else { "" }.fg(Color::Green)),
            Cell::from(&*candidate.name),
            Cell::from(Span::raw(&*candidate.description).fg(MUTED)),
            right(age(now - candidate.pushed_at).fg(MUTED)),
        ])
    });
    // 狭いときは、説明より名前を優先する
    let description = if area.width < TWO_LINE_WIDTH {
        Constraint::Length(0)
    } else {
        Constraint::Fill(1)
    };
    let widths = [
        Constraint::Length(1),
        Constraint::Fill(1),
        description,
        Constraint::Length(4),
    ];
    let header = ["", "REPOSITORY", "DESCRIPTION", "PUSH"];
    draw_table(
        frame,
        block,
        area,
        header,
        rows,
        widths,
        Some(finder.cursor),
    );
}

fn draw_help(frame: &mut Frame, body: Rect) {
    const KEY_WIDTH: u16 = 16;
    let width = body.width.min(74);
    let action_width = usize::from(width.saturating_sub(KEY_WIDTH + 3)).max(1);
    let actions = HELP.map(|(key, action)| (key, wrap(action, action_width)));
    let height: usize = actions.iter().map(|(_, lines)| lines.len()).sum();
    let area = popup(body, width, height as u16 + 2);
    let rows = actions.map(|(key, lines)| {
        let height = lines.len() as u16;
        let action = Text::from_iter(lines);
        Row::new([Cell::from(key.fg(ACCENT)), Cell::from(action)]).height(height)
    });
    let table = Table::new(rows, [Constraint::Length(KEY_WIDTH), Constraint::Min(0)])
        .block(bordered(ACCENT).title(" ヘルプ ".bold()));
    frame.render_widget(Clear, area);
    frame.render_widget(table, area);
}

fn draw_table<'a, const N: usize>(
    frame: &mut Frame,
    block: Block,
    area: Rect,
    header: [&'static str; N],
    rows: impl Iterator<Item = Row<'a>>,
    widths: [Constraint; N],
    cursor: Option<usize>,
) {
    let table = Table::new(rows, widths)
        .header(Row::new(header).style(Style::new().fg(ACCENT).bold()))
        .row_highlight_style(Style::new().bg(SELECTED))
        .block(block);
    frame.render_stateful_widget(table, area, &mut TableState::new().with_selected(cursor));
}

fn draw_message(frame: &mut Frame, block: Block, area: Rect, message: &str) {
    let text = Paragraph::new(message.fg(MUTED)).wrap(Wrap { trim: true });
    frame.render_widget(text.block(block), area);
}

fn empty(app: &App, message: &'static str) -> &'static str {
    match app.selected_repo() {
        Some(repo) if repo.is_missing => {
            "リポジトリが見つかりません（名前と権限を確認してください）"
        }
        _ => message,
    }
}

fn pending(app: &App) -> &'static str {
    if app.repo.is_some() {
        "読み込み中…"
    } else {
        ""
    }
}

fn count<T>(items: Option<Vec<T>>) -> Option<usize> {
    items.map(|items| items.len())
}

fn panel(
    app: &App,
    kind: Panel,
    name: &'static str,
    count: Option<usize>,
    link: Option<Span<'static>>,
) -> Block<'static> {
    let color = if app.focus == kind { ACCENT } else { MUTED };
    let mut title = vec![format!(" {name} ").fg(color).bold()];
    if let Some(count) = count {
        title.push(format!("{count} ").fg(color));
    }
    title.extend(link);
    let filter = app.filter(kind);
    if !filter.is_empty() {
        title.push(format!("/{filter} ").fg(Color::Yellow));
    }
    bordered(color).title(Line::from(title))
}

fn bordered(color: Color) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
}

fn popup(area: Rect, width: u16, height: u16) -> Rect {
    area.centered(
        Constraint::Length(width.min(area.width)),
        Constraint::Length(height.min(area.height)),
    )
}

fn status_icon(status: Status) -> (&'static str, Color) {
    match status {
        Status::Failure => ("✗", Color::Red),
        Status::Waiting => ("!", Color::Yellow),
        Status::Running => ("●", Color::Yellow),
        Status::Queued => ("○", Color::Yellow),
        Status::Cancelled => ("⊘", MUTED),
        Status::Success => ("✓", Color::Green),
        Status::Skipped => ("-", MUTED),
    }
}

fn status_cell(status: Status) -> Cell<'static> {
    let (icon, color) = status_icon(status);
    Cell::from(icon.fg(color))
}

fn right<'a>(span: Span<'a>) -> Cell<'a> {
    Cell::from(Line::from(span).right_aligned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panels(width: u16, height: u16, focus: Panel) -> Vec<Panel> {
        let areas = layout(Rect::new(0, 0, width, height), focus);
        areas.into_iter().map(|(panel, _)| panel).collect()
    }

    #[test]
    fn layout_shows_as_many_panels_as_fit() {
        use Panel::{Pulls, Repos, Runs};
        assert_eq!(panels(170, 40, Repos), [Repos]);
        assert_eq!(panels(170, 40, Pulls), [Pulls, Runs]);
        assert_eq!(panels(45, 60, Runs), [Pulls, Runs]);
        assert_eq!(panels(120, 10, Pulls), [Pulls, Runs]);
        assert_eq!(panels(60, 10, Runs), [Runs]);
    }

    #[test]
    fn repository_without_ci_keeps_its_columns() {
        let repo = Repo {
            name: "me/dotfiles".into(),
            is_missing: false,
            url: String::new(),
            pushed_at: 0,
            open_pulls: 7,
            status: None,
            my_pulls: 0,
            my_status: None,
            review_requests: Vec::new(),
        };
        let mut app = App::new(vec![repo.name.clone()], None);
        app.on_update(crate::fetch::Update::Repos(crate::github::RepoList {
            repos: vec![repo],
            other_reviews: 0,
        }));
        let backend = ratatui::backend::TestBackend::new(60, 8);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| draw(frame, &mut app)).unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("│   dotfiles me"), "{screen}");
    }

    #[test]
    fn flow_breaks_only_between_groups() {
        let groups = ["あい", "cd", "ef"].map(|text| vec![Span::raw(text)]);
        let lines = flow(groups.to_vec(), 6);
        let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(lines, ["あいcd", "ef"]);
    }
}
