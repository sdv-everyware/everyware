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

//! The audience bundle without SDV: the owner's configuration (`config`), the stream of the
//! server (`events`, `hall`), the scenes that mean night or day (`scenes`), and the two loops that
//! keep the house and the server in step (`link`).

pub mod config;
mod events;
pub mod hall;
pub mod link;
pub mod scenes;

#[cfg(test)]
pub(crate) mod testing {
    use std::path::PathBuf;

    /// An empty directory for a test.
    pub fn dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("everyware_audience_{test}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
