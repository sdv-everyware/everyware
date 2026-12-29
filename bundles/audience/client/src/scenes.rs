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

//! Night or day from the scenes that begin (AutomationStarted): the phones go with the tap, not
//! with the last lamp that answered. What fails is for the house's log. The lamps say nothing:
//! they are switched for many reasons.

use everyware_catalog::audience::AudienceMode;
use everyware_catalog::automations::{AutomationSource, AutomationStarted};

/// The scenes of the house that mean day and night: their numbers in the automations bundle
/// (bundles/automations/engine/src/defaults.rs), which stay when a name changes.
pub const GOOD_MORNING: u32 = 1;
pub const GOOD_NIGHT: u32 = 4;

/// What the phones are to show now that this begins; None: it is not about them.
pub fn mode_of(started: &AutomationStarted) -> Option<AudienceMode> {
    // a scene for one room says nothing about the house, and a rule has numbers of its own
    if started.source.enum_value() != Ok(AutomationSource::AUTOMATION_SCENE) || !started.room.is_empty() {
        return None;
    }
    match started.id {
        GOOD_MORNING => Some(AudienceMode::AUDIENCE_DAY),
        GOOD_NIGHT => Some(AudienceMode::AUDIENCE_NIGHT),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_numbers_are_the_house_s_good_morning_and_good_night() {
        let store = everyware_bundle_store::Store::at(crate::testing::dir("scenes"));
        let house = everyware_automations_engine::house::House::open(store, everyware_house::HOME);
        let name = |id: u32| house.state().scenes.iter().find(|s| s.id == id && !s.for_room).map(|s| s.name.as_str());
        assert_eq!((name(GOOD_MORNING), name(GOOD_NIGHT)), (Some("Good morning"), Some("Good night")));
    }

    #[test]
    fn only_the_two_scenes_of_the_whole_house_count() {
        let of = |source: AutomationSource, id: u32, room: &str| {
            let mut s = AutomationStarted::new();
            (s.source, s.id, s.room) = (source.into(), id, room.to_string());
            mode_of(&s)
        };
        const SCENE: AutomationSource = AutomationSource::AUTOMATION_SCENE;
        assert_eq!((of(SCENE, 1, ""), of(SCENE, 4, "")), (Some(AudienceMode::AUDIENCE_DAY), Some(AudienceMode::AUDIENCE_NIGHT)));
        assert_eq!((of(SCENE, 2, ""), of(SCENE, 1, "Office"), of(AutomationSource::AUTOMATION_RULE, 1, "")), (None, None, None));
    }
}
