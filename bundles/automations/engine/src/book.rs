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

//! What the bundle keeps: the presence, the scenes, the rules and the log, one file in the
//! bundle's directory. A change counts once it is in the file: one that cannot be written is
//! refused, so the screen never shows a rule the next start does not know. What is in the file is
//! never written over unseen: a file that is none of ours and one with entries left out are kept
//! under another name, and one that cannot be read stays as it is, without changes in this run.

use crate::{check, defaults};
use everyware_bundle_store::Store;
use everyware_catalog::automations::{AutomationEvent, AutomationRule, AutomationScene, Automations, HousePresence};
use protobuf::Message;
use std::io::{self, ErrorKind};

/// The catalog's bounds (automations.proto).
pub const MAX_RULES: usize = 24;
const MAX_SCENES: usize = 12;
const MAX_LOG: usize = 30;
const FILE: &str = "automations.pb";
/// A file that is none of ours, kept for a look at it.
const BAD_FILE: &str = "automations.pb.bad";
/// The file as it was before entries this version does not know were left out.
const WHOLE_FILE: &str = "automations.pb.whole";
/// The message at its bounds is under 47 KB.
const MAX_FILE: usize = 64 * 1024;

const NOT_KEPT: &str = "the change could not be stored";
const NO_RULE: &str = "no such routine";
const NOT_READ: &str = "the stored routines cannot be read now";

pub struct Book {
    store: Store,
    state: Automations,
    /// The first id no rule has had: a screen that names a rule that is gone never gets another.
    next_id: u32,
    /// What is stored could not be read or kept: nothing is written in this run.
    sealed: bool,
}

impl Book {
    /// What was kept, checked entry by entry; what a house starts with when nothing was.
    pub fn open(store: Store) -> Self {
        let mut sealed = false;
        // what happens next would write over the file: only once it has another place
        let mut keep = |kept: io::Result<()>, name: &str| {
            if let Err(err) = kept {
                log::error!("{name}: {err}: nothing is stored in this run");
                sealed = true;
            }
        };
        let parse = |bytes: Vec<u8>| match Automations::parse_from_bytes(&bytes) {
            Ok(kept) => Ok((kept, bytes)),
            Err(err) => Err(io::Error::new(ErrorKind::InvalidData, err)),
        };
        let state = match store.try_read(FILE, MAX_FILE).and_then(|bytes| bytes.map(parse).transpose()) {
            Ok(None) => defaults::house(),
            Ok(Some((kept, bytes))) => {
                let state = checked(kept.clone());
                if state != kept {
                    log::warn!("{FILE}: not all of it is known here; as it was: {WHOLE_FILE}");
                    keep(store.save_private(WHOLE_FILE, &bytes), WHOLE_FILE);
                }
                state
            }
            // too long, or no message of ours
            Err(err) if err.kind() == ErrorKind::InvalidData => {
                log::warn!("{FILE}: {err}; starting anew, the old one is {BAD_FILE}");
                keep(store.set_aside(FILE, BAD_FILE), BAD_FILE);
                defaults::house()
            }
            Err(err) => {
                keep(Err(err), FILE);
                defaults::house()
            }
        };
        let used = state.rules.iter().map(|r| r.id).chain(state.log.iter().map(|e| e.id)).max().unwrap_or(0);
        Book { store, state, next_id: used.saturating_add(1), sealed }
    }

    pub fn state(&self) -> &Automations {
        &self.state
    }

    pub fn scene(&self, id: u32) -> Option<&AutomationScene> {
        self.state.scenes.iter().find(|s| s.id == id)
    }

    pub fn rule(&self, id: u32) -> Option<&AutomationRule> {
        self.state.rules.iter().find(|r| r.id == id)
    }

    pub fn set_presence(&mut self, presence: HousePresence) -> Result<(), &'static str> {
        self.change(|a| {
            a.presence = presence.into();
            Ok(())
        })
    }

    pub fn set_enabled(&mut self, id: u32, enabled: bool) -> Result<(), &'static str> {
        self.change(|a| {
            a.rules.iter_mut().find(|r| r.id == id).ok_or(NO_RULE)?.enabled = enabled;
            Ok(())
        })
    }

    /// A new rule; its id.
    pub fn create(&mut self, rule: &AutomationRule) -> Result<u32, &'static str> {
        let id = self.next_id;
        let mut rule = check::rule(rule)?;
        rule.id = id;
        self.change(|a| {
            if a.rules.len() >= MAX_RULES {
                return Err("at most 24 routines");
            }
            a.rules.push(rule);
            Ok(())
        })?;
        self.next_id = id.saturating_add(1);
        Ok(id)
    }

    /// The rule with this id becomes `rule`.
    pub fn update(&mut self, rule: &AutomationRule) -> Result<(), &'static str> {
        let rule = check::rule(rule)?;
        self.change(|a| {
            let kept = a.rules.iter_mut().find(|r| r.id == rule.id).ok_or(NO_RULE)?;
            *kept = rule;
            Ok(())
        })
    }

    pub fn delete(&mut self, id: u32) -> Result<(), &'static str> {
        self.change(|a| {
            let at = a.rules.iter().position(|r| r.id == id).ok_or(NO_RULE)?;
            a.rules.remove(at);
            Ok(())
        })
    }

    /// Something happened: the newest first, the oldest go. It happened also when the file
    /// cannot be written.
    pub fn log(&mut self, event: AutomationEvent) {
        self.state.log.insert(0, event);
        self.state.log.truncate(MAX_LOG);
        if self.sealed {
            return;
        }
        if let Err(err) = self.store.save_private(FILE, &bytes(&self.state)) {
            log::warn!("{FILE}: {err}: the log is not kept");
        }
    }

    /// A change, when it is one and once it is in the file.
    fn change(&mut self, make: impl FnOnce(&mut Automations) -> Result<(), &'static str>) -> Result<(), &'static str> {
        if self.sealed {
            return Err(NOT_READ);
        }
        let mut state = self.state.clone();
        make(&mut state)?;
        self.store.save_private(FILE, &bytes(&state)).map_err(|err| {
            log::error!("{FILE}: {err}");
            NOT_KEPT
        })?;
        self.state = state;
        Ok(())
    }
}

