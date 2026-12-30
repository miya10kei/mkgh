# mkgh

GitHubのPRとActionsの状況を1画面で見る、軽量なTUI。
登録したリポジトリの一覧から1つ選ぶと、そのPRとActionsの実行が画面全体に並ぶ。

![リポジトリの一覧画面](docs/repos.png)

![PRとActionsの画面](docs/list.png)

## 特徴

- **リポジトリ一覧**: デフォルトブランチのCI、開いているPR・自分のPR・自分へのレビュー依頼の数を表示する。`a`でGitHub上のリポジトリを探して登録する
- **リポジトリの切り替え**: PRとActionsの画面では、`[` `]`で一覧に戻らずに前後のリポジトリへ移れる
- **PRとActionsの連動**: PRを選ぶと、Actionsの一覧がそのPRの実行だけになる。`Backspace`で選択を外すと、リポジトリの全実行に戻る
- **マージ後のCD**: 最近マージしたPRも表示し、選ぶとマージで起動したデプロイなどの実行を追える。すべて成功して完了したPRは一覧から消える（`m`で表示）
- **詳細画面**: PRは本文・レビュー・チェック・変更ファイル、Actionsはジョブ・ステップ・失敗ログの末尾を表示する。失敗したチェックで`Enter`を押すと、そのジョブのログまで進める
- **ペインの形への対応**: PRとActionsを縦に積み、高さが足りなければ横に並べる。幅が狭いときは1件を2行で表示し、どちらも足りないときは`Tab`で切り替える

| 縦長のPRとActions | 縦長の詳細 |
| --- | --- |
| ![縦長のペインのPRとActions](docs/tall-list.png) | ![縦長のペインの詳細](docs/tall-detail.png) |

閲覧専用で、GitHub上のものは変更しない。

![mkghの詳細画面](docs/detail.png)

## インストール

[mise](https://mise.jdx.dev/)で入れる。対応環境はLinux（x86_64・arm64）とmacOS（arm64）。

```sh
mise use -g github:miya10kei/mkgh
```

miseは、公開から一定時間（`minimum_release_age`）が過ぎるまで新しい版を選ばない。公開直後に使う場合は、mkghだけ対象から外す。

```sh
mise use -g 'github:miya10kei/mkgh[minimum_release_age=0s]'
```

ソースからビルドするには、Rust 1.98以降とCコンパイラが必要。

```sh
cargo install --locked --git https://github.com/miya10kei/mkgh
```

## 使い方

```sh
gh auth login   # 未ログインの場合だけ
mkgh            # リポジトリの一覧から始める
mkgh owner/name # そのリポジトリのPRとActionsを開いて始める
```

登録していないリポジトリを指定すると、登録はせず、終了するまで一覧に加える。

| オプション | 内容 |
| --- | --- |
| `-i, --interval <秒>` | 更新間隔（既定は60、15以上）。実行中のものがある間は15秒 |
| `-V, --version` | 版を表示する |
| `-h, --help` | オプションの一覧を表示する |

### 補完（zsh）

`.zshrc`の`compinit`より後に、次の行を加える。オプションと、登録したリポジトリの名前を`Tab`で補完できる。

```sh
source <(mkgh completion zsh)
```

### 認証

環境変数の`GH_TOKEN`、`GITHUB_TOKEN`、[GitHub CLI](https://cli.github.com/)のログインの順に使う。トークンは保存しない。

- 非公開リポジトリには`repo`、チームへのレビュー依頼の表示には`read:org`のスコープが必要。どちらも`gh auth login`の既定に含まれる
- SAML SSOを使うOrganizationでは、トークンをそのOrganizationに対して承認する必要がある

### 登録したリポジトリ

`~/.config/mkgh/repos`（`XDG_CONFIG_HOME`に従う）に、`owner/name`を1行に1つずつ保存する。直接編集してもよい（次の起動から反映）。

## キー操作

| キー | 動作 |
| --- | --- |
| `↑` `↓` `j` `k` / `g` `G` | 移動 / 先頭・末尾へ |
| `Enter` `→` | リポジトリや詳細を開く、項目の開閉 |
| `Esc` `←` | 1つ前の画面に戻る（絞り込み中は先に解除） |
| `[` `]` | 前後のリポジトリへ切り替え |
| `Tab` | PRとActionsの切り替え |
| `Backspace` | PRの選択を解除して、全実行を表示 |
| `a` / `D` | リポジトリの登録 / 解除 |
| `m` | CDまで完了したマージ済みPRの表示を切り替え |
| `/` | 絞り込み |
| `o` / `y` | ブラウザで開く / URLをコピー |
| `r` | 今すぐ更新 |
| `?` / `q` | ヘルプ / 終了 |

## 軽さのための方針

- 登録したリポジトリの状況は、数によらず1回のGraphQLリクエストで取得する
- PRとActionsは開いているリポジトリの分だけ、詳細とログは開いたときだけ取得する。詳細を開いている間は、一覧の取得を止める
- 実行の一覧はETag付きで取得する。変化がなければ304が返り、[レート制限を消費しない](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api)
- ログは末尾の行だけを持ちながら読み、全体をメモリに載せない
- 非同期ランタイムを使わず、操作も更新もない間は画面を描かない

## 制約

- マージ後の実行は、マージコミットのSHAと、マージ後にPRのブランチで起動した実行（`pull_request`の`closed`）で判断する。次のものはPRに紐付かない場合があり、`Backspace`で全実行を表示すると見える
  - `workflow_run`・`repository_dispatch`・`pull_request_target`で起動したもの。GitHubが[デフォルトブランチの最新コミット](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows)に紐付けるため、続けて別のPRがマージされたときや、デフォルトブランチ以外へのマージでは外れる
  - 複数のPRをまとめて後からデプロイするもの
- マージ済みPRは、マージから10分が過ぎ、マージコミットのチェックとマージで起動した実行に、失敗・中止・実行中・承認待ちのものがなければ、完了とみなす。CDがないPRも10分で一覧から消える。完了とみなした後にCDが始まると、終わるまで一覧に戻る
- GitHub Actions以外のCDは、コミットにチェックやステータスを付けるものだけ、マージ済みPRのCI欄に反映される
- PRは更新が新しい順に50件、マージ済みは20件、実行は30件まで表示する
- diffの全文と実行中のログは表示しない。`o`でブラウザを開いて見る

## 開発

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`MKGH_API_URL`で接続先のAPIを変えられる（既定は`https://api.github.com`）。

`Cargo.toml`のバージョンを上げて`main`にマージすると、各環境のバイナリをビルドし、すべて成功したときだけ新しい版として公開する。
