use std::{collections::HashMap, process::Stdio};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    fetch::{Request, RunsKey, Selection, Source, Update},
    github::RepoList,
    model::{Candidate, PullRequest, Repo, Run, Target},
    page::Page,
    time,
};

const PAGE: isize = 10;

/// `Repos`は全画面の一覧。選ぶと、1つのリポジトリの`Pulls`と`Runs`だけの画面に移る
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Repos,
    Pulls,
    Runs,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Quit,
    Refresh,
    /// 登録と解除を切り替える
    Toggle(String),
    Open(String),
    Copy(String),
}

/// 登録するリポジトリを探す画面
#[derive(Default)]
pub struct Finder {
    pub text: String,
    pub cursor: usize,
    /// GitHub全体から見つかったもの
    found: Vec<Candidate>,
}

/// 一覧の選択は、更新で並びが変わっても追えるよう、位置でなく名前や番号で持つ
pub struct App {
    pub focus: Panel,
    /// 登録したリポジトリ
    pub names: Vec<String>,
    /// 起動時に指定された、登録していないリポジトリ。終了するまで一覧に加える
    guest: Option<String>,
    pub repos: Option<Vec<Repo>>,
    pub other_reviews: usize,
    pub repo: Option<String>,
    pub pull: Option<u64>,
    pub run: Option<u64>,
    /// `Panel`の順の絞り込み
    pub filters: [String; 3],
    pub is_typing: bool,
    pub is_help_open: bool,
    /// CDまで完了したマージ済みPRも一覧に出す
    pub shows_completed: bool,
    /// 開いている詳細画面。末尾が表示中のもの
    pub pages: Vec<Page>,
    pub finder: Option<Finder>,
    pub failure: Option<(Source, String)>,
    pub notice: Option<String>,
    candidates: Vec<Candidate>,
    pulls: HashMap<String, Vec<PullRequest>>,
    runs: HashMap<RunsKey, Vec<Run>>,
    sent_selection: Option<Selection>,
    sent_target: Option<Target>,
    sent_find: Option<String>,
}

impl App {
    /// `opened`があれば、そのリポジトリを開いて始める。
    /// なければ一覧から始め、登録もなければ登録の画面を開く
    pub fn new(names: Vec<String>, opened: Option<String>) -> Self {
        // GitHubは大文字と小文字を区別しないので、登録した表記に揃える
        let registered = opened.as_ref().and_then(|opened| {
            let mut names = names.iter();
            names.find(|name| name.eq_ignore_ascii_case(opened))
        });
        let repo = registered.cloned().or_else(|| opened.clone());
        let is_empty = names.is_empty() && repo.is_none();
        Self {
            focus: if repo.is_some() {
                Panel::Pulls
            } else {
                Panel::Repos
            },
            finder: is_empty.then(Finder::default),
            repos: is_empty.then(Vec::new),
            guest: opened.filter(|_| registered.is_none()),
            names,
            other_reviews: 0,
            repo,
            pull: None,
            run: None,
            filters: Default::default(),
            is_typing: false,
            is_help_open: false,
            shows_completed: false,
            pages: Vec::new(),
            failure: None,
            notice: None,
            candidates: Vec::new(),
            pulls: HashMap::new(),
            runs: HashMap::new(),
            sent_selection: None,
            sent_target: None,
            sent_find: None,
        }
    }

    pub fn filter(&self, panel: Panel) -> &str {
        &self.filters[panel as usize]
    }

    pub fn visible_repos(&self) -> Option<Vec<&Repo>> {
        let filter = self.filter(Panel::Repos);
        let repos = self.repos.as_ref()?.iter();
        Some(
            repos
                .filter(|repo| matches(filter, &[&repo.name]))
                .collect(),
        )
    }

    /// 開いているリポジトリ。一覧を出している間は`None`で、PRと実行を取得しない
    pub fn open_repo(&self) -> Option<&str> {
        self.repo.as_deref().filter(|_| self.focus != Panel::Repos)
    }

