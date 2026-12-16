#!/bin/sh
# usage: scripts/relax-stop.sh [<log>]
#
# <log> に書いている relax test --live を止める。<log> を省くと、すべての relax test --live を止める。
# プロセスを PID で止めるので、このコマンドを含むシェル自身を止めてしまうことはない。
log="$1"
for p in $(pgrep -f '[r]elease/relax test --live'); do
  if [ -z "$log" ] || [ "$(readlink -f /proc/$p/fd/1 2>/dev/null)" = "$(readlink -f "$log")" ]; then
    kill "$p" && echo "stopped relax test --live (pid $p)"
  fi
done
