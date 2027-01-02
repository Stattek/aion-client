//! Skills that are neither an attack at the target, a heal nor a buff to keep up (TODO 85): each kind has its own
//! rules for when it goes out, in the file named after it. They are in `SkillBook::special`, never in `known`, so what
//! `SkillBook::choose` does on its own never touches them.

use aion_data::{Activation, Need, PlacedKind, SkillTemplate};

use super::SkillBook;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// On until we take it off: Slaughter, Kinetic Battery, … (not the mantras, nor Embark).
    Toggle,
    /// Hits whoever stands around us, or in front of us: no target needed.
    Around,
    /// Brings a dead player back.
    Raise,
    /// Lets whoever has it rise where they fell (Hand of Reincarnation).
    Rebirth,
    /// Takes debuffs off, and does nothing else worth a cast.
    Cleanse,
    /// Cast, held and let go.
    Charged,
    /// Gives us mana, for nothing, for our spirit's HP or for our own.
    Mana,
    /// Ends the cooldown of others (Reload).
    Reset,
    /// Puts a servant or a totem out that fights or heals by itself.
    Servant,
    /// What our spirit is told to do for itself or for us, and Summoning Alacrity.
    SpiritOrder,
    /// For a member in danger: a shield, or taking its hits.
    Protect,
    /// Traps, and what makes them go out faster.
    Trap,
    /// Aimed at a place on the ground.
    Ground,
    /// Takes us some metres away at once.
    Leap,
    /// Nothing but faster legs, for a while.
    Speed,
    /// Flight time back.
    Wings,
    /// Unseen.
    Stealth,
}

/// Only for traps: Nimble Fingers.
const FOR_TRAPS: &str = "RA_QUICKSETTING";
/// Only for summons: Summoning Alacrity.
const FOR_SUMMONS: &str = "EL_ELEMENTALCALL";
/// Toggles for what they do to hate: none of ours (TODO 83): Mounting Frustration.
const HATE_TOGGLES: [&str; 1] = ["RI_WARNINGALARM"];

/// The kind of a skill, `None` for one that `SkillBook::choose` and the heals know what to do with (or nobody).
pub fn kind(t: &SkillTemplate) -> Option<Kind> {
    let at_enemies = t.target_relation == "ENEMY";
    let on_us = t.first_target == "ME";
    let heals = t.is_self_heal() || t.is_friend_heal() || t.is_pet_heal();
    let short = !t.is_long_buff();
    match t.activation {
        Activation::Toggle => return (t.mantra.is_none() && !t.mounts_robot && !HATE_TOGGLES.contains(&t.group.as_str())).then_some(Kind::Toggle),
        Activation::Charge => return Some(Kind::Charged),
        Activation::Active | Activation::Maintain => {}
        _ => return None,
    }
    if t.summon.is_some() || t.pet_release || t.unsummons || t.taunt || t.shed || t.mounts_robot {
        return None;
    }
    if t.group == FOR_TRAPS {
        return Some(Kind::Trap);
    }
    if t.group == FOR_SUMMONS {
        return Some(Kind::SpiritOrder);
    }
    if t.resurrects {
        return Some(Kind::Raise);
    }
    if t.rebirth.is_some() && t.dp_cost == 0 && !heals {
        return Some(Kind::Rebirth);
    }
    // (Hypergate Detonation leaves a trap behind too)
    if t.leap.is_some() {
        return Some(Kind::Leap);
    }
    if t.flight_time > 0 && t.sub_type == "HEAL" {
        return Some(Kind::Wings);
    }
    match t.places.map(|p| p.what) {
        Some(PlacedKind::Trap) => return Some(Kind::Trap),
        Some(PlacedKind::Servant | PlacedKind::Totem) => return Some(Kind::Servant),
        Some(PlacedKind::Area) if on_us => return Some(Kind::Around),
        _ => {}
    }
    if t.first_target == "POINT" {
        return (at_enemies || t.places.is_some()).then_some(Kind::Ground);
    }
    if t.pet_order {
        return (!t.is_spirit_command()).then_some(Kind::SpiritOrder);
    }
    if t.hides {
        return Some(Kind::Stealth);
    }
    if t.resets.is_some() {
        return Some(Kind::Reset);
    }
    if (t.drains_percent > 0 && t.first_target == "MYPET") || t.swaps_hp_mp || (on_us && !heals && !t.is_self_buff() && (t.mana_now > 0 || t.mana_percent > 0)) {
        return Some(Kind::Mana);
    }
    // (Fear Shriek starts from the target, if there is one)
    if at_enemies && on_us && t.area {
        return Some(Kind::Around);
    }
    if at_enemies {
        return None;
    }
    // (for the party around us, members only: Noble Grace, Prayer of Victory; the Chanters' Words have their own way)
    let for_party = t.target_relation == "MYPARTY" && on_us && t.needs.contains(&Need::Player) && !super::is_group_word(t);
    if t.protects.is_some() || (t.sub_type == "BUFF" && short && !heals && for_party) || (t.sub_type == "BUFF" && short && !heals && t.first_target == "TARGET") {
        return Some(Kind::Protect);
    }
    if !t.cleanses.is_empty() && !heals && !t.is_mana_song() && t.changes.is_empty() && !t.guard.any() && !t.defensive {
        return Some(Kind::Cleanse);
    }
    let legs = |(stat, by, _): &(String, i32, bool)| *by > 0 && matches!(stat.as_str(), "SPEED" | "FLY_SPEED");
    if on_us && short && !heals && !t.changes.is_empty() && t.changes.iter().all(legs) && t.changes.iter().any(|(stat, ..)| stat == "SPEED") {
        return Some(Kind::Speed);
    }
    None
}

