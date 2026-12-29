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

//! When a rule is due: a time of the day, the sunset, a sensor that crosses a limit, a door that
//! opens, the presence. Each counts as an event: a value that stays beyond its limit or a door
//! that stays open runs nothing again.
//!
//! The clock. A device without network starts in 1970, or some minutes off: a time counts only
//! when it passes between two looks at a clock that is set, a few seconds apart. The first look
//! after the clock is set and every jump of it only start over: what was due in between does not
//! run. A rule for a time runs once a day at most, also when the clock goes back (the end of
//! summer time).
//!
//! No loops. Nothing a rule does is a trigger: a rule cannot set the presence or run another
//! rule. What it does can still come back through the house (a fan that lowers the humidity
//! that started it), so a rule that devices started RUNS_AT_MOST times in RUNS_WITHIN rests until
//! that is over.

use crate::device_type::CONTACT_SENSOR;
use crate::sun;
use everyware_catalog::automations::automation_trigger::When;
use everyware_catalog::automations::{AutomationQuantity, AutomationRule, AutomationThreshold, HousePresence};
use everyware_catalog::matter::{MatterDevices, MatterEndpoint};
use everyware_house::Location;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const DAY: i64 = 86_400;
/// The clock is set from here on (2026-01-01): before, nobody told the device the time.
const CLOCK_SET: i64 = 1_767_225_600;
/// The bundle looks at the clock every few seconds; after a longer pause what was due in it is
/// too late.
const MAX_STEP: i64 = 300;
/// How far the clock may move apart from the time that went by: a correction by a time server is
/// still the time passing, more is a clock that was set.
const MAX_OFF: i64 = 10;
/// Summer time begins: the local clock goes an hour further than the time does.
const MAX_SHIFT: i64 = 3600;
/// How often devices may start one rule: a door in use passes, a loop does not.
pub const RUNS_AT_MOST: usize = 6;
pub const RUNS_WITHIN: u64 = 600;
/// How far a value goes back before the same limit counts again: a sensor's noise around the
/// limit is one crossing.
const HUMIDITY_BACK: f32 = 2.0;
const TEMPERATURE_BACK: f32 = 0.5;

/// The time, as the bundle reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    /// The system's clock, unix time.
    pub unix: i64,
    /// How far the house's time is ahead of UTC now.
    pub offset_s: i64,
    /// Seconds of a clock that only goes on (not set by anybody).
    pub up_s: u64,
}

impl Now {
    /// Whether the clock has been set since the device started.
    pub fn is_set(&self) -> bool {
        self.unix >= CLOCK_SET
    }

    fn local(&self) -> i64 {
        self.unix + self.offset_s
    }
}

/// A rule that is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Due {
    pub rule: u32,
    /// It ran too often: it is told once and does not run.
    pub paused: bool,
}

/// What the triggers remember between two looks.
pub struct Triggers {
    home: Location,
    last: Option<Now>,
    /// The local day a rule for a time or the sunset ran for.
    ran: BTreeMap<u32, i64>,
    /// Whether a sensor is beyond a rule's limit: (rule, node, endpoint).
    beyond: BTreeMap<(u32, u64, u32), bool>,
    /// Whether a contact is closed: (node, endpoint).
    closed: BTreeMap<(u64, u32), bool>,
    /// When devices started a rule, and the rules that rest.
    started: BTreeMap<u32, VecDeque<u64>>,
    resting: BTreeSet<u32>,
}

impl Triggers {
    pub fn new(home: Location) -> Self {
        Triggers {
            home,
            last: None,
            ran: BTreeMap::new(),
            beyond: BTreeMap::new(),
            closed: BTreeMap::new(),
            started: BTreeMap::new(),
            resting: BTreeSet::new(),
        }
    }

    /// A rule changed or went: what was remembered of it is another rule's.
    pub fn forget(&mut self, rule: u32) {
        self.ran.remove(&rule);
        self.beyond.retain(|(r, _, _), _| *r != rule);
        self.started.remove(&rule);
        self.resting.remove(&rule);
    }

