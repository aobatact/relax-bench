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

## 後片付け

作業が終わったら、起動した `relax test --live` のプロセスを必ず止める。止めないとメモリを使い続ける。

```sh
pkill -f '[r]elease/relax test --live'
```

パターンの先頭を `[r]` にしているのは、このコマンドを実行しているシェル自身に一致して、シェルごと終了するのを防ぐため。
