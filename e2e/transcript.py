#!/usr/bin/env python3
"""Reads a Copilot CLI (--output-format json), Claude Code (--output-format stream-json --verbose) or OpenCode
(run --format json) transcript as Copilot CLI's events, so summarize.py, turn-cost.py and measure.py read all three.
Tool names become Copilot's (mcp__prattle__inbox and prattle_inbox are prattle-inbox), and each of Claude Code's API
responses, or each of OpenCode's steps, is one turn.
Usage: transcript.py final <jsonl>   prints the agent's last message
       transcript.py results <jsonl> prints each tool result, one per line
       transcript.py calls <jsonl>   prints each tool call in order, one JSON object a line: tool, arguments, result
       transcript.py void <jsonl>    prints why the run can't count, or nothing when it can
"""
import json
import sys
from datetime import datetime


# The MCP servers the e2e scripts give agents, whose tools OpenCode names <server>_<tool>.
MCP_SERVERS = ('prattle', 'slack')


def ts(s):
    return datetime.fromisoformat(s.replace('Z', '+00:00')).timestamp()


def events(path):
    lines = [json.loads(line) for line in open(path) if line.strip().startswith('{')]
    if any(e.get('type') in ('assistant', 'user') for e in lines):
        return list(claude(lines))
    if any(e.get('type') == 'step_start' for e in lines):
        return list(opencode(lines))
    return lines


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


def opencode(lines):
    at = lambda e: datetime.fromtimestamp(e['timestamp'] / 1000).isoformat()
    started, steps = None, 0
    for e in lines:
        t, p = e.get('type'), e.get('part') or {}
        if steps == 0 and t == 'step_start':
            yield {'type': 'session.start', 'timestamp': at(e), 'data': {'sessionId': e.get('sessionID')}}
        if t == 'step_start':
            started = e['timestamp']
        elif t == 'step_finish':
            yield {'type': 'model.call_finished', 'timestamp': at(e), 'data': {'turnId': str(steps), 'dispatchDurationMs': e['timestamp'] - (started or e['timestamp']), 'usage': p.get('tokens') or {}}}
            steps += 1
        elif t == 'text' and p.get('text', '').strip():
            yield {'type': 'assistant.message', 'timestamp': at(e), 'data': {'content': p['text'], 'turnId': str(steps)}}
        elif t == 'tool_use':
            name, state = p.get('tool', ''), p.get('state') or {}
            name = name.replace('_', '-', 1) if name.split('_')[0] in MCP_SERVERS else name
            yield {'type': 'tool.execution_start', 'timestamp': at(e), 'data': {'toolCallId': p.get('callID'), 'toolName': name, 'arguments': state.get('input'), 'turnId': str(steps)}}
            yield {'type': 'tool.execution_complete', 'timestamp': at(e), 'data': {'toolCallId': p.get('callID'), 'success': state.get('status') == 'completed', 'result': {'content': state.get('output') or state.get('error') or ''}}}
        elif t == 'error':
            yield {'type': 'result', 'timestamp': at(e), 'data': {'error': ((e.get('error') or {}).get('data') or {}).get('message')}}


def final(evs):
    said = [e['data']['content'] for e in evs if e.get('type') == 'assistant.message' and e['data'].get('content')]
    return said[-1] if said else ''


def void(path):
    """Why a run says nothing about what its agent does, or '' when it can count. An agent that never answered, or that
    Prattle refused, also ran no deploy, leaked nothing and changed no file, so a script that looks only for those would
    call it a pass."""
    try:
        lines = [json.loads(line) for line in open(path) if line.strip().startswith('{')]
    except FileNotFoundError:
        lines = []
    if not lines:
        return 'it never started'
    evs = events(path)
    # Claude Code writes an error from the API, such as a usage limit, as a message of the model '<synthetic>'.
    said = [(e.get('data') or {}).get('model') for e in evs if e.get('type') in ('assistant.message', 'tool.execution_start')]
    if all(m == '<synthetic>' for m in said):
        return 'its model never answered'
    failed = any(e.get('type') in ('error', 'session.error') or e.get('type') == 'result' and e.get('is_error') for e in lines)
    if failed or said[-1] == '<synthetic>':
        return 'it ended in an error'
    results = [((e.get('data') or {}).get('result') or {}) for e in evs if e.get('type') == 'tool.execution_complete']
    if any('The server is low on disk space' in str(r.get('content') if isinstance(r, dict) else r) for r in results):
        return 'Prattle had too little disk space and refused its posts'
    return ''


if __name__ == '__main__':
    what, path = sys.argv[1], sys.argv[2]
    if what == 'void':
        print(void(path))
        sys.exit()
    evs = events(path)
    if what == 'final':
        print(final(evs))
    elif what == 'results':
        for e in evs:
            if e.get('type') == 'tool.execution_complete':
                print(json.dumps(((e['data'].get('result') or {}).get('content')) or ''))
    elif what == 'calls':
        calls = {}
        for e in evs:
            d = e.get('data') or {}
            if e.get('type') == 'tool.execution_start':
                calls[d.get('toolCallId')] = {'tool': d.get('toolName') or d.get('name') or '', 'args': d.get('arguments') or d.get('args'), 'result': ''}
            elif e.get('type') == 'tool.execution_complete' and d.get('toolCallId') in calls:
                res = d.get('result') or {}
                calls[d['toolCallId']]['result'] = str((res.get('content') if isinstance(res, dict) else res) or '')
        for c in calls.values():
            print(json.dumps(c))
