# 開発ループ

ビルドとテストには cargo を使う。

## テストの回し方

このワークスペースは大きいので、`cargo test --workspace` は 1 回 45 秒以上かかる。編集のたびには使わず、最後の確認に 1 回だけ使う。

- 普段は、編集したクレートと、その変更を確かめるのに要るクレートだけを `-p` で選んで回す。`-p` は並べて書ける
- `relay-api` の結合テストは `--test` で選ぶ（`handler` が通知の API、`admin` が管理用の API）

```sh
cargo test -p relay-domain                            # 編集したクレートの単体テスト
cargo test -p relay-api --test handler                # 通知の API の結合テスト
cargo test -p relay-domain -p relay-api --test handler rate_limit   # 名前で絞る
```

- `-p` の組み合わせを初めて使うときは、依存のビルドで 10〜30 秒かかることがある。2 回目からは速い

## テストが止まったとき

テストが止まりそうなとき（無限ループやデッドロックが疑われるとき）は、`timeout 60 cargo test -p <package> <テスト名>` のように時間の上限をつけて回す。
