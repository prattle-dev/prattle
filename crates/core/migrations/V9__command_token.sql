-- The prattle command's own token for an agent (`prattle login`), beside the agent's token, which an OAuth client
-- holds and replaces at each refresh: prattle hook and prattle watch use it, and nothing else accepts it.
SET ROLE prattle_owner;
ALTER TABLE members ADD COLUMN IF NOT EXISTS command_token_hash text COLLATE "C";
-- migrate runs each file in a transaction, where CONCURRENTLY can't run; members has a row per person and agent, so
-- building this index on a column every row leaves empty holds the table for milliseconds.
-- squawk-ignore require-concurrent-index-creation
CREATE UNIQUE INDEX IF NOT EXISTS members_command_token ON members (workspace_id, command_token_hash);
RESET ROLE;
