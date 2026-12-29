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

//! The house as the bundle runs it: what is kept (`book`), what is due (`triggers`) and the last
//! report of the devices, in one place. Each input gives the runs it starts; the bundle sends
//! their commands and hands each back with what failed (`done`), and only then it is in the log.

use crate::book::Book;
use crate::check;
use crate::plan::{plan, problem, Order};
use crate::triggers::{Now, Triggers};
use everyware_bundle_store::Store;
use everyware_catalog::automations::{
    AutomationAction, AutomationEvent, AutomationProblem, AutomationProblemKind, AutomationRule, AutomationSource, AutomationStarted, AutomationTarget,
    Automations,
};
use everyware_catalog::automations_service::{AutomationsRunScene, AutomationsSetPresence};
use everyware_catalog::matter::MatterDevices;
use everyware_house::Location;

/// The problems an entry of the log names (automations.proto); it counts them all.
pub(crate) const MAX_PROBLEMS: usize = 4;
/// How long a rule that is due waits for the first report of the devices (seconds): after a start
/// the Matter bundle needs a while to reach them.
const WAIT_FOR_DEVICES: u64 = 120;

/// A scene or a rule on its way: the commands to send, in order.
#[derive(Debug)]
pub struct Run {
    pub orders: Vec<Order>,
    event: AutomationEvent,
    problems: Vec<AutomationProblem>,
}

impl Run {
    /// What the house says of it when it begins, whatever becomes of its commands.
    pub fn started(&self) -> AutomationStarted {
        let mut s = AutomationStarted::new();
        (s.source, s.id, s.room) = (self.event.source, self.event.id, self.event.room.clone());
        s
    }

    /// The run begins: `say` tells the house, then `queue` hands it to the devices. In this order:
    /// a device that hangs holds nobody else up, and a scene there is no room for among the devices
    /// is one all the same. Gives the run back that `queue` did not take.
    pub fn begin(self, say: impl FnOnce(&AutomationStarted), queue: impl FnOnce(Run) -> Result<(), Run>) -> Option<Run> {
        say(&self.started());
        queue(self).err()
    }
}

pub struct House {
    book: Book,
    triggers: Triggers,
    /// None until the first report.
    devices: Option<MatterDevices>,
    /// The rules that were due before it, and since when.
    waiting: Vec<(u32, u64)>,
}

impl House {
    pub fn open(store: Store, home: Location) -> Self {
        House { book: Book::open(store), triggers: Triggers::new(home), devices: None, waiting: Vec::new() }
    }

    /// What the topic says.
    pub fn state(&self) -> &Automations {
        self.book.state()
    }

    /// The clock was looked at.
    pub fn tick(&mut self, now: Now) -> Vec<Run> {
        // one that waited too long runs without devices: the log says so
        let waits = |(_, since): &(u32, u64)| now.up_s.saturating_sub(*since) < WAIT_FOR_DEVICES;
        let late = self.waiting.iter().filter(|w| !waits(w)).map(|(id, _)| *id).collect();
        self.waiting.retain(waits);
        let mut runs = self.runs(late, now);
        let due = self.triggers.tick(now, &self.book.state().rules);
        runs.extend(self.due(due, now));
        runs
    }

    /// The devices reported.
    pub fn report(&mut self, devices: MatterDevices, now: Now) -> Vec<Run> {
        let due = self.triggers.devices(&devices, now, &self.book.state().rules);
        self.devices = Some(devices);
        let waited = std::mem::take(&mut self.waiting).into_iter().map(|(id, _)| id).collect();
        let mut runs = self.runs(waited, now);
        for due in due {
            if due.paused {
                let Some(rule) = self.book.rule(due.rule) else { continue };
                let mut event = of_rule(rule, now);
                event.paused = true;
                log::warn!("routine {} ran too often: it rests", due.rule);
                self.book.log(event);
            } else {
                runs.extend(self.runs(vec![due.rule], now));
            }
        }
        runs
    }

