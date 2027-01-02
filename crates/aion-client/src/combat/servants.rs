//! Servants and totems (`Kind::Servant`), and what our spirit is told to do (`Kind::SpiritOrder`).
//!
//! A servant (`SummonServantEffect`, `ServantNpcAI`) stands 20 s next to us. 0.2 s after it came it takes whoever we have
//! selected then, and never another; it casts at it every 5 s, pays each cast with a third of its HP, and goes when the
//! target dies. The healing one is a totem: it heals the party around it by itself for 69 s.
//!
//! An order is cast by us, and then our spirit casts a skill of its own at the order's target (`PetOrderUseUltraSkillEffect`,
//! SM_SUMMON_USESKILL). Each works with all six spirits.

use super::{Attacks, Choice, Context, Kind, SkillBook, SkillTarget, SHORT_CAST_MS};

/// A spirit with less HP than this doesn't take our blows.
const SPIRIT_SPARES: u32 = 50;
/// The spirit's own skills for us reach so far (Spirit Preserve, Spirit Wall of Protection): a metre less.
const SPIRIT_NEAR: f32 = 14.0;
/// Orders that cost mana only from this mana percent on.
const MANA_FOR_ORDERS: u32 = 30;
/// Servants: the same, and in a party, where the mana is for heals.
const MANA_FOR_SERVANTS: u32 = 30;
const MANA_IN_PARTY: u32 = 50;
/// So many hurt members: the healing servant.
const HURT_FOR_TOTEM: usize = 2;
/// So many foes make a long fight.
const MANY: usize = 3;

/// Who stands around our spirit, for its orders.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SpiritAround {
    pub from_us: f32,
    /// Foes in this fight within `BURN_REACH` of it, and within `PIQUE_REACH`.
    pub foes: usize,
    pub foes_close: usize,
    /// The same for monsters that aren't in it, with a margin.
    pub others: usize,
    pub others_close: usize,
    /// It took on blows for somebody, or shielded us, a moment ago.
    pub guards: bool,
}

/// How far Spirit Burn-to-Ashes and Spirit Pique reach around the spirit.
pub const BURN_REACH: f32 = 15.0;
pub const PIQUE_REACH: f32 = 7.0;

/// Whether the target will live some 8 s, until a servant has cast twice.
fn lives_on(ctx: &Context) -> bool {
    let hp = ctx.scene.target_hp;
    if ctx.tough || ctx.scene.pvp {
        hp >= 25
    } else if ctx.scene.in_party {
        // (several hit it)
        hp >= 90 && ctx.party.members < 2
    } else {
        hp >= 50
    }
}

impl SkillBook {
    /// A servant for the target, which has to be selected, or the healing totem: `hurt` of us and our members near are
    /// hurt; `out`: a servant of ours of this NPC id is out.
    pub fn servant_choice(&self, ctx: &Context, hurt: usize, out: &dyn Fn(u32) -> bool) -> Option<Choice> {
        if !ctx.in_fight || ctx.attacks == Attacks::FollowUps {
            return None;
        }
        let in_party = ctx.scene.in_party;
        let least = if in_party { MANA_IN_PARTY } else { MANA_FOR_SERVANTS };
        // (two heals stay)
        let reserve = if in_party { self.heal_reserve() } else { 0 };
        let rank = |group: &str| match group {
            "PR_HEALINGSERVENT" => {
                let big = ctx.tough && ctx.scene.target_hp >= 50 && ctx.target_distance.is_some();
                (in_party && !ctx.hit_lately && (hurt >= HURT_FOR_TOTEM || big)).then_some(4)
            }
            "PR_ETERNALSERVENT" => Some(3),
            "PR_HOLYSERVENT" => Some(2),
            // (Divine Mirror and Crystal: the Holy Servant's cooldown, two thirds of its damage)
            "PR_HOLYSILIKA" | "PR_HOLYSILIKA_CRYSTAL" => Some(1),
            // (Vexing Energy taunts; Battle Banner is for a place on the ground)
            _ => None,
        };
        let at_target = ctx.target_distance.filter(|_| ctx.scene.mp_percent >= least && lives_on(ctx));
        let (_, t) = self
            .of_kind(Kind::Servant)
            .filter(|t| self.can_cast(t, ctx) && ctx.mp >= t.mp_cost.saturating_add(reserve) && t.places.is_none_or(|p| !out(p.npc)))
            .filter(|t| t.first_target == "ME" || at_target.is_some_and(|d| d <= t.range.unwrap_or(25.0)))
            .filter_map(|t| Some((rank(&t.group)?, t)))
            .max_by_key(|(rank, t)| (*rank, t.level, t.id))?;
        Some(if t.first_target == "ME" { self.choice_of(t, SkillTarget::Me, 0.0) } else { self.choice_of(t, SkillTarget::Enemy, ctx.target_distance?) })
    }

