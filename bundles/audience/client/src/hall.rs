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

//! What the server says of the hall, as the catalog's message: checked, sorted and cut to the
//! seats there are.

use crate::config::Config;
use everyware_catalog::audience::{Audience, AudienceMode};
use serde_json::Value;

/// The seats a screen shows (audience.proto).
pub const SEATS: u64 = 200;
/// More phones than this the server cannot mean.
const MAX_ONLINE: u64 = 100_000;

/// A house with a server that is not heard: no count, no light.
pub fn offline() -> Audience {
    let mut a = Audience::new();
    a.configured = true;
    a
}

/// The bundle's first message, from the configuration it found at its start. With a good one the
/// house has its audience from the first word on: a screen that shows it keeps it while the
/// bundle starts again. Without one a screen that knew an audience from before forgets it.
pub fn before_the_server(config: &Result<Option<Config>, String>) -> Audience {
    match config {
        Ok(Some(_)) => offline(),
        _ => Audience::new(),
    }
}

/// The data of a `state` event; None: not what was agreed. A light that is no seat is left out.
pub fn of_state(data: &str) -> Option<Audience> {
    let json: Value = serde_json::from_str(data).ok()?;
    let mut lights: Vec<u32> = json.get("lights")?.as_array()?.iter().filter_map(Value::as_u64).filter(|n| (1..=SEATS).contains(n)).map(|n| n as u32).collect();
    lights.sort_unstable();
    lights.dedup();
    let online = json.get("online")?.as_u64()?.min(MAX_ONLINE) as u32;
    let mode = match json.get("mode")?.as_str()? {
        "night" => AudienceMode::AUDIENCE_NIGHT,
        "day" => AudienceMode::AUDIENCE_DAY,
        _ => return None,
    };
    let mut a = offline();
    a.connected = true;
    // a phone without a free seat counts too, a light without a phone does not exist
    a.online = online.max(lights.len() as u32);
    a.lights = lights;
    a.mode = mode.into();
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_that_starts_again_does_not_take_the_audience_away() {
        let store = everyware_bundle_store::Store::at(crate::testing::dir("first"));
        let first = || before_the_server(&Config::read(&store, false));
        assert!(!first().configured, "no server, no audience");
        store.save_private(crate::config::FILE, br#"{"url": "https://hall.example.org", "secret": "0123456789abcdef"}"#).unwrap();
        assert_eq!(first(), offline());
        store.save_private(crate::config::FILE, b"{").unwrap();
        assert!(!first().configured);
    }

    fn seen(data: &str) -> Option<(u32, Vec<u32>, AudienceMode)> {
        of_state(data).map(|a| {
            assert!(a.configured && a.connected);
            (a.online, a.lights.clone(), a.mode.unwrap())
        })
    }

    #[test]
    fn the_agreed_state() {
        assert_eq!(seen(r#"{"mode":"night","online":87,"lights":[1,2,5]}"#), Some((87, vec![1, 2, 5], AudienceMode::AUDIENCE_NIGHT)));
        assert_eq!(seen(r#"{"mode":"day","online":0,"lights":[],"more":1}"#), Some((0, vec![], AudienceMode::AUDIENCE_DAY)));
    }

    #[test]
    fn only_seats_are_lights_each_once_and_in_order() {
        let odd = r#"{"mode":"day","online":3,"lights":[200,0,201,-1,2.5,"7",null,1,200,4294967297,18446744073709551615]}"#;
        assert_eq!(seen(odd), Some((3, vec![1, 200], AudienceMode::AUDIENCE_DAY)));
        let many = serde_json::json!({ "mode": "day", "online": 1, "lights": (0..5000).collect::<Vec<u32>>() }).to_string();
        let (online, lights, _) = seen(&many).unwrap();
        assert_eq!((online, lights.len()), (200, 200), "never more lights than phones");
    }

    #[test]
    fn what_was_not_agreed_is_no_state() {
        for bad in ["", "0", "{}", r#"{"mode":"noon","online":1,"lights":[1]}"#, r#"{"mode":"day","lights":[1]}"#, r#"{"mode":"day","online":1}"#, r#"{"mode":"day","online":-1,"lights":[]}"#, r#"{"mode":"day","online":1,"lights":7}"#] {
            assert_eq!(seen(bad), None, "{bad}");
        }
    }
}
