<!--
  Licensed under the Apache License, Version 2.0 (the "License");
  you may not use this file except in compliance with the License.
  You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

  Unless required by applicable law or agreed to in writing, software
  distributed under the License is distributed on an "AS IS" BASIS,
  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
  See the License for the specific language governing permissions and
  limitations under the License.
-->

# The automations bundle

`AutomationsServiceBundle` (APEX `com.everyware.automations`) is what the house does by itself.
It keeps the scenes, the routines (rules), the presence and the activity log, and publishes them
as one message on the topic `automations` (`catalog/automations.proto`). When a scene or a routine
begins it says so on the topic `automations-started`, before the first command; the log has it when
it is over. It looks at the clock and
at the Matter devices, and what is due it does through the `MatterService`, as the screen does.
The screen gets the topic through the dashboard bundle and asks for changes through the
`AutomationsService` (`catalog/automations_service.proto`).

```mermaid
flowchart LR
    APP["the panel"] -- "binder: onAutomationsCommand" --> DB["DashboardServiceBundle<br/>bridge"]
    DB -- "binder: publishAutomations" --> APP
    DB -- "SDV RPC: AutomationsService" --> AB["AutomationsServiceBundle"]
    AB -. "topic automations" .-> DB
    MB["MatterServiceBundle"] -. "topic matter-devices" .-> AB
    AB -- "SDV RPC: MatterService<br/>on, level, heating, fan, cover" --> MB
    CLK["the clock, the sun"] --> AB
    AB <-- "automations.pb" --> ST[("/data/service_bundle_data/<br/>com.everyware.automations/<br/>AutomationsServiceBundle")]
```

## What it knows

| | What | At most |
|---|---|---|
| scene | a name and its actions, run by a tap; for the whole house or, from a room, only for the room's devices | 12 |
| routine | a name, a trigger, "only after sunset", its actions, on or off | 24 |
| action | a target (one device, or every device of a kind) and what it is told | 8 per routine |
| presence | at home, away, asleep: set on the screen | one |
| activity | what ran and what of it failed, newest first | 30 |

A house starts with seven scenes and six routines that name kinds of devices, so they fit any
house. The routines start switched off: nothing moves by itself until somebody wants it.

## When a routine runs

| Trigger | It runs when |
|---|---|
| a time | the clock passes it, once a day |
| sunset | the sun goes down, computed here from the house's place (`libs/house`, the weather's), without network |
| a limit | a sensor's humidity or temperature crosses it; it counts again once the value is back by 2 % or 0.5° |
| a door or window | the contact changes from closed to open |
| the presence | it changes to the one the routine names |

- **An event, not a state.** The first report after a start only says how the house is: a door
  that was open before runs nothing.
- **The clock.** A device without network starts in 1970. A time counts only when it passes
  between two looks (every 5 s) at a clock that is set, and only as time that went by: a clock
  that is set forward or back by more than 10 s runs nothing it jumps over. A correction of up to
  10 s counts as time passing.
- **After a start** the devices come some seconds later. A routine that is due before their first
  report waits for it, two minutes at most; then the log says that no device answered.
- **No loops.** A routine sets no presence and runs no other routine. What it does can still come
  back through the house (a fan lowers the humidity that started it), so a routine that devices
  started 6 times in 10 minutes rests until those minutes are over.

## Known limits

- **A start is a start.** `automations-started` says that a run was taken on, not that a device did
  anything; a run behind another one that hangs is said at once, too, and so is one that finds
  the queue full and is in the log as failed.
- **One command after the other.** All runs share one queue, and a command waits up to 25 s for
  its answer. A device that hangs holds up the scenes and routines behind it, an "All off" too.
- **"Failed" can still happen.** When the Matter bundle stops waiting for a device it does not
  take the command back. The log then says failed, and the device may do it a moment later.
- **A door between two looks.** The contacts are read every 2 s. A door that opens and closes in
  between starts nothing. A contact that was closed, went away and comes back open starts its
  routines when it comes back, later than the door opened.

## What fails is said

Every action becomes commands or a problem, and the problems are in the log's entry: a device the
house does not have any more, one that does not answer, a command that failed. A scene that is run
for a room names a kind of device the room lacks only when nothing at all could be done.

## Security

- The authz policy names services, not methods. So both ends look at the caller's SDV identity:
  this bundle's service answers only the dashboard bundle, and the Matter bundle lets only the
  dashboard bundle pair, rename or place a device. This bundle gets the devices' commands.
- What comes in goes through `engine/src/check.rs`: names at most 32 bytes, values in their range,
  the lists at their bounds. A rule that is not valid is refused with the reason.
- The file is written whole and swapped in (`libs/bundle-store`). A change that cannot be stored
  is refused. Nothing is lost by a start: a file that is none of ours is put aside as
  `automations.pb.bad` and the house starts with the defaults, a file with entries this version
  does not know is kept whole as `automations.pb.whole`, and one that cannot be read stays where
  it is, with every change refused until a start can read it.
- The bundle has no network access of its own and no secret.

## How it is built

- `engine/`: every decision, without SDV: `triggers` (what is due), `plan` (the commands for the
  devices there are), `check`, `book` (the file), `sun`, `defaults`, and `house` (all together).
  Everything takes its time as an argument.
- `src/lib.rs`: the shell. One loop owns the house and takes every input in turn; a second one
  sends the commands, one after the other.
- `apex/permissions.textproto`: publisher of `automations` and `automations-started`, subscriber of `matter-devices`,
  server of `AutomationsService`, client of `MatterService`.

## Testing

- `m everyware_automations_engine_test`: the engine on the host.
- `adb logcat -s automations_bundle`.
