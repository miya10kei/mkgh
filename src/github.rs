use std::{
    collections::HashMap,
    fmt::{self, Display},
    io::BufReader,
    time::Duration,
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use ureq::{
    Agent, Body,
    config::RedirectAuthHeaders,
    http::Response,
    tls::{RootCerts, TlsConfig},
};

use crate::{
    log,
    model::{
        Candidate, Check, Checks, Detail, File, Job, Merge, PullDetail, PullKey, PullRequest, Repo,
        Review, Run, RunDetail, Span, Status, Step, Target,
    },
    registry::is_name,
    time,
};

const REPOS_QUERY: &str = include_str!("query/repos.graphql");
const CANDIDATES_QUERY: &str = include_str!("query/candidates.graphql");
const SEARCH_QUERY: &str = include_str!("query/search.graphql");
const PULLS_QUERY: &str = concat!(
    include_str!("query/pulls.graphql"),
    include_str!("query/pull_fragment.graphql")
);
const PULL_QUERY: &str = concat!(
    include_str!("query/pull.graphql"),
    include_str!("query/pull_fragment.graphql")
);
const TIMEOUT: Duration = Duration::from_secs(30);
/// 待ち時間を示さない制限に当たったとき、GitHubが求める最低限の待ち時間
const DEFAULT_BACKOFF: i64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// この時刻（UNIX時間）まで、すべてのリクエストを止める必要がある
    RateLimited(i64),
    Other(String),
}

impl Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::RateLimited(until) => {
                write!(
                    formatter,
                    "rate limited for {}s",
                    (until - time::now()).max(0)
                )
            }
            Self::Other(message) => formatter.write_str(message),
        }
    }
}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        Self::Other(error.to_string())
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RunsScope {
    All,
    Branch(String),
    Commit(String),
}

pub struct RepoList {
    pub repos: Vec<Repo>,
    /// 登録していないリポジトリでの、自分へのレビュー依頼の数
    pub other_reviews: usize,
}

pub struct CandidatePage {
    pub candidates: Vec<Candidate>,
    pub next: Option<String>,
}

pub struct Client {
    agent: Agent,
    api_url: String,
    authorization: String,
    /// 実行一覧の条件ごとの、ETagと前回の結果。変化がなければ304が返り、レート制限を消費しない
    runs: HashMap<(String, RunsScope), (String, Vec<Run>)>,
}

