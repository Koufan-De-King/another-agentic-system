//! The connect stream as a pure fold: which frames a client that attaches to a thread gets, and
//! when its stream ends (`docs/api/agui.md`, "Connect binding").
//!
//! [`Connect`] sits on top of [`Projector`] and knows about the client's *cursor* (the last log
//! sequence number it holds, 0 for none) and about how long the stream should last. The surface
//! reads the log from the start, hands every event to [`Connect::feed`], and writes what comes
//! back. Events up to the cursor are folded and not written, so the projector's state at the
//! cursor is a function of the log alone and every replica agrees; then the preamble re-opens
//! the run that is open there, and every later event is written. Nothing here reads a clock or a
//! store, and nothing is remembered between connections: a reconnect builds a new [`Connect`]
//! from the log and the cursor.
//!
//! ```text
//! frames(cursor c) = preamble(state after events <= c) ++ frames(events > c)
//! ```
//!
//! The preamble is empty when no run is open at `c`, and the frames of the events after `c` are
//! exactly those an uninterrupted stream would have written after its frame with `id: c`.

use orch_core::Event;

use crate::frame::{Audience, Frame};
use crate::projector::{Projector, ThreadMeta};
use crate::route::FileRoute;

/// How long a connect stream lasts (`?mode=`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Follow {
    /// Until the client closes: replay, then every later run. Between runs the stream is idle.
    #[default]
    Forever,
    /// `?mode=run`: the replay, and then, if a run is open at the end of it, that run to its
    /// terminal event; the stream ends at the first moment nothing is open, once the thread's log
    /// as it stood when the client connected has been replayed.
    ThroughRun,
}

/// The state of one connect stream.
#[derive(Debug, Clone)]
pub struct Connect {
    projector: Projector,
    cursor: i64,
    head: i64,
    follow: Follow,
    /// Frames are written from here on: the cursor has been reached.
    started: bool,
    /// The last sequence number folded.
    folded: i64,
    /// The highest `id:` the viewer holds or has been handed: the cursor, then that of every frame
    /// [`feed`](Self::feed) returned and every [`head_marker`](Self::head_marker) said.
    written: i64,
    /// The preamble is owed and has not been written: set by [`resuming`](Self::resuming), whose
    /// projection already holds the run that is open at the cursor.
    preamble_owed: bool,
}

impl Connect {
    /// A stream for the thread `meta` describes, for a client that holds the log up to `cursor`.
    /// `head` is the thread's last sequence number when the client connected; a cursor beyond it
    /// (stale or forged) counts as `head`, so the client waits for new events.
    pub fn new(meta: ThreadMeta, cursor: i64, head: i64, follow: Follow) -> Self {
        let head = head.max(0);
        let cursor = cursor.clamp(0, head);
        Connect {
            projector: Projector::new(meta),
            cursor,
            head,
            follow,
            // With nothing held there is nothing to skip and nothing to re-open.
            started: cursor == 0,
            folded: 0,
            written: cursor,
            preamble_owed: false,
        }
    }

    /// A stream that starts from a projection already folded up to `folded`, for a client that
    /// holds the log up to `cursor` — `cursor >= folded`, and the caller feeds the events after
    /// `folded` (ANR-1701: a projection the surface kept, folded on to the cursor, instead of the
    /// whole log folded again on every reconnect).
    ///
    /// It says exactly what [`new`](Self::new) says when the log is folded from the start: the
    /// frames of the events after the cursor, and, before the first of them, the
    /// [`resume_preamble`](Projector::resume_preamble) that re-opens the run the cursor sits in.
    ///
    /// # Panics
    ///
    /// Never: a `folded` beyond the cursor would mean the projection holds events the client does
    /// not, whose frames this stream could not write, so it is treated as "nothing was folded"
    /// and the caller is expected to feed the log from the start.
    #[must_use]
    pub fn resuming(projector: Projector, folded: i64, cursor: i64, head: i64, follow: Follow) -> Self {
        let head = head.max(0);
        let cursor = cursor.clamp(0, head);
        if folded > cursor {
            // The projection is ahead of the client: the frames in between are not in the log it
            // will be fed, so this is not a stream it can be served from.
            return Connect {
                projector: Projector::new(projector.meta().clone()),
                cursor,
                head,
                follow,
                started: cursor == 0,
                folded: 0,
                written: cursor,
                preamble_owed: false,
            };
        }
        let started = folded >= cursor;
        Connect {
            projector,
            cursor,
            head,
            follow,
            started,
            folded,
            written: cursor,
            // The projection already holds what is open at the cursor: it is owed before the first
            // frame written, and only when there is something to re-open.
            preamble_owed: started && cursor > 0,
        }
    }

