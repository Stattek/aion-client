//! Which weapon and off-hand to hold: the best set out of everything we own, by the class's table
//! (`aion_data::loadout`).
//!
//! A set has a tier: 0 the class's first choice, then its stand-ins in order, and last a first choice without what
//! belongs in its off-hand (a Templar's sword alone). A later tier is taken only without an earlier one, or when its
//! weapon is `STAND_IN_NEWER` levels newer and the class isn't strict. That depends on what we own, not on what is
//! worn, so no two sets take turns (TODO 34.19).

use aion_data::{is_magical_class, loadout, slot, Gear, ItemTemplate, Mastery, Off};

use super::gear::{is_hand, worth_it, Wearer};

/// A stand-in this many levels newer than the best first choice is held instead.
const STAND_IN_NEWER: u8 = 10;

/// A weapon or shield we own. `worn`: its slots, 0 in the cube.
#[derive(Debug, Clone, Copy)]
pub(super) struct Hand<'a> {
    pub object: u32,
    pub t: &'a ItemTemplate,
    pub worn: u64,
}

/// No object has this id: a weapon we don't own yet.
const NEW: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct Set<'a> {
    main: Hand<'a>,
    off: Option<Hand<'a>>,
    tier: usize,
    score: f32,
}

impl Set<'_> {
    fn has(&self, object: u32) -> bool {
        self.main.object == object || self.off.is_some_and(|o| o.object == object)
    }

    /// The level of its newest weapon.
    fn level(&self) -> u8 {
        self.off.filter(|o| is_weapon(o.t)).map_or(0, |o| o.t.level).max(self.main.t.level)
    }
}

fn is_weapon(t: &ItemTemplate) -> bool {
    matches!(t.gear(), Some((_, Gear::Weapon { .. })))
}

fn two_handed(t: &ItemTemplate) -> bool {
    matches!(t.gear(), Some((_, Gear::Weapon { two_hand: true })))
}