impl Client {
    pub fn new(api_url: String, token: &str) -> Self {
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent = Agent::config_builder()
            .http_status_as_error(false)
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .timeout_global(Some(TIMEOUT))
            .tls_config(tls)
            .user_agent(concat!("mkgh/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self {
            agent,
            api_url,
            authorization: format!("Bearer {token}"),
            runs: HashMap::new(),
        }
    }

    /// 登録したリポジトリの状況を、1回のリクエストで取得する
    pub fn repos(&self, names: &[String]) -> Result<RepoList> {
        let (mut parameters, mut fields) = (Vec::new(), String::new());
        let mut variables = json!({});
        for (index, name) in names.iter().enumerate() {
            let (owner, name) = split_name(name)?;
            parameters.push(format!("$o{index}: String!, $n{index}: String!"));
            fields += &format!(
                "  r{index}: repository(owner: $o{index}, name: $n{index}) {{ ...Repo }}\n"
            );
            variables[format!("o{index}")] = owner.into();
            variables[format!("n{index}")] = name.into();
        }
        let head = format!("query Repos({}) {{\n{fields}", parameters.join(", "));
        let query = REPOS_QUERY.replacen("query Repos {\n", &head, 1);
        let data: ReposData = self.graphql(&query, variables)?;
        Ok(data.into_list(names))
    }

    /// 自分のものと、所属する組織のリポジトリを、最近pushされた順に100件ずつ
    pub fn candidates(&self, cursor: Option<&str>) -> Result<CandidatePage> {
        let data: CandidatesData = self.graphql(CANDIDATES_QUERY, json!({ "cursor": cursor }))?;
        let page = data.viewer.repositories;
        Ok(CandidatePage {
            candidates: into_candidates(page.nodes),
            next: page
                .page_info
                .end_cursor
                .filter(|_| page.page_info.has_next_page),
        })
    }

    /// GitHub全体から探す
    pub fn search(&self, text: &str) -> Result<Vec<Candidate>> {
        let query = if is_name(text) {
            format!("repo:{text} fork:true")
        } else {
            format!("{text} in:name fork:true")
        };
        let data: SearchData = self.graphql(SEARCH_QUERY, json!({ "query": query }))?;
        Ok(into_candidates(data.search.nodes))
    }

    /// 開いているPRと、最近マージされたPR
    pub fn pulls(&self, repo: &str) -> Result<Vec<PullRequest>> {
        let (owner, name) = split_name(repo)?;
        let data: RepositoryData<PullsNode> =
            self.graphql(PULLS_QUERY, json!({ "owner": owner, "name": name }))?;
        let Some(node) = data.repository else {
            return Ok(Vec::new());
        };
        let nodes = node.open.nodes.into_iter().chain(node.merged.nodes);
        Ok(nodes.flatten().map(PullNode::into_pull).collect())
    }

    /// 新しい順の実行一覧。`pull`を渡すと、そのPRのものだけになる
    pub fn runs(&mut self, repo: &str, pull: Option<&PullKey>) -> Result<Vec<Run>> {
        let Some(pull) = pull else {
            return self.runs_in(repo, RunsScope::All);
        };
        let mut runs = self.runs_in(repo, RunsScope::Branch(pull.branch.clone()))?;
        if let Some(merge) = &pull.merge {
            runs.extend(self.runs_in(repo, RunsScope::Commit(merge.sha.clone()))?);
        }
        runs.retain(|run| pull.owns(run));
        runs.sort_by_key(|run| std::cmp::Reverse((run.created_at, run.id)));
        runs.dedup_by_key(|run| run.id);
        Ok(runs)
    }

    fn runs_in(&mut self, repo: &str, scope: RunsScope) -> Result<Vec<Run>> {
        let mut request = self
            .get(&format!("{}/repos/{repo}/actions/runs", self.api_url))
            .query("per_page", "30")
            .query("exclude_pull_requests", "true");
        match &scope {
            RunsScope::All => {}
            RunsScope::Branch(branch) => request = request.query("branch", branch),
            RunsScope::Commit(sha) => request = request.query("head_sha", sha),
        }
        let key = (repo.to_owned(), scope);
        if let Some((etag, _)) = self.runs.get(&key) {
            request = request.header("If-None-Match", etag);
        }
        let response = request.call()?;
        if response.status() == 304
            && let Some((_, runs)) = self.runs.get(&key)
        {
            return Ok(runs.clone());
        }
        let etag = header(&response, "etag").map(str::to_owned);
        let page: RunsPage = read(response)?;
        let runs: Vec<Run> = page
            .workflow_runs
            .into_iter()
            .map(RunNode::into_run)
            .collect();
        if let Some(etag) = etag {
            self.runs.insert(key, (etag, runs.clone()));
        }
        Ok(runs)
    }

    pub fn detail(&mut self, target: &Target) -> Result<Detail> {
        match target {
            Target::PullRequest { repo, number } => {
                self.pull(repo, *number).map(Detail::PullRequest)
            }
            Target::Run { repo, id } => self.run(repo, *id).map(Detail::Run),
        }
    }

    fn pull(&mut self, repo: &str, number: u64) -> Result<PullDetail> {
        let (owner, name) = split_name(repo)?;
        let variables = json!({ "owner": owner, "name": name, "number": number });
        let data: RepositoryData<PullDetailNode> = self.graphql(PULL_QUERY, variables)?;
        let node = data.repository.and_then(|node| node.pull_request);
        let mut detail = node
            .ok_or_else(|| Error::Other(format!("#{number} not found")))?
            .into_detail();
        if detail.pull.key.merge.is_some() {
            detail.merge_runs = self.runs(repo, Some(&detail.pull.key))?;
        }
        Ok(detail)
    }

    fn run(&self, repo: &str, id: u64) -> Result<RunDetail> {
        let url = format!("{}/repos/{repo}/actions/runs/{id}", self.api_url);
        let run: RunNode = read(self.get(&url).call()?)?;
        let request = self.get(&format!("{url}/jobs")).query("per_page", "100");
        let page: JobsPage = read(request.call()?)?;
        let mut jobs: Vec<Job> = page.jobs.into_iter().map(JobNode::into_job).collect();
        jobs.sort_by_key(|job| job.status);
        Ok(RunDetail {
            run: run.into_run(),
            jobs,
        })
    }

    /// 終わったジョブのログから、失敗した箇所までの末尾を取り出す
    pub fn log(&self, repo: &str, job: u64) -> Result<Vec<String>> {
        let url = format!("{}/repos/{repo}/actions/jobs/{job}/logs", self.api_url);
        let response = self.get(&url).call()?;
        if !response.status().is_success() {
            return Err(failure(response));
        }
        log::tail(BufReader::new(response.into_body().into_reader()))
            .map_err(|error| Error::Other(format!("could not read the log: {error}")))
    }

    fn get(&self, url: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        self.agent
            .get(url)
            .header("Authorization", &self.authorization)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
    }

    fn graphql<T: DeserializeOwned>(&self, query: &str, variables: Value) -> Result<T> {
        // GitHub Enterprise ServerのAPIは、RESTが/api/v3、GraphQLが/api/graphqlにある
        let base = self.api_url.strip_suffix("/v3").unwrap_or(&self.api_url);
        let body = json!({ "query": query, "variables": variables }).to_string();
        let response = self
            .agent
            .post(format!("{base}/graphql"))
            .header("Authorization", &self.authorization)
            .content_type("application/json")
            .send(body)?;
        let reset = rate_limit_reset(&response);
        let answer: GraphqlAnswer<T> = read(response)?;
        // 組織のSSOなどで一部だけ読めないときは、エラーと一緒に残りのデータが返る
        if let Some(data) = answer.data {
            return Ok(data);
        }
        let error = answer.errors.into_iter().flatten().next();
        Err(match error {
            Some(error) if error.kind.as_deref() == Some("RATE_LIMITED") => {
                Error::RateLimited(reset.unwrap_or_else(|| time::now() + DEFAULT_BACKOFF))
            }
            Some(error) => Error::Other(error.message),
            None => Error::Other("GitHub returned no data".into()),
        })
    }
}

fn split_name(repo: &str) -> Result<(&str, &str)> {
    repo.split_once('/')
        .ok_or_else(|| Error::Other(format!("invalid repository: {repo}")))
}

fn header<'a>(response: &'a Response<Body>, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}

