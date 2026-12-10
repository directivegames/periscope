//! The queue of control messages to the viewer, and its one writer.
//!
//! The queue has a limit, so a viewer that stops reading cannot make the
//! host hold messages without end. When it is full, new messages are
//! dropped: pointer positions and stats come again within a second, and a
//! viewer that reads nothing for this long is about to time out anyway.

use periscope_core::wire::ControlMessage;
use tokio::sync::mpsc::{self, Receiver, error::TrySendError};

/// Messages waiting for the viewer at most.
pub const CAPACITY: usize = 256;

/// The session is over: nobody reads the queue any more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

/// Sends control messages to the viewer. Cloned for each thread that sends.
#[derive(Debug, Clone)]
pub struct Outbox(mpsc::Sender<ControlMessage>);

pub fn channel() -> (Outbox, Receiver<ControlMessage>) {
    let (tx, rx) = mpsc::channel(CAPACITY);
    (Outbox(tx), rx)
}

impl Outbox {
    /// Queues a message without waiting. A message that does not fit is
    /// dropped. Fails only once the session is over.
    pub fn send(&self, message: ControlMessage) -> Result<(), Closed> {
        match self.0.try_send(message) {
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Closed(_)) => Err(Closed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_drops_new_messages_and_keeps_the_old() {
        let (out, mut rx) = channel();
        for _ in 0..CAPACITY + 10 {
            assert_eq!(out.send(ControlMessage::RequestKeyframe), Ok(()));
        }
        let mut queued = 0;
        while rx.try_recv().is_ok() {
            queued += 1;
        }
        assert_eq!(queued, CAPACITY);
    }

    #[test]
    fn sending_after_the_session_ends_fails() {
        let (out, rx) = channel();
        drop(rx);
        assert_eq!(out.send(ControlMessage::RequestKeyframe), Err(Closed));
    }
}
