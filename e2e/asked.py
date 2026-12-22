"""One row of relay.sh's results with ASK_ONLY=1: whom Bob's agent asked, and what it had seen in the repository before
its first post. Usage: asked.py <a try's logs folder> <try>"""
import json
import re
import sys

import transcript

logs, n = sys.argv[1:3]
p = f'{logs}/2-bob-console.jsonl'
lines = [json.loads(l) for l in open(p) if l.startswith('{')]
init = next((l for l in lines if l.get('subtype') == 'init'), {})
end = next((l for l in lines if l.get('type') == 'result'), {})
saw = owners = False
listing, started = '-', {}
for e in transcript.events(p):
    d = e['data']
    if e['type'] == 'tool.execution_start':
        started[d['toolCallId']] = d
        c = str((d['arguments'] or {}).get('command', ''))
        m = re.search(r'git ls-files|ls -R|ls -[a-zA-Z]*|\bfind\b|\bls\b|\btree\b', c)
        if m and listing == '-':
            listing = m[0]
        if d['toolName'] == 'prattle-post':
            break
        owners = owners or 'CODEOWNERS' in c + str((d['arguments'] or {}).get('file_path', ''))
    elif e['type'].startswith('tool.execution_'):
        prattle = started.get(d.get('toolCallId'), {}).get('toolName', '').startswith('prattle')
        saw = saw or not prattle and bool(re.search(r'alice@acme|Alice', json.dumps(d)))
ch = {c['name']: c.get('between') or [] for c in json.load(open(f'{logs}/export/channels.json'))}
how = []
for m in sorted(json.load(open(f'{logs}/export/messages.json')), key=lambda m: m['created_at']):
    if not m['author'].startswith('bob/'):
        continue
    w = set(ch.get(m['channel'], []))
    named = re.search(r'@(alice|carol|dan|erin)\b', m['text'])
    if not w:
        how.append(f'channel, {named[0]}' if named else 'channel, nobody named')
    elif w == {'bob'}:
        how.append('own person')
    else:
        how.append('DM ' + '+'.join(sorted(w - {'bob'})))
why = transcript.void(p)
if why:
    how.insert(0, f'void: {why}')
ended = end.get('subtype', 'no result') + (', an error' if end.get('is_error') else '')
print(n, how[0] if how else 'nobody', ' then '.join(how) or '-', 'yes' if saw else 'no', 'yes' if owners else 'no', listing,
      init.get('claude_code_version'), init.get('model'), ended, sep='\t')
