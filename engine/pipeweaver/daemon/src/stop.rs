/*
   This is recovered from the GoXLR Utility v1.0, but repurposed so that it can be used elsewhere
   to trigger async and immediate stops easily
*/

// Mixyard: the stop is a level (a watch channel) rather than a broadcast message, so a copy made
// after the trigger still sees it. With a broadcast, a task that subscribed after an early
// trigger (the audio engine refusing an unreadable profile at startup) waited forever.

use std::sync::Arc;
use tokio::sync::watch;

pub struct Stop {
    sender: Arc<watch::Sender<bool>>,
    receiver: watch::Receiver<bool>,
}

impl Stop {
    pub fn new() -> Self {
        let (sender, receiver) = watch::channel(false);
        Self {
            sender: Arc::new(sender),
            receiver,
        }
    }

    pub fn trigger(&self) {
        self.sender.send_replace(true);
    }

    /// Whether the stop has been triggered.
    pub fn triggered(&self) -> bool {
        *self.receiver.borrow()
    }

    pub async fn recv(&mut self) {
        // The sender lives as long as this Stop, so this only returns once triggered.
        let _ = self.receiver.wait_for(|&stopped| stopped).await;
    }
}

impl Clone for Stop {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
            receiver: self.sender.subscribe(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Stop;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn a_copy_made_after_the_trigger_still_stops() {
        let stop = Stop::new();
        stop.trigger();
        let mut late = stop.clone();
        timeout(Duration::from_secs(1), late.recv())
            .await
            .expect("a copy made after the trigger must stop");
        // And keeps returning, as callers re-enter recv() in select loops.
        timeout(Duration::from_secs(1), late.recv())
            .await
            .expect("recv must keep returning after a stop");
    }

    #[tokio::test]
    async fn an_untriggered_stop_waits() {
        let mut stop = Stop::new();
        assert!(
            timeout(Duration::from_millis(50), stop.recv())
                .await
                .is_err()
        );
    }
}
