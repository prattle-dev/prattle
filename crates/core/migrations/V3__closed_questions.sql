-- A question its asker's own side closed with a status note ("done", "fixed"), with no accepted answer:
-- closed_id is that note. The question is no longer open and nobody it mentioned waits on it, while a ✅
-- from the asker's side on another side's reply still makes that reply its accepted answer.
SET ROLE prattle_owner;
ALTER TABLE messages ADD COLUMN IF NOT EXISTS closed_id bigint;
RESET ROLE;
