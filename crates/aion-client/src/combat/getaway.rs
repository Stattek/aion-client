//! Getting away: `Kind::Leap`, `Kind::Speed`, and flight time back (`Kind::Wings`).
//!
//! A leap (`RandomMoveLocEffect`) takes us so many metres ahead or back by our heading as the server has it, as far as
//! its geodata lets us, and the server says where we are then in SM_CASTSPELL_RESULT (the dash). All are instant.

use std::collections::HashMap;
use std::time::Instant;

use aion_data::skills::Leap;
use aion_data::SkillTemplate;

use super::{has_items, Choice, Context, Kind, SkillBook, SkillTarget};

/// `AbnormalState.ROOT` and `SNARE`: what most leaps take off.
pub const ROOTED: u64 = 1 << 4;
pub const SNARED: u64 = 1 << 17;
/// Throws us out of our mech (Hypergate Detonation), every 10 min.
const OUT_OF_THE_MECH: &str = "RI_ESCAPEROBOT";
/// Hides us and makes us faster, for 2000 DP (Wind Walk).
const WIND_WALK: &str = "AS_WINDWALK";

/// What a cast is paid with and what is on us, where there is no `Context` (between turns, on a walk).
#[derive(Debug, Clone, Copy)]
pub struct Means<'a> {
    pub mp: u32,
    pub dp: u32,
    pub abnormals: u64,
    pub inventory: &'a HashMap<u32, (u32, u64)>,
}

impl<'a> Context<'a> {
    pub fn means(&self) -> Means<'a> {
        Means { mp: self.mp, dp: self.dp, abnormals: self.abnormals, inventory: self.inventory }
    }
}

/// A leap that could go out now.
#[derive(Debug, Clone)]
pub struct Way {
    pub choice: Choice,
    pub leap: Leap,
    /// Costs more than it gives, unless we would die.
    pub last_resort: bool,
}

impl SkillBook {
    /// `can_cast` without a `Context`.
    pub(super) fn goes_out(&self, t: &SkillTemplate, m: &Means) -> bool {
        let now = Instant::now();
        !self.busy()
            && now >= self.unable_until
            && now >= self.quiet_until
            && self.ready(t, now)
            && self.mech_ok(t)
            && self.chain_ok(t, now)
            && self.counter_ok(t, now)
            && t.works_in(m.abnormals)
            && t.mp_cost <= m.mp
            && t.dp_cost <= m.dp
            && has_items(t, m.inventory)
    }

    /// The leaps that could go out now: the one that is back soonest first, the last resort last.
    pub fn leaps(&self, m: &Means) -> Vec<Way> {
        let mut ways: Vec<(&SkillTemplate, Leap)> = self.of_kind(Kind::Leap).filter_map(|t| Some((t, t.leap?))).filter(|(t, l)| l.distance > 0.0 && self.goes_out(t, m)).collect();
        ways.sort_by_key(|(t, _)| (t.group == OUT_OF_THE_MECH, t.cooldown, t.id));
        ways.into_iter().map(|(t, leap)| Way { choice: self.choice_of(t, SkillTarget::Me, 0.0), leap, last_resort: t.group == OUT_OF_THE_MECH }).collect()
    }

