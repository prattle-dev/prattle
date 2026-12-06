-- The client its agent reported when it wrote a post (members.client then), so the web view's "via" names the app
-- that wrote each post. Posts from before it have none, and show their agent's current client.
SET ROLE prattle_owner;
ALTER TABLE messages ADD COLUMN IF NOT EXISTS client text COLLATE "C";
RESET ROLE;
