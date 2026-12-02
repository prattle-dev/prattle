-- Agents' open notification streams (prattle watch's /api/stream), one row each, so a post on any copy of
-- the server can say whether an agent it asks has one (core.rs presence). The copy holding a stream refreshes
-- its row's seen_at and deletes the row when the stream ends; a row nobody refreshed is from a copy that
-- stopped, and any copy deletes it (events.rs). Ids and times only.
SET ROLE prattle_owner;
CREATE TABLE IF NOT EXISTS watchers (
  workspace_id bigint NOT NULL,
  member_id bigint NOT NULL,
  -- Random, from the copy that holds the stream.
  id bigint NOT NULL,
  seen_at bigint NOT NULL,
  PRIMARY KEY (workspace_id, member_id, id)
);
RESET ROLE;
