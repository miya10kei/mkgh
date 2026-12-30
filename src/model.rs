/// チェック・ジョブ・ワークフロー実行に共通の状態。並びは一覧での優先順
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Failure,
    Waiting,
    Running,
    Queued,
    Cancelled,
    Success,
    Skipped,
}

impl Status {
    /// RESTの小文字とGraphQLの大文字の両方を受け付ける
    pub fn parse(status: &str, conclusion: Option<&str>) -> Self {
        let state = conclusion.unwrap_or(status).to_ascii_lowercase();
        match state.as_str() {
            "success" | "completed" => Self::Success,
            "failure" | "error" | "timed_out" | "startup_failure" => Self::Failure,
            "action_required" | "waiting" => Self::Waiting,
            "in_progress" => Self::Running,
            "cancelled" | "stale" => Self::Cancelled,
            "neutral" | "skipped" => Self::Skipped,
            _ => Self::Queued,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Queued)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Review {
    Approved,
    ChangesRequested,
    Required,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    pub passed: u32,
    pub failed: u32,
    pub active: u32,
}

impl Checks {
    pub fn add(&mut self, status: Status, count: u32) {
        match status {
            Status::Success => self.passed += count,
            Status::Failure | Status::Cancelled => self.failed += count,
            Status::Waiting | Status::Running | Status::Queued => self.active += count,
            Status::Skipped => {}
        }
    }

    /// 実行しなかったチェックを除いた数
    pub fn total(self) -> u32 {
        self.passed + self.failed + self.active
    }

    pub fn status(self) -> Option<Status> {
        if self.failed > 0 {
            Some(Status::Failure)
        } else if self.active > 0 {
            Some(Status::Running)
        } else if self.passed > 0 {
            Some(Status::Success)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    /// 削除されたか、読む権限がない
    pub is_missing: bool,
    pub url: String,
    pub pushed_at: i64,
    pub open_pulls: u32,
    /// デフォルトブランチの最新コミットの状態
    pub status: Option<Status>,
    pub my_pulls: u32,
    /// 自分のPRのうち、最も急ぐ状態
    pub my_status: Option<Status>,
    /// 自分にレビューが依頼されているPRの番号
    pub review_requests: Vec<u64>,
}

/// 登録の候補
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub description: String,
    pub pushed_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub key: PullKey,
    pub title: String,
    pub url: String,
    pub author: String,
    pub is_mine: bool,
    pub is_draft: bool,
    pub is_conflicting: bool,
    pub review: Option<Review>,
    /// マージ済みなら、マージコミットのチェック
    pub checks: Checks,
    pub updated_at: i64,
}

impl PullRequest {
    /// マージされた時刻、マージ前なら更新された時刻
    pub fn last_event_at(&self) -> i64 {
        let merge = self.key.merge.as_ref();
        merge.map_or(self.updated_at, |merge| merge.at)
    }

    /// マージ後のCDまで終わり、追う必要がなくなったか。`runs`はリポジトリの最近の実行。
    /// 失敗・中止・承認待ちのものがあれば、終わったとみなさない
    pub fn is_completed(&self, runs: &[Run], now: i64) -> bool {
        // マージの直後は、CDがまだ始まっていないことがある
        let is_settled = self
            .key
            .merge
            .as_ref()
            .is_some_and(|merge| !merge.is_recent(now));
        // `pull_request`の`closed`で起動した実行は、マージコミットのチェックに含まれない
        let mut owned = runs.iter().filter(|run| self.key.owns(run));
        is_settled
            && self.checks.failed + self.checks.active == 0
            && owned.all(|run| matches!(run.status, Status::Success | Status::Skipped))
    }
}

/// PRと実行を紐付けるための情報
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullKey {
    pub number: u64,
    pub branch: String,
    /// ブランチがあるリポジトリ。フォークからのPRでは、PR先と異なる
    pub head_repo: Option<String>,
    pub head_sha: String,
    pub created_at: i64,
    pub merge: Option<Merge>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merge {
    pub sha: String,
    pub at: i64,
}

impl Merge {
    /// マージで起動する実行が、これから増えるかもしれないか
    pub fn is_recent(&self, now: i64) -> bool {
        now - self.at < 10 * 60
    }
}

impl PullKey {
    /// マージ前はPRのブランチの実行、マージ後はマージで起動した実行だけを、そのPRのものとする
    pub fn owns(&self, run: &Run) -> bool {
        // ブランチ名だけで判断すると、フォークや、同じ名前の過去のPRの実行が混ざる
        let is_same_branch = run.branch == self.branch && run.head_repo == self.head_repo;
        match &self.merge {
            None => {
                is_same_branch
                    && (run.created_at >= self.created_at || run.head_sha == self.head_sha)
            }
            // `pull_request`の`closed`で起動した実行は、マージコミットでなくPRのブランチに付く
            Some(merge) => {
                run.head_sha == merge.sha || (is_same_branch && run.created_at >= merge.at)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub id: u64,
    pub workflow: String,
    pub title: String,
    pub branch: String,
    pub head_repo: Option<String>,
    pub head_sha: String,
    pub event: String,
    pub actor: String,
    pub url: String,
    pub status: Status,
    pub created_at: i64,
    pub started_at: i64,
    pub updated_at: i64,
}

impl Run {
    /// 実行中なら現在まで、終わっていれば終了までの秒数
    pub fn elapsed(&self, now: i64) -> i64 {
        let end = if self.status.is_active() {
            now
        } else {
            self.updated_at
        };
        (end - self.started_at).max(0)
    }
}

/// 詳細を開く対象
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    PullRequest { repo: String, number: u64 },
    Run { repo: String, id: u64 },
}

pub enum Detail {
    PullRequest(PullDetail),
    Run(RunDetail),
}

pub struct PullDetail {
    pub pull: PullRequest,
    pub base: String,
    pub body: String,
    pub additions: u32,
    pub deletions: u32,
    /// レビューした人と、その結果。依頼中なら`Review::Required`
    pub reviews: Vec<(String, Review)>,
    pub checks: Vec<Check>,
    /// マージで起動した実行。マージ前は空
    pub merge_runs: Vec<Run>,
    pub files: Vec<File>,
    /// 取得しなかったものも含めた数
    pub file_count: u32,
}

pub struct RunDetail {
    pub run: Run,
    pub jobs: Vec<Job>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
}

impl Span {
    pub fn elapsed(self, now: i64) -> Option<i64> {
        Some((self.completed_at.unwrap_or(now) - self.started_at?).max(0))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub status: Status,
    pub span: Span,
    pub url: Option<String>,
}

impl Check {
    /// GitHub Actionsのチェックなら、実行とジョブのid
    pub fn job(&self) -> Option<(u64, u64)> {
        let (_, path) = self.url.as_ref()?.split_once("/actions/runs/")?;
        let (run, job) = path.split_once("/job/")?;
        let job = job.split(['?', '#', '/']).next()?;
        Some((run.parse().ok()?, job.parse().ok()?))
    }
}

pub struct File {
    pub path: String,
    pub change: char,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub name: String,
    pub status: Status,
    pub span: Span,
    pub url: Option<String>,
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub status: Status,
    pub span: Span,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_accepts_rest_and_graphql_spellings() {
        assert_eq!(Status::parse("completed", Some("failure")), Status::Failure);
        assert_eq!(
            Status::parse("COMPLETED", Some("TIMED_OUT")),
            Status::Failure
        );
        assert_eq!(Status::parse("in_progress", None), Status::Running);
        assert_eq!(Status::parse("EXPECTED", None), Status::Queued);
    }

    fn run(branch: &str, head_repo: &str, head_sha: &str, created_at: i64) -> Run {
        Run {
            id: 1,
            workflow: "CI".into(),
            title: String::new(),
            branch: branch.into(),
            head_repo: Some(head_repo.into()),
            head_sha: head_sha.into(),
            event: "push".into(),
            actor: "me".into(),
            url: String::new(),
            status: Status::Success,
            created_at,
            started_at: created_at,
            updated_at: created_at,
        }
    }

    fn key(merge: Option<Merge>) -> PullKey {
        PullKey {
            number: 1,
            branch: "fix".into(),
            head_repo: Some("me/app".into()),
            head_sha: "head".into(),
            created_at: 100,
            merge,
        }
    }

    #[test]
    fn open_pull_owns_runs_of_its_branch() {
        let key = key(None);
        assert!(key.owns(&run("fix", "me/app", "older", 150)));
        assert!(key.owns(&run("fix", "me/app", "head", 90)));
        assert!(!key.owns(&run("fix", "me/app", "previous-pull", 90)));
        assert!(!key.owns(&run("fix", "fork/app", "other", 150)));
        assert!(!key.owns(&run("main", "me/app", "other", 150)));
    }

    #[test]
    fn merged_pull_owns_only_runs_started_by_the_merge() {
        let key = key(Some(Merge {
            sha: "merge".into(),
            at: 200,
        }));
        assert!(key.owns(&run("main", "me/app", "merge", 201)));
        assert!(key.owns(&run("fix", "me/app", "head", 201)));
        assert!(!key.owns(&run("fix", "me/app", "head", 150)));
        assert!(!key.owns(&run("main", "me/app", "next", 201)));
    }

    #[test]
    fn check_finds_its_job_in_the_url() {
        let job = |url: &str| {
            let span = Span {
                started_at: None,
                completed_at: None,
            };
            Check {
                name: "test".into(),
                status: Status::Failure,
                span,
                url: Some(url.into()),
            }
            .job()
        };
        assert_eq!(
            job("https://github.com/me/app/actions/runs/12/job/34"),
            Some((12, 34))
        );
        assert_eq!(
            job("https://github.com/me/app/actions/runs/12/job/34?pr=5"),
            Some((12, 34))
        );
        assert_eq!(job("https://ci.example.com/builds/1"), None);
    }

    #[test]
    fn checks_report_the_most_urgent_state() {
        let mut checks = Checks::default();
        assert_eq!(checks.status(), None);
        checks.add(Status::Skipped, 3);
        assert_eq!(checks.status(), None);
        checks.add(Status::Success, 2);
        assert_eq!(checks.status(), Some(Status::Success));
        checks.add(Status::Queued, 1);
        assert_eq!(checks.status(), Some(Status::Running));
        checks.add(Status::Failure, 1);
        assert_eq!(checks.status(), Some(Status::Failure));
        assert_eq!(checks.total(), 4);
    }

    #[test]
    fn merged_pull_is_completed_after_every_run_succeeds() {
        const NOW: i64 = 10_000;
        let pull = |merged_at: i64, checks: Checks| PullRequest {
            key: PullKey {
                number: 1,
                branch: "topic".into(),
                head_repo: Some("me/a".into()),
                head_sha: "head".into(),
                created_at: 0,
                merge: Some(Merge {
                    sha: "merge".into(),
                    at: merged_at,
                }),
            },
            title: String::new(),
            url: String::new(),
            author: String::new(),
            is_mine: true,
            is_draft: false,
            is_conflicting: false,
            review: None,
            checks,
            updated_at: 0,
        };
        let checks = |status| {
            let mut checks = Checks::default();
            checks.add(status, 1);
            checks
        };
        let done = pull(100, checks(Status::Success));
        assert!(done.is_completed(&[], NOW));
        assert!(pull(100, Checks::default()).is_completed(&[], NOW));
        assert!(!pull(NOW - 60, checks(Status::Success)).is_completed(&[], NOW));
        for status in [Status::Failure, Status::Running, Status::Waiting] {
            assert!(!pull(100, checks(status)).is_completed(&[], NOW));
            let closed = Run {
                status,
                ..run("topic", "me/a", "head", 101)
            };
            assert!(!done.is_completed(&[closed], NOW));
        }
    }
}
