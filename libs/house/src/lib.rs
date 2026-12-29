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

//! Where the house is: one place for every bundle that needs it (the weather's forecast, the
//! automations' sunset), so they cannot disagree.

/// A place on the map.
pub struct Location {
    /// The place, as the dashboard shows it.
    pub name: &'static str,
    /// Degrees north.
    pub latitude: f64,
    /// Degrees east.
    pub longitude: f64,
}

/// The house, in Berlin; one fixed location until the house has a setting for it.
pub const HOME: Location = Location { name: "Berlin", latitude: 52.52, longitude: 13.40 };
