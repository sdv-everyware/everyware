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

//! The house and the server: `follow` keeps what the server says, `tell` says night or day to it.
//! Neither ends, and neither log line names the server.
//!
//! The server sends a sign of life every few seconds. A connection without one is dead, whatever
//! TCP thinks of it, and its count is no count any more.

use crate::config::Config;
use crate::events::Events;
use crate::hall::{of_state, offline};
use everyware_catalog::audience::{Audience, AudienceMode};
use everyware_https::server::{Server, Stream};
use log::{error, info, warn};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{sleep, timeout, timeout_at, Instant};

const STREAM: &str = "/presenter/stream";
const MODE: &str = "/mode";
/// The answer to a mode has no body to speak of.
const MAX_ANSWER: usize = 4096;

/// The times of the two loops.
#[derive(Clone, Copy, Debug)]
pub struct Times {
    /// Without a word from the server for so long the connection is dead (its sign of life comes
    /// every 4 s).
    pub silence: Duration,
    /// A connection the server closed may come back within this before the house shows it.
    pub grace: Duration,
    /// The wait before a new try: the first one, doubled each time, up to the last one.
    pub again: Duration,
    pub again_most: Duration,
    /// A night or a day that did not get through is not tried any longer than this; the server
    /// gets it when it is back (`follow`).
    pub keep: Duration,
    /// A server that does not answer a mode within this is asked anew; the next mode waits no longer.
    pub answer: Duration,
}

impl Default for Times {
    fn default() -> Self {
        let s = Duration::from_secs;
        Times { silence: s(10), grace: s(3), again: Duration::from_millis(500), again_most: s(10), keep: s(60), answer: s(4) }
    }
}

/// How long to wait before each new try.
struct Backoff {
    next: Duration,
    times: Times,
}

impl Backoff {
    fn new(times: Times) -> Self {
        Backoff { next: times.again, times }
    }

    fn next(&mut self) -> Duration {
        let wait = self.next;
        self.next = (wait * 2).min(self.times.again_most);
        wait
    }
}

/// The hall into `hall`, for as long as the bundle runs. A server that comes back with another
/// mode than the phones had gets that one again, through `wishes` (`owed`).
pub async fn follow(config: Config, hall: watch::Sender<Audience>, wishes: watch::Sender<Option<Wish>>, times: Times) {
    let mut backoff = Backoff::new(times);
    // when a connection went whose count the house still shows
    let mut lost: Option<Instant> = None;
    // the server's mode, and since when
    let mut said: Option<(AudienceMode, Instant)> = None;
    let mut wait = Duration::ZERO;
    loop {
        let (mut listening, first) = {
            let connect = heard(&config, wait, &mut backoff, times.silence);
            tokio::pin!(connect);
            let back = match lost {
                Some(at) => timeout_at(at + times.grace, &mut connect).await.ok(),
                None => None,
            };
            match back {
                Some(heard) => heard,
                None => {
                    set(&hall, offline());
                    connect.await
                }
            }
        };
        info!("the server is heard: {} online", first.online);
        let wish = *wishes.borrow();
        let owed = owed(wish, said, first.mode.enum_value_or_default());
        note(&mut said, &first);
        set(&hall, first);
        if let Some(mode) = owed {
            info!("the server came back with another mode: {mode:?} again");
            wishes.send_replace(Some(Wish { mode, at: Instant::now() }));
        }
        let since = Instant::now();
        let silent = loop {
            match timeout(times.silence, listening.next()).await {
                Ok(Ok(Some(state))) => {
                    note(&mut said, &state);
                    set(&hall, state);
                }
                Ok(Ok(None)) => {}
                Ok(Err(err)) => {
                    warn!("the server's stream ended ({err})");
                    break false;
                }
                Err(_) => {
                    warn!("no word from the server for {} s", times.silence.as_secs());
                    break true;
                }
            }
        };
        // a server that takes a connection and drops it again is not asked at full speed
        if since.elapsed() > times.again_most {
            backoff = Backoff::new(times);
        }
        lost = (!silent).then(Instant::now);
        wait = backoff.next();
    }
}

fn note(said: &mut Option<(AudienceMode, Instant)>, state: &Audience) {
    let mode = state.mode.enum_value_or_default();
    if said.is_none_or(|(was, _)| was != mode) {
        *said = Some((mode, Instant::now()));
    }
}

