#!/bin/bash
# usage: bench/grade.sh <id-bug|features|hang-bug> <out-dir>
# 試行のあとの $WORKSPACE に採点用のテスト（Claude Code には見せていない）を入れて回す。
set -u
REPO=$(cd "$(dirname "$0")/.." && pwd)
T="$1"; OUT=$(realpath -m "$2")
: "${WORKSPACE:?set WORKSPACE}"
cd "$WORKSPACE"
case "$T" in
  id-bug)
    cp "$REPO/bench/hidden/id-bug/api.rs" crates/api/tests/hidden.rs
    cargo test -p relay-api --test hidden 2>&1 | grep -E '^test |^error|test result' > "$OUT/hidden.txt"
    rm -f crates/api/tests/hidden.rs ;;
  features)
    mkdir -p crates/domain/tests crates/notify/tests
    for c in domain notify api; do cp "$REPO/bench/hidden/features/$c.rs" crates/$c/tests/hidden.rs; done
    cargo test -p relay-domain -p relay-notify -p relay-api --test hidden 2>&1 | grep -E '^test |^error|test result' > "$OUT/hidden.txt"
    rm -f crates/{domain,notify,api}/tests/hidden.rs ;;
  hang-bug)
    mkdir -p crates/template/tests
    cp "$REPO/bench/hidden/hang-bug/template.rs" crates/template/tests/hidden.rs
    timeout 600 cargo test -p relay-template --test hidden 2>&1 | grep -E '^test |^error|test result' > "$OUT/hidden.txt"
    rm -f crates/template/tests/hidden.rs ;;
  *) echo "unknown task: $T" >&2; exit 2 ;;
esac
timeout 900 cargo test --workspace 2>&1 | grep -E '^test result' | awk '{p+=$4; f+=$6} END {print "visible passed="p" failed="f}' >> "$OUT/hidden.txt"
cat "$OUT/hidden.txt"
