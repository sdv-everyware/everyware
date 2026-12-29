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

//! The owner's configuration: the server's address and the secret that lets the house say night or
//! day. It lies in the bundle's directory only (README.md); no message here repeats any of it.

use everyware_bundle_store::Store;
use everyware_https::server::Server;
use serde_json::Value;

/// The configuration's name in the bundle's directory.
pub const FILE: &str = "audience.json";
const MAX_FILE: usize = 4096;
/// The server takes a secret of these lengths.
const SECRET: std::ops::RangeInclusive<usize> = 16..=200;

/// A server and the secret for it.
#[derive(Clone)]
pub struct Config {
    pub server: Server,
    pub(crate) secret: String,
}

impl Config {
    /// The configuration in the bundle's directory; None: there is none, the house has no audience.
    /// `local_http`: plain http to this machine is allowed (a build that is being worked on).
    pub fn read(store: &Store, local_http: bool) -> Result<Option<Config>, String> {
        match store.try_read(FILE, MAX_FILE) {
            Ok(None) => Ok(None),
            Ok(Some(bytes)) => Config::parse(&bytes, local_http).map(Some).map_err(String::from),
            Err(err) => Err(err.to_string()),
        }
    }

    /// `{"url": "https://…", "secret": "…"}`
    pub fn parse(bytes: &[u8], local_http: bool) -> Result<Config, &'static str> {
        let json: Value = serde_json::from_slice(bytes).map_err(|_| "not JSON")?;
        let text = |key: &str| json.get(key).and_then(Value::as_str);
        let server = Server::parse(text("url").ok_or("no url")?, local_http)?;
        let secret = text("secret").ok_or("no secret")?;
        if !SECRET.contains(&secret.len()) || !secret.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("the secret is not 16 to 200 letters, digits and signs without a space");
        }
        Ok(Config { server, secret: secret.to_string() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef";

    fn store(test: &str) -> Store {
        Store::at(crate::testing::dir(test))
    }

    fn json(url: &str, secret: &str) -> Vec<u8> {
        serde_json::json!({ "url": url, "secret": secret }).to_string().into_bytes()
    }

    #[test]
    fn no_file_is_no_audience_and_a_broken_one_is_an_error() {
        let store = store("config");
        assert!(matches!(Config::read(&store, false), Ok(None)));
        store.save_private(FILE, &json("https://hall.example.org", SECRET)).unwrap();
        assert_eq!(Config::read(&store, false).ok().flatten().unwrap().secret, SECRET);
        store.save_private(FILE, &vec![b' '; MAX_FILE + 1]).unwrap();
        assert!(Config::read(&store, false).is_err());
    }

    #[test]
    fn https_or_this_machine_in_a_debug_build() {
        assert!(Config::parse(&json("http://127.0.0.1:8611", SECRET), false).is_err());
        assert!(Config::parse(&json("http://127.0.0.1:8611", SECRET), true).is_ok());
        assert!(Config::parse(&json("http://hall.example.org", SECRET), true).is_err());
    }

    #[test]
    fn an_error_repeats_neither_the_address_nor_the_secret() {
        let bad = [
            json("http://hall.example.org", SECRET),
            json("https://hall.example.org/path", SECRET),
            json("https://hall.example.org", "short-secret"),
            json("https://hall.example.org", "a secret with\r\nx-header: 1"),
            br#"{"url": "https://hall.example.org", "secret": 1234567890123456}"#.to_vec(),
            br#"{"secret": "0123456789abcdef"}"#.to_vec(),
            br#"{"url": "https://hall.example.org", "secret": "012345678"#.to_vec(),
        ];
        for bytes in bad {
            let error = Config::parse(&bytes, false).err().expect("refused");
            assert!(!error.contains("hall") && !error.contains("0123") && !error.contains("short"), "{error}");
        }
    }
}
