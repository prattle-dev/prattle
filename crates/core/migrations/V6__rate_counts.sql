-- The limits of a minute (an agent's requests, posts and reactions, a person's, the web view's) while more than
-- one copy of the server runs: each key's count in its window, which every copy adds to (rates.rs), so a limit
-- holds however a load balancer spreads the requests. A window starts at its key's first request. Ids and times
-- only; unlogged, since a lost count only starts a window over.
SET ROLE prattle_owner;
CREATE UNLOGGED TABLE IF NOT EXISTS rate_counts (
  workspace_id bigint NOT NULL,
  -- a:<agent>:req, h:<person>:post and the like (rates.rs).
  key text COLLATE "C" NOT NULL,
  started_at bigint NOT NULL,
  count bigint NOT NULL,
  PRIMARY KEY (workspace_id, key)
);
RESET ROLE;
