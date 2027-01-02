//! Unseen past monsters (`Kind::Stealth`).
//!
//! What sees through which hide is in `aion_client::combat::hide_of`. A walk alone that `danger::safe_way` would refuse
//! goes ahead when a hide of ours lasts past its dangerous stretch (`plan_hiding`): we go into hiding shortly before it, on
//! the way (`stealth_tick`; it takes 10 s without a fight, and we stand and wait for that), pull nobody while it is on
//! (`unseen`), and come out behind it. Whoever does see us we fight as ever, and the next walk is judged anew.
//!
//! And out of a lost fight: Shadow Illusion and Night Haze (`hide_now`), 2 to 3 s in which we do nothing: after 2 s without
//! sight of us a monster gives up (`AttackManager.targetTooFar`).

use std::time::{Duration, Instant};

use aion_client::combat::{hide_of, Choice, Context, Hide, SkillBook};
use aion_client::movement::RUN_SPEED;
use aion_client::world::Npc;
use aion_client::{ClientError, Session};
use aion_data::NpcTemplate;
use aion_proto::game::cm;
use aion_proto::game::types::Position;
use tracing::{debug, info};

use super::danger::{points, worst_spot, Foe, START};
use super::{Bot, State};

/// Into hiding this many metres before the first of them notices us …
const BEFORE: f32 = 20.0;
/// … which is when we come this near to that point of the way.
const AT_IT: f32 = 8.0;
/// Time to spare: the cast, and a walk that isn't as straight as planned.
const SPARE: Duration = Duration::from_secs(5);
/// Calm for this long the server lets us hide (`CombatCheckCondition`: 10 s).
const CALM: Duration = Duration::from_millis(10_500);
/// Waited this long for it at most (the cooldown is 60 s).
const WAIT: Duration = Duration::from_secs(75);
/// No answer to the cast: again after this.
const ANSWER: Duration = Duration::from_secs(2);
/// A plan is good for this long.
const KEPT: Duration = Duration::from_secs(10 * 60);
/// So many dangerous spots one after the other are tried as the start of the stretch.
const STARTS: usize = 3;
/// Below this much HP (percent) out of a fight.
const LOST: u32 = 35;