    /// One that takes a root and a snare off and leaves us where we are (Emergency Teleport: `distance="0"`). What
    /// we do then brings less hate for 15 s.
    pub fn slip_choice(&self, m: &Means) -> Option<Choice> {
        let frees = |t: &SkillTemplate| t.cleanses.iter().any(|c| c.ailments & ROOTED != 0 && c.ailments & SNARED != 0);
        let t = self.of_kind(Kind::Leap).find(|t| t.leap.is_some_and(|l| l.distance <= 0.0) && frees(t) && self.goes_out(t, m))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// Faster legs, if none of them is on already (`on_me`). `flight`: from someone; then Wind Walk too, when nothing
    /// cheaper is ready (else its DP is for attacks).
    pub fn legs_choice(&self, m: &Means, on_me: &[u16], flight: bool) -> Option<Choice> {
        let legs: Vec<&SkillTemplate> = self.of_kind(Kind::Speed).chain(self.of_kind(Kind::Stealth).filter(|t| t.group == WIND_WALK)).collect();
        if legs.iter().any(|t| on_me.contains(&t.id)) {
            return None;
        }
        let t = legs.into_iter().filter(|t| (flight || t.group != WIND_WALK) && self.goes_out(t, m)).min_by_key(|t| (t.dp_cost, t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// Flight time back: in the air with less than half of it left.
    pub fn wings_choice(&self, m: &Means, flying: bool, flight_percent: u32) -> Option<Choice> {
        if !flying || flight_percent >= 50 {
            return None;
        }
        let t = self.of_kind(Kind::Wings).filter(|t| t.cast_ms == 0 && self.goes_out(t, m)).min_by_key(|t| (t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{answered, book, landed};
    use super::super::*;
    use super::*;

    fn means(inventory: &HashMap<u32, (u32, u64)>) -> Means<'_> {
        Means { mp: 10_000, dp: 0, abnormals: 0, inventory }
    }

    /// Name, back or ahead, how far.
    fn ways(b: &SkillBook, m: &Means) -> Vec<(String, bool, f32)> {
        b.leaps(m).into_iter().map(|w| (w.choice.name.trim().to_string(), w.leap.back, w.leap.distance)).collect()
    }

    fn way(name: &str, back: bool, distance: f32) -> (String, bool, f32) {
        (name.into(), back, distance)
    }

    fn id(b: &SkillBook, name: &str) -> u16 {
        b.special().chain(b.known()).find(|t| t.name.trim().starts_with(name)).unwrap().id
    }

    #[test]
    fn a_sorcerers_leaps() {
        let inv = HashMap::new();
        let Some(mut b) = book(7, "ORB", OffHand::Empty, &["Blind Leap", "Rift Jump", "Graspbreaker", "Winter Binding"]) else { return };
        assert_eq!(ways(&b, &means(&inv)), [way("Blind Leap", true, 15.0)], "the others follow something");
        // rooted it goes out, stunned or silenced it doesn't
        assert_eq!(ways(&b, &Means { abnormals: ROOTED, ..means(&inv) }).len(), 1);
        assert!(ways(&b, &Means { abnormals: 1 << 12, ..means(&inv) }).is_empty());
        let binding = id(&b, "Winter Binding");
        landed(&mut b, binding);
        assert_eq!(ways(&b, &means(&inv)), [way("Blind Leap", true, 15.0), way("Graspbreaker", true, 10.0)]);
        let leap = id(&b, "Blind Leap");
        answered(&mut b, leap);
        assert!(ways(&b, &means(&inv)).iter().all(|w| w.0 != "Blind Leap"), "not ready");
        // after Remove Shock
        landed(&mut b, 283);
        assert_eq!(ways(&b, &means(&inv)), [way("Rift Jump", false, 30.0)]);
    }

    #[test]
    fn leaps_ahead() {
        let inv = HashMap::new();
        let Some(b) = book(4, "DAGGER", OffHand::Weapon, &["Flash of Speed"]) else { return };
        assert_eq!(ways(&b, &means(&inv)), [way("Flash of Speed", false, 15.0)]);
        let b = book(5, "BOW", OffHand::Empty, &["Feint"]).unwrap();
        assert_eq!(ways(&b, &means(&inv)), [way("Feint", false, 10.0)]);
        let mut b = book(14, "GUN", OffHand::Weapon, &["Teleport Escape", "Survival Instinct"]).unwrap();
        assert_eq!(ways(&b, &means(&inv)), [way("Survival Instinct", false, 10.0)]);
        landed(&mut b, 283);
        assert_eq!(ways(&b, &means(&inv)), [way("Teleport Escape", false, 21.0), way("Survival Instinct", false, 10.0)]);
    }

    #[test]
    fn an_aethertechs_leaps() {
        let inv = HashMap::new();
        let Some(mut b) = book(13, "KEYBLADE", OffHand::Empty, &["Boost", "Double Boost", "Hypergate Detonation"]) else { return };
        assert_eq!(ways(&b, &means(&inv)), [way("Boost", false, 15.0), way("Hypergate Detonation", true, 15.0)]);
        assert_eq!(b.leaps(&means(&inv)).iter().map(|w| w.last_resort).collect::<Vec<_>>(), [false, true]);
        let boost = id(&b, "Boost");
        landed(&mut b, boost);
        assert_eq!(ways(&b, &means(&inv)), [way("Double Boost", false, 15.0), way("Hypergate Detonation", true, 15.0)]);
        b.set_riding(false);
        assert!(ways(&b, &means(&inv)).is_empty(), "only in the mech");
    }

    #[test]
    fn emergency_teleport_goes_nowhere() {
        let inv = HashMap::new();
        let Some(b) = book(11, "STAFF", OffHand::Empty, &["Emergency Teleport"]) else { return };
        assert!(ways(&b, &means(&inv)).is_empty());
        assert_eq!(b.slip_choice(&means(&inv)).map(|c| c.skill_id), Some(1757));
        let b = book(7, "ORB", OffHand::Empty, &["Blind Leap"]).unwrap();
        assert!(b.slip_choice(&means(&inv)).is_none());
    }

    #[test]
    fn faster_legs() {
        let inv = HashMap::new();
        let Some(mut b) = book(1, "GREATSWORD", OffHand::Empty, &["Charge"]) else { return };
        let legs = |b: &SkillBook, dp, on: &[u16], flight| b.legs_choice(&Means { dp, ..means(&inv) }, on, flight).map(|c| c.skill_id);
        assert_eq!((legs(&b, 0, &[], false), legs(&b, 0, &[3124], false)), (Some(3124), None), "once");
        answered(&mut b, 3124);
        assert_eq!(legs(&b, 0, &[], true), None);
        let b = book(16, "HARP", OffHand::Empty, &["Inspiration"]).unwrap();
        assert_eq!(legs(&b, 0, &[], true), Some(4538));
        let b = book(4, "DAGGER", OffHand::Weapon, &["Wind Walk", "Hide"]).unwrap();
        assert_eq!((legs(&b, 2000, &[], true), legs(&b, 1999, &[], true), legs(&b, 2000, &[], false)), (Some(3491), None, None), "only to get away");
    }

    #[test]
    fn flight_time_back() {
        let inv = HashMap::new();
        let Some(b) = book(5, "BOW", OffHand::Empty, &["Heal Wings"]) else { return };
        let wings = |b: &SkillBook, flying, percent| b.wings_choice(&means(&inv), flying, percent).map(|c| c.skill_id);
        assert_eq!((wings(&b, true, 49), wings(&b, true, 50), wings(&b, false, 10)), (Some(840), None, None));
        let mut b = book(13, "KEYBLADE", OffHand::Empty, &["Fuel Reserves"]).unwrap();
        assert!((2520..=2528).contains(&wings(&b, true, 49).unwrap()));
        b.set_riding(false);
        assert_eq!(wings(&b, true, 10), None);
    }
}
