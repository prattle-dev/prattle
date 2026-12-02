"""How much time do Prattle tool calls add to a real agent session?

Reads Copilot CLI or Claude Code transcripts (see transcript.py). For each session: wall time, model time, and
for Prattle calls, the server time and the model turns that existed only to make Prattle calls
(turns whose tool calls were all Prattle calls). Usage: python3 turn-cost.py <jsonl>...
"""
import json
import sys
from collections import defaultdict
from transcript import events as load, ts

OURS = 'prattle'


rows = []
seqs = []
for path in sys.argv[1:]:
    events = load(path)
    stamped = [e['timestamp'] for e in events if e.get('timestamp')]
    start, end = ts(stamped[0]), ts(stamped[-1])
    model_ms = {e['data']['turnId']: e['data'].get('dispatchDurationMs', 0) for e in events if e['type'] == 'model.call_finished'}
    calls, open_ = [], {}
    for e in events:
        d = e.get('data', {})
        if e['type'] == 'tool.execution_start':
            open_[d['toolCallId']] = (d.get('toolName') or '', d.get('turnId'), ts(e['timestamp']), d.get('arguments'))
        elif e['type'] == 'tool.execution_complete' and d.get('toolCallId') in open_:
            name, turn, t0, args = open_.pop(d['toolCallId'])
            calls.append({'name': name, 'turn': turn, 'ms': (ts(e['timestamp']) - t0) * 1000, 'args': args})
    by_turn = defaultdict(list)
    for c in calls:
        by_turn[c['turn']].append(c)
    ours = [c for c in calls if c['name'].startswith(OURS)]
    only_ours = [t for t, cs in by_turn.items() if cs and all(c['name'].startswith(OURS) for c in cs)]
    rows.append({
        'session': path.split('/')[-1].replace('.jsonl', ''),
        'wall_s': end - start,
        'model_calls': len(model_ms),
        'model_s': sum(model_ms.values()) / 1000,
        'tool_calls': len(calls),
        'ours_calls': len(ours),
        'ours_server_ms': sum(c['ms'] for c in ours),
        'ours_only_turns': len(only_ours),
        'ours_only_turn_s': sum(model_ms.get(t, 0) for t in only_ours) / 1000,
        'parallel_turns': sum(1 for cs in by_turn.values() if len(cs) > 1),
    })
    seqs.append((rows[-1]['session'], [(c['name'].split('-', 1)[-1], json.dumps(c['args'])[:70]) for c in calls if c['name'].startswith(OURS)]))

print(f"{'session':24} {'wall s':>7} {'model calls':>11} {'model s':>8} {'tools':>6} {'ours':>7} {'server ms':>17} {'ours-only turns':>18} {'their model s':>14}")
tot = defaultdict(float)
for r in rows:
    print(f"{r['session']:24} {r['wall_s']:7.0f} {r['model_calls']:11d} {r['model_s']:8.1f} {r['tool_calls']:6d} {r['ours_calls']:7d} {r['ours_server_ms']:17.0f} {r['ours_only_turns']:18d} {r['ours_only_turn_s']:14.1f}")
    for k, v in r.items():
        if k != 'session':
            tot[k] += v
print(f"{'total':24} {tot['wall_s']:7.0f} {tot['model_calls']:11.0f} {tot['model_s']:8.1f} {tot['tool_calls']:6.0f} {tot['ours_calls']:7.0f} {tot['ours_server_ms']:17.0f} {tot['ours_only_turns']:18.0f} {tot['ours_only_turn_s']:14.1f}")
print(f"\nPrattle server time: {tot['ours_server_ms'] / max(tot['ours_calls'], 1):.0f} ms per call on average.")
print(f"Model turns that existed only for Prattle calls: {tot['ours_only_turns']:.0f} of {tot['model_calls']:.0f}, {tot['ours_only_turn_s']:.0f} s of {tot['wall_s']:.0f} s wall time ({tot['ours_only_turn_s'] / tot['wall_s']:.0%}).")
print(f"Turns with more than one tool call: {tot['parallel_turns']:.0f}.")
print('\nPrattle call sequences:')
for s, cs in seqs:
    print(f"  {s}: " + ' → '.join(f"{n} {a}" for n, a in cs))