/// The mode to tell a server that was away and is back with `now`. The phones had what was the
/// newest: the house's `wish`, or what the server `said` since (the presenter's page changes it
/// too). A server that starts again begins with night, so night over a day is a loss, and a day
/// over a night is somebody's wish that is not ours to undo. A wish it never took counts always.
fn owed(wish: Option<Wish>, said: Option<(AudienceMode, Instant)>, now: AudienceMode) -> Option<AudienceMode> {
    let untaken = wish.filter(|w| said.is_none_or(|(mode, since)| w.mode != mode && w.at >= since)).map(|w| w.mode);
    let lost = said.map(|(mode, _)| mode).filter(|_| now == AudienceMode::AUDIENCE_NIGHT);
    untaken.or(lost).filter(|mode| *mode != now)
}

/// The server's stream after `wait` and as many tries as it takes.
async fn heard(config: &Config, mut wait: Duration, backoff: &mut Backoff, silence: Duration) -> (Listening, Audience) {
    loop {
        sleep(wait).await;
        match Listening::to(&config.server, &config.secret, silence).await {
            Ok(heard) => return heard,
            Err(err) => {
                wait = backoff.next();
                warn!("the server is not there ({err}); again in {} ms", wait.as_millis());
            }
        }
    }
}

fn set(hall: &watch::Sender<Audience>, now: Audience) {
    hall.send_if_modified(|was| {
        let new = *was != now;
        *was = now;
        new
    });
}

/// An open stream of the server.
struct Listening {
    stream: Stream,
    events: Events,
}

impl Listening {
    /// A connection, and the state the server sends on it at once.
    async fn to(server: &Server, secret: &str, silence: Duration) -> Result<(Listening, Audience), String> {
        let stream = server.events(STREAM, secret).await.map_err(|err| err.to_string())?;
        let mut listening = Listening { stream, events: Events::default() };
        let first = async {
            loop {
                if let Some(state) = listening.next().await? {
                    return Ok(state);
                }
            }
        };
        let first = timeout(silence, first).await.map_err(|_| "no state from it".to_string()).and_then(|state| state)?;
        Ok((listening, first))
    }

    /// The next word of the server: the newest state in it, or None for a sign of life.
    async fn next(&mut self) -> Result<Option<Audience>, String> {
        let piece = self.stream.next().await.map_err(|err| err.to_string())?.ok_or("closed")?;
        let mut state = None;
        for event in self.events.push(&piece)? {
            if event.name == "state" {
                state = Some(of_state(&event.data).ok_or("a state that was not agreed")?);
            }
        }
        Ok(state)
    }
}

/// A night or a day the house asked for, and when.
#[derive(Clone, Copy, Debug)]
pub struct Wish {
    pub mode: AudienceMode,
    pub at: Instant,
}

/// What became of a mode.
#[derive(Debug, PartialEq, Eq)]
enum Told {
    Taken,
    /// The server does not want it, now or later.
    Refused(u16),
    Again(String),
}

/// The newest wish to the server, for as long as the bundle runs. One request after the other: an
/// old one never arrives after a new one.
pub async fn tell(config: Config, mut wishes: watch::Receiver<Option<Wish>>, times: Times) {
    let mut backoff = Backoff::new(times);
    loop {
        let wish = *wishes.borrow_and_update();
        let again = match wish {
            None => None,
            Some(wish) if wish.at.elapsed() > times.keep => {
                error!("{:?} did not get through: given up", wish.mode);
                None
            }
            Some(wish) => match told(&config, wish.mode, times.answer).await {
                Told::Taken => {
                    info!("the server took {:?}", wish.mode);
                    None
                }
                Told::Refused(status) => {
                    error!("the server refused {:?}: HTTP {status}{}", wish.mode, if status == 401 { " (the secret)" } else { "" });
                    None
                }
                Told::Again(why) => {
                    let wait = backoff.next();
                    warn!("{:?} did not get through ({why}); again in {} ms", wish.mode, wait.as_millis());
                    Some(wait)
                }
            },
        };
        let changed = match again {
            None => {
                backoff = Backoff::new(times);
                wishes.changed().await
            }
            // a new wish does not wait for the old one's next try
            Some(wait) => timeout(wait, wishes.changed()).await.unwrap_or(Ok(())),
        };
        if changed.is_err() {
            return;
        }
    }
}

