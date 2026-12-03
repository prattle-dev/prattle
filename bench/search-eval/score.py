"""Scores out/keyword.json (run.ts) against semantic search over the same 10,240 threads, and the two combined: how
often the thread that answers a query is in the top 5 results, on the first query and when the agent retries once
with other words.

Semantic search embeds each message with fastembed's BAAI/bge-small-en-v1.5, locally, and a thread scores as its
best-matching message, as the server's search ranks a thread by its best message.
Usage, from the repository's root, in a virtual environment with fastembed and numpy:
  python3 -m venv bench/search-eval/.venv && bench/search-eval/.venv/bin/pip install fastembed numpy
  bench/search-eval/.venv/bin/python bench/search-eval/score.py
Writes out/results.json and prints a table.
"""
import json
from pathlib import Path

import numpy as np
from fastembed import TextEmbedding

HERE = Path(__file__).parent
corpus = json.loads((HERE / 'corpus.json').read_text())
queries = {q['id']: q for q in json.loads((HERE / 'queries.json').read_text())['queries']}
keyword = {r['id']: r for r in json.loads((HERE / 'out' / 'keyword.json').read_text())['results']}
threads = corpus['targets'] + corpus['distractors'] + [{'id': n['id'], 'question': n['text']} for n in json.loads((HERE / 'out' / 'noise.json').read_text())['noise']]
kind = {t['id']: t['kind'] for t in corpus['targets']}
MODEL = 'BAAI/bge-small-en-v1.5'


def semantic():
    model = TextEmbedding(MODEL)
    texts, owner = [], []
    for t in threads:
        for part in (t['question'], t.get('answer')):
            if part:
                texts.append(part)
                owner.append(t['id'])
    docs = np.array(list(model.embed(texts)), dtype=np.float32)
    docs /= np.linalg.norm(docs, axis=1, keepdims=True)
    ids = sorted(queries)
    ranked = {}
    for which in ('first', 'retry'):
        qv = np.array(list(model.query_embed([queries[i][which] or queries[i]['first'] for i in ids])), dtype=np.float32)
        qv /= np.linalg.norm(qv, axis=1, keepdims=True)
        for i, qid in enumerate(ids):
            best = {}
            for j in np.argsort(-(docs @ qv[i])):
                best.setdefault(owner[j], True)
                if len(best) == 20:
                    break
            ranked[(qid, which)] = list(best)
    return ranked


# The two lists combined by reciprocal rank fusion, as a hybrid search would.
def hybrid(*rankings, k=60):
    score = {}
    for r in rankings:
        for pos, tid in enumerate(r):
            score[tid] = score.get(tid, 0) + 1 / (k + pos + 1)
    return sorted(score, key=lambda t: -score[t])


# Found if the right thread is in the top 5; with a retry, in either query's top 5.
def found(first, retry=None):
    hits = {}
    for group in ('error', 'goal', 'all'):
        ids = [q for q in queries if group == 'all' or kind[q] == group]
        n = sum(1 for q in ids if q in first(q)[:5] or (retry and q in retry(q)[:5]))
        hits[group] = {'found': n, 'of': len(ids)}
    return hits


sem = semantic()
rows = {
    'keyword (the server)': found(lambda q: keyword[q]['first']),
    'keyword, one retry': found(lambda q: keyword[q]['first'], lambda q: keyword[q]['retry']),
    f'semantic ({MODEL})': found(lambda q: sem[(q, 'first')]),
    'semantic, one retry': found(lambda q: sem[(q, 'first')], lambda q: sem[(q, 'retry')]),
    'hybrid': found(lambda q: hybrid(keyword[q]['first'], sem[(q, 'first')])),
    'hybrid, one retry': found(lambda q: hybrid(keyword[q]['first'], sem[(q, 'first')]), lambda q: hybrid(keyword[q]['retry'], sem[(q, 'retry')])),
}
(HERE / 'out' / 'results.json').write_text(json.dumps({'threads': len(threads), 'queries': len(queries), 'top5': rows}, indent=1))
print(f"{len(threads)} threads, {len(queries)} queries ({sum(1 for q in queries if kind[q] == 'error')} from error messages, {sum(1 for q in queries if kind[q] == 'goal')} from goals). Right thread in the top 5:")
for name, r in rows.items():
    a = r['all']
    print(f"{name:42} {a['found']:>2} of {a['of']} ({a['found'] / a['of']:.0%})   errors {r['error']['found']}, goals {r['goal']['found']}")