    pub fn run_scene(&mut self, asked: &AutomationsRunScene, now: Now) -> Result<Run, &'static str> {
        let scene = self.book.scene(asked.id).ok_or("no such scene")?;
        if scene.for_room && asked.only.is_empty() {
            return Err("the scene is for a room: its devices are missing");
        }
        let mut event = event(AutomationSource::AUTOMATION_SCENE, scene.id, &scene.name, now);
        event.room = check::clean(&asked.room, check::MAX_NAME);
        let only = (!asked.only.is_empty()).then_some(asked.only.as_slice());
        Ok(self.run(event, &scene.actions, only))
    }

    /// The presence, when it is another one: into the log, and the rules it starts.
    pub fn set_presence(&mut self, asked: &AutomationsSetPresence, now: Now) -> Result<Vec<Run>, &'static str> {
        let presence = check::presence(asked.presence)?;
        if self.book.state().presence == asked.presence {
            return Ok(Vec::new());
        }
        self.book.set_presence(presence)?;
        let mut event = event(AutomationSource::AUTOMATION_PRESENCE, 0, "", now);
        event.presence = presence.into();
        self.book.log(event);
        let due = self.triggers.presence(presence, now, &self.book.state().rules);
        Ok(self.due(due, now))
    }

    pub fn set_enabled(&mut self, id: u32, enabled: bool) -> Result<(), &'static str> {
        self.book.set_enabled(id, enabled)?;
        self.waiting.retain(|(waits, _)| *waits != id);
        Ok(())
    }

    pub fn create(&mut self, rule: &AutomationRule) -> Result<u32, &'static str> {
        self.book.create(rule)
    }

    pub fn update(&mut self, rule: &AutomationRule) -> Result<(), &'static str> {
        self.book.update(rule)?;
        self.forget(rule.id);
        Ok(())
    }

    pub fn delete(&mut self, id: u32) -> Result<(), &'static str> {
        self.book.delete(id)?;
        self.forget(id);
        Ok(())
    }

    /// A run is over: `failed`, the devices whose command was refused or not answered.
    pub fn done(&mut self, run: Run, failed: Vec<AutomationTarget>) {
        let Run { orders, mut event, mut problems } = run;
        event.done = orders.len().saturating_sub(failed.len()) as u32;
        problems.extend(failed.iter().map(|t| problem(AutomationProblemKind::AUTOMATION_FAILED, t)));
        event.problem_count = problems.len() as u32;
        problems.truncate(MAX_PROBLEMS);
        event.problems = problems;
        self.book.log(event);
    }

    fn forget(&mut self, rule: u32) {
        self.triggers.forget(rule);
        self.waiting.retain(|(waits, _)| *waits != rule);
    }

    /// The runs of the rules that are due; before the first report they wait for it.
    fn due(&mut self, due: Vec<u32>, now: Now) -> Vec<Run> {
        if self.devices.is_some() {
            return self.runs(due, now);
        }
        for id in due {
            if self.waiting.iter().all(|(waits, _)| *waits != id) {
                self.waiting.push((id, now.up_s));
            }
        }
        Vec::new()
    }

    fn runs(&self, due: Vec<u32>, now: Now) -> Vec<Run> {
        due.into_iter().filter_map(|id| self.book.rule(id)).map(|r| self.run(of_rule(r, now), &r.actions, None)).collect()
    }

    fn run(&self, event: AutomationEvent, actions: &[AutomationAction], only: Option<&[everyware_catalog::automations::AutomationDevice]>) -> Run {
        match &self.devices {
            Some(devices) => {
                let plan = plan(actions, devices, only);
                Run { orders: plan.orders, event, problems: plan.problems }
            }
            // the Matter bundle has not said a word yet
            None => {
                let problems = actions.iter().filter_map(|a| a.target.as_ref()).map(|t| problem(AutomationProblemKind::AUTOMATION_OFFLINE, t)).collect();
                Run { orders: Vec::new(), event, problems }
            }
        }
    }
}

fn event(source: AutomationSource, id: u32, name: &str, now: Now) -> AutomationEvent {
    let mut e = AutomationEvent::new();
    e.time = if now.is_set() { now.unix } else { 0 };
    (e.source, e.id, e.name) = (source.into(), id, name.to_string());
    e
}