async fn told(config: &Config, mode: AudienceMode, within: Duration) -> Told {
    let json = match mode {
        AudienceMode::AUDIENCE_NIGHT => r#"{"mode":"night"}"#,
        AudienceMode::AUDIENCE_DAY => r#"{"mode":"day"}"#,
        AudienceMode::AUDIENCE_MODE_UNKNOWN => return Told::Refused(0),
    };
    match config.server.post_json(MODE, &config.secret, json, MAX_ANSWER, within).await {
        Ok(reply) if (200..300).contains(&reply.status) => Told::Taken,
        Ok(reply) if reply.status == 429 || reply.status >= 500 => Told::Again(format!("HTTP {}", reply.status)),
        Ok(reply) => Told::Refused(reply.status),
        Err(err) => Told::Again(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AudienceMode::{AUDIENCE_DAY as DAY, AUDIENCE_NIGHT as NIGHT};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const SECRET: &str = "a-secret-for-a-test";
    const HEAD: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    const MS: fn(u64) -> Duration = Duration::from_millis;
    const FAST: Times = Times { silence: Duration::from_millis(300), grace: Duration::from_millis(200), again: Duration::from_millis(20), again_most: Duration::from_millis(80), keep: Duration::from_millis(600), answer: Duration::from_millis(150) };

    async fn server() -> (TcpListener, Config) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let json = serde_json::json!({ "url": format!("http://{}", listener.local_addr().unwrap()), "secret": SECRET }).to_string();
        (listener, Config::parse(json.as_bytes(), true).unwrap())
    }

    /// The request of the next connection, up to its end.
    async fn request(listener: &TcpListener) -> (TcpStream, String) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (mut text, mut piece) = (String::new(), [0; 1024]);
        loop {
            let n = socket.read(&mut piece).await.unwrap();
            text.push_str(std::str::from_utf8(&piece[..n]).unwrap());
            let body = text.split_once("\r\n\r\n").map(|(head, body)| {
                let length = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()));
                body.len() >= length.unwrap_or(0)
            });
            if n == 0 || body == Some(true) {
                return (socket, text);
            }
        }
    }

    fn state(mode: &str, lights: &[u32]) -> String {
        format!("event: state\ndata: {{\"mode\":\"{mode}\",\"online\":{},\"lights\":{lights:?}}}\n\n", lights.len())
    }

    async fn until(hall: &mut watch::Receiver<Audience>, what: impl FnMut(&Audience) -> bool) -> Audience {
        timeout(MS(3000), hall.wait_for(what)).await.expect("in time").unwrap().clone()
    }

    fn run<F: std::future::Future>(test: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(test)
    }

    #[test]
    fn the_hall_as_the_server_says_it() {
        run(async {
            let (listener, config) = server().await;
            let (tx, mut hall) = watch::channel(Audience::new());
            let _follow = tokio::spawn(follow(config, tx, watch::channel(None).0, FAST));
            let (mut socket, text) = request(&listener).await;
            assert!(text.starts_with("GET /presenter/stream HTTP/1.1\r\n"), "{text}");
            assert!(text.contains(&format!("authorization: Bearer {SECRET}\r\n")), "the server keeps places for who has the secret: {text}");
            assert!(!hall.borrow().connected);
            socket.write_all(format!("{HEAD}{}", state("night", &[1, 2])).as_bytes()).await.unwrap();
            assert_eq!(until(&mut hall, |a| a.connected).await.lights, [1, 2]);
            // a state in two pieces, after a sign of life
            socket.write_all(b"event: beat\ndata: 0\n\nevent: state\ndata: {\"mode\":\"day\",").await.unwrap();
            sleep(MS(30)).await;
            socket.write_all(b"\"online\":3,\"lights\":[1,2,9]}\n\n").await.unwrap();
            let day = until(&mut hall, |a| a.online == 3).await;
            assert_eq!((day.lights.as_slice(), day.mode.unwrap()), ([1, 2, 9].as_slice(), DAY));
        });
    }

    #[test]
    fn a_silent_connection_is_offline_and_a_sign_of_life_keeps_it() {
        run(async {
            let (listener, config) = server().await;
            let (tx, mut hall) = watch::channel(Audience::new());
            let _follow = tokio::spawn(follow(config, tx, watch::channel(None).0, FAST));
            let (mut socket, _) = request(&listener).await;
            socket.write_all(format!("{HEAD}{}", state("night", &[7])).as_bytes()).await.unwrap();
            until(&mut hall, |a| a.connected).await;
            for _ in 0..5 {
                sleep(MS(120)).await;
                socket.write_all(b"event: beat\ndata: 0\n\n").await.unwrap();
                assert!(hall.borrow().connected, "beats for longer than the silence allowed");
            }
            // the socket stays open, nothing comes any more
            let gone = until(&mut hall, |a| !a.connected).await;
            assert_eq!(gone, offline());
            let (mut socket, _) = request(&listener).await;
            socket.write_all(format!("{HEAD}{}", state("day", &[8])).as_bytes()).await.unwrap();
            assert_eq!(until(&mut hall, |a| a.connected).await.lights, [8]);
        });
    }

    #[test]
    fn a_short_drop_does_not_show_and_a_long_one_does() {
        run(async {
            let (listener, config) = server().await;
            let (tx, mut hall) = watch::channel(Audience::new());
            let _follow = tokio::spawn(follow(config, tx, watch::channel(None).0, FAST));
            let (mut socket, _) = request(&listener).await;
            socket.write_all(format!("{HEAD}{}", state("night", &[7])).as_bytes()).await.unwrap();
            until(&mut hall, |a| a.connected).await;
            drop(socket);
            let (mut socket, _) = request(&listener).await;
            socket.write_all(format!("{HEAD}{}", state("night", &[7, 8])).as_bytes()).await.unwrap();
            // the next change is the new count, not an empty house in between
            timeout(MS(1000), hall.changed()).await.unwrap().unwrap();
            assert_eq!(hall.borrow_and_update().lights, [7, 8]);
            drop((socket, listener));
            assert_eq!(until(&mut hall, |a| !a.connected).await, offline());
        });
    }

    #[test]
    fn who_changed_the_mode_last_is_right_and_a_restart_is_nobody() {
        let base = Instant::now();
        let t = |s: u64| base + Duration::from_secs(s);
        let wish = |mode, at| Some(Wish { mode, at: t(at) });
        // the server started again
        assert_eq!(owed(wish(DAY, 1), Some((DAY, t(2))), NIGHT), Some(DAY));
        assert_eq!(owed(None, Some((DAY, t(2))), NIGHT), Some(DAY), "the presenter's page made it day");
        assert_eq!(owed(wish(DAY, 1), Some((DAY, t(2))), DAY), None, "only the connection was gone");
        // the presenter's page made it night after the scene: it stays night
        assert_eq!(owed(wish(DAY, 1), Some((NIGHT, t(3))), NIGHT), None);
        // it made it day while the house was cut off
        assert_eq!(owed(None, Some((NIGHT, t(0))), DAY), None);
        assert_eq!(owed(wish(NIGHT, 1), Some((NIGHT, t(0))), DAY), None, "the scene changed nothing then");
        // a scene while the server was away, also before it was ever heard
        assert_eq!(owed(wish(NIGHT, 5), Some((DAY, t(2))), DAY), Some(NIGHT));
        assert_eq!(owed(wish(DAY, 5), None, NIGHT), Some(DAY));
        assert_eq!(owed(None, None, NIGHT), None);
    }

    /// The next connection: the server says `first`, then `then`, and hangs up.
    async fn says(listener: &TcpListener, first: &str, then: Option<&str>) {
        let (mut socket, _) = request(listener).await;
        socket.write_all(format!("{HEAD}{}", state(first, &[7])).as_bytes()).await.unwrap();
        sleep(MS(30)).await;
        if let Some(then) = then {
            socket.write_all(state(then, &[7]).as_bytes()).await.unwrap();
            sleep(MS(30)).await;
        }
    }

    #[test]
    fn a_server_that_starts_again_gets_the_day_back_and_the_presenter_is_left_alone() {
        run(async {
            let (listener, config) = server().await;
            let (wishes, mut wished) = watch::channel(None::<Wish>);
            let _follow = tokio::spawn(follow(config, watch::channel(Audience::new()).0, wishes, FAST));
            // the presenter's page makes it day on a live connection
            says(&listener, "night", Some("day")).await;
            assert!(!wished.has_changed().unwrap(), "a change is not undone");
            // the server started again
            says(&listener, "night", None).await;
            assert_eq!(wished.borrow_and_update().map(|w| w.mode), Some(DAY));
            // it took that, then the page made it night, and the connection dropped
            says(&listener, "day", Some("night")).await;
            says(&listener, "night", None).await;
            // the page made it day while the house was cut off
            says(&listener, "day", None).await;
            assert!(!wished.has_changed().unwrap(), "nothing to give back");
        });
    }

    #[test]
    fn a_device_that_never_answers_does_not_hold_the_phones_up() {
        use everyware_automations_engine::{house::House, triggers::Now};
        use everyware_catalog::automations_service::AutomationsRunScene;
        use everyware_catalog::matter::{MatterDevices, MatterEndpoint, MatterNode};
        run(async {
            let (listener, config) = server().await;
            let (wishes, wished) = watch::channel(None);
            let _tell = tokio::spawn(tell(config, wished, FAST));
            // a house with one light
            let now = Now { unix: 1_798_000_000, offset_s: 3600, up_s: 50 };
            let mut house = House::open(everyware_bundle_store::Store::at(crate::testing::dir("hangs")), everyware_house::HOME);
            let mut light = MatterEndpoint::new();
            (light.id, light.device_type) = (1, 0x0100);
            light.on_off.mut_or_insert_default();
            let mut node = MatterNode::new();
            (node.node_id, node.online, node.endpoints) = (1, true, vec![light]);
            let mut devices = MatterDevices::new();
            devices.nodes.push(node);
            house.report(devices, now);
            // the two bundles only pass things on: the scene, its start, the wish
            let mut asked = AutomationsRunScene::new();
            asked.id = crate::scenes::GOOD_MORNING;
            let began = Instant::now();
            let mut queued = Vec::new();
            let run = house.run_scene(&asked, now).unwrap();
            let left_out = run.begin(
                |started| {
                    wishes.send_replace(crate::scenes::mode_of(started).map(|mode| Wish { mode, at: Instant::now() }));
                },
                |run| {
                    assert!(wishes.borrow().is_some(), "its start is said before its first command");
                    queued.push(run);
                    Ok(())
                },
            );
            assert!(left_out.is_none());
            let hangs = queued.pop().unwrap();
            let (_socket, text) = timeout(MS(1000), request(&listener)).await.expect("at once");
            eprintln!("from the scene to the server: {:?}", began.elapsed());
            assert!(text.ends_with("{\"mode\":\"day\"}"), "{text}");
            assert!(!hangs.orders.is_empty() && house.state().log.is_empty(), "the light has not answered");
        });
    }

    #[test]
    fn a_server_that_hangs_holds_the_next_mode_up_for_a_moment_only_and_the_old_request_is_cut_off() {
        run(async {
            let (listener, config) = server().await;
            let (tx, rx) = watch::channel(None);
            let _tell = tokio::spawn(tell(config, rx, FAST));
            tx.send_replace(wish(DAY));
            // a server that takes the connection and reads nothing of it
            let (mut hangs, _) = listener.accept().await.unwrap();
            sleep(MS(50)).await;
            tx.send_replace(wish(NIGHT));
            let (_socket, text) = timeout(MS(400), request(&listener)).await.expect("not held up");
            assert!(text.ends_with("{\"mode\":\"night\"}"), "{text}");
            // reset, not closed: what was not sent yet of the old mode is dropped, not sent later
            let mut late = Vec::new();
            assert!(hangs.read_to_end(&mut late).await.is_err(), "the kernel would go on sending it");
        });
    }

    #[test]
    fn a_wrong_answer_is_not_followed() {
        run(async {
            for answer in ["HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n".to_string(), "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\n\r\n".into(), "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nhi".into(), format!("{HEAD}event: state\ndata: {{\"mode\":\"noon\"}}\n\n"), format!("{HEAD}{}", "x".repeat(20_000))] {
                let (listener, config) = server().await;
                let (tx, hall) = watch::channel(Audience::new());
                let _follow = tokio::spawn(follow(config, tx, watch::channel(None).0, FAST));
                let (mut socket, _) = request(&listener).await;
                let _ = socket.write_all(answer.as_bytes()).await;
                // it comes again, and nothing was believed
                let _again = timeout(MS(1500), request(&listener)).await.expect("a new try");
                assert!(!hall.borrow().connected, "{answer:.60}");
            }
        });
    }

    #[test]
    fn a_server_that_hangs_up_at_once_is_not_asked_at_full_speed() {
        run(async {
            let (listener, config) = server().await;
            let _follow = tokio::spawn(follow(config, watch::channel(Audience::new()).0, watch::channel(None).0, FAST));
            let began = Instant::now();
            for _ in 0..4 {
                let (mut socket, _) = timeout(MS(1500), request(&listener)).await.expect("a new try");
                socket.write_all(format!("{HEAD}{}", state("night", &[7])).as_bytes()).await.unwrap();
            }
            // the waits between the four: 20, 40 and 80 ms
            assert!(began.elapsed() >= MS(140), "{:?}", began.elapsed());
        });
    }

    #[test]
    fn the_wait_grows_and_has_an_end() {
        let mut backoff = Backoff::new(Times::default());
        let waits: Vec<u128> = (0..7).map(|_| backoff.next().as_millis()).collect();
        assert_eq!(waits, [500, 1000, 2000, 4000, 8000, 10_000, 10_000]);
    }

    /// A server for the mode: it answers with `statuses` in turn and keeps what it was sent.
    fn answering(listener: TcpListener, statuses: &'static [u16]) -> Arc<Mutex<Vec<String>>> {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let keeps = heard.clone();
        tokio::spawn(async move {
            for status in statuses {
                let (mut socket, text) = request(&listener).await;
                keeps.lock().unwrap().push(text);
                socket.write_all(format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            }
        });
        heard
    }

    fn wish(mode: AudienceMode) -> Option<Wish> {
        Some(Wish { mode, at: Instant::now() })
    }

    #[test]
    fn a_mode_goes_once_with_the_secret() {
        run(async {
            let (listener, config) = server().await;
            let heard = answering(listener, &[204, 204]);
            let (tx, rx) = watch::channel(None);
            let _tell = tokio::spawn(tell(config, rx, FAST));
            sleep(MS(50)).await;
            assert_eq!(heard.lock().unwrap().len(), 0, "nothing before a scene began");
            tx.send_replace(wish(DAY));
            sleep(MS(200)).await;
            let sent = heard.lock().unwrap().clone();
            assert_eq!(sent.len(), 1, "once");
            assert!(sent[0].starts_with("POST /mode HTTP/1.1\r\n") && sent[0].ends_with("\r\n\r\n{\"mode\":\"day\"}"), "{}", sent[0]);
            assert!(sent[0].contains(&format!("authorization: Bearer {SECRET}\r\n")));
            tx.send_replace(wish(NIGHT));
            sleep(MS(200)).await;
            assert!(heard.lock().unwrap()[1].ends_with("{\"mode\":\"night\"}"));
        });
    }

    #[test]
    fn a_busy_server_is_asked_again_and_a_refusal_is_final() {
        run(async {
            let (listener, config) = server().await;
            let heard = answering(listener, &[503, 429, 401, 204]);
            let (tx, rx) = watch::channel(wish(DAY));
            let _tell = tokio::spawn(tell(config, rx, FAST));
            sleep(MS(400)).await;
            assert_eq!(heard.lock().unwrap().len(), 3, "twice busy, then refused");
            drop(tx);
        });
    }

    #[test]
    fn a_mode_that_waited_too_long_is_given_up() {
        run(async {
            let (listener, config) = server().await;
            let heard = answering(listener, &[503; 60]);
            let (_tx, rx) = watch::channel(wish(DAY));
            let _tell = tokio::spawn(tell(config, rx, FAST));
            sleep(FAST.keep + MS(200)).await;
            let tried = heard.lock().unwrap().len();
            assert!(tried > 3);
            sleep(MS(300)).await;
            assert_eq!(heard.lock().unwrap().len(), tried, "no more tries");
        });
    }
}