    /// An order for our spirit, out and near us. `healer`: one of our healers who is hit and hurt, in the spirit's reach.
    pub fn order_choice(&self, ctx: &Context, around: &SpiritAround, healer: Option<u32>) -> Option<Choice> {
        let spirit_hp = ctx.summon_hp?;
        if !ctx.in_fight || ctx.attacks == Attacks::FollowUps || self.spirit_out_of_reach() {
            return None;
        }
        let scene = &ctx.scene;
        let hurt = |below: u32| ctx.hit_lately && ctx.hp_percent < below;
        let guards = !around.guards && spirit_hp >= SPIRIT_SPARES;
        let near = around.from_us <= SPIRIT_NEAR;
        let long = ctx.tough || scene.pvp || scene.foes.len() >= MANY;
        // (one at its end is no long fight)
        let goes_on = ctx.target_distance.is_some() && long && scene.target_hp >= 40;
        let pick = |group: &str| match group {
            // Spirit Preserve: a shield of 3,000 HP for us, 10 s
            "EL_ETERNALSHIELD" if !around.guards && near && hurt(70) => Some((7, SkillTarget::Me)),
            // Command: Bodyguard: all the hits on us, or on a player we name, go to the spirit for 20 s
            "EL_ORDER_PROTECT" if guards && near && hurt(60) => Some((6, SkillTarget::Me)),
            "EL_ORDER_PROTECT" if guards => healer.map(|id| (6, SkillTarget::Player(id))),
            // Command: Absorb Wounds: the same for us only, 2 min, every 5
            "EL_SOULPROTECT" if guards && near && goes_on && hurt(75) => Some((5, SkillTarget::Me)),
            // Spirit Burn-to-Ashes: everything around the spirit
            "EL_STIGMA_ORDER_ETHERERUPTION" if around.foes >= 2 && around.others == 0 && self.held().is_empty() => Some((4, SkillTarget::Pet)),
            // Spirit Wrath Position: its attack up for 30 s
            "EL_PET_ELEMENTALWRAITH" if goes_on => Some((3, SkillTarget::Pet)),
            // Spirit Wall of Protection: what its element gives to those around it
            "EL_ORDER_ELEMENTALFIELD" if goes_on && near => Some((2, SkillTarget::Pet)),
            // Spirit Pique: an area taunt, so never in a party nor near enemy players
            "EL_PET_WIDETAUNT" if !scene.in_party && !scene.pvp && ctx.enemy_player.is_none() && ctx.hit_lately && spirit_hp >= SPIRIT_SPARES => {
                (around.others_close == 0 && self.held().is_empty() && (around.foes_close >= 2 || (ctx.tough && around.foes_close == 1))).then_some((1, SkillTarget::Pet))
            }
            // (Kamikaze lets the spirit go: never)
            _ => None,
        };
        let (_, target, t) = self
            .of_kind(Kind::SpiritOrder)
            .filter(|t| self.can_cast(t, ctx) && around.from_us <= t.range.unwrap_or(25.0))
            .filter(|t| t.mp_cost == 0 || scene.mp_percent >= MANA_FOR_ORDERS)
            .filter(|t| t.cast_ms <= SHORT_CAST_MS || !ctx.hit_lately)
            .filter_map(|t| pick(&t.group).map(|(rank, target)| (rank, target, t)))
            .max_by_key(|(rank, _, t)| (*rank, t.id))?;
        Some(self.choice_of(t, target, 0.0))
    }

