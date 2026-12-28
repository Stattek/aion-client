//! Binding at obelisks: a bot that keeps reviving far from where it was busy binds at the
//! obelisk nearest to that place, when it can spare the kinah.
//!
//! Server (`ResurrectAI`): CM_SHOW_DIALOG on the obelisk → SM_QUESTION_WINDOW 160012 (price as
//! parameter, the obelisk as sender, valid within 5 m) → CM_QUESTION_RESPONSE yes → the price is
//! taken and SM_BIND_POINT_INFO brings the new bind point.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_client::{ClientError, Session, WorldEvent};
use aion_data::QuestRace;
use aion_proto::game::cm;
use aion_proto::game::types::{Position, Race};
use tracing::{debug, info, warn};

use super::{Bot, Goal, State};

pub(super) const BIND_QUESTION: u32 = 160012;
const KINAH: u32 = 182_400_001;
/// A death counts as far when the revive point is this far from where we died (or on another map).
const FAR: f32 = 300.0;
/// Bind after this many far deaths within `FAR_WINDOW`, or after one this far away.
const FAR_DEATHS: usize = 2;
const VERY_FAR: f32 = 800.0;
const FAR_WINDOW: Duration = Duration::from_secs(30 * 60);
/// The obelisk has to be this close to where we died.
const OBELISK_RANGE: f32 = 350.0;
/// Bind only with at least this many times the price on hand, and this much left afterwards.
const PRICE_FACTOR: u64 = 4;
const KINAH_LEFT: u64 = 300;
/// A planned bind is dropped after this long (we went elsewhere).
const PLAN_FOR: Duration = Duration::from_secs(30 * 60);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
struct Obelisk {
    npc: u32,
    map: u32,
    spot: Position,
    price: u32,
}

#[derive(Debug, Default)]
pub(super) struct BindPlan {
    far_deaths: Vec<Instant>,
    /// Where we died last (map, position), until the revive.
    death_spot: Option<(u32, Position)>,
    pending: Option<(Obelisk, Instant)>,
    /// We have set out for it.
    set_out: bool,
    /// Obelisks that didn't work (refused, too far, already bound): npc → when.
    failed: HashMap<u32, Instant>,
    /// Testing (`--bind-first`): bind at the nearest other obelisk right away.
    test: bool,
}

impl BindPlan {
    pub(super) fn new(test: bool) -> Self {
        Self { test, ..Default::default() }
    }

    /// A death on the way to the obelisk ends the plan, and that obelisk is left alone like one that
    /// failed: the camp that killed us stands between it and us (2026-12-28: 105 of 782 deaths of a
    /// run on such walks, 600 alone 20). Returns the obelisk then.
    pub(super) fn died(&mut self, map: u32, at: Position) -> Option<u32> {
        self.death_spot = Some((map, at));
        if !std::mem::take(&mut self.set_out) {
            return None;
        }
        let (o, _) = self.pending.take_if(|(o, _)| o.map == map)?;
        self.failed.insert(o.npc, Instant::now());
        Some(o.npc)
    }

    /// Back at a kisk: that death says nothing about our obelisk.
    pub(super) fn forget_death(&mut self) {
        self.death_spot = None;
    }
}

/// The obelisk nearest to `spot` within `OBELISK_RANGE`, clearly closer to it than the current
/// bind point `bound_at` (half the distance, and not the same obelisk).
fn pick_obelisk(candidates: impl Iterator<Item = Obelisk>, spot: Position, bound_at: Option<Position>) -> Option<Obelisk> {
    candidates
        .filter(|o| o.spot.distance(&spot) <= OBELISK_RANGE)
        .filter(|o| bound_at.is_none_or(|b| o.spot.distance(&b) > 20.0 && o.spot.distance(&spot) < b.distance(&spot) / 2.0))
        .min_by(|a, b| a.spot.distance(&spot).total_cmp(&b.spot.distance(&spot)))
}

/// Whether binding for `price` leaves enough: `PRICE_FACTOR` × the price on hand and at least
/// `KINAH_LEFT` afterwards.
pub(super) fn can_spare(kinah: u64, price: u32) -> bool {
    let price = price as u64;
    kinah >= (price * PRICE_FACTOR).max(price + KINAH_LEFT)
}

