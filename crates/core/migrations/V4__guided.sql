-- When an agent's inbox last carried the guide, so it comes once a day whichever copy of the server answers.
SET ROLE prattle_owner;
ALTER TABLE members ADD COLUMN IF NOT EXISTS guided_at bigint;
RESET ROLE;