impl SkillBook {
    /// Whether one of these kinds can be cast at all with what we hold. What it still takes (`SkillTemplate::needs`)
    /// is for its rules to see to.
    pub(super) fn special_usable(&self, t: &SkillTemplate) -> bool {
        let condition_ok = t.unsupported_condition.as_deref().is_none_or(|c| matches!(c, "target" | "combatcheck" | "skillcharge" | "selfflying" | "targetflying"));
        kind(t).is_some()
            && condition_ok
            && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group))
            && t.off_hand.is_none_or(|need| self.off_hand_ok(need))
    }

    /// Our skills of one kind.
    pub fn of_kind(&self, k: Kind) -> impl Iterator<Item = &SkillTemplate> {
        self.special().filter(move |t| kind(t) == Some(k))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::book;
    use super::super::*;
    use super::*;

    #[test]
    fn every_kind() {
        use Kind::*;
        for (class, weapon, off, kind, names) in [
            (1, "GREATSWORD", OffHand::Empty, Toggle, &["Slaughter", "Defense Preparation"][..]),
            (1, "GREATSWORD", OffHand::Empty, Around, &["Absorbing Fury", "Seismic Billow", "Pressure Wave", "Piercing Rupture", "Severe Precision Cut"]),
            (2, "SWORD", OffHand::Shield, Protect, &["Panoply of Protection", "Bodyguard", "Prayer of Victory"]),
            (4, "DAGGER", OffHand::Weapon, Leap, &["Flash of Speed"]),
            (4, "DAGGER", OffHand::Weapon, Stealth, &["Hide", "Shadow Walk", "Wind Walk"]),
            (5, "BOW", OffHand::Empty, Trap, &["Blazing Trap", "Poisoning Trap", "Spike Trap", "Spike Bite Trap", "Sandstorm Trap", "Skybound Trap", "Nimble Fingers"]),
            (5, "BOW", OffHand::Empty, Wings, &["Heal Wings"]),
            (7, "ORB", OffHand::Empty, Ground, &["Flaming Meteor", "Ice Sheet"]),
            (7, "ORB", OffHand::Empty, Mana, &["Gain Mana", "Exchange Vitality"]),
            (7, "ORB", OffHand::Empty, Leap, &["Blind Leap"]),
            (8, "ORB", OffHand::Empty, Mana, &["Spirit Absorption"]),
            (8, "ORB", OffHand::Empty, SpiritOrder, &["Spirit Wrath Position", "Spirit Preserve", "Command: Bodyguard", "Spirit Burn-to-Ashes", "Summoning Alacrity"]),
            (10, "MACE", OffHand::Shield, Raise, &["Light of Resurrection", "Resurrection Loci"]),
            (10, "MACE", OffHand::Shield, Rebirth, &["Hand of Reincarnation"]),
            (10, "MACE", OffHand::Shield, Cleanse, &["Cleanse", "Splendor of Purification"]),
            (10, "MACE", OffHand::Shield, Servant, &["Summon Holy Servant", "Summon Noble Energy", "Summon Healing Servant"]),
            (10, "MACE", OffHand::Shield, Protect, &["Noble Grace"]),
            (10, "MACE", OffHand::Shield, Charged, &["Flash of Healing"]),
            (11, "STAFF", OffHand::Empty, Around, &["Tremor"]),
            (13, "KEYBLADE", OffHand::Empty, Charged, &["Kinetic Slam", "Ravager Cannon", "Aether Recharge"]),
            (13, "KEYBLADE", OffHand::Empty, Around, &["Chilling Wave", "Riplash"]),
            (13, "KEYBLADE", OffHand::Empty, Mana, &["Power Flux"]),
            (14, "GUN", OffHand::Weapon, Reset, &["Reload", "Autoload"]),
            (14, "GUN", OffHand::Weapon, Toggle, &["Stable Stance"]),
            (16, "HARP", OffHand::Empty, Raise, &["Cherubim Call"]),
            (16, "HARP", OffHand::Empty, Toggle, &["Exultation", "Impassion"]),
        ] {
            let Some(b) = book(class, weapon, off, names) else { return };
            for name in names {
                assert!(b.of_kind(kind).any(|t| t.name.trim() == *name), "{name}: {:?}", b.special().map(|t| (&t.name, super::kind(t))).collect::<Vec<_>>());
            }
            assert!(!b.known().any(|t| names.contains(&t.name.as_str())), "in both: {names:?}");
        }
        // what the heals and attacks know what to do with stays with them
        let b = book(10, "MACE", OffHand::Shield, &["Sympathetic Heal", "Ripple of Purification", "Healing Light"]).unwrap();
        assert_eq!((b.known().count(), b.special().count()), (3, 0));
        let b = book(7, "ORB", OffHand::Empty, &["Aether's Hold", "Magic Fist"]).unwrap();
        assert!(b.known().filter(|t| t.is_offensive()).count() == 2);
    }
}
