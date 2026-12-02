#!/usr/bin/env python3
"""Summarize a Copilot CLI or Claude Code transcript (see transcript.py): tool calls, results, final message."""
import json, sys
from transcript import events

starts = {}
for e in events(sys.argv[1]):
    t, d = e.get('type'), e.get('data') or {}
    if t == 'tool.execution_start':
        starts[d.get('toolCallId')] = d
        name = d.get('toolName') or d.get('name')
        args = d.get('arguments') or d.get('args')
        print(f"CALL {name} {json.dumps(args)[:400]}")
    elif t == 'tool.execution_complete':
        res = d.get('result') or {}
        text = res.get('content') if isinstance(res, dict) else res
        print(f"  -> {'OK' if d.get('success', True) else 'FAIL'}: {str(text)[:300]!r}")
    elif t == 'assistant.message' and d.get('content'):
        # One line per message and never cut: an agent's question for its person is usually the last line.
        print(f"SAY {' ⏎ '.join(l for l in d['content'].strip().splitlines() if l.strip())}")
    elif t == 'result':
        print(f"RESULT {json.dumps(d)[:600]}")
    elif t == 'session.mcp_server_status_changed':
        print(f"MCP {d.get('serverName')} {d.get('status')}")