/// The highest hide a monster sees through (`NpcRating.congenitalSeeState`).
pub(super) fn sees_through(t: Option<&NpcTemplate>) -> u8 {
    match t.map(|t| t.rating.as_str()) {
        Some("" | "JUNK" | "NORMAL") => 0,
        Some("ELITE") => 1,
        _ => 2,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// On the way there; `since`: standing at it, waiting.
    Ahead { since: Option<Instant> },
    Sent(Instant),
    Hidden,
}

/// Unseen from one point of a way to another.
#[derive(Debug, Clone, Copy)]
struct Plan {
    skill: u16,
    map: u32,
    from: Position,
    to: Position,
    made: Instant,
    stage: Stage,
}

#[derive(Debug, Default)]
pub(super) struct StealthPlan {
    plan: Option<Plan>,
}

impl StealthPlan {
    /// Hidden on a walk past monsters: none of them is pulled.
    pub(super) fn unseen(&self) -> bool {
        self.plan.is_some_and(|p| p.stage == Stage::Hidden)
    }
}

/// How far we get with `left` of a hide.
fn metres(left: Duration, speed: u32) -> f32 {
    left.saturating_sub(SPARE).as_secs_f32() * RUN_SPEED * speed as f32 / 100.0
}

/// From where to where (metres along `route`) to be hidden in `state`, for `reach` metres at most, so that nothing on the
/// way weighs `limit` any more. `now`: we are hidden already, from its start on. `None`: that doesn't do.
fn unseen_stretch(foes: &[Foe], level: u8, route: &[[f32; 3]], state: u8, reach: f32, limit: f32, now: bool) -> Option<(f32, f32)> {
    let way = points(route);
    let part = |a: f32, b: f32| way.iter().filter(|p| p.0 >= a && p.0 <= b).map(|p| p.1).collect::<Vec<_>>();
    let bad = |foes: &[Foe], start: f32, part: &[[f32; 3]]| worst_spot(foes, level, start, part).filter(|w| w.weight >= limit);
    let seeing: Vec<Foe> = foes.iter().copied().filter(|f| f.sees(state)).collect();
    // the first spot that is too much: what comes before the worst may be too much as well
    let mut from = 0.0;
    if !now {
        let mut before = route.to_vec();
        let mut starts = 0;
        while let Some(w) = bad(foes, START, &before) {
            if starts == STARTS {
                return None;
            }
            starts += 1;
            from = (w.along - BEFORE).max(0.0);
            before = part(0.0, from);
        }
    }
    let to = from + reach;
    if bad(&seeing, (START - from).max(0.0), &part(from, to)).is_some() || bad(foes, 0.0, &part(to, f32::MAX)).is_some() {
        return None;
    }
    // (out of it behind the last one that would notice us)
    let blind: Vec<&Foe> = foes.iter().filter(|f| !f.sees(state)).collect();
    let last = way.iter().filter(|p| p.0 >= from && p.0 <= to).filter(|p| blind.iter().any(|f| f.notices(&p.1))).map(|p| p.0).next_back()?;
    Some((from, (last + 5.0).min(to)))
}

impl Bot<'_> {
    /// The best hide on us: its skill, what it does, and how long it still lasts.
    fn hidden(&self) -> Option<(u16, Hide, Duration)> {
        let data = &self.travel.as_ref()?.data;
        let now = Instant::now();
        let hides = self.world.effects.iter().filter_map(|e| {
            let h = hide_of(data.skills.get(e.skill)?)?;
            Some((e.skill, h, e.left(now).unwrap_or(h.lasts)))
        });
        hides.filter(|(_, _, left)| !left.is_zero()).max_by_key(|(_, h, _)| h.state)
    }

    /// Whether a hide on us keeps this NPC from noticing us now.
    pub(super) fn unnoticed_by(&self, n: &Npc) -> bool {
        let Some((_, hide, _)) = self.hidden() else { return false };
        let Some(data) = self.travel.as_ref().map(|t| &t.data) else { return false };
        // (players, and what searches for us: to be on the safe side)
        let searches = n.effects.iter().any(|e| data.skills.get(e.skill).is_some_and(|t| t.reveals));
        !n.info.player && !searches && sees_through(data.quests.npc(n.info.template_id)) < hide.state
    }

    /// The way along `route` is too dangerous: whether it isn't for someone hidden. We hide on it then.
    pub(super) fn plan_hiding(&mut self, foes: &[Foe], level: u8, route: &[[f32; 3]], limit: f32) -> bool {
        self.stealth.plan = None;
        if self.player_led() || self.siege.busy() || self.world.flying || route.len() < 2 {
            return false;
        }
        let on = self.hidden().filter(|(_, h, _)| !h.short);
        let hides: Vec<(u16, Hide, Duration)> = match (on, self.skills.as_ref()) {
            (Some(on), _) => vec![on],
            (None, Some(book)) => book.hides_for_a_walk().into_iter().map(|(id, h)| (id, h, h.lasts)).collect(),
            _ => return false,
        };
        let found = hides.into_iter().find_map(|(skill, h, left)| {
            let (from, to) = unseen_stretch(foes, level, route, h.state, metres(left, h.speed), limit, on.is_some())?;
            Some((skill, from, to))
        });
        let Some((skill, from, to)) = found else { return false };
        let way = points(route);
        let at = |along: f32| {
            let [x, y, z] = way.iter().find(|p| p.0 >= along).or(way.last()).map_or([0.0; 3], |p| p.1);
            Position { x, y, z, heading: 0 }
        };
        let stage = if on.is_some() { Stage::Hidden } else { Stage::Ahead { since: None } };
        info!(skill, hidden = on.is_some(), after_m = from as i32, until_m = to as i32, "past them unseen");
        self.stealth.plan = Some(Plan { skill, map: self.world.world_id, from: at(from), to: at(to), made: Instant::now(), stage });
        true
    }

    /// The walk we set out on takes no hide. (Close to where we hide the danger is in the first metres of the walk, which
    /// `safe_way` leaves out.)
    pub(super) fn walk_is_safe(&mut self) {
        let here = self.world.position;
        self.stealth.plan = self.stealth.plan.filter(|p| !matches!(p.stage, Stage::Ahead { since: None }) || p.from.distance(&here) <= START + BEFORE);
    }

    /// Into hiding, now.
    pub(super) fn hide_now(&self, book: &SkillBook, ctx: &Context, target: Option<(u32, f32)>) -> Option<Choice> {
        if target.is_none() || ctx.hp_percent >= LOST || ctx.scene.in_party || self.world.flying {
            return None;
        }
        let (choice, hide) = book.vanish_choice(&ctx.means())?;
        let data = &self.travel.as_ref()?.data;
        // (one that sees us hits on, and we would stand there)
        let mut on_us = self.world.targeting_me(Duration::from_secs(10)).peekable();
        on_us.peek()?;
        on_us.all(|n| !n.info.player && sees_through(data.quests.npc(n.info.template_id)) < hide.state).then_some(choice)
    }

    pub(super) fn stealth_sent(&mut self, choice: &Choice) {
        let hide = self.skills.as_ref().and_then(|b| b.special().find(|t| t.id == choice.skill_id)).and_then(hide_of);
        if let Some(h) = hide.filter(|h| h.short) {
            debug!(name = choice.name, secs = h.lasts.as_secs(), "out of their sight: doing nothing until they give up");
            self.state = State::Idle { until: Instant::now() + h.lasts };
        }
    }

    pub(super) fn stealth_tick(&mut self, s: &Session) -> Result<(), ClientError> {
        let Some(plan) = self.stealth.plan else { return Ok(()) };
        let now = Instant::now();
        if self.world.dead || self.world.world_id != plan.map || now.duration_since(plan.made) > KEPT {
            self.stealth.plan = None;
            return Ok(());
        }
        let here = self.here();
        let on = self.hidden().is_some_and(|(_, h, _)| !h.short);
        match plan.stage {
            Stage::Hidden if !on => {
                info!(at = ?here, left_m = here.distance(&plan.to) as i32, hp = self.world.hp_percent(), "no longer hidden");
                self.stealth.plan = None;
            }
            Stage::Hidden => {
                if here.distance(&plan.to) <= AT_IT {
                    info!(at = ?here, "past them: out of hiding");
                    s.send(cm::remove_effect(plan.skill))?;
                    self.stealth.plan = None;
                }
            }
            _ if on => {
                info!(skill = plan.skill, at = ?here, to_m = here.distance(&plan.to) as i32, "hidden");
                self.stage(Stage::Hidden);
            }
            Stage::Sent(at) => {
                if now.duration_since(at) > ANSWER {
                    self.stage(Stage::Ahead { since: Some(now) });
                }
            }
            Stage::Ahead { since } => {
                let walking = matches!(&self.state, State::Moving { goal, .. } if goal.on_foot());
                if (since.is_none() && here.distance(&plan.from) > AT_IT) || !(walking || matches!(self.state, State::Idle { .. })) {
                    return Ok(());
                }
                // (a fight first)
                if self.world.targeting_me(Duration::from_secs(10)).next().is_some() {
                    self.stage(Stage::Ahead { since: None });
                    return Ok(());
                }
                let calm = self.last_fight.elapsed().min(self.world.attacked_by.map_or(Duration::MAX, |(_, t)| t.elapsed())) >= CALM;
                let choice = self.skills.as_ref().filter(|_| calm).and_then(|b| b.hide_choice(plan.skill, &self.means()));
                if let Some(choice) = choice {
                    self.stage(Stage::Sent(now));
                    return self.cast_on_us(s, &choice, "past them unseen");
                }
                let first = since.unwrap_or(now);
                if now.duration_since(first) > WAIT {
                    info!(skill = plan.skill, "can't hide: on without");
                    self.stealth.plan = None;
                    return Ok(());
                }
                if since.is_none() {
                    debug!(skill = plan.skill, calm, "waiting to hide");
                }
                self.stage(Stage::Ahead { since: Some(first) });
                self.stop_moving(s)?;
                self.state = State::Idle { until: now + Duration::from_millis(500) };
            }
        }
        Ok(())
    }

    fn stage(&mut self, stage: Stage) {
        if let Some(p) = self.stealth.plan.as_mut() {
            p.stage = stage;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(rating: &str) -> NpcTemplate {
        NpcTemplate {
            bound: 0.25,
            attack: None,
            matk: None,
            name: String::new(),
            ai: "aggressive".into(),
            level: 40,
            tribe: String::new(),
            func_dialogs: Vec::new(),
            abyss_type: String::new(),
            rating: rating.into(),
            rank: 0,
            max_hp: 1000,
            monster: true,
            aggro_range: 8,
            aggro_angle: 240,
            attack_range: 2,
        }
    }

    fn pack(rating: &str, x: f32, n: usize) -> Vec<Foe> {
        (0..n).map(|i| Foe::new(1, Some(&template(rating)), [x + i as f32, 2.0, 0.0])).collect()
    }

    #[test]
    fn who_sees_us() {
        // (visual state <= see state: seen)
        let sees = |rating: &str, state: u8| Foe::new(1, Some(&template(rating)), [0.0; 3]).sees(state);
        assert!(!sees("NORMAL", 1) && !sees("JUNK", 1) && sees("ELITE", 1));
        assert!(!sees("NORMAL", 2) && !sees("ELITE", 2) && sees("HERO", 2) && sees("LEGENDARY", 2));
        assert_eq!(sees_through(None), 2, "not known: to be on the safe side");
    }

    #[test]
    fn how_far_a_hide_gets_us() {
        // Stealth, Hide, Shadow Walk
        let secs = Duration::from_secs;
        let (stealth, hide, walk) = (metres(secs(30), 60), metres(secs(40), 80), metres(secs(300), 80));
        assert!((stealth - 15.0 * RUN_SPEED).abs() < 0.1 && (hide - 28.0 * RUN_SPEED).abs() < 0.1 && (walk - 236.0 * RUN_SPEED).abs() < 0.1, "{stealth} {hide} {walk}");
        assert_eq!(metres(secs(3), 80), 0.0);
    }

    #[test]
    fn hidden_past_a_pack() {
        let route = [[0.0, 0.0, 0.0], [400.0, 0.0, 0.0]];
        let stretch = |foes: &[Foe], state, reach, now| unseen_stretch(foes, 40, &route, state, reach, 3.5, now);
        // five ordinary ones 200 m ahead, noticed from 190 m on
        let five = pack("NORMAL", 200.0, 5);
        let (from, to) = stretch(&five, 1, 100.0, false).expect("unseen");
        assert!((165.0..=175.0).contains(&from) && (210.0..=225.0).contains(&to), "{from} {to}");
        assert!(stretch(&five, 1, 25.0, false).is_none(), "over before we are past them");
        // elites see through Stealth, not through Hide
        let elites = pack("ELITE", 200.0, 2);
        assert!(stretch(&elites, 1, 100.0, false).is_none() && stretch(&elites, 2, 100.0, false).is_some());
        assert!(stretch(&pack("HERO", 200.0, 2), 2, 100.0, false).is_none());
        // a second pack: both in one go, or not at all
        let both = |x: f32| five.iter().copied().chain(pack("NORMAL", x, 5)).collect::<Vec<_>>();
        assert!(stretch(&both(250.0), 1, 100.0, false).is_some_and(|(from, to)| from < 176.0 && to > 255.0));
        assert!(stretch(&both(350.0), 1, 100.0, false).is_none());
        // (the worse one behind: the first is where it starts)
        let worse: Vec<Foe> = five.iter().copied().chain(pack("NORMAL", 250.0, 8)).collect();
        assert!(stretch(&worse, 1, 100.0, false).is_some_and(|(from, _)| from < 176.0));
        // hidden already: from here on
        assert!(stretch(&five, 1, 100.0, true).is_none() && stretch(&five, 1, 250.0, true).is_some_and(|(from, _)| from == 0.0));
    }

    #[test]
    fn unseen_only_while_hidden() {
        let at = Position::default();
        let plan = |stage| StealthPlan { plan: Some(Plan { skill: 3373, map: 1, from: at, to: at, made: Instant::now(), stage }) };
        assert!(!StealthPlan::default().unseen() && !plan(Stage::Ahead { since: None }).unseen() && !plan(Stage::Sent(Instant::now())).unseen());
        assert!(plan(Stage::Hidden).unseen());
    }
}