fn of_rule(rule: &AutomationRule, now: Now) -> AutomationEvent {
    let mut e = event(AutomationSource::AUTOMATION_RULE, rule.id, &rule.name, now);
    e.trigger = rule.trigger.clone();
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::tests::dir;
    use crate::testing::{contact, device, house, light, thermostat};
    use everyware_catalog::automations::HousePresence;
    use everyware_house::HOME;

    const NOW: Now = Now { unix: 1_798_000_000, offset_s: 3600, up_s: 50 };

    fn open(test: &str) -> House {
        House::open(Store::at(dir(test)), HOME)
    }

    fn scene(id: u32) -> AutomationsRunScene {
        let mut r = AutomationsRunScene::new();
        r.id = id;
        r
    }

    fn presence(p: HousePresence) -> AutomationsSetPresence {
        let mut r = AutomationsSetPresence::new();
        r.presence = p.into();
        r
    }

    #[test]
    fn a_scene_is_in_the_log_once_it_ran_with_what_is_missing() {
        let mut h = open("scene");
        h.report(house([light(1, true), light(2, true), thermostat(3, 20.0)]), NOW);
        let run = h.run_scene(&scene(1), NOW).unwrap();
        assert_eq!(run.orders.len(), 3);
        assert!(h.state().log.is_empty());
        let failed = vec![run.orders[1].target.clone()];
        h.done(run, failed);
        let e = &h.state().log[0];
        assert_eq!((e.time, e.name.as_str(), e.done, e.problem_count), (NOW.unix, "Good morning", 2, 2));
        let kinds: Vec<_> = e.problems.iter().map(|p| p.kind.unwrap()).collect();
        assert_eq!(kinds, [AutomationProblemKind::AUTOMATION_MISSING, AutomationProblemKind::AUTOMATION_FAILED], "no blinds in this house, and one light refused");
    }

    #[test]
    fn a_run_says_what_begins_before_anything_is_in_the_log() {
        let mut h = open("started");
        h.report(house([light(1, true), contact(4, true)]), NOW);
        let said = |run: &Run| {
            let s = run.started();
            (s.source.unwrap(), s.id, s.room)
        };
        let whole = h.run_scene(&scene(1), NOW).unwrap();
        assert_eq!(said(&whole), (AutomationSource::AUTOMATION_SCENE, 1, String::new()));
        let mut asked = scene(1);
        (asked.only, asked.room) = (vec![device(1)], "Office".into());
        assert_eq!(said(&h.run_scene(&asked, NOW).unwrap()).2, "Office");
        // a rule is no scene, whatever its number
        h.set_enabled(6, true).unwrap();
        let runs = h.report(house([contact(4, false), light(1, false)]), NOW);
        assert_eq!(said(&runs[0]), (AutomationSource::AUTOMATION_RULE, 6, String::new()));
        assert!(h.state().log.is_empty());
    }

    #[test]
    fn a_scene_begins_for_the_house_also_when_the_devices_have_no_room_for_it() {
        let mut h = open("begins");
        h.report(house([light(1, true)]), NOW);
        let said = std::cell::Cell::new(0);
        let left_out = h.run_scene(&scene(4), NOW).unwrap().begin(|s| said.set(s.id), |run| {
            assert_eq!(said.get(), 4, "said before its first command");
            Err(run)
        });
        assert_eq!((said.get(), left_out.map(|run| run.orders.len())), (4, Some(1)));
        assert!(h.run_scene(&scene(1), NOW).unwrap().begin(|s| said.set(s.id), |_| Ok(())).is_none());
        assert_eq!(said.get(), 1);
    }

    #[test]
    fn a_scene_for_a_room_needs_its_devices() {
        let mut h = open("room");
        h.report(house([light(1, true), light(2, true)]), NOW);
        assert!(h.run_scene(&scene(7), NOW).is_err(), "never the whole house by mistake");
        let mut asked = scene(7);
        (asked.only, asked.room) = (vec![device(2)], "Office".into());
        let run = h.run_scene(&asked, NOW).unwrap();
        assert_eq!(run.orders.len(), 1);
        h.done(run, vec![]);
        assert_eq!((h.state().log[0].room.as_str(), h.state().log[0].problem_count), ("Office", 0));
        assert!(h.run_scene(&scene(99), NOW).is_err());
    }

    #[test]
    fn before_the_first_report_no_device_answers() {
        let mut h = open("early");
        let run = h.run_scene(&scene(6), NOW);
        assert!(run.is_err());
        let run = h.run_scene(&scene(2), Now { unix: 40, ..NOW }).unwrap();
        assert!(run.orders.is_empty());
        h.done(run, vec![]);
        let e = &h.state().log[0];
        assert_eq!((e.time, e.done, e.problem_count), (0, 0, 3), "no time while the clock is not set");
        assert_eq!(e.problems[0].kind, AutomationProblemKind::AUTOMATION_OFFLINE.into());
    }

    /// A house whose rule 1 was due a minute after `NOW`, before the first report.
    fn due_early(test: &str) -> (House, impl Fn(u64) -> Now) {
        let mut h = open(test);
        let after = |s: u64| Now { unix: NOW.unix + s as i64, up_s: NOW.up_s + s, ..NOW };
        let minute = (NOW.unix + NOW.offset_s).rem_euclid(86_400) / 60 + 1;
        let mut r = h.state().rules[0].clone();
        r.enabled = true;
        r.trigger.mut_or_insert_default().when = Some(everyware_catalog::automations::automation_trigger::When::AtMinute(minute as u32));
        h.update(&r).unwrap();
        assert!(h.tick(after(0)).is_empty() && h.tick(after(60)).is_empty(), "it waits");
        assert!(h.state().log.is_empty());
        (h, after)
    }

    #[test]
    fn a_rule_that_is_due_before_the_first_report_waits_for_it() {
        let (mut h, after) = due_early("waits");
        let devices = house([light(1, true), thermostat(2, 20.0)]);
        let runs = h.report(devices.clone(), after(90));
        assert_eq!((runs.len(), runs[0].orders.is_empty()), (1, false));
        assert!(h.report(devices, after(92)).is_empty() && h.tick(after(300)).is_empty(), "once");
        // switched off meanwhile: it does not run
        let (mut h, after) = due_early("waits_off");
        h.set_enabled(1, false).unwrap();
        assert!(h.report(house([light(1, true)]), after(90)).is_empty());
    }

    #[test]
    fn a_rule_does_not_wait_for_the_devices_for_ever() {
        let (mut h, after) = due_early("waits_long");
        assert!(h.tick(after(120)).is_empty());
        let mut runs = h.tick(after(185));
        assert_eq!((runs.len(), runs[0].orders.len()), (1, 0));
        h.done(runs.remove(0), vec![]);
        assert_eq!(h.state().log[0].problems[0].kind, AutomationProblemKind::AUTOMATION_OFFLINE.into());
        assert!(h.report(house([light(1, true)]), after(190)).is_empty(), "too late");
    }

    #[test]
    fn a_new_presence_is_logged_and_starts_its_rules_once() {
        let mut h = open("presence");
        h.report(house([thermostat(3, 20.0)]), NOW);
        h.set_enabled(3, true).unwrap();
        assert!(h.set_presence(&presence(HousePresence::HOUSE_PRESENCE_UNKNOWN), NOW).is_err());
        let runs = h.set_presence(&presence(HousePresence::HOUSE_AWAY), NOW).unwrap();
        assert_eq!((runs.len(), runs[0].orders.len(), h.state().log.len()), (1, 1, 1));
        assert_eq!(h.state().log[0].presence, HousePresence::HOUSE_AWAY.into());
        assert_eq!(h.set_presence(&presence(HousePresence::HOUSE_AWAY), NOW).unwrap().len(), 0);
        assert_eq!(h.state().log.len(), 1);
    }

    #[test]
    fn a_door_rule_runs_with_the_devices_of_the_same_report() {
        let mut h = open("door");
        h.set_enabled(6, true).unwrap();
        // 2026-12-23, 05:26 in Berlin
        h.report(house([contact(4, true)]), NOW);
        let runs = h.report(house([contact(4, false), light(1, false)]), NOW);
        assert_eq!((runs.len(), runs[0].orders.len()), (1, 1));
    }

    #[test]
    fn a_rule_that_rests_is_told_in_the_log() {
        let mut h = open("rests");
        h.set_enabled(6, true).unwrap();
        let mut runs = 0;
        for _ in 0..20 {
            h.report(house([contact(4, true)]), NOW);
            runs += h.report(house([contact(4, false)]), NOW).len();
        }
        assert_eq!(runs, crate::triggers::RUNS_AT_MOST);
        assert_eq!(h.state().log.iter().filter(|e| e.paused).count(), 1);
    }
}
