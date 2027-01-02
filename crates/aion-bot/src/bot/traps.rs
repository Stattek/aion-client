//! Traps (`Kind::Trap`). Which one goes out for whom is in the skill book (`trap_choice`); here, when one is of use: something
//! has reached us or is about to. Rangers fight from afar.

use std::time::Duration;

use aion_client::combat::{Choice, Context, Kind, SkillBook};

use super::{areas, Bot};

/// The server lets us have two out (`TrapService`): one more takes the first away.
const MOST: usize = 2;
/// A trap farther from us than this is left from another fight.
const OUT_HERE: f32 = 15.0;
/// From when we begin until a trap lies there, 1 to 2 s to cast: where the target will be then.
const LAID_IN: Duration = Duration::from_millis(1500);

impl Bot<'_> {
    /// A trap to lay now.
    pub(super) fn lay_trap(&self, book: &SkillBook, ctx: &Context, target: Option<(u32, f32)>) -> Option<Choice> {
        let (id, distance) = target?;
        let ours: Vec<u32> = book.of_kind(Kind::Trap).filter_map(|t| t.places).map(|p| p.npc).collect();
        if ours.is_empty() {
            return None;
        }
        let here = self.world.position;
        // (one that went off is there for 5 s more: its turn is over when the next is ready)
        let out = self.world.npcs.values().filter(|n| n.info.creator == self.world.me && !n.dead && ours.contains(&n.info.template_id));
        if out.filter(|n| n.position.distance(&here) <= OUT_HERE).count() >= MOST {
            return None;
        }
        // one that comes for us: where it will be (it stops next to us)
        let comes = self.foe_target(id) == Some(self.world.me);
        let by_then = self.world.npcs.get(&id).filter(|_| comes).map(|n| areas::mark(n).after(LAID_IN).distance(&here));
        let distance = by_then.map_or(distance, |d| d.min(distance));
        book.trap_choice(&Context { target_distance: Some(distance), ..*ctx })
    }
}
