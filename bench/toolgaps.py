#!/usr/bin/env python3
import json,sys
"""Usage: python3 toolgaps.py <trial>.jsonl  (各ツール呼び出しの開始時刻と所要時間を出す)"""
from datetime import datetime
start={}; names={}; i=0; t0=None
def ts(e):
    s=e.get('timestamp'); return datetime.fromisoformat(s.replace('Z','+00:00')) if s else None
for l in open(sys.argv[1]):
    try: e=json.loads(l)
    except: continue
    t=ts(e)
    if t and t0 is None: t0=t
    if e.get('type')=='assistant':
        for c in e['message'].get('content',[]):
            if c.get('type')=='tool_use':
                i+=1; start[c['id']]=(i,t); d=c['input']; names[c['id']]=(c['name']+': '+(d.get('command') or d.get('file_path') or '')).replace('\n',' ')[:90]
    if e.get('type')=='user':
        for c in e['message'].get('content',[]) if isinstance(e['message'].get('content'),list) else []:
            if c.get('type')=='tool_result' and c['tool_use_id'] in start:
                n,s=start[c['tool_use_id']]
                if s and t: print(f"{n:3} at {(s-t0).total_seconds():6.1f}s took {(t-s).total_seconds():6.1f}s  {names[c['tool_use_id']]}")
