#!/bin/sh
# usage: scripts/relax-wait.sh <log> [timeout-sec]
#
# `relax test --live` のログに、最後の編集に対する結果（testverdict の行か、
# コンパイルエラー）が出るまで待って、その行を表示する。
# 前回このスクリプトが結果を返したあとに .rs ファイルの編集がなければ、最新の結果をすぐ返す。
#   終了コード 0: 結果が出た / 1: 時間切れ / 2: このログに書いている relax test --live が動いていない
log="$1"
limit="${2:-180}"
mark="$log.seen"
end=$(( $(date +%s) + limit ))
pattern='^testverdict|^error'

count() { grep -cE "$pattern" "$log" 2>/dev/null || true; }

# このログを開いている relax test --live のプロセス
writer() {
  for p in $(pgrep -f '[r]elease/relax test --live'); do
    [ "$(readlink -f /proc/$p/fd/1 2>/dev/null)" = "$(readlink -f "$log")" ] && { echo "$p"; return; }
  done
}

pid=$(writer)
if [ -n "$pid" ] && [ -f "$mark" ]; then
  # マーカーがプロセスの起動より古ければ、前の --live のものなので捨てる
  btime=$(awk '/^btime/ {print $2}' /proc/stat)
  start=$(( btime + $(awk '{print $22}' /proc/$pid/stat) / $(getconf CLK_TCK) ))
  [ "$(stat -c %Y "$mark")" -lt "$start" ] && rm -f "$mark"
fi

if [ -f "$mark" ] && [ -z "$(find crates -name '*.rs' -newer "$mark" -print -quit)" ]; then
  want=$(cat "$mark")              # 前回から編集なし: 最新の結果でよい
else
  want=$(( $( [ -f "$mark" ] && cat "$mark" || echo 0 ) + 1 ))
fi

while :; do
  n=$(count)
  last=$(grep -E "$pattern|^relax live: (.*patched|restarting)" "$log" 2>/dev/null | tail -1)
  if [ "${n:-0}" -ge "$want" ] && [ "$want" -gt 0 ]; then
    case "$last" in
      testverdict*|error*) echo "$n" > "$mark"; echo "$last"; exit 0 ;;
    esac
  fi
  if [ -z "$(writer)" ]; then
    echo "$n" > "$mark"
    echo "relax test --live is not running for $log. Last lines:"
    tail -5 "$log" 2>/dev/null
    exit 2
  fi
  if [ "$(date +%s)" -ge "$end" ]; then
    echo "timed out after ${limit}s (no new result since the last edit). Last lines of $log:"
    tail -5 "$log"
    exit 1
  fi
  sleep 0.2
done
