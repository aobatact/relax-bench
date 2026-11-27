#!/usr/bin/env python3
"""usage: relax-crates.py <package>
<package> と、ワークスペースの中でそれが（dev-dependencies も含めて）依存するクレートのディレクトリを 1 行ずつ出す。"""
import json, os, subprocess, sys

meta = json.loads(subprocess.run(
    ["cargo", "metadata", "--format-version", "1", "--offline", "--no-deps"],
    capture_output=True, text=True, check=True).stdout)
pkgs = {p["name"]: p for p in meta["packages"]}
todo, seen = [sys.argv[1]], set()
while todo:
    name = todo.pop()
    if name in seen or name not in pkgs:
        continue
    seen.add(name)
    todo += [d["name"] for d in pkgs[name]["dependencies"] if d.get("path")]
for name in sorted(seen):
    print(os.path.relpath(os.path.dirname(pkgs[name]["manifest_path"])))
