//! Where the kinds of skills with their own rules (`aion_client::combat::Kind`, TODO 85) come into a bot's turn. Each kind's
//! rules are in the file named after it, here and in the client's `combat/`; what goes first when several fit is here.
//!
//! Every cast is a `cast` line with its `kind`.

use aion_client::combat::{Choice, Context, Kind, Other, SkillBook};
use aion_client::{ClientError, Session};
use std::time::Duration;

use super::Bot;

/// A monster that turned on us longer ago than this isn't on us any more.
const ON_US_FRESH: Duration = Duration::from_secs(10);

impl Bot<'_> {
    /// Who is in this fight, and how far off: whatever is on us or a member, our target, enemy players on us.
    pub(super) fn foes_in_fight(&self, target: Option<u32>) -> Vec<Other> {
        let on_us: Vec<u32> = self.world.targeting_me(ON_US_FRESH).map(|n| n.info.object_id).collect();
        self.world
            .npcs
            .values()
            .filter(|n| !n.dead && (n.info.is_attackable() || n.info.is_enemy_player()))
            .filter(|n| {
                let id = n.info.object_id;
                Some(id) == target || on_us.contains(&id) || self.fighting_us(id) || self.member_fights(id)
            })
            .map(|n| Other { id: n.info.object_id, distance: n.position_now().distance(&self.world.position), hp_percent: n.hp_percent as u32 })
            .collect()
    }

    /// What can't wait, before our own heals: away from here, a member about to die, HP out of mana.
    pub(super) fn urgent_special(&self, ctx: &Context, target: Option<(u32, f32)>) -> Option<Choice> {
        let book = self.skills.as_ref()?;
        if book.busy() {
            return None;
        }
        self.leap_away(book, ctx, target).or_else(|| self.protect_member(book, ctx)).or_else(|| book.life_from_mana(ctx))
    }

    /// The rest, after our heals and buffs and before the attacks. `follow_up`: an attack that is the next step of a chain
    /// is ready, and lost if it waits; only a chain step of our own goes before it.
    pub(super) fn special_choice(&self, ctx: &Context, target: Option<(u32, f32)>, follow_up: bool) -> Option<Choice> {
        let book: &SkillBook = self.skills.as_ref()?;
        if follow_up {
            return book.area_choice(ctx, true);
        }
        self.cleanse(book, ctx)
            .or_else(|| self.raise_dead(book, ctx))
            .or_else(|| book.mana_choice(ctx))
            .or_else(|| self.toggle_on(book, ctx))
            .or_else(|| self.spirit_order(book, ctx, target))
            .or_else(|| self.servant_out(book, ctx, target))
            .or_else(|| self.lay_trap(book, ctx, target))
            .or_else(|| self.hit_the_ground(book, ctx, target))
            .or_else(|| book.area_choice(ctx, false))
            .or_else(|| self.charge_up(book, ctx, target))
            .or_else(|| self.hide_now(book, ctx, target))
    }

    /// One of them went out at `target` (or whomever the choice names).
    pub(super) fn special_sent(&mut self, kind: Kind, choice: &Choice, target: Option<(u32, f32)>) {
        match kind {
            Kind::Charged => self.charge_sent(choice, target),
            Kind::Cleanse | Kind::Raise | Kind::Rebirth | Kind::Protect => self.rescue_sent(kind, choice),
            Kind::Servant | Kind::SpiritOrder => self.servant_sent(kind, choice, target),
            Kind::Leap | Kind::Speed | Kind::Wings => self.getaway_sent(kind, choice),
            Kind::Stealth => self.stealth_sent(choice),
            Kind::Around | Kind::Ground | Kind::Trap => self.area_sent(kind, choice),
            Kind::Toggle => self.toggle_sent(choice),
            Kind::Mana | Kind::Reset => {}
        }
    }

    /// Every step: toggles off, charges let go, what we sent and what came of it.
    pub(super) fn special_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        self.charge_tick(s)?;
        self.toggles_tick(s)?;
        self.rescue_tick(s)?;
        self.servants_tick(s)?;
        self.getaway_tick(s)?;
        self.stealth_tick(s)
    }
}
