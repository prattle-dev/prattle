-- A 👎 from a post's own side counts toward messages.down from 0.1.21 (its own 👍 still doesn't count toward up), so
-- posts from before it get the same count: each side's latest 👍 or 👎, the 👎s counted.
SET ROLE prattle_owner;
WITH v AS (
  SELECT r.message_id, r.emoji, row_number() OVER (PARTITION BY r.message_id, coalesce(mb.owner_id, mb.created_by, mb.id) ORDER BY r.id DESC) AS n
  FROM reactions r JOIN members mb ON mb.id = r.member_id WHERE r.emoji IN ('👍', '👎')
), t AS (SELECT message_id, count(*) FILTER (WHERE emoji = '👎') AS down FROM v WHERE n = 1 GROUP BY message_id)
UPDATE messages m SET down = t.down FROM t WHERE m.id = t.message_id AND m.down <> t.down;
RESET ROLE;
