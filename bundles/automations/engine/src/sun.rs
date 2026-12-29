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

//! The sun at a place, computed on the device: whether it is dark and when the sun goes down.
//!
//! The low precision formulas of the Astronomical Almanac (the sun's place to 0.01° between 1950
//! and 2050), so a sunset is right to about a minute: no network, no table.

use everyware_house::Location;

/// Seconds of a day.
const DAY: i64 = 86_400;
/// Unix time of the epoch J2000.0.
const J2000: f64 = 946_728_000.0;
/// The sun's centre at sunset: its upper edge on the horizon, with the refraction there.
const HORIZON: f64 = -0.833;

/// The sun's height over the horizon in degrees, and its hour angle (0 at solar noon, -180 to
/// 180).
fn sun(unix: f64, at: &Location) -> (f64, f64) {
    let d = (unix - J2000) / DAY as f64;
    let anomaly = (357.529 + 0.985_600_28 * d).to_radians();
    let longitude = (280.459 + 0.985_647_36 * d + 1.915 * anomaly.sin() + 0.020 * (2.0 * anomaly).sin()).to_radians();
    let tilt = (23.439 - 0.000_000_36 * d).to_radians();
    let ascension = (tilt.cos() * longitude.sin()).atan2(longitude.cos()).to_degrees();
    let declination = (tilt.sin() * longitude.sin()).asin();
    let sidereal = (18.697_374_558 + 24.065_709_824_419_08 * d) * 15.0;
    let hour = (sidereal + at.longitude - ascension + 180.0).rem_euclid(360.0) - 180.0;
    let latitude = at.latitude.to_radians();
    let height = (latitude.sin() * declination.sin() + latitude.cos() * declination.cos() * hour.to_radians().cos()).asin();
    (height.to_degrees(), hour)
}

/// Whether the sun is down at `unix`.
pub fn is_dark(unix: i64, at: &Location) -> bool {
    sun(unix as f64, at).0 < HORIZON
}

/// The unix time of the sunset of the local day `day` (days since 1970-01-01 in the house's time,
/// `offset_s` ahead of UTC); None when the sun does not go down that day, or does not come up.
pub fn sunset(day: i64, offset_s: i64, at: &Location) -> Option<i64> {
    let noon = (day * DAY + DAY / 2 - offset_s) as f64;
    // 15° an hour from the clock's noon to the sun's
    let top = noon - sun(noon, at).1 * 240.0;
    let (mut up, mut down) = (top, top + DAY as f64 / 2.0);
    if sun(up, at).0 < HORIZON || sun(down, at).0 >= HORIZON {
        return None;
    }
    // the sun only sinks between its noon and its midnight
    while down - up > 1.0 {
        let middle = (up + down) / 2.0;
        if sun(middle, at).0 < HORIZON {
            down = middle;
        } else {
            up = middle;
        }
    }
    Some(down.round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use everyware_house::HOME;

    /// Days since 1970-01-01.
    const MIDSUMMER: i64 = 20_625; // 2026-06-21
    const MIDWINTER: i64 = 20_808; // 2026-12-21

    #[track_caller]
    fn near(got: Option<i64>, day: i64, utc_h: i64, utc_min: i64) {
        let want = day * DAY + utc_h * 3600 + utc_min * 60;
        let got = got.expect("a sunset");
        assert!((got - want).abs() <= 120, "{} s off", got - want);
    }

    #[test]
    fn sunset_in_berlin_is_the_almanacs() {
        // 21:33 CEST and 15:54 CET
        near(sunset(MIDSUMMER, 7200, &HOME), MIDSUMMER, 19, 33);
        near(sunset(MIDWINTER, 3600, &HOME), MIDWINTER, 14, 54);
    }

    #[test]
    fn it_is_dark_between_sunset_and_sunrise() {
        let set = sunset(MIDWINTER, 3600, &HOME).unwrap();
        assert!(!is_dark(set - 300, &HOME) && is_dark(set + 300, &HOME));
        assert!(is_dark(MIDWINTER * DAY, &HOME), "midnight");
        assert!(!is_dark(MIDWINTER * DAY + 11 * 3600, &HOME), "noon");
    }

    #[test]
    fn a_place_where_the_sun_stays_up_or_down_has_no_sunset() {
        let north = Location { name: "Tromsø", latitude: 69.65, longitude: 18.96 };
        assert_eq!(sunset(MIDSUMMER, 7200, &north), None);
        assert_eq!(sunset(MIDWINTER, 3600, &north), None);
    }

    #[test]
    fn a_place_far_from_its_time_zones_middle_has_its_own_days_sunset() {
        // Los Angeles, 2026-06-21: 20:08 PDT, already the next day in UTC
        let west = Location { name: "Los Angeles", latitude: 34.05, longitude: -118.24 };
        near(sunset(MIDSUMMER, -7 * 3600, &west), MIDSUMMER + 1, 3, 8);
    }
}
