use std::{
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use crate::{
    github::{CandidatePage, Client, Error, RepoList},
    model::{Candidate, Detail, PullKey, PullRequest, Run, Target},
    time,
};

/// 実行中のものがある間の更新間隔
const ACTIVE_INTERVAL: Duration = Duration::from_secs(15);
/// カーソルが通り過ぎただけのリポジトリやPRを取得しないための待ち時間
const SETTLE_TIME: Duration = Duration::from_millis(250);

/// 入力が落ち着くまで検索しないための待ち時間
const TYPING_TIME: Duration = Duration::from_millis(400);
/// マージ直後は、CDが始まるのを見逃さないよう、実行がなくても短い間隔で更新する
const AFTER_MERGE_SECS: i64 = 10 * 60;

/// 画面に表示中の範囲。これだけを定期的に取得する
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub repo: String,
    pub pull: Option<PullKey>,
}

pub type RunsKey = (String, Option<u64>);

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Select(Option<Selection>),
    OpenDetail(Option<Target>),
    /// リポジトリとジョブのid。ログは大きいため、1回だけ取得する
    OpenLog(String, u64),
    /// 登録したリポジトリが変わった
    Watch(Vec<String>),
    /// 登録の候補を集める。文字列があれば、GitHub全体からも探す
    Find(Option<String>),
    Refresh,
}

pub enum Update {
    Repos(RepoList),
    Pulls(String, Vec<PullRequest>),
    Runs(RunsKey, Vec<Run>),
    Detail(Target, Box<Detail>),
    Log(u64, Vec<String>),
    Candidates(Vec<Candidate>),
    Found(String, Vec<Candidate>),
    Failed(Source, Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Detail,
    Log,
    Runs,
    Pulls,
    Search,
    Candidates,
    Repos,
}

/// 先頭ほど、画面の操作への応答として急ぐ
const SOURCES: [Source; 7] = [
    Source::Detail,
    Source::Log,
    Source::Runs,
    Source::Pulls,
    Source::Search,
    Source::Candidates,
    Source::Repos,
];

pub struct Fetcher<F> {
    client: Client,
    names: Vec<String>,
    interval: Duration,
    selection: Option<Selection>,
    target: Option<Target>,
    log: Option<(String, u64)>,
    /// `SOURCES`の順の、次に取得する時刻
    due: [Instant; SOURCES.len()],
    search: Option<String>,
    is_finding: bool,
    /// 候補の続きの位置。すべて集めたら`None`
    candidates: Option<Option<String>>,
    limited_until: Option<Instant>,
    send: F,
}

impl<F: Fn(Update)> Fetcher<F> {
    pub fn new(client: Client, names: Vec<String>, interval: Duration, send: F) -> Self {
        Self {
            client,
            names,
            interval,
            selection: None,
            target: None,
            log: None,
            due: [Instant::now(); SOURCES.len()],
            search: None,
            is_finding: false,
            candidates: Some(None),
            limited_until: None,
            send,
        }
    }