impl Wearer<'_> {
    fn hand_score(&self, t: &ItemTemplate) -> f32 {
        t.score_trained(is_magical_class(self.class), (self.training)(&t.group).unwrap_or(0.0))
    }

    /// The off-hand our first choice wants and we have the passive for.
    fn off_wanted(&self) -> Off {
        match loadout(self.class).off {
            Off::Shield if (self.knows)(&Mastery::Shield) => Off::Shield,
            Off::Weapon if self.dual => Off::Weapon,
            _ => Off::Empty,
        }
    }

    /// The tier of a set, if we may hold it.
    fn tier(&self, main: &ItemTemplate, off: Option<&ItemTemplate>) -> Option<usize> {
        let l = loadout(self.class);
        let of = |t: &ItemTemplate| {
            let g = t.group.as_str();
            if l.main.contains(&g) { Some(0) } else { l.stand_ins.iter().position(|s| s.contains(&g)).map(|i| i + 1) }
        };
        let mut tier = of(main).filter(|_| is_weapon(main))?;
        let off_is_weapon = off.is_some_and(is_weapon);
        if let Some(off) = off {
            if two_handed(main) || two_handed(off) || (off_is_weapon && !self.dual) {
                return None;
            }
            if off_is_weapon {
                tier = tier.max(of(off)?);
            }
        }
        let complete = match self.off_wanted() {
            Off::Empty => true,
            Off::Shield => off.is_some() && !off_is_weapon,
            Off::Weapon => off_is_weapon,
        };
        Some(if tier == 0 && !complete { l.stand_ins.len() + 1 } else { tier })
    }

    fn set<'h>(&self, main: Hand<'h>, off: Option<Hand<'h>>) -> Option<Set<'h>> {
        let tier = self.tier(main.t, off.map(|o| o.t))?;
        Some(Set { main, off, tier, score: self.hand_score(main.t) + off.map_or(0.0, |o| self.hand_score(o.t)) })
    }

    /// The set to hold out of `hands`.
    fn best_set<'h>(&self, hands: &[Hand<'h>]) -> Option<Set<'h>> {
        let usable: Vec<Hand> = hands.iter().copied().filter(|h| self.wear_slots(h.t).is_some()).collect();
        let l = loadout(self.class);
        let mut best: Vec<Option<Set>> = vec![None; l.stand_ins.len() + 2];
        for &main in usable.iter().filter(|h| is_weapon(h.t)) {
            let offs = usable.iter().filter(|o| o.object != main.object && !two_handed(o.t)).map(|o| Some(*o));
            for set in offs.chain([None]).filter_map(|off| self.set(main, off)) {
                let b = &mut best[set.tier];
                // (of equals what we wear, then any fixed order: the inventory has none)
                let key = |s: &Set| (s.main.worn & slot::MAIN_HAND != 0, s.off.is_some_and(|o| o.worn != 0), s.main.object, s.off.map(|o| o.object));
                let better = |b: &Set| set.score > b.score || (set.score == b.score && !set.has(NEW) && (b.has(NEW) || key(&set) > key(b)));
                if b.as_ref().is_none_or(better) {
                    *b = Some(set);
                }
            }
        }
        let incomplete = best.pop().flatten();
        let chosen = best.into_iter().flatten().reduce(|a, b| if !l.strict && b.level() >= a.level().saturating_add(STAND_IN_NEWER) { b } else { a });
        chosen.or(incomplete)
    }

    /// The set worn now, if it is one of ours.
    fn worn_set(&self) -> Option<Set<'_>> {
        let on = |bit: u64| self.hands.iter().copied().find(|h| h.worn & bit != 0);
        let main = on(slot::MAIN_HAND)?;
        self.set(main, on(slot::SUB_HAND).filter(|o| o.object != main.object))
    }

    /// The next weapon or shield to put on: (object id, slot, the score of the set it belongs to, the score of the set
    /// worn; none when that is of another tier).
    pub(super) fn next_hand(&self) -> Option<(u32, u64, f32, Option<f32>)> {
        let set = self.best_set(self.hands)?;
        let current = self.worn_set().filter(|w| w.tier == set.tier).map(|w| w.score);
        if !worth_it(set.score, current) {
            return None;
        }
        let (object, bit) = match set.off {
            // (the other of a pair stays where it is)
            _ if set.main.worn == 0 => (set.main.object, if set.off.is_some_and(|o| o.worn & slot::MAIN_HAND != 0) { slot::SUB_HAND } else { slot::MAIN_HAND }),
            Some(off) if off.worn == 0 => (off.object, if is_weapon(off.t) && set.main.worn & slot::MAIN_HAND == 0 { slot::MAIN_HAND } else { slot::SUB_HAND }),
            _ => return None,
        };
        Some((object, bit, set.score, current))
    }

    /// Whether `t` belongs to our first choice, in the main hand or the off-hand.
    fn first_choice(&self, t: &ItemTemplate) -> bool {
        if is_weapon(t) { loadout(self.class).main.contains(&t.group.as_str()) } else { self.off_wanted() == Off::Shield }
    }

    /// What we own of the same part of the first choice as `t`, best first, and how many of them it takes.
    fn same_part(&self, t: &ItemTemplate) -> (Vec<Hand<'_>>, usize) {
        let usable = |h: &&Hand| self.wear_slots(h.t).is_some() && self.first_choice(h.t) && is_weapon(h.t) == is_weapon(t);
        let mut owned: Vec<Hand> = self.hands.iter().filter(usable).copied().collect();
        owned.sort_by(|a, b| self.hand_score(b.t).total_cmp(&self.hand_score(a.t)).then((b.worn != 0).cmp(&(a.worn != 0))).then(b.object.cmp(&a.object)));
        (owned, if is_weapon(t) && self.off_wanted() == Off::Weapon { 2 } else { 1 })
    }

    /// The first choice isn't complete, and `t`, of it, isn't so old that we would keep the stand-in anyway.
    fn completes(&self, set: &Set, t: &ItemTemplate) -> bool {
        let strict = loadout(self.class).strict;
        set.tier != 0 && (strict || !is_weapon(t) || set.tier > loadout(self.class).stand_ins.len() || set.level() < t.level.saturating_add(STAND_IN_NEWER))
    }

    /// `Wearer::gain` for a weapon or shield we don't own: a part of our first choice against the one we own, a
    /// stand-in as the set it would make against the one we have.
    pub(super) fn hand_gain(&self, t: &ItemTemplate) -> Option<(u64, f32, Option<f32>)> {
        let mut with: Vec<Hand> = self.hands.to_vec();
        with.push(Hand { object: NEW, t, worn: 0 });
        let after = self.best_set(&with)?;
        if self.first_choice(t) {
            if !after.has(NEW) && !self.completes(&after, t) {
                return None;
            }
            let (owned, wanted) = self.same_part(t);
            let replaced = owned.get(wanted - 1);
            let bit = match replaced {
                _ if !is_weapon(t) => slot::SUB_HAND,
                Some(h) if h.worn & slot::MAIN_HAND == 0 && wanted == 2 => slot::SUB_HAND,
                None if !owned.is_empty() => slot::SUB_HAND,
                _ => slot::MAIN_HAND,
            };
            return Some((bit, self.hand_score(t), replaced.map(|h| self.hand_score(h.t))));
        }
        if !after.has(NEW) {
            return None;
        }
        let bit = if after.main.object == NEW { slot::MAIN_HAND } else { slot::SUB_HAND };
        let current = self.best_set(self.hands).and_then(|b| match b.tier.cmp(&after.tier) {
            std::cmp::Ordering::Equal => Some(b.score),
            // (far newer than our first choice: a gain, whatever the scores say)
            std::cmp::Ordering::Less => Some(b.score.min(after.score * 0.9)),
            std::cmp::Ordering::Greater => None,
        });
        Some((bit, after.score, current))
    }

    /// Whether to keep the weapon or shield `object` from the cube: a part of the best set, or of the first choice
    /// while that isn't complete.
    pub(super) fn keeps(&self, object: u32) -> bool {
        let Some(set) = self.best_set(self.hands) else { return false };
        if set.has(object) {
            // (one that isn't worth the swap goes)
            return self.worn_set().is_none_or(|w| w.tier != set.tier || worth_it(set.score, Some(w.score)));
        }
        let Some(h) = self.hands.iter().find(|h| h.object == object && self.wear_slots(h.t).is_some()) else { return false };
        let (owned, wanted) = self.same_part(h.t);
        self.first_choice(h.t) && self.completes(&set, h.t) && owned.iter().take(wanted).any(|o| o.object == object)
    }

    /// A weapon or shield that only stands in for our first choice, when we can use that.
    pub(super) fn stands_in(&self, t: &ItemTemplate) -> bool {
        is_hand(t) && !self.first_choice(t) && loadout(self.class).main.iter().any(|g| (self.training)(g).is_some())
    }

    /// Our first choice wants something in the off-hand and we own nothing for it.
    pub(super) fn lacks_off_hand(&self) -> bool {
        let usable = |h: &&Hand| self.wear_slots(h.t).is_some() && self.first_choice(h.t);
        match self.off_wanted() {
            Off::Empty => false,
            Off::Shield => !self.hands.iter().filter(usable).any(|h| !is_weapon(h.t)),
            Off::Weapon => self.hands.iter().filter(usable).count() < 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::gear::tests::item;
    use super::*;
    use aion_data::GameData;

    /// What a level-`level` bot of `class` with every passive ends up holding from `owned`, putting one thing on after
    /// the other as the server does; it must settle.
    fn settles<'a>(class: u32, level: u8, owned: &[&'a ItemTemplate]) -> Vec<(u64, &'a str)> {
        let mut hands: Vec<Hand> = owned.iter().enumerate().map(|(i, t)| Hand { object: i as u32 + 1, t, worn: 0 }).collect();
        for _ in 0..8 {
            let Some((object, bit, ..)) = with(class, level, &hands, |w| w.next_hand()) else {
                let mut on: Vec<(u64, &str)> = hands.iter().filter(|h| h.worn != 0).map(|h| (h.worn, h.t.group.as_str())).collect();
                on.sort();
                // what isn't worn isn't kept either, but for parts of an incomplete first choice
                for h in hands.iter().filter(|h| h.worn == 0 && with(class, level, &hands, |w| w.keeps(h.object))) {
                    assert!(loadout(class).main.contains(&h.t.group.as_str()) || h.t.group == "SHIELD", "{class} keeps {}", h.t.name);
                }
                return on;
            };
            let two = two_handed(hands.iter().find(|h| h.object == object).unwrap().t);
            let bits = if two { slot::MAIN_HAND | slot::SUB_HAND } else { bit };
            for h in hands.iter_mut() {
                if h.object == object {
                    h.worn = bits;
                } else if h.worn & bits != 0 {
                    h.worn = 0;
                }
            }
        }
        panic!("class {class} never settles");
    }

    fn with<R>(class: u32, level: u8, hands: &[Hand], f: impl FnOnce(&Wearer) -> R) -> R {
        let (knows, training) = (|_: &Mastery| true, |_: &str| Some(0.0));
        f(&Wearer { class, level, asmodian: false, knows: &knows, dual: matches!(class, 1 | 3..=5 | 14), training: &training, hands, worn: &|_| None })
    }

    fn weapon(id: u32, group: &str, level: u8, attack: f32) -> ItemTemplate {
        item(id, group, level, &[("PHYSICAL_ATTACK", attack), ("BOOST_MAGICAL_SKILL", attack)])
    }

    const MAIN: u64 = slot::MAIN_HAND;
    const SUB: u64 = slot::SUB_HAND;
    const BOTH: u64 = MAIN | SUB;

    #[test]
    fn first_choice_then_stand_ins() {
        let w = |group: &str, level| weapon(0, group, level, level as f32 * if group == "DAGGER" { 9.0 } else { 3.0 });
        let (sword, mace, dagger, great, pole) = (w("SWORD", 40), w("MACE", 40), w("DAGGER", 40), w("GREATSWORD", 22), w("POLEARM", 40));
        let (staff, shield, gun, cannon, blade, bow) = (w("STAFF", 20), w("SHIELD", 20), w("GUN", 40), w("CANNON", 40), w("KEYBLADE", 20), w("BOW", 20));
        // Gladiators: any two-hander, however old; then swords and maces; daggers last
        assert_eq!(settles(1, 45, &[&dagger, &dagger, &sword, &great]), [(BOTH, "GREATSWORD")]);
        assert_eq!(settles(1, 45, &[&great, &pole, &sword, &shield]), [(BOTH, "POLEARM")]);
        assert_eq!(settles(1, 45, &[&dagger, &dagger, &sword, &mace]).iter().filter(|(_, g)| *g == "DAGGER").count(), 0);
        assert_eq!(settles(1, 45, &[&dagger, &dagger]), [(MAIN, "DAGGER"), (SUB, "DAGGER")]);
        // Templars: a shield; the greatsword without one or when ten levels newer; no daggers
        assert_eq!(settles(2, 45, &[&dagger, &great, &sword, &shield]), [(MAIN, "SWORD"), (SUB, "SHIELD")]);
        assert_eq!(settles(2, 45, &[&great, &sword]), [(BOTH, "GREATSWORD")]);
        assert_eq!(settles(2, 45, &[&w("GREATSWORD", 30), &w("SWORD", 20), &shield]), [(BOTH, "GREATSWORD")]);
        assert_eq!(settles(2, 45, &[&w("GREATSWORD", 29), &w("SWORD", 20), &shield]), [(MAIN, "SWORD"), (SUB, "SHIELD")]);
        assert!(settles(2, 45, &[&dagger]).is_empty());
        // Assassins: two daggers, else with a sword
        assert_eq!(settles(4, 45, &[&sword, &sword, &w("DAGGER", 35), &w("DAGGER", 35)]), [(MAIN, "DAGGER"), (SUB, "DAGGER")]);
        assert_eq!(settles(4, 45, &[&sword, &dagger]).len(), 2);
        assert_eq!(settles(5, 45, &[&dagger, &dagger, &bow]), [(BOTH, "BOW")]);
        // Clerics never a staff, Chanters a mace only without one
        assert_eq!(settles(10, 45, &[&w("STAFF", 45), &w("MACE", 20), &shield]), [(MAIN, "MACE"), (SUB, "SHIELD")]);
        assert!(settles(10, 45, &[&staff]).is_empty());
        assert_eq!(settles(11, 45, &[&staff, &mace, &shield]), [(BOTH, "STAFF")]);
        assert_eq!(settles(11, 45, &[&mace, &shield]), [(MAIN, "MACE"), (SUB, "SHIELD")]);
        // two pistols, then the cannon, then one pistol; the cipher-blade for the mech
        assert_eq!(settles(14, 45, &[&gun, &gun, &cannon]), [(MAIN, "GUN"), (SUB, "GUN")]);
        assert_eq!(settles(14, 45, &[&gun, &cannon]), [(BOTH, "CANNON")]);
        assert_eq!(settles(14, 45, &[&gun]), [(MAIN, "GUN")]);
        assert_eq!(settles(13, 45, &[&gun, &blade]), [(BOTH, "KEYBLADE")]);
    }

    /// Parts of the first choice are wanted and kept before the set is complete; stand-ins aren't bought.
    #[test]
    fn the_parts_of_a_set() {
        let (great, sword, shield, better) = (weapon(1, "GREATSWORD", 40, 90.0), weapon(2, "SWORD", 38, 40.0), weapon(3, "SHIELD", 38, 5.0), weapon(4, "SWORD", 40, 50.0));
        let on = Hand { object: 1, t: &great, worn: BOTH };
        let (held, old) = (Hand { object: 2, t: &sword, worn: 0 }, weapon(5, "SWORD", 30, 20.0));
        with(2, 45, &[on], |w| {
            assert_eq!(w.gain(&sword).map(|g| (g.0, g.2)), Some((MAIN, None)));
            assert_eq!(w.gain(&shield).map(|g| (g.0, g.2)), Some((SUB, None)));
            assert!(w.gain(&old).is_none(), "the greatsword would stay");
            assert!(w.stands_in(&great) && !w.stands_in(&sword) && !w.stands_in(&shield) && w.lacks_off_hand());
        });
        with(2, 45, &[on, held], |w| {
            assert!(w.keeps(2) && w.next_hand().is_none());
            assert_eq!(w.gain(&better), Some((MAIN, 150.0, Some(120.0))));
        });
        with(1, 45, &[on, held], |w| assert!(!w.keeps(2) && w.gain(&better).is_none() && w.stands_in(&shield)));
        // the second dagger, then one over the weaker
        let (a, b, c) = (weapon(6, "DAGGER", 40, 40.0), weapon(7, "DAGGER", 40, 30.0), weapon(8, "DAGGER", 40, 35.0));
        let (main, sub) = (Hand { object: 6, t: &a, worn: MAIN }, Hand { object: 7, t: &b, worn: SUB });
        with(4, 45, &[main], |w| assert_eq!(w.gain(&b), Some((SUB, 90.0, None))));
        with(4, 45, &[main, sub], |w| assert_eq!((w.gain(&c), w.gain(&b), w.lacks_off_hand()), (Some((SUB, 105.0, Some(90.0))), None, false)));
    }

    /// A quest's choice of weapons: our kind, though another scores higher; none of a kind we never hold.
    #[test]
    fn rewards_of_our_kind() {
        use super::super::gear::pick_reward;
        let choice = [weapon(1, "DAGGER", 40, 200.0), weapon(2, "STAFF", 40, 60.0), weapon(3, "GREATSWORD", 40, 60.0), weapon(4, "MACE", 40, 60.0)];
        let (old, shield, worn) = (weapon(5, "MACE", 30, 50.0), weapon(6, "SHIELD", 30, 5.0), weapon(7, "GREATSWORD", 30, 50.0));
        let pick = |class, hands: &[Hand]| {
            with(class, 45, hands, |w| pick_reward(choice.iter().enumerate().filter_map(|(i, t)| w.gain(t).map(|(_, new, current)| (i as u16, false, new - current.unwrap_or(0.0))))))
        };
        let on = |object, t, worn| Hand { object, t, worn };
        assert_eq!(pick(1, &[on(7, &worn, BOTH)]), 2);
        for class in [2, 10] {
            assert_eq!(pick(class, &[on(5, &old, MAIN), on(6, &shield, SUB)]), 3, "{class}");
        }
        assert_eq!(pick(11, &[on(5, &old, MAIN), on(6, &shield, SUB)]), 1);
        assert_eq!(pick(4, &[]), 0);
    }

    /// Against the server data: every advanced class, with a good weapon of each kind near level 45 and a shield.
    #[test]
    fn real_weapons_for_every_class() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = GameData::load(std::path::Path::new(&dir)).unwrap();
        let expect: &[(u32, &[&str])] = &[
            (1, &["GREATSWORD", "POLEARM"]),
            (2, &["SWORD", "MACE"]),
            (4, &["DAGGER"]),
            (5, &["BOW"]),
            (7, &["ORB", "SPELLBOOK"]),
            (8, &["ORB", "SPELLBOOK"]),
            (10, &["MACE"]),
            (11, &["STAFF"]),
            (13, &["KEYBLADE"]),
            (14, &["GUN"]),
            (16, &["HARP"]),
        ];
        for &(class, groups) in expect {
            let mut items: Vec<&ItemTemplate> = data.items.items.values().filter(|t| is_hand(t) && (38..=45).contains(&t.level) && t.quality == "LEGEND" && t.wearable_by(class, 45, false)).collect();
            items.sort_by_key(|t| t.id);
            let mut owned: Vec<&ItemTemplate> = Vec::new();
            for t in items {
                if owned.iter().filter(|o| o.group == t.group).count() < 3 {
                    owned.push(t);
                }
            }
            let on = settles(class, 45, &owned);
            assert!(groups.contains(&on[0].1), "{class}: {on:?}");
            let off = on.get(1).map(|o| o.1);
            match loadout(class).off {
                Off::Empty => assert_eq!(on[0].0, BOTH, "{class}: {on:?}"),
                Off::Shield => assert_eq!(off, Some("SHIELD"), "{class}"),
                Off::Weapon => assert_eq!(off, Some(groups[0]), "{class}"),
            }
        }
    }

    /// Against the server data: shield and two-pistol skills need what they say, and a mastery its percent.
    #[test]
    fn off_hand_conditions_and_masteries() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = GameData::load(std::path::Path::new(&dir)).unwrap();
        let needs = |n| data.skills.iter().filter(|s| s.off_hand == Some(n) && s.unsupported_condition.is_none()).count();
        assert!(needs(aion_data::OffHandNeed::Shield) > 30 && needs(aion_data::OffHandNeed::Dual) > 100);
        let best = |g: &str, magical| data.skills.iter().filter(|s| s.mastery == Some(Mastery::Weapon(g.into())) && s.mastery_bonus.1 == magical).map(|s| s.mastery_bonus.0).fold(0.0, f32::max);
        assert!(best("DAGGER", false) >= 45.0 && best("ORB", true) >= 44.0 && best("ORB", false) == 0.0);
    }
}
