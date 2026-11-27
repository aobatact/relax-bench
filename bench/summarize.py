#!/usr/bin/env python3
"""Summarize a Claude Code stream-json trial log: tool calls in order, results excerpt, totals."""
import json
import sys

path = sys.argv[1]
width = int(sys.argv[2]) if len(sys.argv) > 2 else 160
calls = {}
order = []
final = None
for line in open(path, encoding="utf-8"):
    line = line.strip()
    if not line:
        continue
    try:
        ev = json.loads(line)
    except json.JSONDecodeError:
        continue
    t = ev.get("type")
    if t == "assistant":
        for c in ev["message"].get("content", []):
            if c.get("type") == "tool_use":
                inp = c["input"]
                if c["name"] == "Bash":
                    desc = inp.get("command", "")
                    if inp.get("run_in_background"):
                        desc = "[bg] " + desc
                elif c["name"] in ("Read", "Edit", "Write"):
                    desc = inp.get("file_path", "")
                elif c["name"] in ("Grep", "Glob"):
                    desc = inp.get("pattern", "")
                else:
                    desc = json.dumps(inp, ensure_ascii=False)
                calls[c["id"]] = {"name": c["name"], "desc": desc, "result": ""}
                order.append(c["id"])
            elif c.get("type") == "text" and c["text"].strip():
                order.append(("text", c["text"].strip()))
    elif t == "user":
        content = ev["message"].get("content", [])
        if isinstance(content, list):
            for c in content:
                if c.get("type") == "tool_result" and c["tool_use_id"] in calls:
                    r = c.get("content")
                    if isinstance(r, list):
                        r = " ".join(x.get("text", "") for x in r if isinstance(x, dict))
                    calls[c["tool_use_id"]]["result"] = str(r)
    elif t == "result":
        final = ev

n = 0
for item in order:
    if isinstance(item, tuple):
        print(f"   💬 {item[1][:width].replace(chr(10), ' ')}")
        continue
    n += 1
    c = calls[item]
    desc = c["desc"].replace("\n", " ⏎ ")
    res = c["result"].replace("\n", " ⏎ ")
    print(f"{n:3d}. {c['name']}: {desc[:width]}")
    if c["name"] == "Bash":
        print(f"       → {res[-width:]}")

if final:
    u = final.get("usage", {})
    print("---")
    print(
        f"turns={final.get('num_turns')} duration={final.get('duration_ms', 0)/1000:.1f}s "
        f"api={final.get('duration_api_ms', 0)/1000:.1f}s cost=${final.get('total_cost_usd', 0):.3f}"
    )
    print(
        f"tokens: in={u.get('input_tokens')} cache_read={u.get('cache_read_input_tokens')} "
        f"cache_write={u.get('cache_creation_input_tokens')} out={u.get('output_tokens')}"
    )
    print("result:", (final.get("result") or "")[:1500])
