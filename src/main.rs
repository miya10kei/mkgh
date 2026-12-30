mod app;
mod fetch;
mod format;
mod github;
mod log;
mod model;
mod page;
mod registry;
mod time;
mod ui;

use std::{
    env,
    io::{IsTerminal, stdout},
    process::Command as Process,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use crossterm::{
    clipboard::CopyToClipboard,
    event::{Event as TermEvent, KeyEventKind},
    execute,
};
use ratatui::DefaultTerminal;
use signal_hook::{
    consts::{SIGHUP, SIGTERM},
    iterator::Signals,
};

use crate::{
    app::{App, Command},
    fetch::{Fetcher, Request, Update},
    github::Client,
    registry::Registry,
};

/// 経過時間の表示を進める間隔。実行中のものが見えている間だけ、毎秒進める
const TICK: Duration = Duration::from_secs(30);
const ACTIVE_TICK: Duration = Duration::from_secs(1);

const ZSH_COMPLETION: &str = include_str!("completion.zsh");

/// GitHubのPRとActionsの状況を1画面で見る軽量TUI
#[derive(Parser)]
#[command(
    version,
    args_conflicts_with_subcommands = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    action: Option<Action>,

    /// 最初に開くリポジトリ（owner/name）。登録していなくても開ける
    #[arg(value_name = "REPOSITORY", value_parser = repository)]
    repository: Option<String>,

    /// 更新間隔（秒、15以上）。実行中のものがある間は15秒
    #[arg(short, long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(15..))]
    interval: u64,
}

#[derive(Subcommand)]
enum Action {
    /// シェルの補完スクリプトを出力する
    Completion { shell: Shell },
}

#[derive(Clone, Copy, ValueEnum)]
enum Shell {
    Zsh,
}

fn repository(text: &str) -> Result<String, &'static str> {
    if registry::is_name(text) {
        Ok(text.into())
    } else {
        Err("owner/nameの形で指定してください")
    }
}

enum Event {
    Terminal(TermEvent),
    Update(Update),
    OpenFailed(String),
    Quit,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(Action::Completion { shell }) = cli.action {
        let Shell::Zsh = shell;
        print!("{ZSH_COMPLETION}");
        return Ok(());
    }
    if !stdout().is_terminal() {
        bail!("mkgh must run in a terminal");
    }
    let api_url = env::var("MKGH_API_URL").unwrap_or_else(|_| "https://api.github.com".into());
    let client = Client::new(api_url, &token()?);

    let registry = Registry::open()?;
    let app = App::new(registry.load()?, cli.repository);

    let (events_tx, events) = mpsc::channel();
    let (requests_tx, requests) = mpsc::channel();
    let updates = events_tx.clone();
    let interval = Duration::from_secs(cli.interval);
    let fetcher = Fetcher::new(client, app.watched(), interval, move |update| {
        let _ = updates.send(Event::Update(update));
    });
    thread::spawn(move || fetcher.run(requests));
    let mut signals = Signals::new([SIGTERM, SIGHUP])?;
    let quit = events_tx.clone();
    thread::spawn(move || signals.forever().next().map(|_| quit.send(Event::Quit)));

    let terminal = ratatui::init();
    let input = events_tx.clone();
    thread::spawn(move || {
        while let Ok(event) = crossterm::event::read() {
            if input.send(Event::Terminal(event)).is_err() {
                return;
            }
        }
        let _ = input.send(Event::Quit);
    });
    let result = run(terminal, app, &registry, &events, &events_tx, &requests_tx);
    ratatui::restore();
    result
}

fn run(
    mut terminal: DefaultTerminal,
    mut app: App,
    registry: &Registry,
    events: &Receiver<Event>,
    events_tx: &Sender<Event>,
    requests: &Sender<Request>,
) -> Result<()> {
    loop {
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        for request in app.take_requests() {
            requests.send(request)?;
        }
        let tick = if app.has_visible_active_run() {
            ACTIVE_TICK
        } else {
            TICK
        };
        let command = match events.recv_timeout(tick) {
            Ok(Event::Terminal(TermEvent::Key(key))) if key.kind != KeyEventKind::Release => {
                app.on_key(key)
            }
            Ok(Event::Terminal(_)) | Err(RecvTimeoutError::Timeout) => None,
            Ok(Event::Update(update)) => {
                app.on_update(update);
                None
            }
            Ok(Event::OpenFailed(url)) => {
                app.notice = Some(format!("ブラウザを開けません: {url}"));
                None
            }
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => Some(Command::Quit),
        };
        match command {
            None => {}
            Some(Command::Quit) => return Ok(()),
            Some(Command::Refresh) => requests.send(Request::Refresh)?,
            Some(Command::Toggle(name)) => match registry.toggle(&name) {
                Ok(names) => {
                    app.on_names(names);
                    requests.send(Request::Watch(app.watched()))?;
                }
                Err(error) => app.notice = Some(error.to_string()),
            },
            Some(Command::Copy(url)) => {
                execute!(stdout(), CopyToClipboard::to_clipboard_from(&url))?;
                app.notice = Some(format!("コピーしました: {url}"));
            }
            Some(Command::Open(url)) => {
                let events = events_tx.clone();
                thread::spawn(move || {
                    if !app::open_url(&url) {
                        let _ = events.send(Event::OpenFailed(url));
                    }
                });
            }
        }
    }
}

/// 環境変数、なければghのログイン情報を使う
fn token() -> Result<String> {
    let variable = ["GH_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|token| !token.is_empty());
    if let Some(token) = variable {
        return Ok(token);
    }
    const HINT: &str = "run `gh auth login` or set GH_TOKEN";
    let output = Process::new("gh")
        .args(["auth", "token"])
        .output()
        .context(HINT)?;
    let token = String::from_utf8(output.stdout)?.trim().to_owned();
    if token.is_empty() {
        bail!(HINT);
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn completion_covers_every_option_and_command() {
        let mut command = Cli::command();
        command.build();
        for option in command.get_opts() {
            let (short, long) = (option.get_short().unwrap(), option.get_long().unwrap());
            assert!(ZSH_COMPLETION.contains(&format!("{{-{short}")), "{short}");
            assert!(ZSH_COMPLETION.contains(&format!(",--{long}")), "{long}");
        }
        for action in command.get_subcommands() {
            let entry = format!("'{}:", action.get_name());
            assert!(ZSH_COMPLETION.contains(&entry), "{entry}");
        }
    }
}
