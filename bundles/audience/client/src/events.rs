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

//! Server-sent events (text/event-stream) from the pieces of a body, with an end to what a server
//! may send: a line or an event over the limit is an error, and the connection goes.

/// An event's data, or its lines so far, at most: 200 seats are under 1 KiB.
const MAX_EVENT: usize = 8 * 1024;

/// An event: its name and its data.
#[derive(Debug, PartialEq, Eq)]
pub struct Event {
    pub name: String,
    pub data: String,
}

/// The parser: it holds what an event has so far.
#[derive(Default)]
pub struct Events {
    line: Vec<u8>,
    name: String,
    data: String,
}

impl Events {
    /// The events that are complete with this piece of the body.
    pub fn push(&mut self, piece: &[u8]) -> Result<Vec<Event>, &'static str> {
        let mut events = Vec::new();
        for byte in piece {
            if *byte != b'\n' {
                if self.line.len() == MAX_EVENT {
                    return Err("a line over the limit");
                }
                self.line.push(*byte);
                continue;
            }
            let line = std::mem::take(&mut self.line);
            let line = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(&line));
            if line.is_empty() {
                let (name, data) = (std::mem::take(&mut self.name), std::mem::take(&mut self.data));
                if !data.is_empty() {
                    events.push(Event { name, data });
                }
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((&line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => self.name = value.to_string(),
                "data" => {
                    if self.data.len() + value.len() >= MAX_EVENT {
                        return Err("an event over the limit");
                    }
                    if !self.data.is_empty() {
                        self.data.push('\n');
                    }
                    self.data.push_str(value);
                }
                // a comment, an id, a retry: not ours
                _ => {}
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: &str, data: &str) -> Event {
        Event { name: name.into(), data: data.into() }
    }

    #[test]
    fn events_come_whole_however_the_body_is_cut() {
        let body = b": hello\nevent: state\ndata: {\"online\":1}\n\nevent: beat\r\ndata: 0\r\n\r\nid: 7\ndata: a\ndata: b\n\n";
        let whole = vec![event("state", "{\"online\":1}"), event("beat", "0"), event("", "a\nb")];
        assert_eq!(Events::default().push(body).unwrap(), whole);
        let mut events = Events::default();
        let bytewise: Vec<Event> = body.iter().flat_map(|b| events.push(&[*b]).unwrap()).collect();
        assert_eq!(bytewise, whole);
    }

    #[test]
    fn an_event_without_its_end_is_none() {
        let mut events = Events::default();
        assert_eq!(events.push(b"event: state\ndata: 1\n").unwrap(), []);
        assert_eq!(events.push(b"\n").unwrap(), [event("state", "1")]);
        assert_eq!(events.push(b"event: state\n\n\n").unwrap(), [], "no data, no event");
    }

    #[test]
    fn a_line_and_an_event_have_a_limit() {
        assert!(Events::default().push(&vec![b'x'; MAX_EVENT + 1]).is_err());
        let line = [b"data: ".as_slice(), &vec![b'x'; 1000], b"\n"].concat();
        let mut events = Events::default();
        assert!((0..9).any(|_| events.push(&line).is_err()), "many lines of one event");
    }
}