fn bytes(state: &Automations) -> Vec<u8> {
    state.write_to_bytes().expect("a message without required fields can be written")
}

/// A kept state within the catalog's bounds: an entry that is not valid is left out.
fn checked(kept: Automations) -> Automations {
    let mut a = Automations::new();
    a.presence = check::presence(kept.presence).unwrap_or(HousePresence::HOUSE_AT_HOME).into();
    for s in &kept.scenes {
        match check::scene(s) {
            Ok(s) if s.id != 0 && a.scenes.len() < MAX_SCENES && a.scenes.iter().all(|o| o.id != s.id) => a.scenes.push(s),
            Ok(s) => log::warn!("{FILE}: scene {} left out", s.id),
            Err(why) => log::warn!("{FILE}: scene {} left out: {why}", s.id),
        }
    }
    for r in &kept.rules {
        match check::rule(r) {
            Ok(r) if r.id != 0 && a.rules.len() < MAX_RULES && a.rules.iter().all(|o| o.id != r.id) => a.rules.push(r),
            Ok(r) => log::warn!("{FILE}: rule {} left out", r.id),
            Err(why) => log::warn!("{FILE}: rule {} left out: {why}", r.id),
        }
    }
    a.log = kept.log;
    a.log.truncate(MAX_LOG);
    for e in &mut a.log {
        (e.name, e.room) = (check::clean(&e.name, check::MAX_NAME), check::clean(&e.room, check::MAX_NAME));
        e.problems.truncate(crate::house::MAX_PROBLEMS);
    }
    a
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use everyware_catalog::automations::automation_trigger::When;
    use std::path::PathBuf;

    pub(crate) fn dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("everyware_automations_{test}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn new_rule(minute: u32) -> AutomationRule {
        let mut r = defaults::house().rules[0].clone();
        r.id = 0;
        r.trigger.mut_or_insert_default().when = Some(When::AtMinute(minute));
        r
    }

    #[test]
    fn a_change_is_there_at_the_next_start() {
        let dir = dir("kept");
        let mut b = Book::open(Store::at(&dir));
        assert_eq!(b.state(), &defaults::house());
        b.set_presence(HousePresence::HOUSE_AWAY).unwrap();
        b.set_enabled(2, true).unwrap();
        b.delete(3).unwrap();
        let id = b.create(&new_rule(60)).unwrap();
        let mut moved = b.rule(id).unwrap().clone();
        moved.trigger.mut_or_insert_default().when = Some(When::AtMinute(90));
        b.update(&moved).unwrap();
        let again = Book::open(Store::at(&dir));
        assert_eq!(again.state(), b.state());
        assert_eq!(again.state().presence, HousePresence::HOUSE_AWAY.into());
        assert!(again.rule(2).unwrap().enabled && again.rule(3).is_none());
        assert_eq!(again.rule(id), Some(&moved));
    }

    #[test]
    fn a_bad_rule_changes_nothing() {
        let mut b = Book::open(Store::at(dir("bad_rule")));
        let before = b.state().clone();
        assert_eq!(b.create(&new_rule(1440)), Err("a time is 00:00 to 23:59"));
        let mut late = new_rule(1440);
        late.id = 1;
        assert_eq!(b.update(&late), Err("a time is 00:00 to 23:59"));
        let mut other = new_rule(1);
        other.id = 99;
        assert_eq!((b.update(&other), b.delete(99), b.set_enabled(99, true)), (Err(NO_RULE), Err(NO_RULE), Err(NO_RULE)));
        assert_eq!(b.state(), &before);
    }

    #[test]
    fn there_are_as_many_rules_as_the_topic_takes() {
        let mut b = Book::open(Store::at(dir("many")));
        while b.state().rules.len() < MAX_RULES {
            b.create(&new_rule(1)).unwrap();
        }
        assert_eq!(b.create(&new_rule(1)), Err("at most 24 routines"));
    }

    #[test]
    fn an_id_is_not_given_twice() {
        let dir = dir("ids");
        let mut b = Book::open(Store::at(&dir));
        let id = b.create(&new_rule(1)).unwrap();
        b.delete(id).unwrap();
        assert_eq!(b.create(&new_rule(1)).unwrap(), id + 1);
    }

    #[test]
    fn a_change_that_cannot_be_written_is_refused() {
        let dir = dir("read_only");
        let mut b = Book::open(Store::at(dir.join("no such directory")));
        assert_eq!(b.set_enabled(1, true), Err(NOT_KEPT));
        assert!(!b.rule(1).unwrap().enabled);
    }

    #[test]
    fn a_broken_file_is_set_aside() {
        let dir = dir("broken");
        std::fs::write(dir.join(FILE), b"\xff\xff\xff").unwrap();
        assert_eq!(Book::open(Store::at(&dir)).state(), &defaults::house());
        assert_eq!(std::fs::read(dir.join(BAD_FILE)).unwrap(), b"\xff\xff\xff");
        // one that is too long the same way, and the house goes on
        let long = vec![0u8; MAX_FILE + 1];
        std::fs::write(dir.join(FILE), &long).unwrap();
        let mut b = Book::open(Store::at(&dir));
        assert_eq!(std::fs::read(dir.join(BAD_FILE)).unwrap(), long);
        b.set_enabled(1, true).unwrap();
        assert!(Book::open(Store::at(&dir)).rule(1).unwrap().enabled);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        // a directory in its place: it opens, and reading it fails for every user
        let dir = dir("unreadable");
        std::fs::create_dir(dir.join(FILE)).unwrap();
        std::fs::write(dir.join(FILE).join("kept"), b"x").unwrap();
        let mut b = Book::open(Store::at(&dir));
        assert_eq!((b.set_enabled(1, true), b.create(&new_rule(1))), (Err(NOT_READ), Err(NOT_READ)));
        b.log(AutomationEvent::new());
        assert_eq!(b.state().log.len(), 1, "what happens is still told");
        assert!(dir.join(FILE).join("kept").exists() && !dir.join(BAD_FILE).exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "not even a temporary file");
    }

    #[test]
    fn a_file_without_a_place_for_its_copy_is_not_written_over() {
        for (name, bytes) in [(BAD_FILE, b"\xff\xff\xff".to_vec()), (WHOLE_FILE, unknown_rule().write_to_bytes().unwrap())] {
            let dir = dir("no_place");
            std::fs::write(dir.join(FILE), &bytes).unwrap();
            // the copy's name is taken by a directory that is not empty
            std::fs::create_dir_all(dir.join(name).join("x")).unwrap();
            let mut b = Book::open(Store::at(&dir));
            assert_eq!(b.set_enabled(2, true), Err(NOT_READ));
            assert_eq!(std::fs::read(dir.join(FILE)).unwrap(), bytes);
        }
    }

    /// A house with a rule whose trigger this version does not know.
    fn unknown_rule() -> Automations {
        let mut a = defaults::house();
        a.rules[0].trigger.mut_or_insert_default().when = None;
        a
    }

    #[test]
    fn entries_that_are_left_out_stay_in_a_copy() {
        let dir = dir("left_out");
        let bytes = unknown_rule().write_to_bytes().unwrap();
        std::fs::write(dir.join(FILE), &bytes).unwrap();
        let mut b = Book::open(Store::at(&dir));
        b.set_enabled(2, true).unwrap();
        assert_eq!(std::fs::read(dir.join(WHOLE_FILE)).unwrap(), bytes);
        // the next start has nothing to leave out: the copy stays the one with the entry
        assert!(Book::open(Store::at(&dir)).rule(1).is_none());
        assert_eq!(std::fs::read(dir.join(WHOLE_FILE)).unwrap(), bytes);
    }

    #[test]
    fn a_kept_entry_that_is_not_valid_is_left_out() {
        let dir = dir("entries");
        let mut a = defaults::house();
        a.rules[0].trigger.mut_or_insert_default().when = Some(When::AtMinute(5000));
        a.rules[2].id = a.rules[1].id;
        a.scenes[0].actions.clear();
        std::fs::write(dir.join(FILE), a.write_to_bytes().unwrap()).unwrap();
        let b = Book::open(Store::at(&dir));
        assert_eq!(b.state().rules.iter().map(|r| r.id).collect::<Vec<_>>(), [2, 4, 5, 6]);
        assert_eq!(b.state().scenes.len(), a.scenes.len() - 1);
    }

    #[test]
    fn the_log_has_the_newest_first_and_an_end() {
        let dir = dir("log");
        let mut b = Book::open(Store::at(&dir));
        for time in 0..40 {
            let mut e = AutomationEvent::new();
            e.time = time;
            b.log(e);
        }
        // also what is published before the next start
        assert_eq!(b.state().log.len(), 30);
        let b = Book::open(Store::at(&dir));
        assert_eq!((b.state().log.len(), b.state().log[0].time, b.state().log[29].time), (30, 39, 10));
    }
}
