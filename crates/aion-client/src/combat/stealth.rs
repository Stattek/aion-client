//! Unseen (`Kind::Stealth`).
//!
//! Server (`HideEffect`, `Creature.seesThrough`): a monster sees whoever's hide is no higher than what it sees through:
//! nothing for ordinary ones, `HIDE1` for elites, `HIDE2` for heroes and legendary ones (`NpcRating`), more with a skill
//! that searches. One that doesn't see us doesn't turn on us, and one that fights us gives up after 2 s. A hide ends with
//! a hit on us (not the two short ones), an attack, a skill that isn't a buff for us, after so many buffs (`bufcount`), a
//! potion, and at the first word with most NPCs.

use std::time::Duration;

use aion_data::{Need, SkillTemplate};

use super::getaway::Means;
use super::{Choice, Kind, SkillBook, SkillTarget};

/// What a hide of ours does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hide {
    /// `CreatureVisualState`: 1 or 2.
    pub state: u8,
    /// How long it lasts at least (`duration2` less `randomtime`).
    pub lasts: Duration,
    /// Percent of our speed left.
    pub speed: u32,
    /// Hits don't end it (`type="3"`); it is over after 2 or 3 s.
    pub short: bool,
}

/// The hide of a skill: its state and how much shorter it can turn out (s), by its `stack`.
pub fn hide_of(t: &SkillTemplate) -> Option<Hide> {
    if !t.hides {
        return None;
    }
    let (state, less, short) = match t.stack.as_str() {
        // Stealth; Hide
        "RA_HIDE" => (1, 20, false),
        "SC_HIDE" => (2, 20, false),
        // Shadow Walk; Wind Walk
        "AS_STIGMA_SHADOWWALK" => (2, 0, false),
        "AS_WINDWALK" => (2, 10, false),
        // Shadow Illusion; Night Haze
        "AS_SHADOWILLUSION" => (1, 0, true),
        "RA_FASTHIDE" => (2, 0, true),
        _ => return None,
    };
    let legs: i32 = t.changes.iter().filter(|(stat, _, percent)| stat == "SPEED" && *percent).map(|(_, by, _)| *by).sum();
    Some(Hide { state, lasts: Duration::from_millis(t.buff_ms as u64).saturating_sub(Duration::from_secs(less)), speed: (100 + legs).max(0) as u32, short })
}

impl SkillBook {
    /// The hides for a walk that are ready (but for the 10 s without a fight they take), the one that is back soonest first.
    pub fn hides_for_a_walk(&self) -> Vec<(u16, Hide)> {
        let mut all: Vec<(&SkillTemplate, Hide)> =
            self.of_kind(Kind::Stealth).filter(|t| t.needs.contains(&Need::Calm) && self.ready_to_cast(t.id)).filter_map(|t| Some((t, hide_of(t)?))).collect();
        // (of two with one cooldown the better one)
        all.sort_by_key(|(t, h)| (t.cooldown, std::cmp::Reverse(h.state), t.id));
        all.into_iter().map(|(t, h)| (t.id, h)).collect()
    }

    /// This hide, now.
    pub fn hide_choice(&self, skill: u16, m: &Means) -> Option<Choice> {
        let t = self.of_kind(Kind::Stealth).find(|t| t.id == skill && self.goes_out(t, m))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// Out of a fight for 2 or 3 s: Shadow Illusion (after Remove Shock), Night Haze.
    pub fn vanish_choice(&self, m: &Means) -> Option<(Choice, Hide)> {
        let (t, h) = self.of_kind(Kind::Stealth).filter_map(|t| Some((t, hide_of(t)?))).find(|(t, h)| h.short && self.goes_out(t, m))?;
        Some((self.choice_of(t, SkillTarget::Me, 0.0), h))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{answered, book, landed};
    use super::super::*;

    fn hides(b: &SkillBook) -> Vec<(u16, u8, u64, u32)> {
        b.hides_for_a_walk().into_iter().map(|(id, h)| (id, h.state, h.lasts.as_secs(), h.speed)).collect()
    }

    #[test]
    fn hides_for_walks() {
        let Some(mut b) = book(4, "DAGGER", OffHand::Weapon, &["Stealth", "Hide", "Shadow Walk", "Wind Walk", "Shadow Illusion"]) else { return };
        assert_eq!(hides(&b), [(3373, 2, 40, 80), (3222, 1, 30, 60), (3329, 2, 300, 80)]);
        // (Stealth and Hide share a cooldown)
        answered(&mut b, 3373);
        assert_eq!(hides(&b), [(3329, 2, 300, 80)]);
        let inv = HashMap::new();
        let m = Means { mp: 5000, dp: 0, abnormals: 0, inventory: &inv };
        assert_eq!((b.hide_choice(3329, &m).map(|c| c.target), b.hide_choice(3373, &m).is_none()), (Some(SkillTarget::Me), true));
        let b = book(5, "BOW", OffHand::Empty, &["Stealth"]).unwrap();
        assert_eq!(hides(&b), [(3222, 1, 30, 60)]);
    }

    #[test]
    fn out_of_a_fight() {
        let Some(mut b) = book(4, "DAGGER", OffHand::Weapon, &["Hide", "Shadow Illusion"]) else { return };
        let inv = HashMap::new();
        let m = Means { mp: 5000, dp: 0, abnormals: 0, inventory: &inv };
        let vanish = |b: &SkillBook| b.vanish_choice(&m).map(|(c, h)| (c.skill_id, h.state, h.lasts.as_secs()));
        assert_eq!(vanish(&b), None);
        // after Remove Shock
        landed(&mut b, 283);
        assert_eq!(vanish(&b), Some((3441, 1, 3)));
        let b = book(5, "BOW", OffHand::Empty, &["Night Haze"]).unwrap();
        assert!(vanish(&b).is_some_and(|(id, state, secs)| (936..=938).contains(&id) && state == 2 && secs >= 2));
    }
}
