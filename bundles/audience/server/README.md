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

# The server and the page for the phones

People open a page on their phones. It is night there, until the presenter makes it day.
The server listens on 127.0.0.1 only. Node 20 or later, no packages. The audience bundle
(`../README.md`) reads it and tells it night or day. It is not part of the image.

```
 phones  --GET /events (SSE), read only-->  server.mjs  <--POST /mode, with the secret--  the bundle, /presenter
                                                |
                                                +--GET /presenter/stream (SSE)-->  the bundle, /presenter
```

```bash
node server.mjs            # http://127.0.0.1:8611/ and /presenter
node --test "test/*.test.mjs"   # about 20 s
node test/load.mjs         # 200 phones, about 30 s
node test/browser.mjs DIR  # the pages in a headless Chrome: checks, pictures and a film in DIR
node test/build-preview.mjs preview.html   # the page alone: a tap switches night and day
```

The page is the logo: at night the cat sleeps, in the morning points of light gather into the ring and the cat wakes.
`logo/logo.svg` is the logo as named groups; the page has the same shapes inline.

The secret is made at the first start in `~/.config/audience-demo/secret` (mode 600), or comes from
`AUDIENCE_SECRET` or `AUDIENCE_SECRET_FILE`.

| Variable | Default | |
|---|---|---|
| `PORT` | 8611 | |
| `PUBLIC_URL` | `http://127.0.0.1:8611/` | the address in the QR code |
| `PRESENTER_ORIGIN` | none | the one other origin whose page may use `/mode` and `/presenter/stream` (CORS) |

## Contract for the bundle

`GET /presenter/stream`: server-sent events. Event `state`, sent at once on connect, then on
change, at most 5 a second:

```
event: state
data: {"mode":"night","online":87,"lights":[1,2,5]}
```

- `mode`: `night` or `day`.
- `online`: every phone that joined and is here now.
- `lights`: their seats, 1 to 200, in order. A phone gets the lowest free seat and keeps it while it
  is online and over a short drop (15 s). Phones beyond 200 have no seat: they get night and day and
  are in `online` only.
- Event `beat` every 4 s: a sign of life, its data means nothing.
- It carries no IP address, user agent or token.
- With `Authorization: Bearer <secret>`, as the bundle does: 5 places of its own, which no open
  stream can take. Beyond 5 the oldest of them is closed, so a bundle that starts again always gets
  in. A wrong secret, or any other `Authorization`: 401.
- Without the header, as the presenter page: open to read, 20 streams at most, then 503.

`POST /mode`, header `Authorization: Bearer <secret>`, body `{"mode":"day"}` or `{"mode":"night"}`.
204 when done, also when nothing changed; 401 without the secret, 400 for any other body.

## Between a phone and the server

- `GET /events`: `mode` at once and on change, `beat` every 4 s. With `?join=1&t=<token>` also
  `light` `{"token","number"}`; number 0 is no seat.
- `GET /here?t=<token>` every 4 s. A phone that was silent for 9 s is not counted; 410 tells it to
  open its stream again.

## Before this is hosted

- HTTPS in front of it: phones keep the screen on (wake lock) only on a secure page.
- The proxy must not buffer `/events` or compress it, and its idle time must be over 4 s.
- One process: the state is in its memory, a restart begins with night.
- Anybody can open many streams and so take the seats. There is a limit for all (600), none per
  address: a hall often has one address for everybody.
