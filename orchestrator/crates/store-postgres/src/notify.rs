//! The `NOTIFY`s of this crate: one statement carries a batch of pieces (ANR-1703).
//!
//! `pg_notify` is a function, so its calls are rows of a `SELECT` over `unnest` rather than
//! statements of their own: the pieces of one publish, or the hints of one commit (the thread, the
//! outbox and the inbox), are one round trip and one implicit transaction where they were one
//! round trip each. A listener hears them in the order the statement produced the rows, which is
//! the order they were given.
//!
//! **The payload bound is per notification, never per batch.** A `NOTIFY` carries less than
//! 8 000 bytes (*verified 2026-11-29* on PostgreSQL 18: 7 999 bytes is accepted, 8 000 is `ERROR:
//! payload string too long`), and the port keeps the number as `MAX_PAYLOAD_BYTES` = 7 999
//! (ADR 0015, open question 25). Each row is one notification with its own payload, so batching
//! never adds payloads together and never makes one too long; what the live encoder guarantees per
//! piece (`encode_live`) stays the guarantee here.
//!
//! [`BATCH_BYTES`] and [`BATCH_PIECES`] bound the **statement**: the driver serialises the whole
//! parameter before it sends it, and a statement that fails loses every piece in it (the port's
//! `publish_live` is best effort). A batch over either bound is split into several statements, in
//! order, each awaited before the next runs, so nothing is reordered and nothing is lost — see
//! [`batches`].
//!
//! One thing the server does that a caller must know: **identical `(channel, payload)` pairs in one
//! transaction are delivered once** (*verified 2026-11-29* on PostgreSQL 18: three identical
//! payloads in one statement arrive as one notification). Nothing here sends a duplicate — the
//! pieces of one publish differ by their byte offset and the hints of one commit differ by their
//! channel — and a caller that means to send the same payload twice must send it in two statements,
//! as it had to when every piece was its own statement.

use std::ops::Range;

use crate::sql::{Executor, SqlError, query};

/// One notification: the channel and the payload.
type Row<'a> = (&'a str, &'a str);

/// The most payload bytes one statement carries, and the most pieces.
///
/// Postgres's own limit is per notification and is not these; they keep one statement small. Twice
/// the longest text the relay holds for a refresh (`live_max_bytes`, 64 KiB by default, ADR 0027),
/// so a whole reply's refresh is still one statement; sixty-four pieces, because the relay follows
/// at most eight replies and a refresh of the longest text it holds is eleven pieces.
pub(crate) const BATCH_BYTES: usize = 2 * 64 * 1024;
/// See [`BATCH_BYTES`].
pub(crate) const BATCH_PIECES: usize = 64;

/// One statement, one notification per row: the channel and the payload of each are the row's.
///
/// `unnest` with several arrays produces the rows in array order, and the target list is evaluated
/// per row as the rows come, so the notifications are queued in the order of the arrays (proven
/// against a listener by `tests/postgres.rs`, "every piece of one publish arrives, in order", and
/// against a session that listens to itself, 2026-11-29).
const NOTIFY_ROWS: &str = "SELECT pg_notify(c, p) FROM unnest($1::text[], $2::text[]) AS u(c, p)";

/// Sends `rows` — `(channel, payload)` — as notifications, in order, in as few statements as the
/// bounds allow. No row is no statement.
///
/// Runs where `exec` points: a pool (one connection per statement, each statement finished before
/// the next starts) or a transaction (delivered when it commits).
///
/// # Errors
/// The driver's. A batch that fails ends the send: the rows after it are not sent, as one statement
/// per piece left them unsent.
pub(crate) async fn notify<'c>(
    exec: impl Into<Executor<'c>>,
    rows: &[Row<'_>],
) -> Result<(), SqlError> {
    let ex: Executor<'c> = exec.into();
    for range in batches(rows) {
        let batch = &rows[range];
        let channels: Vec<&str> = batch.iter().map(|(channel, _)| *channel).collect();
        let payloads: Vec<&str> = batch.iter().map(|(_, payload)| *payload).collect();
        query(NOTIFY_ROWS)
            .bind(channels)
            .bind(payloads)
            .execute(ex)
            .await?;
    }
    Ok(())
}