    /// Summoning Alacrity: for 10 s a summon takes no time to cast. For a spirit lost in a fight.
    pub fn alacrity_choice(&self, ctx: &Context) -> Option<Choice> {
        let t = self.of_kind(Kind::SpiritOrder).find(|t| t.group == ALACRITY && self.can_cast(t, ctx))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// Whether Summoning Alacrity is among the effects `on` us.
    pub fn alacrity_on(&self, mut on: impl Iterator<Item = u16>) -> bool {
        on.any(|id| self.data.skills.get(id).is_some_and(|t| t.group == ALACRITY))
    }
}

const ALACRITY: &str = "EL_ELEMENTALCALL";

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::tests::{book, fight};
    use super::super::{OffHand, Other, PartyNear, Scene};
    use super::*;

    fn name(c: Option<Choice>) -> Option<(String, SkillTarget)> {
        c.map(|c| (c.name.trim().to_string(), c.target))
    }

    #[test]
    fn clerics_servants() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = fight(&inv, &none, &[]);
        let at = |name: &str| Some((name.to_string(), SkillTarget::Enemy));
        let nobody = |_: u32| false;
        let Some(b) = book(10, "MACE", OffHand::Shield, &["Summon Holy Servant"]) else { return };
        let go = |b: &SkillBook, ctx: &Context| name(b.servant_choice(ctx, 0, &nobody));
        assert_eq!(go(&b, &ctx), at("Summon Holy Servant"));
        assert_eq!(go(&b, &Context { scene: Scene { target_hp: 40, ..Scene::default() }, ..ctx }), None, "dead too soon");
        assert_eq!(go(&b, &Context { tough: true, scene: Scene { target_hp: 40, ..Scene::default() }, ..ctx }), at("Summon Holy Servant"));
        assert_eq!(go(&b, &Context { target_distance: Some(26.0), ..ctx }), None);
        assert_eq!(go(&b, &Context { target_distance: None, ..ctx }), None);
        let party = Context { party: PartyNear { members: 3, casters: 1 }, scene: Scene { in_party: true, ..Scene::default() }, ..ctx };
        assert_eq!(go(&b, &party), None, "a party is done with it sooner");
        assert_eq!(go(&b, &Context { tough: true, ..party }), at("Summon Holy Servant"));
        assert_eq!(go(&b, &Context { tough: true, scene: Scene { mp_percent: 45, ..party.scene }, ..party }), None, "the mana is for heals");
        // the stronger one first, and never the one that taunts
        let b = book(10, "MACE", OffHand::Shield, &["Summon Holy Servant", "Summon Noble Energy"]).unwrap();
        assert_eq!(go(&b, &ctx), at("Summon Noble Energy"));
        let b = book(10, "MACE", OffHand::Shield, &["Summon Vexing Energy"]).unwrap();
        assert_eq!(go(&b, &Context { tough: true, ..ctx }), None);
    }

    #[test]
    fn healing_servant() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let party = Context { scene: Scene { in_party: true, ..Scene::default() }, ..fight(&inv, &none, &[]) };
        let Some(b) = book(10, "MACE", OffHand::Shield, &["Summon Healing Servant"]) else { return };
        let go = |ctx: &Context, hurt: usize, out: bool| b.servant_choice(ctx, hurt, &|_| out).map(|c| c.target);
        assert_eq!((go(&party, 1, false), go(&party, 2, false), go(&party, 2, true)), (None, Some(SkillTarget::Me), None));
        assert_eq!(go(&Context { tough: true, ..party }, 0, false), Some(SkillTarget::Me), "a big fight begins");
        assert_eq!(go(&Context { hit_lately: true, ..party }, 3, false), None, "a second to cast");
        assert_eq!(go(&Context { scene: Scene::default(), ..party }, 2, false), None, "alone");
    }

    #[test]
    fn orders() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = Context { summon_hp: Some(100), ..fight(&inv, &none, &[]) };
        let tough = Context { tough: true, ..ctx };
        let hurt = Context { hit_lately: true, hp_percent: 55, ..ctx };
        let by_us = SpiritAround { from_us: 5.0, foes: 1, foes_close: 1, ..SpiritAround::default() };
        let spirits = |names: &[&str]| book(8, "ORB", OffHand::Empty, names);
        let go = |b: &SkillBook, ctx: &Context, around: &SpiritAround| b.order_choice(ctx, around, None).map(|c| c.target);

        let Some(b) = spirits(&["Spirit Wrath Position"]) else { return };
        assert_eq!((go(&b, &ctx, &by_us), go(&b, &tough, &by_us)), (None, Some(SkillTarget::Pet)));
        assert_eq!(go(&b, &Context { summon_hp: None, ..tough }, &by_us), None);
        assert_eq!(go(&b, &tough, &SpiritAround { from_us: 30.0, ..by_us }), None);
        let three = [1, 2, 3].map(|id| Other { id, distance: 5.0, hp_percent: 100 });
        assert_eq!(go(&b, &Context { scene: Scene { foes: &three, ..Scene::default() }, ..ctx }, &by_us), Some(SkillTarget::Pet));

        let b = spirits(&["Spirit Preserve"]).unwrap();
        assert_eq!((go(&b, &tough, &by_us), go(&b, &hurt, &by_us)), (None, Some(SkillTarget::Me)), "the shield is ours");
        assert_eq!(go(&b, &hurt, &SpiritAround { from_us: 20.0, ..by_us }), None, "15 m from the spirit");

        let b = spirits(&["Command: Bodyguard"]).unwrap();
        assert_eq!((go(&b, &ctx, &by_us), go(&b, &hurt, &by_us)), (None, Some(SkillTarget::Me)));
        assert_eq!(b.order_choice(&ctx, &by_us, Some(7)).map(|c| c.target), Some(SkillTarget::Player(7)));
        assert_eq!(go(&b, &Context { summon_hp: Some(30), ..hurt }, &by_us), None, "the spirit dies of it");
        assert_eq!(go(&b, &hurt, &SpiritAround { guards: true, ..by_us }), None);

        let b = spirits(&["Command: Absorb Wounds"]).unwrap();
        assert_eq!((go(&b, &hurt, &by_us), go(&b, &Context { tough: true, ..hurt }, &by_us)), (None, Some(SkillTarget::Me)));

        let b = spirits(&["Spirit Burn-to-Ashes"]).unwrap();
        let two = SpiritAround { foes: 2, foes_close: 2, ..by_us };
        assert_eq!((go(&b, &ctx, &by_us), go(&b, &ctx, &two), go(&b, &ctx, &SpiritAround { others: 1, ..two })), (None, Some(SkillTarget::Pet), None));
        assert_eq!(go(&b, &hurt, &two), None, "2 s to cast");

        let b = spirits(&["Spirit Wall of Protection"]).unwrap();
        assert_eq!((go(&b, &ctx, &by_us), go(&b, &tough, &by_us)), (None, Some(SkillTarget::Pet)));

        let b = spirits(&["Spirit Pique"]).unwrap();
        assert_eq!((go(&b, &ctx, &two), go(&b, &hurt, &two), go(&b, &hurt, &by_us)), (None, Some(SkillTarget::Pet), None), "off us, if there are two");
        assert_eq!(go(&b, &Context { tough: true, ..hurt }, &by_us), Some(SkillTarget::Pet));
        assert_eq!(go(&b, &Context { enemy_player: Some(40.0), ..hurt }, &two), None, "a taunt");
        assert_eq!(go(&b, &Context { scene: Scene { in_party: true, ..Scene::default() }, ..hurt }, &two), None);
        assert_eq!(go(&b, &hurt, &SpiritAround { others_close: 1, ..two }), None);
    }

    #[test]
    fn summoning_alacrity() {
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let ctx = fight(&inv, &none, &[]);
        let Some(b) = book(8, "ORB", OffHand::Empty, &["Summoning Alacrity"]) else { return };
        let c = b.alacrity_choice(&ctx).unwrap();
        assert_eq!(c.target, SkillTarget::Me);
        assert!(b.alacrity_on([1, c.skill_id].into_iter()) && !b.alacrity_on([1].into_iter()));
        // it is no order: never by itself
        assert!(b.order_choice(&Context { summon_hp: Some(100), tough: true, ..ctx }, &SpiritAround::default(), None).is_none());
    }
}