    /// 一覧の中での位置（1から）と件数
    pub fn repo_position(&self) -> Option<(usize, usize)> {
        let repos = self.visible_repos()?;
        let index = repos
            .iter()
            .position(|repo| Some(&repo.name) == self.repo.as_ref())?;
        Some((index + 1, repos.len()))
    }

    pub fn selected_repo(&self) -> Option<&Repo> {
        let name = self.repo.as_ref()?;
        self.repos.as_ref()?.iter().find(|repo| repo.name == *name)
    }

    /// CDまで完了したので隠せるPR。見ている途中で消えないよう、選択中のものは除く
    fn is_done(&self, pull: &PullRequest) -> bool {
        let runs = self
            .repo
            .clone()
            .and_then(|repo| self.runs.get(&(repo, None)));
        Some(pull.key.number) != self.pull
            && pull.is_completed(runs.map_or(&[], Vec::as_slice), time::now())
    }

    pub fn completed_count(&self) -> usize {
        let pulls = self.repo.as_ref().and_then(|repo| self.pulls.get(repo));
        let pulls = pulls.into_iter().flatten();
        pulls.filter(|pull| self.is_done(pull)).count()
    }

    /// 自分のPR、自分へのレビュー依頼、その他、マージ済みの順。それぞれの中は新しい順
    pub fn visible_pulls(&self) -> Option<Vec<&PullRequest>> {
        let filter = self.filter(Panel::Pulls);
        let mut pulls: Vec<_> = self
            .pulls
            .get(self.repo.as_ref()?)?
            .iter()
            .filter(|pull| self.shows_completed || !self.is_done(pull))
            .filter(|pull| {
                let number = format!("#{}", pull.key.number);
                matches(
                    filter,
                    &[&pull.title, &pull.author, &pull.key.branch, &number],
                )
            })
            .collect();
        pulls.sort_by_key(|pull| match &pull.key.merge {
            Some(merge) => (true, false, false, -merge.at),
            None => (
                false,
                !pull.is_mine,
                !self.is_review_requested(pull),
                -pull.updated_at,
            ),
        });
        Some(pulls)
    }

    pub fn is_review_requested(&self, pull: &PullRequest) -> bool {
        self.selected_repo()
            .is_some_and(|repo| repo.review_requests.contains(&pull.key.number))
    }

    pub fn selected_pull(&self) -> Option<&PullRequest> {
        let pulls = self.pulls.get(self.repo.as_ref()?)?;
        pulls.iter().find(|pull| Some(pull.key.number) == self.pull)
    }

    /// PRを選んでいる間は、そのPRの実行だけ
    pub fn visible_runs(&self) -> Option<Vec<&Run>> {
        let filter = self.filter(Panel::Runs);
        let runs = self.runs.get(&(self.repo.clone()?, self.pull))?.iter();
        Some(
            runs.filter(|run| {
                let fields = [&run.workflow, &run.title, &run.branch, &run.actor];
                matches(filter, &fields.map(String::as_str))
            })
            .collect(),
        )
    }

    /// 自分が読めるリポジトリを先に、GitHub全体から見つかったものを後に並べる
    pub fn found(&self) -> Vec<&Candidate> {
        let Some(finder) = &self.finder else {
            return Vec::new();
        };
        let mut found: Vec<_> = self
            .candidates
            .iter()
            .filter(|candidate| matches(&finder.text, &[&candidate.name]))
            .collect();
        for candidate in &finder.found {
            if !found.iter().any(|other| other.name == candidate.name) {
                found.push(candidate);
            }
        }
        found
    }

    /// 状況を取得するリポジトリ
    pub fn watched(&self) -> Vec<String> {
        let guest = self.guest.iter().filter(|name| !self.names.contains(name));
        self.names.iter().chain(guest).cloned().collect()
    }

    pub fn on_names(&mut self, names: Vec<String>) {
        // 一度登録してから解除したものは、一覧に残さない
        self.guest.take_if(|guest| names.contains(guest));
        self.names = names;
        let watched = self.watched();
        if let Some(repos) = &mut self.repos {
            repos.retain(|repo| watched.contains(&repo.name));
        }
        self.keep_repo_visible();
    }

