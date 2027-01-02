//! Mana and cooldowns (`Kind::Mana`, `Kind::Reset`).
//!
//! MP Recovery (`AROMATHERAPY`) is of this kind too, but uses up a powder that nobody buys: never.

use std::time::{Duration, Instant};

use aion_data::SkillTemplate;

use super::{Choice, Context, Kind, SkillBook, SkillTarget, SHORT_CAST_MS};

/// Gain Mana, Spirit Absorption: below this mana percent.
const LOW: u32 = 60;
/// What gives (nearly) all of it back, or costs divine power: Recharge, Power Flux.
const VERY_LOW: u32 = 30;
/// Spirit Absorption takes a tenth of the spirit's HP: from this percent on.
const SPIRIT_SPARES: u32 = 40;
/// Reload, Autoload: what they end has more than this left.
const WORTH_A_RELOAD: Duration = Duration::from_secs(5);
/// … and the target of a plain fight more HP than this (percent).
const FIGHT_GOES_ON: u32 = 25;
/// HP for mana: below this HP percent, …
const DYING: u32 = 25;
/// … when it gives at least this percent of our HP, and so many times what we have.
const WORTH_A_SWAP: u32 = 60;
const TIMES_MORE: u32 = 3;
/// Recharge: HP and mana at once, every 3 min. It is a heal of ours, so it is in `known`.
const RECHARGE: &str = "RI_RAPIDCHARGE";

impl SkillBook {
    /// Mana for us, or a cooldown ended.
    pub fn mana_choice(&self, ctx: &Context) -> Option<Choice> {
        let t = self.reload(ctx).or_else(|| self.mana_back(ctx))?;
        let target = if t.first_target == "MYPET" { SkillTarget::Pet } else { SkillTarget::Me };
        Some(self.choice_of(t, target, 0.0))
    }

    /// Gunshot, Trunk Shot and Crosstrigger share a cooldown that Reload and Autoload end (`SkillCooltimeResetEffect`).
    fn reload(&self, ctx: &Context) -> Option<&SkillTemplate> {
        if ctx.target_distance.is_none() || !(ctx.tough || ctx.scene.pvp || ctx.scene.target_hp > FIGHT_GOES_ON) {
            return None;
        }
        let by = Instant::now() + WORTH_A_RELOAD;
        let runs = |id: u16| self.cooldown_until.get(&(0x1_0000 | id as u32)).is_some_and(|until| *until > by);
        // (the one that is ready again sooner first: Reload every 30 s, Autoload every minute)
        self.of_kind(Kind::Reset).filter(|t| t.resets.is_some_and(|(from, to)| (from..=to).any(runs)) && self.can_cast(t, ctx)).min_by_key(|t| (t.cooldown, t.id))
    }

    /// The mana skill for how low we are: one that costs nothing before one for divine power.
    fn mana_back(&self, ctx: &Context) -> Option<&SkillTemplate> {
        let mp = ctx.scene.mp_percent;
        let fits = |t: &SkillTemplate| {
            if t.swaps_hp_mp || !t.items.is_empty() {
                false
            } else if t.first_target == "MYPET" {
                // (2 s of casting: not under blows, unless there is hardly any mana left)
                let in_peace = t.cast_ms <= SHORT_CAST_MS || !ctx.hit_lately || mp < VERY_LOW;
                mp < LOW && in_peace && ctx.summon_hp.is_some_and(|hp| hp > SPIRIT_SPARES) && !self.spirit_out_of_reach()
            } else {
                mp < if t.dp_cost > 0 || t.group == RECHARGE { VERY_LOW } else { LOW }
            }
        };
        let recharge = self.known().filter(|t| t.group == RECHARGE);
        self.of_kind(Kind::Mana).chain(recharge).filter(|t| fits(t) && self.can_cast(t, ctx)).min_by_key(|t| (t.dp_cost, t.cooldown, t.id))
    }

