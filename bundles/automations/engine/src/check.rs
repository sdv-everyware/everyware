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

//! Whether a rule or a scene is one: what a screen sends and what the bundle's file holds go
//! through here, so the rest of the bundle never meets a value out of its range.

use everyware_catalog::automations::automation_action::What;
use everyware_catalog::automations::automation_trigger::When;
use everyware_catalog::automations::{AutomationAction, AutomationKind, AutomationQuantity, AutomationRule, AutomationScene, AutomationTarget, AutomationTrigger, HousePresence};

/// The catalog's bounds (automations.proto).
pub const MAX_NAME: usize = 32;
pub const MAX_NOTE: usize = 48;
pub const MAX_ACTIONS: usize = 8;
/// The fan's modes a rule may set (matter_service.proto, MatterSetFanMode).
const FAN_MODES: [&str; 5] = ["Off", "Low", "Medium", "High", "Auto"];
/// Setpoints a rule may give; the device's own limits are narrower.
const HEATING_C: std::ops::RangeInclusive<f32> = 5.0..=35.0;

/// A text as it is kept: one line, trimmed, at most `max` bytes, cut at a character.
pub fn clean(text: &str, max: usize) -> String {
    let line: String = text.chars().filter(|c| !c.is_control()).collect();
    let line = line.trim();
    let mut end = line.len().min(max);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].trim_end().to_string()
}

/// The rule with its texts cleaned, or why it is none.
pub fn rule(rule: &AutomationRule) -> Result<AutomationRule, &'static str> {
    let mut rule = rule.clone();
    rule.name = clean(&rule.name, MAX_NAME);
    let when = rule.trigger.as_ref().and_then(|t: &AutomationTrigger| t.when.as_ref()).ok_or("a rule needs a trigger")?;
    trigger(when)?;
    actions(&mut rule.actions)?;
    Ok(rule)
}

/// The scene with its texts cleaned, or why it is none.
pub fn scene(scene: &AutomationScene) -> Result<AutomationScene, &'static str> {
    let mut scene = scene.clone();
    scene.name = clean(&scene.name, MAX_NAME);
    scene.note = clean(&scene.note, MAX_NOTE);
    if scene.name.is_empty() {
        return Err("a scene needs a name");
    }
    actions(&mut scene.actions)?;
    Ok(scene)
}

/// A presence the house can have.
pub fn presence(p: protobuf::EnumOrUnknown<HousePresence>) -> Result<HousePresence, &'static str> {
    match p.enum_value() {
        Ok(HousePresence::HOUSE_PRESENCE_UNKNOWN) | Err(_) => Err("no such presence"),
        Ok(p) => Ok(p),
    }
}

fn trigger(when: &When) -> Result<(), &'static str> {
    match when {
        When::AtMinute(m) if *m < 24 * 60 => Ok(()),
        When::AtMinute(_) => Err("a time is 00:00 to 23:59"),
        When::Sunset(_) => Ok(()),
        When::Threshold(t) => {
            device(t.device.as_ref())?;
            let range = match t.quantity.enum_value() {
                Ok(AutomationQuantity::AUTOMATION_HUMIDITY) => 0.0..=100.0,
                Ok(AutomationQuantity::AUTOMATION_TEMPERATURE) => -40.0..=60.0,
                _ => return Err("a limit needs a quantity"),
            };
            // a NaN is in no range
            if range.contains(&t.limit) { Ok(()) } else { Err("the limit is out of range") }
        }
        When::Opened(o) => device(o.device.as_ref()),
        When::Presence(p) => presence(*p).map(|_| ()),
        _ => Err("no such trigger"),
    }
}

/// A device that is named has a node.
fn device(d: Option<&everyware_catalog::automations::AutomationDevice>) -> Result<(), &'static str> {
    if d.is_some_and(|d| d.node_id == 0) { Err("no such device") } else { Ok(()) }
}

