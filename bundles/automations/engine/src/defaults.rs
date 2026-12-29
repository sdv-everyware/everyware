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

//! What a house starts with: scenes and routines that name kinds of devices, not devices, so
//! they fit any house. The routines are switched off: nothing in the house moves by itself until
//! somebody wants it.

use everyware_catalog::automations::automation_action::What;
use everyware_catalog::automations::automation_trigger::When;
use everyware_catalog::automations::{
    AutomationAction, AutomationKind, AutomationOpened, AutomationQuantity, AutomationRule, AutomationScene, AutomationSunset, AutomationTarget, AutomationThreshold, Automations, HousePresence,
};
use AutomationKind::{AUTOMATION_COVER as COVERS, AUTOMATION_FAN as FANS, AUTOMATION_LIGHT as LIGHTS, AUTOMATION_PLUG as PLUGS, AUTOMATION_THERMOSTAT as HEATING};

/// The state of a house nobody has changed.
pub fn house() -> Automations {
    let mut a = Automations::new();
    a.presence = HousePresence::HOUSE_AT_HOME.into();
    let fan = |mode: &str| (FANS, What::FanMode(mode.to_string()));
    a.scenes = vec![
        scene(1, "Good morning", "Lights · comfort", false, [(LIGHTS, What::LevelPercent(70)), (COVERS, What::ClosedPercent(0)), (HEATING, What::HeatingC(21.0))]),
        // no plugs: a fridge may hang on one
        scene(2, "Away", "Save energy", false, [(LIGHTS, What::On(false)), (HEATING, What::HeatingC(18.0)), fan("Off")]),
        scene(3, "Evening", "Warm & relaxed", false, [(LIGHTS, What::LevelPercent(40)), (COVERS, What::ClosedPercent(100)), (HEATING, What::HeatingC(21.5))]),
        scene(4, "Good night", "Quiet & secure", false, [(LIGHTS, What::On(false)), (COVERS, What::ClosedPercent(100)), (HEATING, What::HeatingC(18.0))]),
        scene(5, "Evening", "", true, [(LIGHTS, What::LevelPercent(40)), (COVERS, What::ClosedPercent(100))]),
        scene(6, "Reading", "", true, [(LIGHTS, What::LevelPercent(90))]),
        scene(7, "All off", "", true, [(LIGHTS, What::On(false)), (PLUGS, What::On(false)), fan("Off")]),
    ];
    let mut damp = AutomationThreshold::new();
    (damp.quantity, damp.above, damp.limit) = (AutomationQuantity::AUTOMATION_HUMIDITY.into(), true, 60.0);
    a.rules = vec![
        rule(1, When::Sunset(AutomationSunset::new()), (LIGHTS, What::LevelPercent(40))),
        rule(2, When::AtMinute(22 * 60 + 30), (LIGHTS, What::On(false))),
        rule(3, When::Presence(HousePresence::HOUSE_AWAY.into()), (HEATING, What::HeatingC(18.0))),
        rule(4, When::Threshold(damp), fan("High")),
        rule(5, When::AtMinute(7 * 60), (HEATING, What::HeatingC(21.0))),
        AutomationRule { only_dark: true, ..rule(6, When::Opened(AutomationOpened::new()), (LIGHTS, What::On(true))) },
    ];
    a
}

fn action((kind, what): (AutomationKind, What)) -> AutomationAction {
    let mut target = AutomationTarget::new();
    target.kind = kind.into();
    let mut a = AutomationAction::new();
    (a.target, a.what) = (Some(target).into(), Some(what));
    a
}

fn scene(id: u32, name: &str, note: &str, for_room: bool, actions: impl IntoIterator<Item = (AutomationKind, What)>) -> AutomationScene {
    let mut s = AutomationScene::new();
    (s.id, s.name, s.note, s.for_room) = (id, name.to_string(), note.to_string(), for_room);
    s.actions = actions.into_iter().map(action).collect();
    s
}

fn rule(id: u32, when: When, what: (AutomationKind, What)) -> AutomationRule {
    let mut r = AutomationRule::new();
    r.id = id;
    r.trigger.mut_or_insert_default().when = Some(when);
    r.actions = vec![action(what)];
    r
}

#[cfg(test)]
mod tests {
    use crate::check;

    #[test]
    fn what_a_house_starts_with_is_valid_and_off() {
        let a = super::house();
        assert!(a.scenes.iter().all(|s| check::scene(s).as_ref() == Ok(s)));
        assert!(a.rules.iter().all(|r| check::rule(r).as_ref() == Ok(r) && !r.enabled));
        assert!(check::presence(a.presence).is_ok());
    }
}
