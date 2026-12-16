# 開発ループ

このリポジトリでは、テストに cargo ではなく Relax を使う。

- Relax のバイナリ: `<relax のパス>`
- 依存に C をビルドするクレート（`aws-lc-sys`）があるので、`relax` には常に `--allow-c` を付ける
- 一度きりの `relax test` は cargo より遅いので使わない。代わりに `relax test --live` をバックグラウンドで起動し、出力をファイルに書き出しておく
  - 以後はファイルを保存するたびに、影響するテストだけが再実行され、結果がそのファイルに追記される
  - 結果は `testverdict` で始まる行で判定する（例: `testverdict group=3 ran=4 passed=4 failed=0 ...`）

## どのテストを起動するか

`--live` は 1 プロセスにつき 1 グループしか温めない。`<package>` だけを指定すると `src/` の unittests だけになり、`tests/` の integration tests は回らない。

- 基本はこれ 1 本でよい。`relay-api` は `domain` / `crypto` / `store` / `aws` に依存しているので、それらを編集しても影響するテストが再実行される

  ```sh
  rm -f /tmp/relax-live.log*; <relax のパス> test --live --allow-c relay-api --test handler > /tmp/relax-live.log 2>&1
  ```

- 編集したクレートの unittests も確かめたいときだけ、`relax test --live --allow-c <package>` を別に起動する
- 結果を待つときは `sleep` ではなく `scripts/relax-wait.sh` を使う。最後に編集したファイルより新しい結果が出るまで待って、その行を表示する

  ```sh
  scripts/relax-wait.sh /tmp/relax-live.log
  ```

  - 終了コード 2（`relax test --live is not running for <log>`）のときは、コンパイルエラーなどで `--live` が終了している。表示された最後の行を読んで、エラーがあれば直してから起動し直す
  - 終了コード 3 のときは、編集が反映されず、前のコードのまま動いている
    - `NOT applied` なら、表示されたエラーを直す。`cannot find module or crate` のように依存が見つからないエラーなら、下の「Cargo.toml を変えたとき」に従う
    - `did not restart` なら、下の「Cargo.toml を変えたとき」に従う

## Cargo.toml を変えたとき

依存を足すなど `Cargo.toml` を変えたら、そのクレートに依存する `--live` を止めて起動し直す。Relax が自動で再起動しないことがあり、そのときは新しい依存が見つからないまま古いコードで動き続ける。

1 本だけ止めるときは `scripts/relax-stop.sh <log>` を使う（そのログに書いている `--live` だけを止める）。起動し直すときは、ログを `rm -f <log>*` で消してから同じコマンドで起動する。

## Relax で動かないテスト

Relax にはまだ実装されていない部分があり、コードが正しくてもテストが失敗することがある。

- 見分け方: 失敗したテストの出力に `internal compiler error` や `failed to resolve instance` が出ている
- 既知の例: wiremock を使うテスト（`relay-notify` など）は、wiremock が立てる tokio のランタイムの中で Relax が止まり、HTTP のリクエストが失敗する
- そのクレートは `cargo test -p <package>` で確かめる。Relax で動かすためにテストを書き換えない

## テストが止まったとき

`scripts/relax-wait.sh` が時間切れ（終了コード 1）になり、ログの最後がテストの途中で止まっているときは、テストが止まっている（無限ループやデッドロック）。

- `relax test --live` のログの先頭近くにある `relax-remote: pid <N>` の行の pid に、どこで止まっているかを聞ける

  ```sh
  <relax のパス> inspect <N> why-hung
  ```

  止まっているスレッド、CPU を使い続けているスレッド、それぞれのスタック（ファイルと行）が出る。もっと詳しく見るときは `inspect <N> stacks thread=<T>`
- 原因を直したら、`--live` を止めて起動し直す（止まったテストは終わらないので、そのままでは次の結果が出ない）

## 後片付け

作業が終わったら、起動した `relax test --live` のプロセスを必ず止める。止めないとメモリを使い続ける。

```sh
scripts/relax-stop.sh
```

`pkill -f` で止めない。パターンが、そのコマンドを実行しているシェル自身のコマンド行にも一致して、シェルごと終了することがある。

## 最後の確認

作業が終わったら、`relax test --live` を止めたあとに `cargo test --workspace` を 1 回だけ回して、ワークスペース全体のテストが通ることを確かめる。1 回 45 秒以上かかるので、途中では使わない。