fn rate_limit_reset(response: &Response<Body>) -> Option<i64> {
    if let Some(seconds) = header(response, "retry-after") {
        return Some(time::now() + seconds.parse().unwrap_or(DEFAULT_BACKOFF));
    }
    if header(response, "x-ratelimit-remaining") == Some("0") {
        return header(response, "x-ratelimit-reset")?.parse().ok();
    }
    None
}

fn read<T: DeserializeOwned>(response: Response<Body>) -> Result<T> {
    if response.status().is_success() {
        // 実行一覧は1件が数十KBあるため、全体をメモリに載せずに読む
        return serde_json::from_reader(BufReader::new(response.into_body().into_reader()))
            .map_err(|error| Error::Other(format!("unexpected response: {error}")));
    }
    Err(failure(response))
}

fn failure(response: Response<Body>) -> Error {
    let status = response.status();
    let reset = rate_limit_reset(&response);
    let message = serde_json::from_reader::<_, ErrorBody>(response.into_body().into_reader())
        .map(|body| body.message)
        .unwrap_or_default();
    let is_limited =
        matches!(status.as_u16(), 403 | 429) && (reset.is_some() || message.contains("rate limit"));
    if is_limited {
        let until = reset.unwrap_or_else(|| time::now() + DEFAULT_BACKOFF);
        return Error::RateLimited(until);
    }
    Error::Other(format!("HTTP {status}: {message}"))
}

#[derive(Deserialize)]
struct ErrorBody {
    message: String,
}

#[derive(Deserialize)]
struct GraphqlAnswer<T> {
    data: Option<T>,
    errors: Option<Vec<GraphqlError>>,
}

#[derive(Deserialize)]
struct GraphqlError {
    #[serde(rename = "type")]
    kind: Option<String>,
    message: String,
}

