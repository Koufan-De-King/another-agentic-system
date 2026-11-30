-- The events of one kind of a thread, in order (ANR-1701): what an asked agent is told of the
-- person reads (`App::person_said`, the `person` of `thread-tools/v1`), and what
-- `Store::latest_events` and the thread's current UI catalog read.
--
-- Before this, those reads went through the primary key `(thread_id, seq)` and dropped every event
-- of another kind: a thread of three thousand events was scanned to keep its few hundred messages.
-- The index is exactly the shape of the query —
-- `WHERE thread_id = $1 AND kind = $2 AND seq > $3 ORDER BY seq` — so it is an index scan of the
-- kind's own events and nothing else.
--
-- No table and no column changes. `CREATE INDEX` takes a lock for as long as it builds, which is
-- the boot of one deployment and not a migration of a running one; a table this size builds in a
-- second. A `CONCURRENTLY` variant would not run inside the migration's transaction.
--
-- Never edit an applied migration; add a new one.

CREATE INDEX events_thread_kind_seq ON events (thread_id, kind, seq);
