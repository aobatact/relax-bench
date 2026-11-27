#!/bin/bash
# usage: bench/run-trial.sh <branch> <prompt-file> <out-dir>
#
# このリポジトリの <branch> のツリーを、"Initial commit" 1 つだけのリポジトリとして
# $WORKSPACE に展開し、Claude Code に <prompt-file> の課題を解かせる。
# ログは <out-dir>/trial.jsonl などに保存する。
#
# 環境変数
#   WORKSPACE  課題を展開するディレクトリ（必須）。target/ は試行の間で使い回す
#   RELAX      relax のバイナリのパス。CLAUDE.md の `<relax のパス>` をこれに置き換える
set -u
REPO=$(cd "$(dirname "$0")/.." && pwd)
B="$1"; PROMPT_FILE=$(realpath "$2"); OUT=$(realpath -m "$3")
: "${WORKSPACE:?set WORKSPACE}"
mkdir -p "$WORKSPACE" "$OUT"

# ワークスペースは 1 つなので、同時に 2 つの試行を走らせない
exec 9>"$WORKSPACE.lock"
flock -n 9 || { echo "another trial is running" >&2; exit 3; }

cd "$WORKSPACE"
find . -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} +
# -m: 展開したファイルの mtime を今にする。コミットの時刻のままだと cargo が古い成果物を使うことがある
git -C "$REPO" archive "$B" | tar -x -m -C "$WORKSPACE"
if [ -f CLAUDE.md ]; then
  : "${RELAX:?this branch has CLAUDE.md for Relax; set RELAX}"
  sed -i "s#<relax のパス>#$RELAX#g" CLAUDE.md
fi
git init -q && git add -A && git commit -qm "Initial commit"
rm -f /tmp/relax-*.log /tmp/relax-*.log.* /tmp/relax-*.seen

s=$(date +%s.%N)
timeout -k 30 2400 claude -p "$(cat "$PROMPT_FILE")" --output-format stream-json --verbose \
  --setting-sources project --strict-mcp-config --no-session-persistence \
  --allowedTools Bash Read Edit Write Glob Grep \
  --disallowedTools "Bash(git push:*)" "Bash(git reset:*)" "Bash(rm -rf:*)" \
  > "$OUT/trial.jsonl" 2> "$OUT/trial.err"
rc=$?
echo "branch=$B rc=$rc wall=$(echo "$(date +%s.%N)-$s" | bc)s" | tee "$OUT/summary.txt"
git add -A >/dev/null 2>&1; git diff --cached --stat | tee -a "$OUT/summary.txt"
git diff --cached > "$OUT/trial.diff"
for p in $(pgrep -f '[r]elease/relax test --live'); do echo "leftover relax pid $p" >> "$OUT/summary.txt"; kill "$p"; done