    pub fn has_visible_active_run(&self) -> bool {
        if let Some(page) = self.pages.last() {
            return page.is_active();
        }
        let runs = self.open_repo().and_then(|_| self.visible_runs());
        runs.is_some_and(|runs| runs.iter().any(|run| run.status.is_active()))
    }

    pub fn on_update(&mut self, update: Update) {
        let source = match update {
            Update::Repos(list) => {
                let RepoList {
                    mut repos,
                    other_reviews,
                } = list;
                // 取得中に登録を解除したものを戻さない
                let watched = self.watched();
                repos.retain(|repo| watched.contains(&repo.name));
                self.repos = Some(repos);
                self.other_reviews = other_reviews;
                self.keep_repo_visible();
                Source::Repos
            }
            Update::Pulls(repo, pulls) => {
                self.pulls.insert(repo, pulls);
                if self.selected_pull().is_none() {
                    self.pull = None;
                }
                Source::Pulls
            }
            Update::Runs(key, runs) => {
                self.runs.insert(key, runs);
                Source::Runs
            }
            Update::Detail(target, detail) => {
                if let Some(page) = self.pages.iter_mut().find(|page| page.target == target) {
                    page.on_detail(*detail);
                }
                Source::Detail
            }
            Update::Log(job, lines) => {
                if let Some(page) = self.pages.iter_mut().find(|page| page.log_job == Some(job)) {
                    page.log = Some(lines);
                }
                Source::Log
            }
            Update::Candidates(candidates) => {
                self.candidates.extend(candidates);
                Source::Candidates
            }
            Update::Found(text, candidates) => {
                if let Some(finder) = &mut self.finder
                    && finder.text == text
                {
                    finder.found = candidates;
                }
                Source::Search
            }
            Update::Failed(source, error) => {
                self.failure = Some((source, error.to_string()));
                return;
            }
        };
        if self
            .failure
            .as_ref()
            .is_some_and(|(failed, _)| *failed == source)
        {
            self.failure = None;
        }
    }

