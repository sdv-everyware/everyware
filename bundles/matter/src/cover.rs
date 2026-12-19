// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! MatterService.MoveCover's request as the move it asks of a Window Covering: its tests need
//! neither SDV nor a device.

/// The move of a covering: to an end, a stop, or to a position (percent closed, 0 to 100).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    Open,
    Close,
    Stop,
    Lift(u8),
}

/// `action` as the request names it; a position past 100 % is closed. None for any other action.
pub fn parse(action: &str, lift_closed_percent: u32) -> Option<Move> {
    match action {
        "Open" => Some(Move::Open),
        "Close" => Some(Move::Close),
        "Stop" => Some(Move::Stop),
        "Lift" => Some(Move::Lift(u8::try_from(lift_closed_percent.min(100)).unwrap_or(100))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_actions_and_nothing_else() {
        assert_eq!(parse("Open", 7), Some(Move::Open));
        assert_eq!(parse("Close", 7), Some(Move::Close));
        assert_eq!(parse("Stop", 7), Some(Move::Stop));
        assert_eq!(parse("Lift", 42), Some(Move::Lift(42)));
        assert_eq!(parse("open", 0), None);
        assert_eq!(parse("", 0), None);
        assert_eq!(parse("Tilt", 50), None);
    }

    #[test]
    fn a_position_past_the_end_is_closed() {
        assert_eq!(parse("Lift", 100), Some(Move::Lift(100)));
        assert_eq!(parse("Lift", 101), Some(Move::Lift(100)));
        assert_eq!(parse("Lift", u32::MAX), Some(Move::Lift(100)));
        assert_eq!(parse("Lift", 0), Some(Move::Lift(0)));
    }
}