/// The batches `rows` is sent in, in order, as index ranges: each within [`BATCH_BYTES`] and
/// [`BATCH_PIECES`].
fn batches(rows: &[Row<'_>]) -> Vec<Range<usize>> {
    batches_within(rows, BATCH_BYTES, BATCH_PIECES)
}

/// [`batches`], with the bounds given, so that a test can reach the split with a handful of rows.
///
/// A payload wider than `max_bytes` is a batch of its own: the encoder already cut it to what one
/// notification carries, and the statement must not refuse it here.
fn batches_within(rows: &[Row<'_>], max_bytes: usize, max_pieces: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0usize, 0usize);
    for (at, (_, payload)) in rows.iter().enumerate() {
        let full = at > start && (bytes + payload.len() > max_bytes || at - start >= max_pieces);
        if full {
            out.push(start..at);
            start = at;
            bytes = 0;
        }
        bytes += payload.len();
    }
    if start < rows.len() {
        out.push(start..rows.len());
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn rows(payloads: &[&'static str]) -> Vec<Row<'static>> {
        payloads.iter().map(|p| ("orch_live", *p)).collect()
    }

    fn widths(rows: &[Row<'_>], range: &Range<usize>) -> usize {
        rows[range.clone()].iter().map(|(_, p)| p.len()).sum()
    }

    /// Nothing to send is no statement: an empty batch would still be a round trip.
    #[test]
    fn no_row_is_no_statement() {
        assert!(batches(&[]).is_empty());
    }

    /// The ordinary case is one statement, and every row keeps its order.
    #[test]
    fn the_rows_that_fit_are_one_batch_in_order() {
        let rows = rows(&["a", "bb", "ccc"]);
        assert_eq!(batches(&rows), vec![0..3]);
    }

    /// A batch that would exceed either bound is split, in order, and every row is in exactly one
    /// batch: nothing is dropped and nothing is repeated.
    #[test]
    fn a_batch_over_a_bound_is_split_in_order_and_loses_nothing() {
        let rows = rows(&["aa", "bb", "cc", "dd", "ee"]);
        // Bytes: three rows of two bytes per batch.
        assert_eq!(
            batches_within(&rows, 6, 100),
            [0..3, 3..5],
            "split on the byte bound"
        );
        // Pieces: two rows per batch.
        assert_eq!(
            batches_within(&rows, usize::MAX, 2),
            [0..2, 2..4, 4..5],
            "split on the piece bound"
        );
        let split = batches_within(&rows, 6, 2);
        let mut joined: Vec<Row<'_>> = Vec::new();
        for range in &split {
            joined.extend_from_slice(&rows[range.clone()]);
        }
        assert_eq!(
            joined, rows,
            "the order of the rows is the order of the batches"
        );
        for range in &split {
            assert!(widths(&rows, range) <= 6 && range.len() <= 2, "{range:?}");
        }
    }

    /// A payload wider than the byte bound is not refused and not cut here: it is a batch of its
    /// own (the encoder cut it to what one notification carries).
    #[test]
    fn a_payload_wider_than_the_byte_bound_is_a_batch_of_its_own() {
        let rows = rows(&["xxxxxxxxxx", "y", "zz"]);
        assert_eq!(
            batches_within(&rows, 4, 100),
            [0..1, 1..3],
            "the wide row alone, then what fits"
        );
        assert_eq!(widths(&rows, &(0..1)), 10);
    }

    /// The real bounds: a whole reply's refresh (sixty-four KiB of text, eleven pieces of the
    /// relay's six) is one statement, and a batch is never the notification limit.
    #[test]
    fn a_whole_refresh_is_one_statement() {
        // The bounds, pinned at compile time: eleven pieces of the relay's six KiB fit in one batch,
        // and one notification carries one piece, never the batch.
        const {
            assert!(BATCH_BYTES >= 11 * 6 * 1024);
            assert!(BATCH_PIECES >= 11);
        };
        let pieces: Vec<String> = (0..11).map(|_| "x".repeat(6 * 1024)).collect();
        let rows: Vec<Row<'_>> = pieces.iter().map(|p| ("orch_live", p.as_str())).collect();
        assert_eq!(batches(&rows), vec![0..11]);
    }
}
