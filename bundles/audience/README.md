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

# The audience bundle

`AudienceServiceBundle` (APEX `com.everyware.audience`) shows the hall of a talk as lights of the
house: every phone that opened the talk's page and joined is one light. It reads the phones that
are online from the owner's server and publishes them on the topic `audience`
(`catalog/audience.proto`). When the scene Good morning or Good night begins, it tells the server
day or night, and the phones follow.

It is for one evening, not for a house: without a configuration it only looks for one, and the
screen has no Audience tab.

```mermaid
flowchart LR
    PH["phones<br/>the talk's page"] <--> SV["the owner's server"]
    SV -- "GET /presenter/stream (SSE)<br/>mode, online, lights" --> AU["AudienceServiceBundle"]
    AU -- "POST /mode<br/>night or day" --> SV
    AB["AutomationsServiceBundle"] -. "topic automations-started" .-> AU
    AU -. "topic audience" .-> DB["DashboardServiceBundle"]
    DB -- "binder: publishAudience" --> APP["the panel"]
```

## The server

`server/` has one, with the page for the phones. Any server that speaks this will do:

| | |
|---|---|
| `GET /presenter/stream` | with `Authorization: Bearer <secret>`: the server keeps places for whoever has it, so that nobody in the hall can take them all. Server-sent events. `state` on every change and at once on connect: `{"mode":"night","online":87,"lights":[1,2,5]}`. A light is a seat, 1 to 200, and stays the phone's while it is online. Some other event at least every 9 s as a sign of life |
| `POST /mode` | `{"mode":"day"}` or `{"mode":"night"}` with the same header; any 2xx is a yes |

The configuration is `audience.json` in the bundle's directory
(`/data/service_bundle_data/com.everyware.audience/AudienceServiceBundle`):

```json
{"url": "https://hall.example.org", "secret": "16 to 200 characters"}
```

`scripts/audience-config.sh` puts it there and takes it away again (`--remove`).

## What the house shows and when

- **A count is what the server says now.** Without a word from the server for 10 s, or 3 s after a
  connection it closed, the hall is not connected: no count and no lights. A shorter drop does not
  show. The dashboard bundle does the same when this bundle is gone (`bundles/dashboard/src/hall.rs`).
- **The tab stays while the bundle starts again:** with a good configuration its first message
  says that there is an audience, not heard yet.
- **A new try** comes after 0.5, 1, 2, 4, 8 and then every 10 s.
- **Night and day come with the start of a scene**, by its number, not from the lamps: the phones
  follow the tap, and a device that does not answer holds nothing up and turns nothing back. A
  scene for one room, or one from before this bundle listened, says nothing. Rules run no scenes,
  so a rule changes nothing here.
- **Night or day that did not get through** is tried again for 60 s, and once more when a lost
  connection is back. A refusal (4xx) is not tried again before that. A server that does not
  answer holds the next mode up for 4 s at most: one request goes after the other, and the one
  given up is cut off, so that nothing of it arrives later.
- **A server that starts again gets its day back.** It begins with night, so night after a lost
  connection, where day was, is told day again. On a live connection the server is right: its
  presenter's page changes the mode too. A day after a lost night is that page's, and stays. Night
  made on that page while the house was cut off cannot be told from a restart, and becomes day.
- At most 5 messages a second go to the screen.

## Security

- The address and the secret are in the one file, mode 0600, and never in git, the image or the
  log. An error in the file is logged without what is in it.
- The connection is https with the system's CAs, no redirects. Plain http is taken only on a build
  that is being worked on (`ro.debuggable`) and only to this machine: `localhost`, `127.0.0.0/8`,
  `[::1]`, and `10.0.2.2`, which is the host of an emulator.
- What the server says is not trusted: an event is at most 8 KiB, a light outside 1 to 200 is
  dropped, and a state that is not as agreed ends the connection. The house takes numbers and a
  mode from it, no text and no command.
- The server cannot reach the house: the bundle offers no service and calls no other bundle
  (`apex/permissions.textproto`: publisher of `audience`, subscriber of `automations-started`).
- The secret goes to that server only, with both requests, and never over plain http to another
  machine. A server that refuses it (401) is not heard either: the panel says Offline.

## How it is built

- `client/`: everything without SDV: `config`, `events` (server-sent events), `hall` (what of a
  state is taken), `scenes` (which scene begins), `link` (the two loops with the server).
- `src/lib.rs`: the shell: the publisher, the subscription, the loops.
- HTTPS is `libs/https`, its `server` module.

## Testing

- `m everyware_audience_client_test everyware_https_test`: on the host, the loops against a server
  in the test.
- A server on the computer the device is attached to: `adb reverse tcp:8611 tcp:8611`, and
  `http://127.0.0.1:8611` as the address.
- `adb logcat -s audience_bundle`.