impl Bot<'_> {
    fn kinah(&self) -> u64 {
        self.world.item_count(KINAH)
    }

    /// After a revive: was it far from where we died? Plan a bind near there when it keeps happening.
    pub(super) fn after_revive(&mut self) {
        let Some((map, spot)) = self.bind.death_spot.take() else { return };
        let here = self.world.position;
        let distance = if map == self.world.world_id { spot.distance(&here) } else { f32::INFINITY };
        if distance < FAR {
            return;
        }
        let p = &mut self.bind;
        p.far_deaths.push(Instant::now());
        p.far_deaths.retain(|t| t.elapsed() < FAR_WINDOW);
        if p.pending.is_some() || (p.far_deaths.len() < FAR_DEATHS && distance < VERY_FAR) {
            debug!(distance, deaths = p.far_deaths.len(), "revived far from where we died");
            return;
        }
        self.plan_bind(map, spot, distance);
    }

    /// Obelisks of our race on `map` that haven't failed us lately.
    fn obelisks_on(&mut self, map: u32) -> Vec<Obelisk> {
        let Some(brain) = self.brain.as_ref() else { return Vec::new() };
        let data = brain.data();
        let race = if self.race == Race::Asmodian { QuestRace::Asmodians } else { QuestRace::Elyos };
        let failed = &mut self.bind.failed;
        failed.retain(|_, t| t.elapsed() < Duration::from_secs(3600));
        data.travel
            .bind_points
            .iter()
            .filter(|(npc, _)| !failed.contains_key(npc) && data.quests.npc(**npc).is_none_or(|t| t.serves(race)))
            .flat_map(|(&npc, &price)| {
                data.quests.spots(npc, map).map(move |s| Obelisk { npc, map, spot: Position { x: s.x, y: s.y, z: s.z, heading: 0 }, price })
            })
            .collect()
    }

    fn plan_test_bind(&mut self) {
        let (map, here) = (self.world.world_id, self.world.position);
        let bound_at = self.world.bind_point.filter(|(m, _)| *m == map).map(|(_, p)| p);
        let o = self
            .obelisks_on(map)
            .into_iter()
            .filter(|o| bound_at.is_none_or(|b| o.spot.distance(&b) > 20.0))
            .min_by(|a, b| a.spot.distance(&here).total_cmp(&b.spot.distance(&here)));
        info!(obelisk = ?o.map(|o| o.npc), bound = ?bound_at, kinah = self.kinah(), "test: binding at the nearest other obelisk");
        self.bind.pending = o.filter(|o| can_spare(self.kinah(), o.price)).map(|o| (o, Instant::now()));
    }

    /// Plans a bind at the obelisk nearest to `spot` (on `map`), if there is a fitting one and
    /// we can spare its price.
    pub(super) fn plan_bind(&mut self, map: u32, spot: Position, distance: f32) {
        let bound_at = self.world.bind_point.filter(|(m, _)| *m == map).map(|(_, p)| p);
        let candidates = self.obelisks_on(map);
        let p = &mut self.bind;
        let Some(o) = pick_obelisk(candidates.into_iter(), spot, bound_at) else {
            debug!(distance, "no obelisk near where we keep dying");
            return;
        };
        let kinah = self.world.item_count(KINAH);
        if !can_spare(kinah, o.price) {
            info!(kinah, price = o.price, "dying far from the bind point, but can't spare the kinah to bind");
            return;
        }
        info!(npc = o.npc, price = o.price, kinah, distance, "dying far from the bind point: binding near there");
        p.pending = Some((o, Instant::now()));
        p.set_out = false;
    }

    /// The bind errand, if one is planned and we are on its map. Returns true when it moved us.
    pub(super) fn bind_step(&mut self, s: &Session) -> Result<bool, ClientError> {
        if std::mem::take(&mut self.bind.test) {
            self.plan_test_bind();
        }
        let Some((o, since)) = self.bind.pending else { return Ok(false) };
        if since.elapsed() > PLAN_FOR {
            self.bind.pending = None;
            return Ok(false);
        }
        if o.map != self.world.world_id {
            return Ok(false);
        }
        self.bind.set_out = true;
        let visible = self.world.nearest_with_template(&[o.npc], 150.0, &|_| true).map(|n| (n.info.object_id, n.position));
        match visible {
            Some((object_id, at)) => self.move_to(s, at, 1.5, Goal::Bind { object_id })?,
            None => self.move_to(s, o.spot, 3.0, Goal::Bind { object_id: 0 })?,
        }
        if !self.on_the_way() {
            if self.dares.refused {
                info!(npc = o.npc, "the way to the obelisk is too dangerous: not binding there");
            } else {
                warn!(npc = o.npc, "obelisk out of reach");
            }
            self.bind_failed();
            return Ok(false);
        }
        Ok(true)
    }

    fn bind_failed(&mut self) {
        if let Some((o, _)) = self.bind.pending.take() {
            self.bind.failed.insert(o.npc, Instant::now());
        }
    }

    /// At the obelisk: talk to it (`object_id` 0: we only reached its spot, look again).
    pub(super) fn arrive_at_obelisk(&mut self, s: &Session, object_id: u32) -> Result<State, ClientError> {
        let now = Instant::now();
        if object_id == 0 {
            if self.bind.pending.is_some_and(|(o, _)| self.world.nearest_with_template(&[o.npc], 30.0, &|_| true).is_none()) {
                warn!("no obelisk at its spawn spot");
                self.bind_failed();
            }
            return Ok(State::Idle { until: now + Duration::from_millis(300) });
        }
        s.send(cm::show_dialog(object_id))?;
        Ok(State::Binding { since: now })
    }

    pub(super) fn on_bind_event(&mut self, s: &Session, ev: &WorldEvent) -> Result<(), ClientError> {
        match ev {
            WorldEvent::Question { code: BIND_QUESTION, sender_id } if matches!(self.state, State::Binding { .. }) => {
                s.send(cm::question_response(BIND_QUESTION, true, *sender_id))?;
            }
            // any other question is left unanswered (the server times it out): say which
            WorldEvent::Question { code, sender_id } => debug!(code, sender_id, "question not answered"),
            WorldEvent::BindPointChanged => {
                if let Some((o, _)) = self.bind.pending.take() {
                    info!(npc = o.npc, kinah = self.kinah(), "bound at the obelisk");
                    self.bind.far_deaths.clear();
                }
                if matches!(self.state, State::Binding { .. }) {
                    self.state = State::Idle { until: Instant::now() + Duration::from_secs(1) };
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Binding timeout (no question, refused, not enough kinah after all).
    pub(super) fn binding_tick(&mut self, since: Instant) {
        if since.elapsed() > ANSWER_TIMEOUT {
            if !self.kisk_bind_failed() {
                warn!("obelisk didn't bind us");
                self.bind_failed();
            }
            self.state = State::Idle { until: Instant::now() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_death_on_the_way_ends_the_plan() {
        let at = Position { x: 0.0, y: 0.0, z: 0.0, heading: 0 };
        let mut p = BindPlan::new(false);
        p.pending = Some((Obelisk { npc: 5, map: 1, spot: at, price: 50 }, Instant::now()));
        // planned only: the death has nothing to do with it
        assert_eq!(p.died(1, at), None);
        assert!(p.pending.is_some() && p.failed.is_empty());
        p.set_out = true;
        assert_eq!(p.died(1, at), Some(5));
        assert!(p.pending.is_none() && p.failed.contains_key(&5) && p.death_spot.is_some());
        assert_eq!(p.died(1, at), None);
    }

    #[test]
    fn obelisk_choice_and_price() {
        let p = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let o = |npc, x| Obelisk { npc, map: 1, spot: p(x), price: 50 };
        let death = p(1000.0);
        // nearest to the death spot within range; the current bind point's own obelisk is skipped
        let list = [o(1, 900.0), o(2, 980.0), o(3, 1500.0)];
        assert_eq!(pick_obelisk(list.into_iter(), death, Some(p(0.0))).map(|o| o.npc), Some(2));
        // bound right there already: nothing to do
        assert!(pick_obelisk([o(2, 980.0)].into_iter(), death, Some(p(985.0))).is_none());
        // only somewhat closer than the current bind point: not worth it
        assert!(pick_obelisk([o(1, 800.0)].into_iter(), death, Some(p(700.0))).is_none());
        assert!(can_spare(400, 50) && !can_spare(300, 50) && !can_spare(150, 50));
        assert!(can_spare(4000, 900) && !can_spare(3000, 900));
    }
}
