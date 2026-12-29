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

//! What a scene or a rule means for the devices there are now: a MatterService command per
//! device, and what cannot be done with why (a device the house does not have, one that does not
//! answer). Nothing is left out without a word: every action gives a command or a problem.

use crate::device_type::*;
use everyware_catalog::automations::automation_action::What;
use everyware_catalog::automations::{AutomationAction, AutomationDevice, AutomationKind, AutomationProblem, AutomationProblemKind, AutomationTarget};
use everyware_catalog::matter::{MatterDevices, MatterEndpoint, MatterNode};
use everyware_catalog::matter_service::matter_command::Command;
use everyware_catalog::matter_service::{MatterMoveCover, MatterMoveToLevel, MatterSetFanMode, MatterSetOnOff, MatterSetSetpoint};

/// What one device is told.
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    /// The device it is for, as a target (for the log when it fails).
    pub target: AutomationTarget,
    /// In this order; one that fails ends them.
    pub commands: Vec<Command>,
}

/// The commands, in the actions' order, and what cannot be done.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub orders: Vec<Order>,
    pub problems: Vec<AutomationProblem>,
}

/// What an action's target can be for a device.
fn kind_of(device_type: u32) -> AutomationKind {
    match device_type {
        ON_OFF_LIGHT | DIMMABLE_LIGHT => AutomationKind::AUTOMATION_LIGHT,
        PLUG => AutomationKind::AUTOMATION_PLUG,
        THERMOSTAT => AutomationKind::AUTOMATION_THERMOSTAT,
        FAN => AutomationKind::AUTOMATION_FAN,
        WINDOW_COVERING => AutomationKind::AUTOMATION_COVER,
        _ => AutomationKind::AUTOMATION_KIND_UNKNOWN,
    }
}

/// A problem with a target.
pub fn problem(kind: AutomationProblemKind, target: &AutomationTarget) -> AutomationProblem {
    let mut p = AutomationProblem::new();
    (p.kind, p.target) = (kind.into(), Some(target.clone()).into());
    p
}

/// The commands of `actions` for `devices`. `only`: the devices a scene run for a room may
/// touch; None is the whole house. A room rarely has every kind a scene is for, so there a
/// kind without a device is a problem only when the scene finds nothing at all to do.
pub fn plan(actions: &[AutomationAction], devices: &MatterDevices, only: Option<&[AutomationDevice]>) -> Plan {
    let mut plan = Plan::default();
    let mut absent = Vec::new();
    for action in actions {
        let (Some(target), Some(what)) = (action.target.as_ref(), action.what.as_ref()) else { continue };
        let found: Vec<(&MatterNode, &MatterEndpoint)> = devices
            .nodes
            .iter()
            .flat_map(|n| n.endpoints.iter().map(move |e| (n, e)))
            .filter(|(n, e)| only.is_none_or(|only| only.iter().any(|d| d.node_id == n.node_id && d.endpoint == e.id)))
            .filter(|(n, e)| matches(target, n, e))
            .collect();
        if found.is_empty() {
            absent.push(problem(AutomationProblemKind::AUTOMATION_MISSING, target));
        }
        for (n, e) in found {
            let mut device = AutomationDevice::new();
            (device.node_id, device.endpoint) = (n.node_id, e.id);
            let mut target = AutomationTarget::new();
            target.device = Some(device).into();
            if !n.online {
                plan.problems.push(problem(AutomationProblemKind::AUTOMATION_OFFLINE, &target));
                continue;
            }
            match commands(what, n.node_id, e) {
                Some(commands) => plan.orders.push(Order { target, commands }),
                None => plan.problems.push(problem(AutomationProblemKind::AUTOMATION_UNSUPPORTED, &target)),
            }
        }
    }
    let nothing = plan.orders.is_empty() && plan.problems.is_empty();
    absent.retain(|p| only.is_none() || nothing || p.target.device.is_some());
    plan.problems.extend(absent);
    plan
}

