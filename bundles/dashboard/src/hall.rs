// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//      http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! The hall of a talk (topic `audience`) for the screen, without SDV: the bundle gives it the
//! topic's publishers and messages (lib.rs), the test makes them.
//!
//! A subscription goes on when its publisher is gone, without a word, and the last count would
//! stay on the screen as if it were now. So the publishers are watched as well.

use everyware_catalog::audience::Audience;
use futures_util::stream::{Stream, StreamExt};
use log::{error, info, warn};
use std::fmt::Debug;
use std::future::Future;

/// Shows every message, and a hall that is not heard once its publisher is gone; then it waits for
/// the next one. `there`: a publisher came (true) or went (false), those from before first.
/// `subscribe` gives the messages, the last one from before first. Ends when either gives up.
pub async fn follow<M, E, F>(mut there: impl Stream<Item = bool> + Unpin, mut subscribe: impl FnMut() -> F, mut show: impl FnMut(Audience))
where
    M: Stream<Item = Result<Vec<Audience>, E>> + Unpin,
    E: Debug,
    F: Future<Output = Option<M>>,
{
    // a new publisher may be there before the old one is gone
    let mut publishers = 0u32;
    let mut configured = false;
    loop {
        while publishers == 0 {
            match there.next().await {
                Some(came) => publishers += u32::from(came),
                None => return,
            }
        }
        let Some(mut messages) = subscribe().await else { return };
        info!("subscribed to Audience#audience");
        let watched = loop {
            tokio::select! {
                // what is still on its way from a publisher that is gone is old
                biased;
                change = there.next() => match change {
                    Some(true) => publishers += 1,
                    Some(false) => {
                        publishers = publishers.saturating_sub(1);
                        if publishers == 0 {
                            break true;
                        }
                    }
                    None => break false,
                },
                message = messages.next() => match message {
                    Some(Ok(halls)) => for hall in halls {
                        configured = hall.configured;
                        show(hall);
                    },
                    Some(Err(e)) => error!("Error receiving message on Audience#audience: {e:?}"),
                    None => break false,
                },
            }
        };
        warn!("nobody publishes Audience#audience any more");
        if configured {
            let mut gone = Audience::new();
            gone.configured = true;
            show(gone);
        }
        if !watched {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

    type Messages = Result<Vec<Audience>, String>;

    /// The receiver as a stream.
    fn stream<T>(rx: UnboundedReceiver<T>) -> impl Stream<Item = T> + Unpin {
        Box::pin(futures_util::stream::unfold(rx, |mut rx| async { rx.recv().await.map(|t| (t, rx)) }))
    }

    fn hall(configured: bool, online: u32) -> Audience {
        let mut a = Audience::new();
        (a.configured, a.connected, a.online) = (configured, configured, online);
        a
    }

    /// Runs `test` beside `follow`: it gets the publishers' side, a subscription's messages and
    /// what the screen has got so far (whether it is connected, and the count).
    fn beside<T: Future<Output = ()>>(test: impl FnOnce(UnboundedSender<bool>, UnboundedReceiver<UnboundedSender<Messages>>, &'static RefCell<Vec<(bool, u32)>>) -> T) {
        let shown: &'static RefCell<Vec<(bool, u32)>> = Box::leak(Box::default());
        let (there_tx, there) = unbounded_channel();
        let (subscribed_tx, subscribed) = unbounded_channel();
        let subscribe = || {
            let (tx, rx) = unbounded_channel::<Messages>();
            let _ = subscribed_tx.send(tx);
            std::future::ready(Some(stream(rx)))
        };
        let follow = follow(stream(there), subscribe, |a| {
            assert!(a.configured || a.online == 0);
            shown.borrow_mut().push((a.connected, a.online));
        });
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            tokio::select! {
                () = follow => panic!("it ended"),
                () = test(there_tx, subscribed, shown) => {}
            }
        });
    }

    /// Everything that is on its way arrives.
    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn a_bundle_that_is_gone_leaves_no_count_behind_and_a_new_one_is_heard() {
        beside(|there, mut subscribed, shown| async move {
            there.send(true).unwrap();
            let messages = subscribed.recv().await.unwrap();
            messages.send(Ok(vec![hall(true, 86), hall(true, 87)])).unwrap();
            settle().await;
            assert_eq!(*shown.borrow(), [(true, 86), (true, 87)]);
            // the subscription does not end; a message that was still on its way is old
            there.send(false).unwrap();
            messages.send(Ok(vec![hall(true, 88)])).unwrap();
            settle().await;
            assert_eq!(shown.borrow()[2..], [(false, 0)]);
            there.send(true).unwrap();
            let messages = subscribed.recv().await.unwrap();
            messages.send(Ok(vec![hall(true, 90)])).unwrap();
            settle().await;
            assert_eq!(shown.borrow()[3..], [(true, 90)]);
        });
    }

    #[test]
    fn a_new_publisher_before_the_old_one_is_gone_keeps_the_hall() {
        beside(|there, mut subscribed, shown| async move {
            there.send(true).unwrap();
            let messages = subscribed.recv().await.unwrap();
            messages.send(Ok(vec![hall(true, 87)])).unwrap();
            there.send(true).unwrap();
            there.send(false).unwrap();
            settle().await;
            messages.send(Ok(vec![hall(true, 88)])).unwrap();
            settle().await;
            assert_eq!(*shown.borrow(), [(true, 87), (true, 88)]);
        });
    }

    #[test]
    fn a_house_without_an_audience_gets_none_when_the_bundle_goes() {
        beside(|there, mut subscribed, shown| async move {
            there.send(true).unwrap();
            let messages = subscribed.recv().await.unwrap();
            messages.send(Ok(vec![hall(false, 0)])).unwrap();
            settle().await;
            there.send(false).unwrap();
            settle().await;
            assert_eq!(shown.borrow().len(), 1);
        });
    }
}