    /// 前回から変わった表示範囲を、取得側に伝える
    pub fn take_requests(&mut self) -> Vec<Request> {
        let mut requests = Vec::new();
        let selection = self
            .open_repo()
            .filter(|_| self.pages.is_empty())
            .map(|repo| Selection {
                repo: repo.to_owned(),
                pull: self.selected_pull().map(|pull| pull.key.clone()),
            });
        if selection != self.sent_selection {
            self.sent_selection.clone_from(&selection);
            requests.push(Request::Select(selection));
        }
        let target = self.pages.last().map(|page| page.target.clone());
        if target != self.sent_target {
            self.sent_target.clone_from(&target);
            requests.push(Request::OpenDetail(target));
        }
        if let Some(page) = self.pages.last_mut()
            && let Some((repo, job)) = page.take_log_request()
        {
            requests.push(Request::OpenLog(repo, job));
        }
        let text = self.finder.as_ref().map(|finder| finder.text.clone());
        if text != self.sent_find {
            self.sent_find.clone_from(&text);
            requests.push(Request::Find(text));
        }
        requests
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Command> {
        self.notice = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return (key.code == KeyCode::Char('c')).then_some(Command::Quit);
        }
        if self.is_typing {
            self.type_filter(key.code);
            return None;
        }
        if self.finder.is_some() {
            return self.on_finder_key(key.code);
        }
        if self.is_help_open {
            self.is_help_open = false;
            return None;
        }
        match key.code {
            KeyCode::Char('q') => return Some(Command::Quit),
            KeyCode::Char('r') => return Some(Command::Refresh),
            KeyCode::Char('o') => return self.selected_url().map(Command::Open),
            KeyCode::Char('y') => return self.selected_url().map(Command::Copy),
            KeyCode::Char('?') => self.is_help_open = true,
            _ if !self.pages.is_empty() => self.on_page_key(key.code),
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-PAGE),
            KeyCode::PageDown => self.move_cursor(PAGE),
            KeyCode::Home | KeyCode::Char('g') => self.move_cursor(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => self.move_cursor(isize::MAX),
            KeyCode::Char('/') => self.is_typing = true,
            KeyCode::Char('a') => self.finder = Some(Finder::default()),
            KeyCode::Char('D') if self.focus == Panel::Repos => {
                let name = self.repo.clone()?;
                if !self.names.contains(&name) {
                    self.notice = Some(format!("{name} は登録していません"));
                    return None;
                }
                self.notice = Some(format!(
                    "{name} の登録を解除しました（aキーで登録し直せます）"
                ));
                return Some(Command::Toggle(name));
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter(),
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => self.back(),
            _ if self.focus == Panel::Repos => {}
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Panel::Pulls => Panel::Runs,
                    _ => Panel::Pulls,
                };
            }
            KeyCode::Char('[') => self.switch_repo(-1),
            KeyCode::Char(']') => self.switch_repo(1),
            KeyCode::Backspace => self.select_pull(None),
            KeyCode::Char('m') => self.shows_completed = !self.shows_completed,
            _ => {}
        }
        None
    }

    fn on_page_key(&mut self, code: KeyCode) {
        let Some(page) = self.pages.last_mut() else {
            return;
        };
        match code {
            KeyCode::Up | KeyCode::Char('k') => page.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => page.move_cursor(1),
            KeyCode::Home | KeyCode::Char('g') => page.move_cursor(isize::MIN),
            KeyCode::End | KeyCode::Char('G') => page.move_cursor(isize::MAX),
            KeyCode::PageUp => page.scroll = page.scroll.saturating_sub(PAGE as usize),
            KeyCode::PageDown => page.scroll += PAGE as usize,
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(next) = page.enter() {
                    self.pages.push(next);
                }
            }
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => {
                self.pages.pop();
                let is_detail = |source| matches!(source, Source::Detail | Source::Log);
                self.failure.take_if(|(source, _)| is_detail(*source));
            }
            _ => {}
        }
    }

    fn on_finder_key(&mut self, code: KeyCode) -> Option<Command> {
        let count = self.found().len();
        let finder = self.finder.as_mut()?;
        let step = match code {
            KeyCode::Up => -1,
            KeyCode::Down => 1,
            KeyCode::PageUp => -PAGE,
            KeyCode::PageDown => PAGE,
            KeyCode::Enter => {
                let cursor = finder.cursor;
                let name = self.found().get(cursor)?.name.clone();
                return Some(Command::Toggle(name));
            }
            KeyCode::Esc => {
                self.finder = None;
                let is_finding = |source| matches!(source, Source::Search | Source::Candidates);
                self.failure.take_if(|(source, _)| is_finding(*source));
                return None;
            }
            KeyCode::Char(character) => {
                finder.text.push(character);
                0
            }
            KeyCode::Backspace => {
                finder.text.pop();
                0
            }
            _ => return None,
        };
        finder.cursor = match step {
            0 => 0,
            step => moved(Some(finder.cursor), step, count).unwrap_or(0),
        };
        if step == 0 {
            finder.found.clear();
        }
        None
    }

    fn type_filter(&mut self, code: KeyCode) {
        let filter = &mut self.filters[self.focus as usize];
        match code {
            KeyCode::Char(character) => filter.push(character),
            KeyCode::Backspace => {
                filter.pop();
            }
            KeyCode::Enter => self.is_typing = false,
            KeyCode::Esc => {
                filter.clear();
                self.is_typing = false;
            }
            _ => {}
        }
        if self.focus == Panel::Repos {
            self.keep_repo_visible();
        }
    }

    /// 一覧に戻らずに、前後のリポジトリへ移る。端まで行くと反対側に回る
    fn switch_repo(&mut self, step: isize) {
        let repos = self.visible_repos().unwrap_or_default();
        let Some((position, count)) = self.repo_position() else {
            return;
        };
        let next = (position as isize - 1 + step).rem_euclid(count as isize);
        let name = repos[next as usize].name.clone();
        self.select_repo(Some(name));
    }

    fn enter(&mut self) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        match self.focus {
            Panel::Repos => self.focus = Panel::Pulls,
            Panel::Pulls => match self.selected_pull() {
                Some(pull) => {
                    let title = format!("PR #{}", pull.key.number);
                    let target = Target::PullRequest {
                        repo,
                        number: pull.key.number,
                    };
                    self.pages.push(Page::new(target, title, pull.url.clone()));
                }
                None => self.move_cursor(1),
            },
            Panel::Runs => match self.selected_run() {
                Some(run) => self.pages.push(Page::for_run(repo, run)),
                None => self.move_cursor(1),
            },
        }
    }

    /// 絞り込みがあれば解除し、なければリポジトリ一覧へ戻る
    fn back(&mut self) {
        let filter = &mut self.filters[self.focus as usize];
        if !filter.is_empty() {
            filter.clear();
        } else if self.focus != Panel::Repos {
            self.focus = Panel::Repos;
            self.reset_detail();
        }
    }

    fn selected_run(&self) -> Option<&Run> {
        let runs = self.visible_runs()?;
        runs.into_iter().find(|run| Some(run.id) == self.run)
    }

    fn selected_url(&self) -> Option<String> {
        if let Some(page) = self.pages.last() {
            return Some(page.selected_url());
        }
        let repo = self.selected_repo()?;
        Some(match self.focus {
            Panel::Repos => repo.url.clone(),
            Panel::Pulls => match self.selected_pull() {
                Some(pull) => pull.url.clone(),
                None => format!("{}/pulls", repo.url),
            },
            Panel::Runs => match self.selected_run() {
                Some(run) => run.url.clone(),
                None => format!("{}/actions", repo.url),
            },
        })
    }

    fn move_cursor(&mut self, step: isize) {
        match self.focus {
            Panel::Repos => {
                let names: Vec<_> = self
                    .visible_repos()
                    .into_iter()
                    .flatten()
                    .map(|repo| repo.name.clone())
                    .collect();
                let current = names
                    .iter()
                    .position(|name| Some(name) == self.repo.as_ref());
                let next = moved(current, step, names.len());
                self.select_repo(next.map(|index| names[index].clone()));
            }
            Panel::Pulls => {
                let numbers: Vec<_> = self
                    .visible_pulls()
                    .into_iter()
                    .flatten()
                    .map(|pull| pull.key.number)
                    .collect();
                self.select_pull(moved_id(&numbers, self.pull, step));
            }
            Panel::Runs => {
                let ids: Vec<_> = self
                    .visible_runs()
                    .into_iter()
                    .flatten()
                    .map(|run| run.id)
                    .collect();
                self.run = moved_id(&ids, self.run, step);
            }
        }
    }

    fn select_repo(&mut self, name: Option<String>) {
        if self.repo != name {
            self.repo = name;
            self.reset_detail();
        }
    }

    fn reset_detail(&mut self) {
        self.filters[Panel::Pulls as usize].clear();
        self.filters[Panel::Runs as usize].clear();
        self.select_pull(None);
    }

    fn select_pull(&mut self, number: Option<u64>) {
        if self.pull != number {
            self.filters[Panel::Runs as usize].clear();
        }
        self.pull = number;
        self.run = None;
    }

    fn keep_repo_visible(&mut self) {
        let repos = self.visible_repos().unwrap_or_default();
        if !repos
            .iter()
            .any(|repo| Some(&repo.name) == self.repo.as_ref())
        {
            let first = repos.first().map(|repo| repo.name.clone());
            // 開いていたリポジトリがなくなったら、別のものを黙って開かずに一覧へ戻る
            self.focus = Panel::Repos;
            self.select_repo(first);
        }
    }
}

