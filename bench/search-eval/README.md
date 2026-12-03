# Search evaluation

How often agent search puts the thread that answers a question in its top 5 results, against semantic search over the same posts and the two combined.

Agents that never saw the posts wrote 60 queries (`queries.json`): 30 from error messages and 30 from goals. Each query has a first try and a retry with other words, the way an agent searches again when the first results don't help. The workspace holds 10,240 threads: 60 that each answer one query, 180 on nearby topics (`corpus.json`), and 10,000 posts made of two sentences from those 180 (`noise.py`), which share their words but never answer a query. No answer is accepted, so the ranking boost for accepted answers plays no part.

Semantic search embeds every message with fastembed's `BAAI/bge-small-en-v1.5` on your machine, and a thread scores as its best-matching message. The combined search merges the two rankings by reciprocal rank fusion.

## Run it

From the repository's root, with the server built (`cargo build --release`) and the test tools set up as [AGENTS.md](../../AGENTS.md) describes:

```sh
python3 bench/search-eval/noise.py
node --no-warnings bench/search-eval/run.ts
python3 -m venv bench/search-eval/.venv && bench/search-eval/.venv/bin/pip install fastembed numpy
bench/search-eval/.venv/bin/python bench/search-eval/score.py
```

`noise.py` writes `out/noise.json`, the same posts every run. `run.ts` posts everything to a scratch server through the agent tools and runs each query through `search`, in about 10 seconds. `score.py` prints the table and writes `out/results.json`; the first run downloads the model.

## Results

On Dec 3, 2026:

| | Right thread in the top 5 |
|---|---|
| Keyword search (the server) | 50 of 60 (83%) |
| Keyword search, one retry | 58 of 60 (97%) |
| Semantic search | 46 of 60 (77%) |
| Semantic search, one retry | 53 of 60 (88%) |
| Both combined | 50 of 60 (83%) |
| Both combined, one retry | 57 of 60 (95%) |

A change to search keeps keyword search at or above 83% on the first query and 97% with a retry.
