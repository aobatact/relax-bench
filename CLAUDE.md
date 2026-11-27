# 開発ループ

ビルドとテストには cargo を使う。

## cargo は常に `--workspace` で実行する

`cargo test` / `cargo build` / `cargo clippy` には、`-p <package>` ではなく常に `--workspace` を付ける。

- `-p` で一部のクレートだけを選ぶと、依存クレートの feature の組み合わせが `--workspace` のときと変わり、依存を数十個ビルドし直す（60 秒以上かかる）
- `-p` と `--workspace` を交互に使うと、そのたびにビルドし直しになる
- `--workspace` のままでも、テストは絞り込める。ビルド済みなら 1 秒前後で終わる

```sh
cargo test --workspace                     # 全部
cargo test --workspace --test handler      # integration tests の handler だけ
cargo test --workspace rate_limit          # 名前に rate_limit を含むテストだけ
```