/// 読めない要素は`null`になる
#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
struct Total {
    #[serde(rename = "totalCount")]
    total_count: u32,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct ReposData {
    mine: Nodes<SearchNode>,
    review: Nodes<SearchNode>,
    /// `r0`、`r1`…の別名で取得した、登録したリポジトリ
    #[serde(flatten)]
    named: HashMap<String, Option<RepoNode>>,
}

impl ReposData {
    fn into_list(mut self, names: &[String]) -> RepoList {
        // 改名されたリポジトリも登録時の名前で扱い、検索結果との照合にだけ現在の名前を使う
        let mut repos: Vec<(String, Repo)> = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let node = self.named.remove(&format!("r{index}")).flatten();
            let current = node.as_ref().map(|node| node.name_with_owner.clone());
            repos.push((
                current.unwrap_or_default(),
                RepoNode::into_repo(node, name.clone()),
            ));
        }
        let mut other_reviews = 0;
        let find = |node: &SearchNode| {
            let name = &node.repository.name;
            repos.iter().position(|(current, _)| current == name)
        };
        let mine: Vec<_> = self.mine.nodes.into_iter().flatten().collect();
        let mine: Vec<_> = mine.into_iter().map(|node| (find(&node), node)).collect();
        let review: Vec<_> = self.review.nodes.into_iter().flatten().collect();
        let review: Vec<_> = review.into_iter().map(|node| (find(&node), node)).collect();
        for (index, node) in mine {
            if let Some(index) = index {
                let repo = &mut repos[index].1;
                let rollup = node.commits.and_then(Nodes::into_rollup);
                let statuses = [repo.my_status, rollup.map(State::into_status)];
                repo.my_pulls += 1;
                repo.my_status = statuses.into_iter().flatten().min();
            }
        }
        for (index, node) in review {
            match index {
                Some(index) => repos[index].1.review_requests.push(node.number),
                None => other_reviews += 1,
            }
        }
        let mut repos: Vec<Repo> = repos.into_iter().map(|(_, repo)| repo).collect();
        repos.sort_by_key(|repo| std::cmp::Reverse(repo.pushed_at));
        RepoList {
            repos,
            other_reviews,
        }
    }
}

