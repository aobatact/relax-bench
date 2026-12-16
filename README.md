# relax-bench

Claude Code の開発ループで、テストの実行に [Relax](https://github.com/makepad/relax) を使う場合と cargo を使う場合を比べるためのサンプルです。

サンプルは、Webhook で受けた通知を保存して転送する、架空の通知中継サービスです。AWS Lambda で動く想定で、DynamoDB と SQS の呼び出しはモックでテストします。

## ブランチ

このブランチ（main）には、試行を回すスクリプトと採点用のテストだけを置いています。課題のワークスペースはほかのブランチにあります。

| ブランチ | 中身 |
|---|---|
| `features` | ワークスペース。機能追加の課題（`bench/prompts/features.txt`）の開始時点 |
| `features-relax-v6.3` | `features` に、Relax 用の CLAUDE.md（v6.3）と補助スクリプトを足したもの |
| `features-cargo` | `features` に、cargo 用の CLAUDE.md を足したもの |
| `id-bug` | ID の長さの上限にバグを入れたもの（`bench/prompts/id-bug.txt`） |
| `id-bug-relax-v6` | `id-bug` に、Relax 用の CLAUDE.md（v6）と補助スクリプトを足したもの |
| `cursor-bug` | 一覧 API のカーソルにバグを入れたもの（`bench/prompts/cursor-bug.txt`） |
| `large-features` | 約 2.5 万行、16 クレートに大きくしたワークスペース。機能追加の課題の開始時点 |
| `large-features-relax-v6.3` | `large-features` に、Relax 用の CLAUDE.md（v6.3）と補助スクリプトを足したもの |
| `large-features-relax-v6.4` | `large-features-relax-v6.3` に、最後に `cargo test --workspace` で全体を確かめる指示を足したもの |
| `hang-bug` | `large-features` に、テンプレートの切り詰めが止まるバグを入れたもの（`bench/prompts/hang-bug.txt`） |
| `hang-bug-relax-v6.5` | `hang-bug` に、Relax 用の CLAUDE.md（v6.5: 止まったテストを `relax inspect` で調べる）と補助スクリプトを足したもの |
| `hang-bug-cargo` | `hang-bug` に、cargo 用の CLAUDE.md（止まったテストには `timeout` をつける）を足したもの |
| `large-features-cargo` | `large-features` に、大きいワークスペース用の cargo の CLAUDE.md を足したもの |

CLAUDE.md なしで cargo を使う試行は、`features`、`large-features`、`id-bug`、`cursor-bug` をそのまま使います。

## 試行の回し方

必要なもの: Rust（edition 2024）、C コンパイラ（`aws-lc-sys` のビルドに使う）、Claude Code、Relax（Relax の試行のみ）。

```sh
export WORKSPACE=~/relax-bench-workspace           # 課題を展開する場所
export RELAX=~/relax/target/release/relax          # Relax の試行のときだけ

bench/run-trial.sh features-relax-v6.3 bench/prompts/features.txt out/relax-a
bench/grade.sh features out/relax-a

bench/run-trial.sh features bench/prompts/features.txt out/cargo-a
bench/grade.sh features out/cargo-a
```

- `run-trial.sh` は、ブランチのツリーを "Initial commit" 1 つだけのリポジトリとして `$WORKSPACE` に展開して、`claude -p` で課題を解かせます。`target/` は消さずに使い回すので、1 回目はビルドに時間がかかります。計測の前に一度、空の試行を回して温めておくとよいです
- CLAUDE.md の `<relax のパス>` は `$RELAX` に置き換えます。補助スクリプトは `release/relax test --live` を含むコマンド行でプロセスを探すので、Relax は `target/release/relax` にあるものを使ってください
- 時間とコストは `out/*/trial.jsonl` の最後の `result` イベント（`duration_ms`、`duration_api_ms`、`total_cost_usd`）から読みます。`bench/toolgaps.py` はツール呼び出しごとの所要時間を、`bench/summarize.py` はツール呼び出しの一覧を出します
- `grade.sh` は、Claude Code に見せていない採点用のテスト（`bench/hidden/`）をワークスペースに入れて回します。`cursor-bug` には採点用のテストはありません。`hang-bug` の採点用のテストは、5 秒で終わらなければ失敗にします
- `run-trial.sh` は `--allowedTools` で使えるツールを絞り、`git push` などを禁止していますが、Claude Code はワークスペースの中でコマンドを実行します。使い捨ての環境で回してください
