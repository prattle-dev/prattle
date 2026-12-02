#!/usr/bin/env python3
"""Reads a Copilot CLI (--output-format json) or Claude Code (--output-format stream-json --verbose) transcript as
Copilot CLI's events, so summarize.py, turn-cost.py and measure.py read both. Claude Code's tool names become
Copilot's (mcp__prattle__inbox is prattle-inbox) and each of its API responses is one turn.
Usage: transcript.py final <jsonl>   prints the agent's last message
       transcript.py results <jsonl> prints each tool result, one per line
"""
import json
import sys
from datetime import datetime


def ts(s):
    return datetime.fromisoformat(s.replace('Z', '+00:00')).timestamp()


def events(path):
    lines = [json.loads(line) for line in open(path) if line.strip().startswith('{')]
    if not any(e.get('type') in ('assistant', 'user') for e in lines):
        return lines
    return list(claude(lines))


def tool_name(name):
    if name.startswith('mcp__'):
        return '-'.join(name.split('__')[1:3])
    return name.lower()


def text_of(content):
    if isinstance(content, str):
        return content
    return '\n'.join(b.get('text', '') for b in content or [] if isinstance(b, dict))


def claude(lines):
    turns, last = {}, None
    for e in lines:
        t, d, at = e.get('type'), e.get('message') or {}, e.get('timestamp')
        if t == 'system' and e.get('subtype') == 'init':
            yield {'type': 'session.start', 'timestamp': at, 'data': {'sessionId': e.get('session_id'), 'model': e.get('model')}}
        elif t == 'assistant':
            if d['id'] not in turns:
                turns[d['id']] = str(len(turns))
                took = (ts(at) - ts(last)) * 1000 if at and last else 0
                yield {'type': 'model.call_finished', 'timestamp': at, 'data': {'turnId': turns[d['id']], 'dispatchDurationMs': took, 'model': d.get('model'), 'usage': d.get('usage') or {}}}
            for b in d.get('content') or []:
                if b.get('type') == 'text' and b.get('text', '').strip():
                    yield {'type': 'assistant.message', 'timestamp': at, 'data': {'content': b['text'], 'turnId': turns[d['id']], 'model': d.get('model')}}
                elif b.get('type') == 'tool_use':
                    yield {'type': 'tool.execution_start', 'timestamp': at, 'data': {'toolCallId': b['id'], 'toolName': tool_name(b['name']), 'arguments': b.get('input'), 'turnId': turns[d['id']]}}
        elif t == 'user' and isinstance(d.get('content'), list):
            for b in d['content']:
                if b.get('type') == 'tool_result':
                    yield {'type': 'tool.execution_complete', 'timestamp': at, 'data': {'toolCallId': b['tool_use_id'], 'success': not b.get('is_error'), 'result': {'content': text_of(b.get('content'))}}}
        elif t == 'result':
            yield {'type': 'result', 'timestamp': last, 'data': {k: e.get(k) for k in ('num_turns', 'duration_ms', 'total_cost_usd', 'usage', 'modelUsage', 'permission_denials')}}
        elif t == 'rate_limit_event':
            yield {'type': 'claude.rate_limit', 'timestamp': last, 'data': e.get('rate_limit_info')}
        last = at or last


def final(evs):
    said = [e['data']['content'] for e in evs if e.get('type') == 'assistant.message' and e['data'].get('content')]
    return said[-1] if said else ''


if __name__ == '__main__':
    what, path = sys.argv[1], sys.argv[2]
    evs = events(path)
    if what == 'final':
        print(final(evs))
    elif what == 'results':
        for e in evs:
            if e.get('type') == 'tool.execution_complete':
                print(json.dumps(((e['data'].get('result') or {}).get('content')) or ''))
