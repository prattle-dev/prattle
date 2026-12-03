"""Writes out/noise.json: 10,000 posts, each two sentences from different distractor threads in corpus.json.

They share the targets' words but never hold a target's text, so they compete for every query without
being right answers. The seed is fixed, so every run writes the same posts.
Usage, from the repository's root: python3 bench/search-eval/noise.py
"""
import json
import random
import re
from pathlib import Path

HERE = Path(__file__).parent
corpus = json.loads((HERE / 'corpus.json').read_text())
sentences = []
for d in corpus['distractors']:
    for text in (d['question'], d['answer']):
        if text:
            sentences += [s.strip() for s in re.split(r'(?<=[.?!])\s+', text) if len(s.strip()) > 25]
rng = random.Random(11)
posts, seen = [], set()
while len(posts) < 10000:
    a, b = rng.sample(sentences, 2)
    text = f'{a} {b}'
    if text not in seen:
        seen.add(text)
        posts.append({'id': f'n{len(posts):05d}', 'channel': rng.choice(['build', 'infra', 'api', 'general', 'data']), 'text': text})
(HERE / 'out').mkdir(exist_ok=True)
(HERE / 'out' / 'noise.json').write_text(json.dumps({'noise': posts}))
print(f'{len(posts)} noise posts from {len(sentences)} distractor sentences')