fn matches(target: &AutomationTarget, n: &MatterNode, e: &MatterEndpoint) -> bool {
    match target.device.as_ref() {
        Some(d) => d.node_id == n.node_id && d.endpoint == e.id,
        None => {
            let kind = kind_of(e.device_type);
            kind != AutomationKind::AUTOMATION_KIND_UNKNOWN && target.kind == kind.into() && (target.room.is_empty() || target.room == e.room.trim())
        }
    }
}

/// The commands for one device; None when it cannot do it.
fn commands(what: &What, node_id: u64, e: &MatterEndpoint) -> Option<Vec<Command>> {
    let kind = kind_of(e.device_type);
    let switch = |on: bool| {
        let mut r = MatterSetOnOff::new();
        (r.node_id, r.endpoint, r.on) = (node_id, e.id, on);
        Command::SetOnOff(r)
    };
    match what {
        What::On(on) => matches!(kind, AutomationKind::AUTOMATION_LIGHT | AutomationKind::AUTOMATION_PLUG).then(|| vec![switch(*on)]),
        What::LevelPercent(percent) if kind == AutomationKind::AUTOMATION_LIGHT => {
            // a light that cannot be dimmed is on at any level but 0
            if *percent == 0 || e.device_type != DIMMABLE_LIGHT {
                return Some(vec![switch(*percent > 0)]);
            }
            let mut r = MatterMoveToLevel::new();
            (r.node_id, r.endpoint) = (node_id, e.id);
            r.level = ((f64::from(*percent) * 254.0 / 100.0).round() as u32).clamp(1, 254);
            // a light that is off ignores MoveToLevel (Matter, Level Control: Options,
            // ExecuteIfOff), so it is switched on first, also when the last report has it on:
            // that may be older than the light's state
            Some(vec![switch(true), Command::MoveToLevel(r)])
        }
        What::HeatingC(celsius) => {
            let t = e.thermostat.as_ref()?;
            let (lowest, highest) = (t.min_heat_setpoint_c, t.max_heat_setpoint_c);
            let mut r = MatterSetSetpoint::new();
            (r.node_id, r.endpoint, r.heating) = (node_id, e.id, true);
            r.celsius = if lowest < highest { celsius.clamp(lowest, highest) } else { *celsius };
            Some(vec![Command::SetSetpoint(r)])
        }
        What::FanMode(mode) if kind == AutomationKind::AUTOMATION_FAN => {
            let mut r = MatterSetFanMode::new();
            (r.node_id, r.endpoint, r.mode) = (node_id, e.id, mode.clone());
            Some(vec![Command::SetFanMode(r)])
        }
        What::ClosedPercent(closed) if kind == AutomationKind::AUTOMATION_COVER => {
            // the ends as Open and Close: a covering without a position takes those only
            let mut r = MatterMoveCover::new();
            (r.node_id, r.endpoint, r.lift_closed_percent) = (node_id, e.id, *closed);
            r.action = match closed {
                0 => "Open",
                100 => "Close",
                _ => "Lift",
            }
            .to_string();
            Some(vec![Command::MoveCover(r)])
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use AutomationKind::*;
    use AutomationProblemKind::*;

    fn in_room(mut n: MatterNode, room: &str) -> MatterNode {
        n.endpoints[0].room = room.to_string();
        n
    }

    fn kinds(plan: &Plan) -> Vec<AutomationProblemKind> {
        plan.problems.iter().map(|p| p.kind.unwrap()).collect()
    }

    #[test]
    fn a_kind_is_every_device_of_it() {
        let devices = house([light(1, true), dimmer(2), contact(3, true)]);
        let p = plan(&[to_kind(AUTOMATION_LIGHT, "", What::LevelPercent(40))], &devices, None);
        assert_eq!(p.problems, vec![]);
        // the light that cannot be dimmed is switched on, the other goes to 40 % of 254
        assert!(matches!(&p.orders[0].commands[..], [Command::SetOnOff(r)] if r.node_id == 1 && r.on));
        // switched on first: a light that is off does not move
        assert!(matches!(&p.orders[1].commands[..], [Command::SetOnOff(on), Command::MoveToLevel(r)] if on.node_id == 2 && on.on && r.node_id == 2 && r.level == 102));
        let p = plan(&[to_kind(AUTOMATION_LIGHT, "", What::LevelPercent(0))], &devices, None);
        assert!(p.orders.iter().all(|o| matches!(&o.commands[..], [Command::SetOnOff(r)] if !r.on)));
    }

    #[test]
    fn a_room_of_the_target_leaves_the_others_alone() {
        let devices = house([in_room(light(1, true), "Bedroom"), in_room(light(2, true), "Office"), light(3, true)]);
        let p = plan(&[to_kind(AUTOMATION_LIGHT, "Office", What::On(false))], &devices, None);
        assert_eq!(p.orders.len(), 1);
        assert_eq!(p.orders[0].target.device.node_id, 2);
    }

    #[test]
    fn a_device_the_house_does_not_have_is_a_problem() {
        let devices = house([light(1, true)]);
        let gone = to_device(9, What::On(true));
        let p = plan(&[gone.clone(), to_kind(AUTOMATION_COVER, "", What::ClosedPercent(100)), to_device(1, What::On(false))], &devices, None);
        assert_eq!((p.orders.len(), kinds(&p)), (1, vec![AUTOMATION_MISSING, AUTOMATION_MISSING]));
        assert_eq!(p.problems[0].target, gone.target, "the log can say which");
    }

    #[test]
    fn a_device_that_does_not_answer_gets_no_command() {
        let mut away = light(1, true);
        away.online = false;
        let p = plan(&[to_kind(AUTOMATION_LIGHT, "", What::On(false))], &house([away, light(2, true)]), None);
        assert_eq!((p.orders.len(), kinds(&p)), (1, vec![AUTOMATION_OFFLINE]));
        assert_eq!(p.problems[0].target.device.node_id, 1);
    }

    #[test]
    fn a_device_gets_only_what_it_can_do() {
        let p = plan(&[to_device(1, What::HeatingC(20.0)), to_device(2, What::On(true))], &house([light(1, true), thermostat(2, 20.0)]), None);
        assert_eq!((p.orders.len(), kinds(&p)), (0, vec![AUTOMATION_UNSUPPORTED, AUTOMATION_UNSUPPORTED]));
    }

    #[test]
    fn the_thermostats_limits_hold() {
        let p = plan(&[to_kind(AUTOMATION_THERMOSTAT, "", What::HeatingC(30.0))], &house([thermostat(1, 20.0)]), None);
        assert!(matches!(&p.orders[0].commands[..], [Command::SetSetpoint(r)] if r.heating && r.celsius == 25.0));
    }

    #[test]
    fn a_covering_goes_to_its_ends_by_name() {
        let blinds = || node(1, WINDOW_COVERING, |_| {});
        for (closed, action) in [(0, "Open"), (100, "Close"), (60, "Lift")] {
            let p = plan(&[to_kind(AUTOMATION_COVER, "", What::ClosedPercent(closed))], &house([blinds()]), None);
            assert!(matches!(&p.orders[0].commands[..], [Command::MoveCover(r)] if r.action == action && r.lift_closed_percent == closed));
        }
    }

    #[test]
    fn a_scene_for_a_room_touches_only_its_devices() {
        let devices = house([light(1, true), light(2, true)]);
        let actions = [to_kind(AUTOMATION_LIGHT, "", What::On(false)), to_kind(AUTOMATION_FAN, "", What::FanMode("Off".into()))];
        let p = plan(&actions, &devices, Some(&[device(2)]));
        assert_eq!((p.orders.len(), p.orders[0].target.device.node_id), (1, 2));
        assert_eq!(p.problems, vec![], "a room without a fan is no problem");
        // a room with nothing for the scene is one
        let p = plan(&actions, &devices, Some(&[device(7)]));
        assert_eq!(kinds(&p), vec![AUTOMATION_MISSING, AUTOMATION_MISSING]);
    }
}
