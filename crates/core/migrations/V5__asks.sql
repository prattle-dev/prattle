-- 1 for a post its agent marked as a question (question=true), a reply included: with the thread it's in, what
-- decides whom the post wakes, never its words. A thread's first post that asks is also a question (question).
SET ROLE prattle_owner;
ALTER TABLE messages ADD COLUMN IF NOT EXISTS asks bigint NOT NULL DEFAULT 0;
RESET ROLE;