    /// HP for mana when we are about to die: Exchange Vitality, Reverse Condition. Both do the same (`SwitchHpMpEffect`):
    /// our HP becomes as much as our mana was, up to our most, and our mana as much as our HP was.
    pub fn life_from_mana(&self, ctx: &Context) -> Option<Choice> {
        let most = ctx.scene.max_hp;
        // (not known: 0)
        if most == 0 || !ctx.hit_lately || ctx.hp_percent == 0 || ctx.hp_percent >= DYING {
            return None;
        }
        let then = (ctx.mp.min(most) as u64 * 100 / most as u64) as u32;
        if then < WORTH_A_SWAP || then < ctx.hp_percent * TIMES_MORE {
            return None;
        }
        let t = self.of_kind(Kind::Mana).filter(|t| t.swaps_hp_mp && self.can_cast(t, ctx)).min_by_key(|t| (t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// Whether the divine power for `t` is to stay for Power Flux (2,000 for all our mana) instead: we are on the way
    /// down to where it goes out, and there wouldn't be enough for both.
    pub fn dp_kept_for_mana(&self, t: &SkillTemplate, ctx: &Context) -> bool {
        let flux = self.of_kind(Kind::Mana).filter(|o| o.dp_cost > 0 && o.id != t.id).map(|o| o.dp_cost).min();
        t.dp_cost > 0 && ctx.scene.mp_percent < LOW && flux.is_some_and(|cost| ctx.dp < t.dp_cost + cost)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::tests::{book, fight, landed};
    use super::super::*;

    /// A fight with so much mana (percent).
    fn low<'a>(base: &Context<'a>, mp_percent: u32) -> Context<'a> {
        Context { scene: Scene { mp_percent, ..base.scene }, ..*base }
    }

    fn name(b: &SkillBook, ctx: &Context) -> Option<String> {
        b.mana_choice(ctx).map(|c| c.name.trim().to_string())
    }

    #[test]
    fn mana_when_low() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let base = fight(&inv, &none, &[]);
        let Some(b) = book(7, "ORB", OffHand::Empty, &["Gain Mana", "Exchange Vitality"]) else { return };
        assert_eq!(name(&b, &low(&base, 59)).as_deref(), Some("Gain Mana"));
        assert_eq!(name(&b, &low(&base, 60)), None);
        // after a fight too
        assert_eq!(name(&b, &Context { in_fight: false, target_distance: None, ..low(&base, 59) }).as_deref(), Some("Gain Mana"));
        // from the spirit
        let b = book(8, "ORB", OffHand::Empty, &["Spirit Absorption"]).unwrap();
        let with = |hp| Context { summon_hp: hp, ..low(&base, 50) };
        let c = b.mana_choice(&with(Some(80))).expect("Spirit Absorption");
        assert_eq!((c.name.as_str(), c.target), ("Spirit Absorption", SkillTarget::Pet));
        assert!(b.mana_choice(&with(Some(40))).is_none() && b.mana_choice(&with(None)).is_none());
        let hit = Context { hit_lately: true, ..with(Some(80)) };
        assert!(b.mana_choice(&hit).is_none() && b.mana_choice(&low(&hit, 20)).is_some());
    }

    #[test]
    fn recharge_before_power_flux() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let Some(mut b) = book(13, "KEYBLADE", OffHand::Empty, &["Power Flux", "Recharge", "Overdrive Trigger"]) else { return };
        let base = Context { dp: 2000, ..fight(&inv, &none, &[]) };
        assert_eq!(name(&b, &low(&base, 40)), None);
        let c = b.mana_choice(&low(&base, 29)).expect("Recharge");
        assert_eq!(c.name, "Recharge");
        landed(&mut b, c.skill_id);
        assert_eq!(name(&b, &low(&base, 29)).as_deref(), Some("Power Flux"));
        assert_eq!(name(&b, &Context { dp: 1999, ..low(&base, 29) }), None);
        // Overdrive Trigger leaves it the divine power once the mana runs down
        let overdrive = b.known().find(|t| t.name == "Overdrive Trigger").unwrap();
        assert!(b.dp_kept_for_mana(overdrive, &low(&base, 50)) && !b.dp_kept_for_mana(overdrive, &low(&base, 80)));
        assert!(!b.dp_kept_for_mana(overdrive, &Context { dp: 4000, ..low(&base, 50) }), "enough for both");
    }

    #[test]
    fn life_for_mana() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        for (class, weapon, hand, skill) in [(7, "ORB", OffHand::Empty, "Exchange Vitality"), (10, "MACE", OffHand::Shield, "Reverse Condition")] {
            let Some(b) = book(class, weapon, hand, &[skill]) else { return };
            let base = fight(&inv, &none, &[]);
            let dying = Context { hp_percent: 15, mp: 5000, hit_lately: true, scene: Scene { max_hp: 6000, ..base.scene }, ..base };
            assert_eq!(b.life_from_mana(&dying).map(|c| c.name.trim().to_string()).as_deref(), Some(skill));
            for no in [
                Context { hp_percent: 30, ..dying },
                Context { mp: 2000, ..dying },
                Context { hp_percent: 24, mp: 3700, ..dying },
                Context { hit_lately: false, ..dying },
                Context { scene: Scene { max_hp: 0, ..dying.scene }, ..dying },
            ] {
                assert!(b.life_from_mana(&no).is_none(), "{} % HP, {} MP", no.hp_percent, no.mp);
            }
            assert!(b.mana_choice(&low(&dying, 20)).is_none(), "never for the mana");
        }
    }

    #[test]
    fn reload_in_a_fight_that_goes_on() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        for skill in ["Reload", "Autoload"] {
            let Some(mut b) = book(14, "GUN", OffHand::Weapon, &[skill, "Gunshot"]) else { return };
            let ctx = fight(&inv, &none, &[]);
            assert!(name(&b, &ctx).is_none(), "nothing to end");
            let shot = b.known().find(|t| t.name.trim() == "Gunshot").unwrap();
            let (shot, key) = (shot.id, shot.cooldown_key());
            landed(&mut b, shot);
            assert_eq!(name(&b, &ctx).as_deref(), Some(skill));
            assert!(name(&b, &Context { target_distance: None, ..ctx }).is_none());
            let dying = Scene { target_hp: 20, ..ctx.scene };
            assert!(name(&b, &Context { scene: dying, ..ctx }).is_none() && name(&b, &Context { scene: dying, tough: true, ..ctx }).is_some());
            b.cooldown_until.insert(key, Instant::now() + Duration::from_secs(4));
            assert!(name(&b, &ctx).is_none(), "ready soon anyway");
            b.cooldown_until.insert(key, Instant::now() + Duration::from_secs(10));
            let reload = b.mana_choice(&ctx).unwrap().skill_id;
            landed(&mut b, reload);
            assert!(!b.cooldown_until.contains_key(&key), "ended");
        }
    }
}