    /// The rules whose time came since the last look.
    pub fn tick(&mut self, now: Now, rules: &[AutomationRule]) -> Vec<u32> {
        if !now.is_set() {
            self.last = None;
            return Vec::new();
        }
        let Some(last) = self.last.replace(now) else { return Vec::new() };
        let (step, local_step) = (now.unix - last.unix, now.local() - last.local());
        let off = step - now.up_s.saturating_sub(last.up_s) as i64;
        if !(0..=MAX_STEP).contains(&step) || off.abs() > MAX_OFF || local_step > MAX_STEP + MAX_SHIFT {
            log::info!("the clock moved by {step} s ({local_step} s in local time): the times in between do not run");
            return Vec::new();
        }
        let today = now.local().div_euclid(DAY);
        let mut due = Vec::new();
        for rule in rules.iter().filter(|r| r.enabled) {
            // the moment of a day, and whether it lies between the two looks
            let day = match when(rule) {
                Some(When::AtMinute(m)) => {
                    let at = |day: i64| day * DAY + i64::from(*m) * 60;
                    [today - 1, today].into_iter().find(|d| (last.local() + 1..=now.local()).contains(&at(*d)))
                }
                // a sunset after midnight is the day's before
                Some(When::Sunset(_)) => [today - 1, today]
                    .into_iter()
                    .find(|d| sun::sunset(*d, now.offset_s, &self.home).is_some_and(|s| (last.unix + 1..=now.unix).contains(&s))),
                _ => None,
            };
            let Some(day) = day else { continue };
            if self.ran.insert(rule.id, day) != Some(day) && self.light_allows(rule, now) {
                due.push(rule.id);
            }
        }
        due
    }

    /// The rules the devices started with this report. The first value of a sensor only says
    /// where it stands.
    pub fn devices(&mut self, report: &MatterDevices, now: Now, rules: &[AutomationRule]) -> Vec<Due> {
        let mut started = BTreeSet::new();
        for (node, e) in report.nodes.iter().filter(|n| n.online).flat_map(|n| n.endpoints.iter().map(move |e| (n.node_id, e))) {
            if e.device_type == CONTACT_SENSOR {
                if let Some(state) = e.boolean_state.as_ref() {
                    let opened = self.closed.insert((node, e.id), state.state) == Some(true) && !state.state;
                    if opened {
                        started.extend(rules.iter().filter(|r| matches!(when(r), Some(When::Opened(o)) if is(o.device.as_ref(), node, e))).map(|r| r.id));
                    }
                }
            }
            for rule in rules {
                let Some(When::Threshold(t)) = when(rule) else { continue };
                if !is(t.device.as_ref(), node, e) {
                    continue;
                }
                let Some((value, back)) = value(t, e) else { continue };
                let key = (rule.id, node, e.id);
                let before = self.beyond.get(&key).copied();
                let beyond = is_beyond(t, value, back, before == Some(true));
                self.beyond.insert(key, beyond);
                if beyond && before == Some(false) {
                    started.insert(rule.id);
                }
            }
        }
        let due: Vec<u32> = rules.iter().filter(|r| r.enabled && started.contains(&r.id) && self.light_allows(r, now)).map(|r| r.id).collect();
        due.into_iter().filter_map(|id| self.start(id, now)).collect()
    }

    /// The rules for a presence that was just set.
    pub fn presence(&self, presence: HousePresence, now: Now, rules: &[AutomationRule]) -> Vec<u32> {
        rules
            .iter()
            .filter(|r| r.enabled && matches!(when(r), Some(When::Presence(p)) if *p == presence.into()) && self.light_allows(r, now))
            .map(|r| r.id)
            .collect()
    }

    /// A rule only for the dark does not run by day, nor while nobody knows the time.
    fn light_allows(&self, rule: &AutomationRule, now: Now) -> bool {
        !rule.only_dark || (now.is_set() && sun::is_dark(now.unix, &self.home))
    }

    /// Counts a start by the devices: due, or paused (told once), or nothing while it rests.
    fn start(&mut self, rule: u32, now: Now) -> Option<Due> {
        let times = self.started.entry(rule).or_default();
        while times.front().is_some_and(|t| now.up_s.saturating_sub(*t) >= RUNS_WITHIN) {
            times.pop_front();
        }
        if times.len() >= RUNS_AT_MOST {
            return self.resting.insert(rule).then_some(Due { rule, paused: true });
        }
        times.push_back(now.up_s);
        self.resting.remove(&rule);
        Some(Due { rule, paused: false })
    }
}

fn when(rule: &AutomationRule) -> Option<&When> {
    rule.trigger.as_ref()?.when.as_ref()
}

/// Whether a trigger's device (none: any) is this endpoint.
fn is(device: Option<&everyware_catalog::automations::AutomationDevice>, node: u64, e: &MatterEndpoint) -> bool {
    device.is_none_or(|d| d.node_id == node && d.endpoint == e.id)
}

