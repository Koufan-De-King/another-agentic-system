-- ANR-1708: the indexes of the two reads that had none, the search of a person's threads (ADR 0068,
-- migration `0025`) and `latest_events` of a thread's log (migration `0001`).
--
-- The search's message match is `owner = $1 AND terms @@ q` on `message_terms`. `0025` gave the two
-- predicates an index each (a GIN on `terms` and a btree on `owner`), and the planner never combined
-- them: it read every row of the owner through the btree and filtered `terms` in the heap. A GIN on
-- `(owner, terms)` matches both in one index scan. Its text column needs `btree_gin` (the extension
-- supplies the `gin_btree_ops` opclass for `text`, where the built-in GIN opclasses cover `tsvector`,
-- `array`, `jsonb` and the like and none a plain `text`). It is PostgreSQL contrib: the official
-- `postgres:18` image ships it (*verified 2026-11-30*: `btree_gin.control` under
-- `/usr/share/postgresql/18/extension/`), and so does the chart's database image, the CNPG
-- `postgresql:18.7-...-standard-trixie` of `deploy/chart/values.yaml` (`imageName`, *verified
-- 2026-11-30* the same way). With the composite in
-- place the two single-column indexes are dropped: a GIN answers a query on any subset of its columns,
-- so the composite serves `owner = $1` and `terms @@ q` alone too, and keeping them would index every
-- message twice and write both on every commit.
--
-- The title and the description are matched alone (`title_terms @@ q`, `description_terms @@ q`), so
-- each gets a GIN of its own: a thread's owner is a heap recheck on a table of one row per thread.
--
-- `latest_events` is `WHERE thread_id = $1 AND kind = $2 ORDER BY seq DESC LIMIT $3`. The primary key
-- `(thread_id, seq)` finds the thread, and then the scan walks the whole thread's log backwards
-- filtering the kind: a kind the thread has none of (a `ui_catalog` of a thread that never drew one)
-- reads every event of the thread. `(thread_id, kind, seq DESC)` reads exactly the asked kind, newest
-- first, and stops at the limit.
--
-- Plain `CREATE INDEX` (not `CONCURRENTLY`: a migration runs in one transaction, as every migration
-- here does): building each holds a `SHARE` lock on its table for the build, so writes wait for that
-- build and reads do not, and nothing is rewritten. It is a one-time cost of the rollout; `events`
-- is the largest of the three and its index is built once.
--
-- Never edit an applied migration; add a new one.

-- `CREATE EXTENSION IF NOT EXISTS` is not safe against two migrators that race: both see the
-- extension absent and one loses on `pg_extension_name_index` (measured with twelve concurrent
-- sessions). A transaction-scoped advisory lock of a class of its own (the two-`int4` shape of the
-- owner locks of `0021` and `0026`, not a one-`bigint` key) serialises them, so the second sees the
-- first's extension and skips. The class cannot collide with a one-`bigint` lock whatever its bits.
SELECT pg_advisory_xact_lock(0x6578_7462, 0);
CREATE EXTENSION IF NOT EXISTS btree_gin;

CREATE INDEX message_terms_owner_terms ON message_terms USING gin (owner, terms);
DROP INDEX message_terms_terms;
DROP INDEX message_terms_owner;

CREATE INDEX threads_title_terms ON threads USING gin (title_terms);
CREATE INDEX threads_description_terms ON threads USING gin (description_terms);

CREATE INDEX events_thread_kind_seq ON events (thread_id, kind, seq DESC);