#[derive(Deserialize)]
struct SearchNode {
    number: u64,
    repository: RepoName,
    commits: Option<Nodes<CommitNode<State>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoNode {
    name_with_owner: String,
    url: String,
    pushed_at: Option<String>,
    pull_requests: Total,
    default_branch_ref: Option<BranchNode>,
}

impl RepoNode {
    fn into_repo(node: Option<Self>, name: String) -> Repo {
        let mut repo = Repo {
            url: format!("https://github.com/{name}"),
            name,
            is_missing: node.is_none(),
            pushed_at: 0,
            open_pulls: 0,
            status: None,
            my_pulls: 0,
            my_status: None,
            review_requests: Vec::new(),
        };
        if let Some(node) = node {
            let target = node.default_branch_ref.and_then(|branch| branch.target);
            let rollup = target.and_then(|target| target.status_check_rollup);
            repo.url = node.url;
            repo.pushed_at = parse_time(node.pushed_at.as_deref()).unwrap_or(0);
            repo.open_pulls = node.pull_requests.total_count;
            repo.status = rollup.map(State::into_status);
        }
        repo
    }
}

#[derive(Deserialize)]
struct CandidatesData {
    viewer: ViewerNode,
}

#[derive(Deserialize)]
struct ViewerNode {
    repositories: CandidateNodes,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidateNodes {
    page_info: PageInfo,
    nodes: Vec<Option<CandidateNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct SearchData {
    search: Nodes<CandidateNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandidateNode {
    name_with_owner: String,
    description: Option<String>,
    pushed_at: Option<String>,
}

fn into_candidates(nodes: Vec<Option<CandidateNode>>) -> Vec<Candidate> {
    let nodes = nodes.into_iter().flatten();
    nodes
        .map(|node| Candidate {
            name: node.name_with_owner,
            description: node.description.unwrap_or_default(),
            pushed_at: parse_time(node.pushed_at.as_deref()).unwrap_or(0),
        })
        .collect()
}

#[derive(Deserialize)]
struct BranchNode {
    target: Option<Commit<State>>,
}

#[derive(Deserialize)]
struct CommitNode<R> {
    commit: Commit<R>,
}

#[derive(Deserialize)]
struct Commit<R> {
    #[serde(rename = "statusCheckRollup", default = "Option::default")]
    status_check_rollup: Option<R>,
}

#[derive(Deserialize)]
struct State {
    state: String,
}

impl State {
    /// チェック全体のまとめでは、実行中も待機中も`PENDING`になる
    fn into_status(self) -> Status {
        match Status::parse(&self.state, None) {
            Status::Queued => Status::Running,
            status => status,
        }
    }
}

impl<R> Nodes<CommitNode<R>> {
    fn into_rollup(self) -> Option<R> {
        let node = self.nodes.into_iter().flatten().next()?;
        node.commit.status_check_rollup
    }
}

#[derive(Deserialize)]
struct RepositoryData<T> {
    repository: Option<T>,
}

#[derive(Deserialize)]
struct PullsNode {
    open: Nodes<PullNode>,
    merged: Nodes<PullNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullNode {
    number: u64,
    title: String,
    url: String,
    is_draft: bool,
    mergeable: String,
    review_decision: Option<String>,
    created_at: String,
    updated_at: String,
    head_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<RepoName>,
    viewer_did_author: bool,
    author: Option<Login>,
    commits: Option<Nodes<CommitNode<Rollup<CountNodes>>>>,
    merged_at: Option<String>,
    merge_commit: Option<MergeCommit>,
}

#[derive(Deserialize)]
struct MergeCommit {
    oid: String,
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Option<Rollup<CountNodes>>,
}

#[derive(Deserialize)]
struct RepoName {
    /// GraphQLは`nameWithOwner`、RESTは`full_name`
    #[serde(rename = "nameWithOwner", alias = "full_name")]
    name: String,
}

#[derive(Deserialize)]
struct Rollup<T> {
    contexts: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CountNodes {
    check_run_counts_by_state: Option<Vec<Count>>,
    status_context_counts_by_state: Option<Vec<Count>>,
}

#[derive(Deserialize)]
struct Count {
    state: String,
    count: u32,
}

impl PullNode {
    fn into_pull(self) -> PullRequest {
        let mut checks = Checks::default();
        let merged_at = parse_time(self.merged_at.as_deref());
        let (sha, merge_rollup) = self
            .merge_commit
            .map(|commit| (commit.oid, commit.status_check_rollup))
            .unzip();
        let rollup = self.commits.and_then(Nodes::into_rollup);
        if let Some(rollup) = rollup.or(merge_rollup.flatten()) {
            let counts = rollup.contexts;
            let counts = [
                counts.check_run_counts_by_state,
                counts.status_context_counts_by_state,
            ];
            for count in counts.into_iter().flatten().flatten() {
                checks.add(Status::parse(&count.state, None), count.count);
            }
        }
        PullRequest {
            key: PullKey {
                number: self.number,
                branch: self.head_ref_name,
                head_repo: self.head_repository.map(|repo| repo.name),
                head_sha: self.head_ref_oid,
                created_at: time::parse(&self.created_at).unwrap_or(0),
                merge: sha.zip(merged_at).map(|(sha, at)| Merge { sha, at }),
            },
            title: self.title,
            url: self.url,
            author: login(self.author),
            is_mine: self.viewer_did_author,
            is_draft: self.is_draft,
            is_conflicting: self.mergeable == "CONFLICTING",
            review: match self.review_decision.as_deref() {
                Some("APPROVED") => Some(Review::Approved),
                Some("CHANGES_REQUESTED") => Some(Review::ChangesRequested),
                Some("REVIEW_REQUIRED") => Some(Review::Required),
                _ => None,
            },
            checks,
            updated_at: time::parse(&self.updated_at).unwrap_or(0),
        }
    }
}

/// 削除されたアカウントは、GitHubの画面と同じくghostとする
fn login(user: Option<Login>) -> String {
    user.map_or_else(|| "ghost".into(), |user| user.login)
}

#[derive(Deserialize)]
struct PullDetailNode {
    #[serde(rename = "pullRequest")]
    pull_request: Option<PullDetailFields>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullDetailFields {
    #[serde(flatten)]
    pull: PullNode,
    body: String,
    base_ref_name: String,
    additions: u32,
    deletions: u32,
    changed_files: u32,
    files: Option<Nodes<FileNode>>,
    latest_opinionated_reviews: Option<Nodes<ReviewNode>>,
    review_requests: Option<Nodes<ReviewRequestNode>>,
    head: Nodes<CommitNode<Rollup<Nodes<ContextNode>>>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileNode {
    path: String,
    additions: u32,
    deletions: u32,
    change_type: String,
}

#[derive(Deserialize)]
struct ReviewNode {
    state: String,
    author: Option<Login>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewRequestNode {
    requested_reviewer: Option<Login>,
}

impl PullDetailFields {
    fn into_detail(self) -> PullDetail {
        let reviews = self.latest_opinionated_reviews.map(|nodes| nodes.nodes);
        let reviews = reviews.into_iter().flatten().flatten().filter_map(|node| {
            let review = match node.state.as_str() {
                "APPROVED" => Review::Approved,
                "CHANGES_REQUESTED" => Review::ChangesRequested,
                _ => return None,
            };
            Some((login(node.author), review))
        });
        let requests = self.review_requests.map(|nodes| nodes.nodes);
        let requests = requests
            .into_iter()
            .flatten()
            .flatten()
            .map(|node| (login(node.requested_reviewer), Review::Required));
        let contexts = self.head.into_rollup().map(|rollup| rollup.contexts.nodes);
        let contexts = contexts.into_iter().flatten().flatten();
        let mut checks: Vec<Check> = contexts.map(ContextNode::into_check).collect();
        checks.sort_by_key(|check| check.status);
        let files = self.files.map(|nodes| nodes.nodes);
        PullDetail {
            pull: self.pull.into_pull(),
            base: self.base_ref_name,
            body: self.body,
            additions: self.additions,
            deletions: self.deletions,
            reviews: reviews.chain(requests).collect(),
            checks,
            merge_runs: Vec::new(),
            files: files
                .into_iter()
                .flatten()
                .flatten()
                .map(|node| File {
                    path: node.path,
                    // `ADDED`や`MODIFIED`を、gitと同じ1文字にする
                    change: node.change_type.chars().next().unwrap_or('M'),
                    additions: node.additions,
                    deletions: node.deletions,
                })
                .collect(),
            file_count: self.changed_files,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ContextNode {
    #[serde(rename_all = "camelCase")]
    CheckRun {
        name: String,
        status: String,
        conclusion: Option<String>,
        started_at: Option<String>,
        completed_at: Option<String>,
        details_url: Option<String>,
        check_suite: Option<CheckSuite>,
    },
    #[serde(rename_all = "camelCase")]
    StatusContext {
        context: String,
        state: String,
        target_url: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckSuite {
    workflow_run: Option<WorkflowRun>,
}

#[derive(Deserialize)]
struct WorkflowRun {
    workflow: Workflow,
}

#[derive(Deserialize)]
struct Workflow {
    name: String,
}

impl ContextNode {
    fn into_check(self) -> Check {
        match self {
            Self::CheckRun {
                name,
                status,
                conclusion,
                started_at,
                completed_at,
                details_url,
                check_suite,
            } => {
                let run = check_suite.and_then(|suite| suite.workflow_run);
                Check {
                    name: match run {
                        Some(run) => format!("{} / {name}", run.workflow.name),
                        None => name,
                    },
                    status: Status::parse(&status, conclusion.as_deref()),
                    span: parse_span(started_at, completed_at),
                    url: details_url,
                }
            }
            Self::StatusContext {
                context,
                state,
                target_url,
            } => Check {
                name: context,
                status: Status::parse(&state, None),
                span: parse_span(None, None),
                url: target_url,
            },
        }
    }
}

#[derive(Deserialize)]
struct RunsPage {
    workflow_runs: Vec<RunNode>,
}

#[derive(Deserialize)]
struct RunNode {
    id: u64,
    name: Option<String>,
    display_title: Option<String>,
    head_branch: Option<String>,
    head_repository: Option<RepoName>,
    head_sha: String,
    event: String,
    status: Option<String>,
    conclusion: Option<String>,
    html_url: String,
    created_at: String,
    run_started_at: Option<String>,
    updated_at: String,
    actor: Option<Login>,
}

impl RunNode {
    fn into_run(self) -> Run {
        let created_at = time::parse(&self.created_at).unwrap_or(0);
        Run {
            id: self.id,
            workflow: self.name.unwrap_or_default(),
            title: self.display_title.unwrap_or_default(),
            branch: self.head_branch.unwrap_or_default(),
            head_repo: self.head_repository.map(|repo| repo.name),
            head_sha: self.head_sha,
            event: self.event,
            actor: login(self.actor),
            url: self.html_url,
            status: Status::parse(
                self.status.as_deref().unwrap_or_default(),
                self.conclusion.as_deref(),
            ),
            created_at,
            started_at: parse_time(self.run_started_at.as_deref()).unwrap_or(created_at),
            updated_at: time::parse(&self.updated_at).unwrap_or(0),
        }
    }
}

#[derive(Deserialize)]
struct JobsPage {
    jobs: Vec<JobNode>,
}

#[derive(Deserialize)]
struct JobNode {
    id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    html_url: Option<String>,
    steps: Option<Vec<StepNode>>,
}

#[derive(Deserialize)]
struct StepNode {
    name: String,
    status: String,
    conclusion: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
}

impl JobNode {
    fn into_job(self) -> Job {
        let steps = self.steps.into_iter().flatten();
        Job {
            id: self.id,
            name: self.name,
            status: Status::parse(&self.status, self.conclusion.as_deref()),
            span: parse_span(self.started_at, self.completed_at),
            url: self.html_url,
            steps: steps
                .map(|step| Step {
                    name: step.name,
                    status: Status::parse(&step.status, step.conclusion.as_deref()),
                    span: parse_span(step.started_at, step.completed_at),
                })
                .collect(),
        }
    }
}

fn parse_span(started_at: Option<String>, completed_at: Option<String>) -> Span {
    Span {
        started_at: parse_time(started_at.as_deref()),
        completed_at: parse_time(completed_at.as_deref()),
    }
}

fn parse_time(text: Option<&str>) -> Option<i64> {
    time::parse(text?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_json(name: &str, pushed_at: &str) -> Value {
        json!({
            "nameWithOwner": name,
            "url": format!("https://github.com/{name}"),
            "pushedAt": pushed_at,
            "pullRequests": { "totalCount": 3 },
            "defaultBranchRef": { "target": { "statusCheckRollup": { "state": "PENDING" } } },
        })
    }

    fn commits(state: &str) -> Value {
        json!({ "nodes": [{ "commit": { "statusCheckRollup": { "state": state } } }] })
    }

    #[test]
    fn repos_count_my_pulls_and_review_requests() {
        let names = ["me/old", "org/new", "me/gone"].map(String::from);
        let new = json!({ "nameWithOwner": "org/renamed" });
        let old = json!({ "nameWithOwner": "me/old" });
        let data: ReposData = serde_json::from_value(json!({
            "mine": { "nodes": [
                { "number": 1, "repository": old, "commits": commits("SUCCESS") },
                { "number": 2, "repository": old, "commits": commits("FAILURE") },
            ] },
            "review": { "nodes": [
                { "number": 7, "repository": new },
                { "number": 8, "repository": { "nameWithOwner": "org/unregistered" } },
                null,
            ] },
            "r0": repo_json("me/old", "2026-01-01T00:00:00Z"),
            "r1": repo_json("org/renamed", "2026-02-01T00:00:00Z"),
            "r2": null,
        }))
        .unwrap();
        let list = data.into_list(&names);
        let [new, old, gone] = &list.repos[..] else {
            panic!("{:?}", list.repos);
        };

        assert_eq!(new.name, "org/new");
        assert_eq!(new.review_requests, [7]);
        assert_eq!(new.status, Some(Status::Running));
        assert_eq!((old.my_pulls, old.my_status), (2, Some(Status::Failure)));
        assert!(gone.is_missing);
        assert_eq!(list.other_reviews, 1);
    }

    #[test]
    fn checks_accept_both_kinds_of_context() {
        let nodes: Nodes<ContextNode> = serde_json::from_value(json!({ "nodes": [
            {
                "name": "build", "status": "IN_PROGRESS", "conclusion": null,
                "startedAt": "2026-01-01T00:00:00Z", "completedAt": null, "detailsUrl": null,
                "checkSuite": { "workflowRun": { "workflow": { "name": "CI" } } },
            },
            { "context": "external", "state": "ERROR", "targetUrl": null },
        ] }))
        .unwrap();
        let checks: Vec<Check> = nodes
            .nodes
            .into_iter()
            .flatten()
            .map(ContextNode::into_check)
            .collect();

        assert_eq!(checks[0].name, "CI / build");
        assert_eq!(checks[0].status, Status::Running);
        assert_eq!(checks[1].status, Status::Failure);
    }
}