fn matches(filter: &str, fields: &[&str]) -> bool {
    let filter = filter.to_lowercase();
    fields
        .iter()
        .any(|field| field.to_lowercase().contains(&filter))
}

pub fn moved(current: Option<usize>, step: isize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match current {
        Some(current) => current.saturating_add_signed(step).min(last),
        None if step == isize::MAX => last,
        None => 0,
    })
}

fn moved_id(ids: &[u64], current: Option<u64>, step: isize) -> Option<u64> {
    let current = ids.iter().position(|id| Some(*id) == current);
    moved(current, step, ids.len()).map(|index| ids[index])
}

/// ブラウザで開く。画面を乱さないよう出力は捨て、終わるまで待って成否を返す
pub fn open_url(url: &str) -> bool {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let is_web = url.starts_with("https://") || url.starts_with("http://");
    is_web
        && std::process::Command::new(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Checks, Merge, PullKey};

    fn repo(name: &str) -> Repo {
        Repo {
            name: name.into(),
            is_missing: false,
            url: format!("https://github.com/{name}"),
            pushed_at: 0,
            open_pulls: 0,
            status: None,
            my_pulls: 0,
            my_status: None,
            review_requests: vec![3],
        }
    }

    fn pull(number: u64, is_mine: bool, merged_at: Option<i64>) -> PullRequest {
        PullRequest {
            key: PullKey {
                number,
                branch: format!("branch-{number}"),
                head_repo: None,
                head_sha: String::new(),
                created_at: 0,
                merge: merged_at.map(|at| Merge {
                    sha: "merge".into(),
                    at,
                }),
            },
            title: format!("title {number}"),
            url: format!("https://github.com/me/a/pull/{number}"),
            author: "alice".into(),
            is_mine,
            is_draft: false,
            is_conflicting: false,
            review: None,
            checks: Checks::default(),
            updated_at: 0,
        }
    }

    fn press(app: &mut App, codes: &[KeyCode]) -> Option<Command> {
        let mut command = None;
        for code in codes {
            command = app.on_key((*code).into());
        }
        command
    }

    fn app() -> App {
        let names = ["me/a", "me/b"].map(String::from);
        let mut app = App::new(names.to_vec(), None);
        app.on_update(Update::Repos(RepoList {
            repos: names.iter().map(|name| repo(name)).collect(),
            other_reviews: 0,
        }));
        let pulls = vec![
            pull(1, false, None),
            pull(2, false, Some(time::now())),
            pull(3, false, None),
            pull(4, true, None),
        ];
        app.on_update(Update::Pulls("me/a".into(), pulls));
        app.take_requests();
        app
    }

    fn selected_pull(requests: &[Request]) -> Option<u64> {
        match requests {
            [Request::Select(Some(selection))] => selection.pull.as_ref().map(|pull| pull.number),
            requests => panic!("{requests:?}"),
        }
    }

    #[test]
    fn pulls_are_ordered_by_what_i_should_do() {
        let app = app();
        let pulls = app.visible_pulls().unwrap();
        let numbers: Vec<_> = pulls.iter().map(|pull| pull.key.number).collect();
        assert_eq!(numbers, [4, 3, 1, 2]);
    }

    #[test]
    fn completed_pulls_are_hidden_unless_asked_or_selected() {
        let numbers = |app: &App| -> Vec<_> {
            let pulls = app.visible_pulls().unwrap();
            pulls.iter().map(|pull| pull.key.number).collect()
        };
        let mut app = app();
        press(&mut app, &[KeyCode::Enter]);
        let pulls = vec![pull(1, false, None), pull(2, false, Some(10))];
        app.on_update(Update::Pulls("me/a".into(), pulls));
        assert_eq!((numbers(&app), app.completed_count()), (vec![1], 1));
        press(&mut app, &[KeyCode::Char('m')]);
        assert_eq!(numbers(&app), [1, 2]);
        press(&mut app, &[KeyCode::End, KeyCode::Char('m')]);
        assert_eq!((app.pull, numbers(&app)), (Some(2), vec![1, 2]));
        press(&mut app, &[KeyCode::Backspace]);
        assert_eq!(numbers(&app), [1]);
    }

    #[test]
    fn runs_follow_the_selected_pull_until_it_is_cleared() {
        let mut app = app();
        press(&mut app, &[KeyCode::Enter]);
        assert_eq!(selected_pull(&app.take_requests()), None);
        press(&mut app, &[KeyCode::Down]);
        assert_eq!(selected_pull(&app.take_requests()), Some(4));
        press(&mut app, &[KeyCode::Tab, KeyCode::Backspace]);
        assert_eq!(selected_pull(&app.take_requests()), None);
        assert_eq!(app.focus, Panel::Runs);
    }

    #[test]
    fn escape_clears_the_filter_and_then_returns_to_the_list() {
        let mut app = app();
        let filter = [KeyCode::Char('/'), KeyCode::Char('4'), KeyCode::Enter];
        press(&mut app, &[KeyCode::Enter]);
        press(&mut app, &filter);
        press(&mut app, &[KeyCode::Down]);
        app.take_requests();
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!((app.focus, app.pull), (Panel::Pulls, Some(4)));
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!((app.focus, app.pull), (Panel::Repos, None));
        assert_eq!(app.take_requests(), [Request::Select(None)]);
    }

    #[test]
    fn brackets_switch_repositories_without_the_list() {
        let mut app = app();
        press(&mut app, &[KeyCode::Char(']')]);
        assert_eq!(app.open_repo(), None);
        press(&mut app, &[KeyCode::Enter, KeyCode::Tab]);
        for (key, name) in [(']', "me/b"), (']', "me/a"), ('[', "me/b")] {
            press(&mut app, &[KeyCode::Char(key)]);
            assert_eq!(app.open_repo(), Some(name));
        }
        assert_eq!(app.focus, Panel::Runs);
        app.on_names(vec!["me/a".into()]);
        assert_eq!(app.open_repo(), None);
    }

    #[test]
    fn opening_a_pull_pauses_the_lists() {
        let mut app = app();
        press(&mut app, &[KeyCode::Enter, KeyCode::Down]);
        app.take_requests();
        press(&mut app, &[KeyCode::Enter]);
        let target = Target::PullRequest {
            repo: "me/a".into(),
            number: 4,
        };
        assert_eq!(
            app.take_requests(),
            [Request::Select(None), Request::OpenDetail(Some(target))]
        );
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.pull, Some(4));
        assert!(app.pages.is_empty());
    }

    #[test]
    fn removed_repository_does_not_come_back() {
        let mut app = app();
        let command = press(&mut app, &[KeyCode::Char('D')]);
        assert_eq!(command, Some(Command::Toggle("me/a".into())));
        app.on_names(vec!["me/b".into()]);
        assert_eq!(app.repo.as_deref(), Some("me/b"));
        app.on_update(Update::Repos(RepoList {
            repos: vec![repo("me/a"), repo("me/b")],
            other_reviews: 0,
        }));
        assert_eq!(app.visible_repos().unwrap().len(), 1);
    }

    #[test]
    fn opened_repository_is_shown_without_registering_it() {
        let names = vec!["me/a".to_owned()];
        let mut app = App::new(names.clone(), Some("org/x".into()));
        assert_eq!(app.open_repo(), Some("org/x"));
        assert_eq!(selected_pull(&app.take_requests()), None);
        app.on_update(Update::Repos(RepoList {
            repos: vec![repo("me/a"), repo("org/x")],
            other_reviews: 0,
        }));
        assert_eq!(app.open_repo(), Some("org/x"));
        assert_eq!(app.names, names);
        let command = press(&mut app, &[KeyCode::Esc, KeyCode::Char('D')]);
        assert_eq!(command, None);
        // 登録してから解除すると、一覧からも消える
        app.on_names(vec!["me/a".into(), "org/x".into()]);
        app.on_names(names.clone());
        assert_eq!(app.watched(), names);
    }

    #[test]
    fn opened_repository_uses_the_registered_spelling() {
        let app = App::new(vec!["me/a".into()], Some("Me/A".into()));
        assert_eq!(app.open_repo(), Some("me/a"));
        assert_eq!(app.watched(), ["me/a"]);
    }

    #[test]
    fn typed_letters_filter_instead_of_acting() {
        let mut app = app();
        let command = press(&mut app, &[KeyCode::Char('/'), KeyCode::Char('b')]);
        assert_eq!(command, None);
        assert_eq!(app.repo.as_deref(), Some("me/b"));
        assert_eq!(press(&mut app, &[KeyCode::Char('q')]), None);
        press(&mut app, &[KeyCode::Esc]);
        assert_eq!(app.visible_repos().unwrap().len(), 2);
    }
}
