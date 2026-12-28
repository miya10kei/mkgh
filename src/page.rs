use std::collections::HashSet;

use crate::{
    app::moved,
    model::{Check, Detail, Run, RunDetail, Status, Target},
};

/// 詳細画面で選べる行。更新で並びが変わっても追えるよう、位置でなく中身で持つ
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// 折りたたんだ本文の開閉
    Body,
    /// まとめて表示した、成功したチェックの開閉
    PassedChecks,
    Check(String),
    Run(u64),
    /// ステップの開閉
    Job(u64),
    File(String),
}

/// PRまたは実行の詳細画面
pub struct Page {
    pub target: Target,
    pub title: String,
    url: String,
    pub detail: Option<Detail>,
    pub cursor: Option<Action>,
    /// 画面の先頭に出す行
    pub scroll: usize,
    /// カーソルが動いたので、見える位置まで画面を動かす
    pub is_cursor_moved: bool,
    /// 開いている項目
    pub opened: HashSet<Action>,
    /// 前回の描画に含まれていた、選べる行
    pub actions: Vec<Action>,
    /// ログを表示するジョブ
    pub log_job: Option<u64>,
    pub log: Option<Vec<String>>,
    is_log_requested: bool,
}

impl Page {
    pub fn new(target: Target, title: String, url: String) -> Self {
        Self {
            target,
            title,
            url,
            detail: None,
            cursor: None,
            scroll: 0,
            is_cursor_moved: false,
            opened: HashSet::new(),
            actions: Vec::new(),
            log_job: None,
            log: None,
            is_log_requested: false,
        }
    }

    pub fn for_run(repo: String, run: &Run) -> Self {
        let title = format!("Actions > {}", run.workflow);
        Self::new(Target::Run { repo, id: run.id }, title, run.url.clone())
    }

    /// チェックに対応するジョブを開いた状態の、実行の詳細
    fn for_check(repo: String, check: &Check) -> Option<Self> {
        let (id, job) = check.job()?;
        let title = format!("Actions > {}", check.name);
        let mut page = Self::new(Target::Run { repo, id }, title, check.url.clone()?);
        page.cursor = Some(Action::Job(job));
        Some(page)
    }

    pub fn repo(&self) -> &str {
        match &self.target {
            Target::PullRequest { repo, .. } | Target::Run { repo, .. } => repo,
        }
    }

    pub fn is_active(&self) -> bool {
        match &self.detail {
            None => false,
            Some(Detail::PullRequest(detail)) => {
                detail.checks.iter().any(|check| check.status.is_active())
                    || detail.merge_runs.iter().any(|run| run.status.is_active())
            }
            Some(Detail::Run(detail)) => detail.run.status.is_active(),
        }
    }

    pub fn on_detail(&mut self, detail: Detail) {
        if self.detail.is_none() {
            self.is_cursor_moved = true;
            match &detail {
                Detail::PullRequest(detail) => {
                    let first = detail.checks.first();
                    let failed = first.filter(|check| check.status == Status::Failure);
                    self.cursor = failed.map(|check| Action::Check(check.name.clone()));
                }
                Detail::Run(detail) => self.open_first_job(detail),
            }
        }
        if let Detail::Run(detail) = &detail
            && self.log_job.is_none()
        {
            let is_open = |id: &u64| self.opened.contains(&Action::Job(*id));
            self.log_job = failed_jobs(detail).find(is_open);
        }
        self.detail = Some(detail);
    }

    fn open_first_job(&mut self, detail: &RunDetail) {
        let is_known = |action: &Action| {
            let mut jobs = detail.jobs.iter();
            jobs.any(|job| *action == Action::Job(job.id))
        };
        let urgent = detail
            .jobs
            .first()
            .filter(|job| job.status < Status::Queued)
            .map(|job| Action::Job(job.id));
        self.cursor = self.cursor.take().filter(is_known).or(urgent);
        self.opened.extend(self.cursor.clone());
    }

    /// まだ頼んでいなければ、取得すべきログのリポジトリとジョブ
    pub fn take_log_request(&mut self) -> Option<(String, u64)> {
        let job = self.log_job.filter(|_| !self.is_log_requested)?;
        self.is_log_requested = true;
        Some((self.repo().into(), job))
    }

    pub fn cursor_index(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        self.actions.iter().position(|action| action == cursor)
    }

    pub fn move_cursor(&mut self, step: isize) {
        let next = moved(self.cursor_index(), step, self.actions.len());
        self.cursor = next.map(|index| self.actions[index].clone());
        self.is_cursor_moved = true;
        // 端への移動では、選べない行（先頭の見出しや末尾のログ）まで見せる
        if matches!(step, isize::MIN | isize::MAX) {
            self.scroll = if step == isize::MIN { 0 } else { usize::MAX };
            self.is_cursor_moved = false;
        }
    }

    /// 選択中の項目を開閉する。別の詳細に進むときは、その画面を返す
    pub fn enter(&mut self) -> Option<Page> {
        let action = self.cursor.clone()?;
        match (&action, &self.detail) {
            (Action::Check(name), Some(Detail::PullRequest(detail))) => {
                let check = detail.checks.iter().find(|check| check.name == *name)?;
                return Self::for_check(self.repo().into(), check);
            }
            (Action::Run(id), Some(Detail::PullRequest(detail))) => {
                let run = detail.merge_runs.iter().find(|run| run.id == *id)?;
                return Some(Self::for_run(self.repo().into(), run));
            }
            (Action::File(_), _) => return None,
            _ => {}
        }
        if self.opened.remove(&action) {
            return None;
        }
        if let (Action::Job(id), Some(Detail::Run(detail))) = (&action, &self.detail)
            && failed_jobs(detail).any(|failed| failed == *id)
            && self.log_job != Some(*id)
        {
            self.log_job = Some(*id);
            self.log = None;
            self.is_log_requested = false;
        }
        self.opened.insert(action);
        None
    }

    /// 選択中の項目のURL。なければ、この画面のもの
    pub fn selected_url(&self) -> String {
        let url = match (&self.cursor, &self.detail) {
            (Some(Action::Check(name)), Some(Detail::PullRequest(detail))) => {
                let check = detail.checks.iter().find(|check| check.name == *name);
                check.and_then(|check| check.url.clone())
            }
            (Some(Action::Run(id)), Some(Detail::PullRequest(detail))) => {
                let run = detail.merge_runs.iter().find(|run| run.id == *id);
                run.map(|run| run.url.clone())
            }
            (Some(Action::File(_)), _) => Some(format!("{}/files", self.url)),
            (Some(Action::Job(id)), Some(Detail::Run(detail))) => {
                let job = detail.jobs.iter().find(|job| job.id == *id);
                job.and_then(|job| job.url.clone())
            }
            _ => None,
        };
        url.unwrap_or_else(|| self.url.clone())
    }
}

fn failed_jobs(detail: &RunDetail) -> impl Iterator<Item = u64> {
    let jobs = detail.jobs.iter();
    jobs.filter(|job| job.status == Status::Failure)
        .map(|job| job.id)
}