/// What an endpoint measures of a limit's quantity, and how far back counts as back.
fn value(t: &AutomationThreshold, e: &MatterEndpoint) -> Option<(f32, f32)> {
    let (value, back) = match t.quantity.enum_value().ok()? {
        AutomationQuantity::AUTOMATION_HUMIDITY => (e.humidity.as_ref().filter(|h| h.known)?.percent, HUMIDITY_BACK),
        AutomationQuantity::AUTOMATION_TEMPERATURE => {
            let sensor = e.temperature.as_ref().filter(|t| t.known).map(|t| t.celsius);
            let room = e.thermostat.as_ref().filter(|t| t.local_temperature_known).map(|t| t.local_temperature_c);
            (sensor.or(room)?, TEMPERATURE_BACK)
        }
        AutomationQuantity::AUTOMATION_QUANTITY_UNKNOWN => return None,
    };
    value.is_finite().then_some((value, back))
}

/// Whether the value is beyond the limit; one that was stays so until it is `back` behind it.
fn is_beyond(t: &AutomationThreshold, value: f32, back: f32, was: bool) -> bool {
    let back = if was { back } else { 0.0 };
    if t.above { value > t.limit - back } else { value < t.limit + back }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use everyware_catalog::automations::{AutomationOpened, AutomationSunset};
    use everyware_house::HOME;

    /// 2026-12-21, midnight in Berlin.
    const MIDNIGHT: i64 = 20_808 * DAY - 3600;

    fn rule(id: u32, when: When) -> AutomationRule {
        let mut r = AutomationRule::new();
        (r.id, r.enabled) = (id, true);
        r.trigger.mut_or_insert_default().when = Some(when);
        r
    }

    fn at(id: u32, h: u32, min: u32) -> AutomationRule {
        rule(id, When::AtMinute(h * 60 + min))
    }

    /// The time `h:min:s` of the test's day in Berlin's winter time.
    fn clock(h: i64, min: i64, s: i64) -> Now {
        Now { unix: MIDNIGHT + h * 3600 + min * 60 + s, offset_s: 3600, up_s: (h * 3600 + min * 60 + s) as u64 }
    }

    fn over(id: u32, quantity: AutomationQuantity, above: bool, limit: f32) -> AutomationRule {
        let mut t = AutomationThreshold::new();
        (t.quantity, t.above, t.limit) = (quantity.into(), above, limit);
        rule(id, When::Threshold(t))
    }

    fn opened(id: u32) -> AutomationRule {
        rule(id, When::Opened(AutomationOpened::new()))
    }

    const RUN: fn(u32) -> Due = |rule| Due { rule, paused: false };

    #[test]
    fn a_time_runs_once_when_it_passes() {
        let mut t = Triggers::new(HOME);
        let rules = [at(1, 22, 30), at(2, 22, 31)];
        assert_eq!(t.tick(clock(22, 29, 55), &rules), vec![]);
        assert_eq!(t.tick(clock(22, 30, 0), &rules), vec![1]);
        assert_eq!(t.tick(clock(22, 30, 5), &rules), vec![]);
        assert_eq!(t.tick(clock(22, 31, 2), &rules), vec![2], "between two looks");
        // the next day again
        t.tick(clock(46, 29, 58), &rules);
        assert_eq!(t.tick(clock(46, 30, 3), &rules), vec![1]);
    }

    #[test]
    fn midnight_belongs_to_the_day_it_starts() {
        let mut t = Triggers::new(HOME);
        let rules = [at(1, 0, 0), at(2, 23, 59)];
        t.tick(clock(23, 58, 58), &rules);
        assert_eq!(t.tick(clock(23, 59, 3), &rules), vec![2]);
        assert_eq!(t.tick(clock(24, 0, 1), &rules), vec![1]);
    }

    #[test]
    fn a_disabled_rule_does_not_run() {
        let mut t = Triggers::new(HOME);
        let mut r = at(1, 7, 0);
        r.enabled = false;
        t.tick(clock(6, 59, 58), &[r.clone()]);
        assert_eq!(t.tick(clock(7, 0, 1), &[r]), vec![]);
    }

    #[test]
    fn the_clock_of_1970_runs_nothing_nor_does_setting_it() {
        let mut t = Triggers::new(HOME);
        let rules = [at(1, 1, 0), at(2, 7, 0)];
        // 01:00 in 1970 passes
        for s in [-5, 0, 5] {
            assert_eq!(t.tick(Now { unix: s, offset_s: 3600, up_s: 10 }, &rules), vec![]);
        }
        // the network sets the clock past 07:00: that is not 07:00 passing
        assert_eq!(t.tick(clock(7, 0, 2), &rules), vec![]);
        // a clock that was some minutes slow is set right
        let mut t = Triggers::new(HOME);
        t.tick(clock(6, 50, 0), &rules);
        assert_eq!(t.tick(clock(7, 5, 0), &rules), vec![]);
    }

    #[test]
    fn only_time_that_went_by_runs_a_rule() {
        let rules = [at(1, 7, 0)];
        // five seconds later the clock is set two minutes on, over 07:00, or some more seconds
        for (set, runs) in [(clock(7, 2, 0), vec![]), (clock(7, 0, 14), vec![]), (clock(7, 0, 3), vec![1])] {
            let mut t = Triggers::new(HOME);
            t.tick(clock(6, 59, 58), &rules);
            assert_eq!(t.tick(Now { up_s: clock(7, 0, 3).up_s, ..set }, &rules), runs, "{set:?}");
        }
        // a correction of some seconds is time passing
        let mut t = Triggers::new(HOME);
        t.tick(clock(6, 59, 50), &rules);
        assert_eq!(t.tick(Now { up_s: clock(6, 59, 55).up_s, ..clock(7, 0, 1) }, &rules), vec![1]);
    }

    #[test]
    fn a_clock_that_goes_back_does_not_run_a_rule_twice() {
        let mut t = Triggers::new(HOME);
        let rules = [at(1, 2, 30)];
        let summer = |h, min, s| Now { offset_s: 7200, ..clock(h, min, s) };
        // 02:30 in summer time, an hour later 02:30 in winter time
        t.tick(summer(1, 29, 58), &rules);
        assert_eq!(t.tick(summer(1, 30, 1), &rules), vec![1]);
        t.tick(clock(2, 29, 58), &rules);
        assert_eq!(t.tick(clock(2, 30, 1), &rules), vec![]);
    }

    #[test]
    fn a_time_the_beginning_of_summer_time_skips_runs_at_the_jump() {
        let mut t = Triggers::new(HOME);
        let rules = [at(1, 2, 30)];
        t.tick(clock(1, 59, 58), &rules);
        assert_eq!(t.tick(Now { offset_s: 7200, ..clock(2, 0, 1) }, &rules), vec![1]);
    }

    #[test]
    fn another_time_zone_does_not_run_the_hours_between() {
        let mut t = Triggers::new(HOME);
        let rules = [at(1, 12, 0)];
        t.tick(clock(10, 0, 0), &rules);
        assert_eq!(t.tick(Now { offset_s: 9 * 3600, ..clock(10, 0, 5) }, &rules), vec![]);
    }

    #[test]
    fn the_sunset_runs_once() {
        let mut t = Triggers::new(HOME);
        let rules = [rule(1, When::Sunset(AutomationSunset::new()))];
        let set = sun::sunset(20_808, 3600, &HOME).unwrap();
        let look = |s: i64| Now { unix: set + s, offset_s: 3600, up_s: (100 + s) as u64 };
        assert_eq!(t.tick(look(-4), &rules), vec![]);
        assert_eq!(t.tick(look(1), &rules), vec![1]);
        assert_eq!(t.tick(look(6), &rules), vec![]);
    }

    #[test]
    fn a_limit_counts_when_it_is_crossed_not_while_it_is() {
        use AutomationQuantity::AUTOMATION_HUMIDITY as HUMIDITY;
        let mut t = Triggers::new(HOME);
        let rules = [over(1, HUMIDITY, true, 60.0)];
        let mut at = |percent: f32| t.devices(&house([humidity(5, percent)]), clock(12, 0, 0), &rules);
        assert_eq!(at(70.0), vec![], "the first value only says where it stands");
        assert_eq!(at(50.0), vec![]);
        assert_eq!(at(60.0), vec![], "not over yet");
        assert_eq!(at(61.0), vec![RUN(1)]);
        assert_eq!(at(65.0), vec![]);
        // the sensor's noise around the limit is no new crossing, two percent back is
        assert_eq!((at(59.5), at(60.5)), (vec![], vec![]));
        assert_eq!((at(57.9), at(60.5)), (vec![], vec![RUN(1)]));
    }

    #[test]
    fn a_limit_from_above_and_the_thermostats_room() {
        let mut t = Triggers::new(HOME);
        let rules = [over(1, AutomationQuantity::AUTOMATION_TEMPERATURE, false, 18.0)];
        let mut at = |c: f32| t.devices(&house([thermostat(5, c)]), clock(12, 0, 0), &rules);
        assert_eq!((at(19.0), at(17.5), at(17.0)), (vec![], vec![RUN(1)], vec![]));
        assert_eq!((at(f32::NAN), at(16.0)), (vec![], vec![]), "no value is no value");
    }

    #[test]
    fn a_limit_of_one_device_does_not_hear_the_others() {
        let mut t = Triggers::new(HOME);
        let mut r = over(1, AutomationQuantity::AUTOMATION_HUMIDITY, true, 60.0);
        if let Some(When::Threshold(th)) = r.trigger.as_mut().unwrap().when.as_mut() {
            th.device = Some(device(5)).into();
        }
        let rules = [r];
        let mut at = |a: f32, b: f32| t.devices(&house([humidity(5, a), humidity(6, b)]), clock(12, 0, 0), &rules);
        at(50.0, 50.0);
        assert_eq!(at(50.0, 80.0), vec![]);
        assert_eq!(at(70.0, 80.0), vec![RUN(1)]);
    }

    #[test]
    fn a_door_counts_when_it_opens() {
        let mut t = Triggers::new(HOME);
        let rules = [opened(1)];
        let mut door = |closed: bool| t.devices(&house([contact(3, closed)]), clock(12, 0, 0), &rules);
        assert_eq!(door(false), vec![], "open since before");
        assert_eq!((door(true), door(false), door(false)), (vec![], vec![RUN(1)], vec![]));
        // a sensor that does not answer says nothing
        let mut away = contact(3, true);
        away.online = false;
        assert_eq!(t.devices(&house([away]), clock(12, 0, 0), &rules), vec![]);
        assert_eq!(t.devices(&house([contact(3, false)]), clock(12, 0, 0), &rules), vec![]);
    }

    #[test]
    fn a_rule_for_the_dark_does_not_run_by_day_or_without_a_clock() {
        let mut t = Triggers::new(HOME);
        let mut r = opened(1);
        r.only_dark = true;
        let rules = [r];
        let mut open = |now: Now| {
            t.devices(&house([contact(3, true)]), now, &rules);
            t.devices(&house([contact(3, false)]), now, &rules)
        };
        assert_eq!(open(clock(12, 0, 0)), vec![]);
        assert_eq!(open(clock(20, 0, 0)), vec![RUN(1)]);
        assert_eq!(open(Now { unix: 100, offset_s: 3600, up_s: 100 }), vec![]);
    }

    #[test]
    fn a_rule_that_starts_itself_again_and_again_rests() {
        let mut t = Triggers::new(HOME);
        let rules = [opened(1)];
        let mut open = |up_s: u64| {
            let now = Now { up_s, ..clock(12, 0, 0) };
            t.devices(&house([contact(3, true)]), now, &rules);
            t.devices(&house([contact(3, false)]), now, &rules)
        };
        for i in 0..RUNS_AT_MOST as u64 {
            assert_eq!(open(i * 10), vec![RUN(1)]);
        }
        assert_eq!(open(70), vec![Due { rule: 1, paused: true }], "told once");
        assert_eq!(open(80), vec![]);
        // the first starts are long enough ago
        assert_eq!(open(RUNS_WITHIN), vec![RUN(1)]);
    }

    #[test]
    fn the_presence_starts_its_rules() {
        let t = Triggers::new(HOME);
        let mut off = rule(3, When::Presence(HousePresence::HOUSE_AWAY.into()));
        off.enabled = false;
        let rules = [rule(1, When::Presence(HousePresence::HOUSE_AWAY.into())), rule(2, When::Presence(HousePresence::HOUSE_ASLEEP.into())), off];
        assert_eq!(t.presence(HousePresence::HOUSE_AWAY, clock(9, 0, 0), &rules), vec![1]);
    }

    #[test]
    fn a_changed_rule_starts_over() {
        let mut t = Triggers::new(HOME);
        t.tick(clock(6, 59, 58), &[at(1, 7, 0)]);
        assert_eq!(t.tick(clock(7, 0, 1), &[at(1, 7, 0)]), vec![1]);
        // moved to 07:10 of the same day: it runs again
        t.forget(1);
        t.tick(clock(7, 9, 58), &[at(1, 7, 10)]);
        assert_eq!(t.tick(clock(7, 10, 1), &[at(1, 7, 10)]), vec![1]);
    }
}
