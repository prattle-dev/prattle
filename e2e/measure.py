#!/usr/bin/env python3
"""What each agent session did with Prattle, from Copilot CLI or Claude Code transcripts (see transcript.py).
One tab-separated line per transcript:
  inbox     start (before it changed a file or posted), later, or no
  ask       for each question it posted, whether a search came before it (yes/no), or - with no question
  posts     each post's length in characters; ? marks a question, @ a DM
  final_m   whether its last message names a Prattle message (m12), as when it tells its person about one
  calls     tool calls, of them Prattle calls, and model turns that held only Prattle calls
  read_tok  tokens of Prattle's results it read (o200k_base with tiktoken installed, else characters / 4)
  model     the model, and what it used: Claude Code's input and output tokens, or Copilot CLI's AI credits
Usage: measure.py <jsonl>...
"""
import re
import sys
from collections import defaultdict
from transcript import events, final

try:
    import tiktoken
    count = tiktoken.get_encoding('o200k_base').encode
except ImportError:
    count = None


def tokens(text):
    return len(count(text)) if count else round(len(text) / 4)


def measure(path):
    evs = events(path)
    starts = [e['data'] for e in evs if e.get('type') == 'tool.execution_start']
    results = {e['data']['toolCallId']: (e['data'].get('result') or {}).get('content') or '' for e in evs if e.get('type') == 'tool.execution_complete'}
    ours = [s for s in starts if s.get('toolName', '').startswith('prattle-')]
    tool = lambda s: s['toolName'].split('-', 1)[1]
    inbox = 'no'
    for s in starts:
        if s['toolName'] == 'prattle-inbox':
            inbox = 'start'
            break
        if s['toolName'] in ('edit', 'create', 'write', 'apply_patch', 'prattle-post'):
            inbox = 'later' if any(c['toolName'] == 'prattle-inbox' for c in starts) else 'no'
            break
    ok = {e['data']['toolCallId'] for e in evs if e.get('type') == 'tool.execution_complete' and e['data'].get('success', True)}
    asks, posts, searched = [], [], False
    for s in ours:
        a = s.get('arguments') or {}
        if tool(s) == 'search' and a.get('query'):
            searched = True
        if tool(s) == 'post' and s['toolCallId'] in ok:
            question = a.get('question') in (True, 'true')
            if question:
                asks.append('yes' if searched else 'no')
            posts.append(f"{len(a.get('text') or '')}{'?' if question else ''}{'@' if a.get('to') else ''}")
    by_turn = defaultdict(list)
    for s in starts:
        by_turn[s.get('turnId')].append(s)
    only_ours = sum(1 for cs in by_turn.values() if all(c in ours for c in cs))
    read = sum(tokens(results.get(s['toolCallId'], '')) for s in ours)
    claude = [e['data'] for e in evs if e.get('type') == 'result' and (e.get('data') or {}).get('usage')]
    if claude:
        u = claude[-1]['usage']
        took = u.get('input_tokens', 0) + u.get('cache_read_input_tokens', 0) + u.get('cache_creation_input_tokens', 0)
        names = sorted({e['data'].get('model') for e in evs if e.get('type') == 'model.call_finished'} - {None})
        model = f"{'+'.join(names)} {took / 1000:.0f}k in, {u.get('output_tokens', 0) / 1000:.1f}k out"
    else:
        # Copilot CLI counts a resumed session's credits from its start.
        names = sorted({e['data'].get('model') for e in evs if e.get('type') == 'model.call_final_result'} - {None})
        credits = [e['data'].get('totalNanoAiu', 0) for e in evs if e.get('type') == 'session.usage_checkpoint']
        resumed = ' (session so far)' if any(e.get('type') == 'session.resume' for e in evs) else ''
        model = f"{'+'.join(names) or '?'} {credits[-1] / 1e9 if credits else 0:.2f} credits{resumed}"
    told = 'yes' if re.search(r'\bm\d+\b', final(evs)) else 'no'
    return [inbox, ','.join(asks) or '-', ','.join(posts) or '-', told, f"{len(starts)}/{len(ours)}/{only_ours}", str(read), model]


if __name__ == '__main__':
    print('\t'.join(['transcript', 'inbox', 'ask', 'posts', 'final_m', 'calls', 'read_tok', 'model']))
    for path in sys.argv[1:]:
        print('\t'.join([path.rsplit('/', 1)[-1].removesuffix('.jsonl')] + measure(path)))
