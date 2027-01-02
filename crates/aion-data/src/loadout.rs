//! What each class fights with and wears (the user, 2027-01-02; checked against the masteries, the skills' weapon
//! conditions and the items' stats in the server's data). `stand_ins` are weapons a class holds while it has no first
//! choice, best first: never any other group, so no Templar with daggers and no Cleric with a staff.

/// What belongs in the off-hand with the first choice of weapon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Off {
    /// Nothing: a two-hander, or a starting class with a single weapon.
    Empty,
    Shield,
    /// A second weapon of the first choice.
    Weapon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loadout {
    /// The first choice of weapon groups.
    pub main: &'static [&'static str],
    pub off: Off,
    /// Groups to hold for want of a first choice, in order.
    pub stand_ins: &'static [&'static [&'static str]],
    /// The first choice wins however old it is.
    pub strict: bool,
    /// The armour kinds of the class; lighter ones only for want of it. Empty: any (starting classes).
    pub armor: &'static [&'static str],
}

const PLATE: &[&str] = &["PLATE"];
const CHAIN: &[&str] = &["CHAIN"];
const LEATHER: &[&str] = &["LEATHER"];
const CLOTH: &[&str] = &["ROBE", "CLOTHES"];

pub fn loadout(class_id: u32) -> Loadout {
    use Off::*;
    let l = |main, off, stand_ins, strict, armor| Loadout { main, off, stand_ins, strict, armor };
    match class_id {
        // Warrior
        0 => l(&["SWORD", "MACE"], Shield, &[], false, &[]),
        // Gladiator: ten skills need a two-hander; daggers only with nothing else
        1 => l(&["GREATSWORD", "POLEARM"], Empty, &[&["SWORD", "MACE"], &["DAGGER"]], true, PLATE),
        // Templar: ten skills need a shield
        2 => l(&["SWORD", "MACE"], Shield, &[&["GREATSWORD"]], false, PLATE),
        // Scout
        3 => l(&["DAGGER", "SWORD"], Weapon, &[], false, &[]),
        // Assassin
        4 => l(&["DAGGER"], Weapon, &[&["SWORD"]], false, LEATHER),
        // Ranger: nearly all its skills need a bow (2026-12-26: all nine fought with two daggers)
        5 => l(&["BOW"], Empty, &[&["DAGGER", "SWORD"]], true, LEATHER),
        // Mage
        6 => l(&["SPELLBOOK"], Empty, &[], false, &[]),
        // Sorcerer, Spiritmaster
        7 | 8 => l(&["ORB", "SPELLBOOK"], Empty, &[], false, CLOTH),
        // Priest
        9 => l(&["MACE"], Shield, &[], false, &[]),
        // Cleric
        10 => l(&["MACE"], Shield, &[], true, CHAIN),
        // Chanter: the mace of its Priest days until it has a staff
        11 => l(&["STAFF"], Empty, &[&["MACE"]], true, CHAIN),
        // Engineer
        12 => l(&["GUN"], Empty, &[], false, &[]),
        // Aethertech: the mech needs a cipher-blade
        13 => l(&["KEYBLADE"], Empty, &[&["GUN"]], true, CHAIN),
        // Gunslinger
        14 => l(&["GUN"], Weapon, &[&["CANNON"]], false, LEATHER),
        // Artist, Songweaver
        15 => l(&["HARP"], Empty, &[], false, &[]),
        _ => l(&["HARP"], Empty, &[], true, CLOTH),
    }
}