fn actions(actions: &mut [AutomationAction]) -> Result<(), &'static str> {
    if actions.is_empty() {
        return Err("nothing to do: an action is missing");
    }
    if actions.len() > MAX_ACTIONS {
        return Err("at most 8 actions");
    }
    for a in actions {
        let what = a.what.as_ref().ok_or("an action needs a command")?;
        match what {
            What::On(_) => {}
            What::LevelPercent(p) if *p <= 100 => {}
            What::LevelPercent(_) => return Err("a level is 0 to 100"),
            What::HeatingC(c) if HEATING_C.contains(c) => {}
            What::HeatingC(_) => return Err("a temperature is 5 to 35 °C"),
            What::FanMode(m) if FAN_MODES.contains(&m.as_str()) => {}
            What::FanMode(_) => return Err("no such fan mode"),
            What::ClosedPercent(p) if *p <= 100 => {}
            What::ClosedPercent(_) => return Err("a covering is closed 0 to 100"),
            _ => return Err("no such command"),
        }
        let kinds: &[AutomationKind] = match what {
            What::On(_) => &[AutomationKind::AUTOMATION_LIGHT, AutomationKind::AUTOMATION_PLUG],
            What::LevelPercent(_) => &[AutomationKind::AUTOMATION_LIGHT],
            What::HeatingC(_) => &[AutomationKind::AUTOMATION_THERMOSTAT],
            What::FanMode(_) => &[AutomationKind::AUTOMATION_FAN],
            _ => &[AutomationKind::AUTOMATION_COVER],
        };
        let t: &mut AutomationTarget = a.target.as_mut().ok_or("an action needs a device")?;
        t.room = clean(&t.room, MAX_NAME);
        match t.device.as_ref() {
            Some(d) => device(Some(d))?,
            None if t.kind.enum_value().is_ok_and(|k| kinds.contains(&k)) => {}
            None => return Err("the devices cannot do this"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{device as dev, to_device, to_kind};
    use everyware_catalog::automations::AutomationThreshold;

    fn at(minute: u32, actions: Vec<AutomationAction>) -> AutomationRule {
        with(When::AtMinute(minute), actions)
    }

    fn with(when: When, actions: Vec<AutomationAction>) -> AutomationRule {
        let mut r = AutomationRule::new();
        r.trigger.mut_or_insert_default().when = Some(when);
        r.actions = actions;
        r
    }

    fn off() -> Vec<AutomationAction> {
        vec![to_kind(AutomationKind::AUTOMATION_LIGHT, "", What::On(false))]
    }

    #[test]
    fn a_time_is_within_the_day() {
        assert!(rule(&at(0, off())).is_ok() && rule(&at(1439, off())).is_ok());
        assert_eq!(rule(&at(1440, off())), Err("a time is 00:00 to 23:59"));
        assert_eq!(rule(&AutomationRule::new()), Err("a rule needs a trigger"));
    }

    #[test]
    fn a_limit_is_a_number_the_sensor_can_reach() {
        let over = |quantity: AutomationQuantity, limit: f32| {
            let mut t = AutomationThreshold::new();
            (t.quantity, t.above, t.limit) = (quantity.into(), true, limit);
            rule(&with(When::Threshold(t), off())).map(|_| ())
        };
        assert_eq!(over(AutomationQuantity::AUTOMATION_HUMIDITY, 60.0), Ok(()));
        assert_eq!(over(AutomationQuantity::AUTOMATION_TEMPERATURE, -10.0), Ok(()));
        for bad in [f32::NAN, f32::INFINITY, -1.0, 101.0] {
            assert_eq!(over(AutomationQuantity::AUTOMATION_HUMIDITY, bad), Err("the limit is out of range"), "{bad}");
        }
        assert_eq!(over(AutomationQuantity::AUTOMATION_QUANTITY_UNKNOWN, 5.0), Err("a limit needs a quantity"));
    }

    #[test]
    fn an_action_is_one_its_devices_can_do() {
        use AutomationKind::*;
        let one = |a: AutomationAction| rule(&at(1, vec![a])).map(|_| ());
        assert_eq!(one(to_kind(AUTOMATION_LIGHT, "", What::LevelPercent(40))), Ok(()));
        assert_eq!(one(to_kind(AUTOMATION_PLUG, "", What::LevelPercent(40))), Err("the devices cannot do this"));
        assert_eq!(one(to_kind(AUTOMATION_KIND_UNKNOWN, "", What::On(true))), Err("the devices cannot do this"));
        assert_eq!(one(to_kind(AUTOMATION_LIGHT, "", What::LevelPercent(101))), Err("a level is 0 to 100"));
        assert_eq!(one(to_kind(AUTOMATION_THERMOSTAT, "", What::HeatingC(f32::NAN))), Err("a temperature is 5 to 35 °C"));
        assert_eq!(one(to_kind(AUTOMATION_FAN, "", What::FanMode("Turbo".into()))), Err("no such fan mode"));
        assert_eq!(one(to_kind(AUTOMATION_COVER, "", What::ClosedPercent(200))), Err("a covering is closed 0 to 100"));
        assert_eq!(one(to_device(0, What::On(true))), Err("no such device"));
        assert_eq!(one(to_device(5, What::On(true))), Ok(()));
        assert_eq!(rule(&at(1, vec![])), Err("nothing to do: an action is missing"));
        assert_eq!(rule(&at(1, vec![off()[0].clone(); 9])), Err("at most 8 actions"));
        assert_eq!(dev(1).endpoint, 1);
    }

    #[test]
    fn names_are_one_line_and_cut_at_a_character() {
        assert_eq!(clean("  Good\nmorning ", 32), "Goodmorning");
        assert_eq!(clean(&"ü".repeat(20), 31), "ü".repeat(15));
        let mut r = at(1, off());
        r.name = "x".repeat(50);
        assert_eq!(rule(&r).unwrap().name.len(), MAX_NAME);
    }
}
