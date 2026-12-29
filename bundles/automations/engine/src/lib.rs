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

//! What the automations bundle decides, without SDV: which rule is due (`triggers`), which
//! commands a scene or a rule means for the devices there are (`plan`), whether a rule is one
//! (`check`), what is kept (`book`), the sun (`sun`), and all of it together (`house`). The
//! bundle (../src/lib.rs) only reads the clock and the topic, calls the MatterService and
//! publishes. Everything takes its time as an argument, so the tests have a clock of their own.

pub mod book;
pub mod check;
mod defaults;
pub mod house;
pub mod plan;
pub mod sun;
pub mod triggers;

/// The one caller of the AutomationsService: the screen's bridge (bundles/dashboard).
const CALLER_PACKAGE: &str = "com.everyware.dashboard";
const CALLER_BUNDLE: &str = "DashboardServiceBundle";

/// Whether the SDV identity of a caller (package, bundle) may ask. The authz policy lets any
/// bundle that declares itself a client call; only the screen's bridge asks.
pub fn caller_allowed(package: &str, bundle: &str) -> bool {
    package == CALLER_PACKAGE && bundle == CALLER_BUNDLE
}

/// Matter device types (Matter Device Library) the rules and scenes know.
pub(crate) mod device_type {
    pub const ON_OFF_LIGHT: u32 = 0x0100;
    pub const DIMMABLE_LIGHT: u32 = 0x0101;
    pub const PLUG: u32 = 0x010A;
    pub const THERMOSTAT: u32 = 0x0301;
    pub const FAN: u32 = 0x002B;
    pub const WINDOW_COVERING: u32 = 0x0202;
    pub const CONTACT_SENSOR: u32 = 0x0015;
}

#[cfg(test)]
pub(crate) mod testing {
    //! A house for the tests.
    use everyware_catalog::automations::{automation_action::What, AutomationAction, AutomationDevice, AutomationKind, AutomationTarget};
    use everyware_catalog::matter::*;

    pub fn node(node_id: u64, device_type: u32, set: impl Fn(&mut MatterEndpoint)) -> MatterNode {
        let mut e = MatterEndpoint::new();
        (e.id, e.device_type) = (1, device_type);
        set(&mut e);
        let mut n = MatterNode::new();
        (n.node_id, n.online, n.endpoints) = (node_id, true, vec![e]);
        n
    }

    pub fn house(nodes: impl IntoIterator<Item = MatterNode>) -> MatterDevices {
        let mut d = MatterDevices::new();
        d.nodes = nodes.into_iter().collect();
        d
    }

    pub fn light(id: u64, on: bool) -> MatterNode {
        node(id, 0x0100, |e| e.on_off.mut_or_insert_default().on = on)
    }

    pub fn dimmer(id: u64) -> MatterNode {
        node(id, 0x0101, |e| {
            e.on_off.mut_or_insert_default().on = true;
            e.level.mut_or_insert_default().level = 100;
        })
    }

    pub fn thermostat(id: u64, celsius: f32) -> MatterNode {
        node(id, 0x0301, |e| {
            let t = e.thermostat.mut_or_insert_default();
            (t.local_temperature_c, t.local_temperature_known) = (celsius, true);
            (t.min_heat_setpoint_c, t.max_heat_setpoint_c) = (7.0, 25.0);
        })
    }

    pub fn contact(id: u64, closed: bool) -> MatterNode {
        node(id, 0x0015, |e| e.boolean_state.mut_or_insert_default().state = closed)
    }

    pub fn humidity(id: u64, percent: f32) -> MatterNode {
        node(id, 0x0307, |e| {
            let h = e.humidity.mut_or_insert_default();
            (h.percent, h.known) = (percent, true);
        })
    }

    pub fn device(node_id: u64) -> AutomationDevice {
        let mut d = AutomationDevice::new();
        (d.node_id, d.endpoint) = (node_id, 1);
        d
    }

    pub fn to_kind(kind: AutomationKind, room: &str, what: What) -> AutomationAction {
        let mut t = AutomationTarget::new();
        (t.kind, t.room) = (kind.into(), room.to_string());
        let mut a = AutomationAction::new();
        (a.target, a.what) = (Some(t).into(), Some(what));
        a
    }

    pub fn to_device(node_id: u64, what: What) -> AutomationAction {
        let mut t = AutomationTarget::new();
        t.device = Some(device(node_id)).into();
        let mut a = AutomationAction::new();
        (a.target, a.what) = (Some(t).into(), Some(what));
        a
    }
}

#[cfg(test)]
mod tests {
    use super::caller_allowed;

    #[test]
    fn only_the_screens_bridge_asks() {
        assert!(caller_allowed("com.everyware.dashboard", "DashboardServiceBundle"));
        assert!(!caller_allowed("com.everyware.dashboard", "WeatherServiceBundle"));
        assert!(!caller_allowed("com.example", "DashboardServiceBundle"));
    }
}