    /// 同時接続を避けるGitHubの指針に従い、1つずつ取得する
    pub fn run(mut self, requests: Receiver<Request>) {
        loop {
            while let Ok(request) = requests.try_recv() {
                self.accept(request);
            }
            let now = Instant::now();
            let due = self
                .wanted()
                .find(|source| self.due[*source as usize] <= now);
            if let Some(source) = due {
                self.fetch(source);
                continue;
            }
            let next = self.wanted().map(|source| self.due[source as usize]).min();
            let wait = next.map_or(self.interval, |next| next - now);
            match requests.recv_timeout(wait) {
                Ok(request) => self.accept(request),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn wanted(&self) -> impl Iterator<Item = Source> + '_ {
        SOURCES.into_iter().filter(|source| match source {
            Source::Detail => self.target.is_some(),
            Source::Log => self.log.is_some(),
            Source::Runs | Source::Pulls => self.selection.is_some(),
            Source::Search => self.search.is_some(),
            Source::Candidates => self.is_finding && self.candidates.is_some(),
            Source::Repos => !self.names.is_empty(),
        })
    }

    fn accept(&mut self, request: Request) {
        let now = Instant::now();
        match request {
            Request::Select(selection) => {
                let repo = |selection: &Option<Selection>| {
                    selection.as_ref().map(|selection| selection.repo.clone())
                };
                if repo(&self.selection) != repo(&selection) {
                    self.schedule(Source::Pulls, now + SETTLE_TIME);
                }
                self.schedule(Source::Runs, now + SETTLE_TIME);
                self.selection = selection;
            }
            Request::OpenDetail(target) => {
                self.target = target;
                self.schedule(Source::Detail, now);
            }
            Request::OpenLog(repo, job) => {
                self.log = Some((repo, job));
                self.schedule(Source::Log, now);
            }
            Request::Watch(names) => {
                self.names = names;
                self.schedule(Source::Repos, now);
            }
            Request::Find(text) => {
                self.is_finding = text.is_some();
                self.search = text.filter(|text| !text.is_empty());
                self.schedule(Source::Search, now + TYPING_TIME);
            }
            Request::Refresh => {
                for source in SOURCES {
                    self.schedule(source, now);
                }
            }
        }
    }

    fn schedule(&mut self, source: Source, at: Instant) {
        // 制限中は、操作があっても解除まで取得しない
        let limited_until = self.limited_until.unwrap_or(at);
        self.due[source as usize] = at.max(limited_until);
    }

    fn fetch(&mut self, source: Source) {
        let active = self.interval.min(ACTIVE_INTERVAL);
        let mut interval = self.interval;
        let result = match (source, &self.selection, &self.target) {
            (Source::Repos, ..) => self.client.repos(&self.names).map(Update::Repos),
            (Source::Candidates, ..) => {
                let cursor = self.candidates.clone().flatten();
                self.client.candidates(cursor.as_deref()).map(
                    |CandidatePage { candidates, next }| {
                        interval = Duration::ZERO;
                        self.candidates = next.map(Some);
                        Update::Candidates(candidates)
                    },
                )
            }
            (Source::Search, ..) => {
                let text = self.search.take().unwrap_or_default();
                let found = self.client.search(&text);
                found.map(|candidates| Update::Found(text, candidates))
            }
            (Source::Pulls, Some(selection), _) => {
                self.client.pulls(&selection.repo).map(|pulls| {
                    if pulls.iter().any(|pull| pull.checks.active > 0) {
                        interval = active;
                    }
                    Update::Pulls(selection.repo.clone(), pulls)
                })
            }
            (Source::Runs, Some(Selection { repo, pull }), _) => {
                self.client.runs(repo, pull.as_ref()).map(|runs| {
                    let is_just_merged = pull.as_ref().is_some_and(is_just_merged);
                    if is_just_merged || runs.iter().any(|run| run.status.is_active()) {
                        interval = active;
                    }
                    let number = pull.as_ref().map(|pull| pull.number);
                    Update::Runs((repo.clone(), number), runs)
                })
            }
            (Source::Detail, _, Some(target)) => self.client.detail(target).map(|detail| {
                if is_active(&detail) {
                    interval = active;
                }
                Update::Detail(target.clone(), Box::new(detail))
            }),
            (Source::Log, ..) => {
                let Some((repo, job)) = self.log.take() else {
                    return;
                };
                let lines = self.client.log(&repo, job);
                lines.map(|lines| Update::Log(job, lines))
            }
            _ => return,
        };
        let now = Instant::now();
        if let Err(Error::RateLimited(until)) = &result {
            let wait = Duration::from_secs((until - time::now()).max(1) as u64);
            self.limited_until = Some(now + wait);
            for other in SOURCES {
                self.schedule(other, self.due[other as usize]);
            }
        }
        self.schedule(source, now + interval);
        (self.send)(result.unwrap_or_else(|error| Update::Failed(source, error)));
    }
}

fn is_just_merged(pull: &PullKey) -> bool {
    let merge = pull.merge.as_ref();
    merge.is_some_and(|merge| time::now() - merge.at < AFTER_MERGE_SECS)
}

fn is_active(detail: &Detail) -> bool {
    match detail {
        Detail::PullRequest(detail) => {
            is_just_merged(&detail.pull.key)
                || detail.checks.iter().any(|check| check.status.is_active())
                || detail.merge_runs.iter().any(|run| run.status.is_active())
        }
        Detail::Run(detail) => detail.run.status.is_active(),
    }
}