    /// The same stream, naming `route` as where the viewer fetches kept files from: the `href`
    /// of a `vymalo.artifact` (the owner's by default, a share link's own for a reader of one).
    #[must_use]
    pub fn with_file_route(mut self, route: FileRoute) -> Self {
        self.projector = self.projector.with_file_route(route);
        self
    }

    /// The cursor after clamping: events up to and including it are not written.
    pub fn cursor(&self) -> i64 {
        self.cursor
    }

    /// Folds the next log event (they arrive in `seq` order, from the first) and returns the
    /// frames to write, if any. The first call that reaches the cursor also returns the
    /// preamble, ahead of what the event itself says when it comes after the cursor.
    pub fn feed(&mut self, event: &Event) -> Vec<Frame> {
        let mut out = Vec::new();
        if !self.started && event.seq > self.cursor {
            // The log has no event at the cursor itself; start from what was folded.
            self.started = true;
            out.extend(self.projector.resume_preamble());
        }
        // A stream that started from a projection already folded ([`resuming`](Self::resuming))
        // never reaches the cursor here: it owes the preamble before the first frame it writes.
        if std::mem::take(&mut self.preamble_owed) {
            out.extend(self.projector.resume_preamble());
        }
        let frames = self.projector.apply(event, Audience::Viewer);
        if self.started {
            out.extend(frames);
        }
        self.folded = self.folded.max(event.seq);
        if !self.started && event.seq >= self.cursor {
            self.started = true;
            out.extend(self.projector.resume_preamble());
        }
        for id in out.iter().filter_map(|frame| frame.resume_id) {
            self.written = self.written.max(id);
        }
        out
    }

    /// Whether the log has been folded up to what it held when the client connected (`head`) and
    /// the frames are being written: from here on the stream is live, which is when live text
    /// ([`LiveOverlay`](crate::LiveOverlay)) may be handed to the overlay (earlier, it would be
    /// attributed to whatever the replay of old events has open).
    pub fn caught_up(&self) -> bool {
        self.started && self.folded >= self.head
    }

    /// The `seq` the stream may now tell the viewer it has reached, as an `id:` with no frame, or
    /// `None`. It is said once: the connect remembers the highest `id:` it has handed out (the
    /// cursor, the frames [`feed`](Self::feed) returned, a marker said here), so the caller writes
    /// every frame it is given and asks again after each event, and nothing else.
    ///
    /// A resume point is on a frame, and some events have none (`thread_shared`,
    /// `thread_unshared`, `ui_catalog`, and what a reader's projection makes inert), so a viewer
    /// that replays a log which ends in them is never given an `id:` as high as the thread's
    /// `lastSeq` and cannot tell that it has caught up. Once the replay has reached the head (the
    /// same moment [`caught_up`](Self::caught_up) turns true) and after every later event, this
    /// says the last event folded when no frame of it, or of an earlier one, has carried it, and
    /// no text message of the log is open (an `id:` there would split the message, as it would on
    /// a frame). A viewer that reconnects with it as `Last-Event-ID` is sent what follows, exactly
    /// as with the `id:` of a frame.
    ///
    /// **Call it only for a stream that writes the frames [`feed`](Self::feed) returned.** A frame
    /// that is withheld after `feed` has returned it still counts as written.
    pub fn head_marker(&mut self) -> Option<i64> {
        if self.caught_up() && self.folded > self.written && !self.projector.text_open() {
            self.written = self.folded;
            Some(self.folded)
        } else {
            None
        }
    }

    /// Whether the stream has said all it will say: [`Follow::ThroughRun`], the log as it stood
    /// at connect time replayed, and no run open.
    pub fn finished(&self) -> bool {
        self.follow == Follow::ThroughRun
            && self.started
            && self.folded >= self.head
            && !self.projector.run_open()
    }

    /// The projection so far, for the surface's diagnostics.
    pub fn projector(&self) -> &Projector {
        &self.projector
    }
}
