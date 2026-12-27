//! The bot's status for the status API (`crate::status`, `aion-botctl`): what it does and why,
//! in words, plus its numbers. Built about once a second from the tick in `play`.

use std::time::Instant;

use aion_botview::{pct, Activity, BotDetail, BotSummary, Conn, DeathView, EffectView, GroupRole, GroupView, MemberView, Motion, TargetView};
use aion_data::GameData;
use aion_proto::game::types::Position;

use super::jobs::JobKind;
use super::{Bot, Goal, State};
use crate::coord::COORD;
use crate::quests::{class_name, Hop, Task};
use crate::status::STATUS;

const KINAH: u32 = 182_400_001;

impl JobKind {
    fn activity(self) -> Activity {
        match self {
            JobKind::Siege => Activity::Siege,
            JobKind::Sell => Activity::Sell,
            JobKind::Broker => Activity::Broker,
            JobKind::CoinShop => Activity::CoinShop,
            JobKind::Train => Activity::Train,
            JobKind::Gather => Activity::Gather,
            JobKind::WorkOrder => Activity::WorkOrder,
            JobKind::Warehouse => Activity::Warehouse,
        }
    }
}

/// What a walk to `goal` counts as when nothing more specific says (`Bot::activity`).
fn goal_activity(goal: &Goal) -> Option<Activity> {
    Some(match goal {
        // (part of getting back on our feet, as binding is)
        Goal::Bind { .. } | Goal::SoulHeal { .. } => Activity::Bind,
        Goal::Sell { .. } => Activity::Sell,
        Goal::Broker { .. } => Activity::Broker,
        Goal::Warehouse { .. } => Activity::Warehouse,
        Goal::Train { .. } => Activity::Train,
        Goal::Siege { .. } => Activity::Siege,
        Goal::Flee { .. } => Activity::Flee,
        Goal::Dodge { .. } => return None,
        Goal::Follow | Goal::Rally => Activity::FollowGroup,
        Goal::Gather { quest: 0, .. } => Activity::Gather,
        Goal::Craft { quest: 0, .. } => Activity::WorkOrder,
        _ => return None,
    })
}

/// What the body does in `state`.
fn motion_of(state: &State, flying: bool) -> Motion {
    match state {
        State::Idle { .. } => Motion::Idle,
        State::Moving { goal: Goal::Attack(_) | Goal::Dodge { .. }, .. } | State::Attacking { .. } => Motion::Fighting,
        State::Moving { .. } if flying => Motion::Flying,
        State::Moving { goal: Goal::Loot(_), .. } => Motion::Looting,
        State::Moving { .. } => Motion::Walking,
        State::Looting { .. } => Motion::Looting,
        State::Dead { .. } => Motion::Dead,
        State::Talking(_)
        | State::Hopping { .. }
        | State::Binding { .. }
        | State::SoulHealing { .. }
        | State::Shopping { .. }
        | State::Selling { .. }
        | State::Brokering { .. }
        | State::Storing { .. }
        | State::Training { .. } => Motion::Npc,
        State::Using { .. } => Motion::Using,
        State::Flying { .. } | State::Windstream(_) | State::Leaping { .. } | State::Lifting { .. } | State::TakingOff { .. } => Motion::Flying,
        State::Returning { .. } | State::Teleporting { .. } => Motion::Teleporting,
        State::Gathering { .. } => Motion::Gathering,
        State::Crafting { .. } => Motion::Crafting,
    }
}

/// `x,y,z` rounded to meters.
fn at(p: &Position) -> String {
    format!("{:.0},{:.0},{:.0}", p.x, p.y, p.z)
}

impl Bot<'_> {
    fn view_data(&self) -> Option<&GameData> {
        self.travel.as_ref().map(|t| &*t.data)
    }

    fn quest_label(&self, quest: u32) -> String {
        match self.view_data().and_then(|d| d.quests.get(quest)) {
            Some(t) if !t.name.is_empty() => format!("{quest} {}", t.name),
            _ => quest.to_string(),
        }
    }

    /// An NPC template's name, else its id.
    fn template_label(&self, npc: u32) -> String {
        match self.view_data().and_then(|d| d.quests.npc(npc)) {
            Some(t) if !t.name.is_empty() => t.name.clone(),
            _ => format!("npc {npc}"),
        }
    }

    /// Something in sight by object id: its template's name, "player" for an enemy player.
    fn object_label(&self, object_id: u32) -> String {
        match self.world.npcs.get(&object_id) {
            Some(n) if n.info.player => format!("player {object_id}"),
            Some(n) => self.template_label(n.info.template_id),
            None => match self.world.gatherables.get(&object_id) {
                Some((t, _)) => self.template_label(*t),
                None => format!("#{object_id}"),
            },
        }
    }

    fn map_label(&self, map: u32) -> String {
        self.view_data().and_then(|d| d.travel.maps.get(&map)).map(|m| m.name.clone()).unwrap_or_default()
    }

    fn target_view(&self, object_id: u32) -> Option<TargetView> {
        let n = self.world.npcs.get(&object_id)?;
        let p = n.destination.unwrap_or(n.position);
        let me = self.world.position;
        Some(TargetView {
            object_id,
            name: self.object_label(object_id),
            level: n.info.level,
            hp_pct: n.hp_percent,
            player: n.info.player,
            distance: ((p.x - me.x).powi(2) + (p.y - me.y).powi(2) + (p.z - me.z).powi(2)).sqrt(),
        })
    }

    /// What the bot spends this moment on, most specific first (walks count as what they are for).
    pub(super) fn activity(&self) -> Activity {
        if matches!(self.state, State::Dead { .. }) || self.world.dead {
            return Activity::Dead;
        }
        if let Some(kind) = self.jobs.running() {
            return kind.activity();
        }
        if self.siege.busy() {
            return Activity::Siege;
        }
        if self.in_group_instance() {
            return Activity::Instance;
        }
        match &self.state {
            State::Returning { .. } => return Activity::Escape,
            State::Binding { .. } | State::SoulHealing { .. } => return Activity::Bind,
            State::Selling { .. } => return Activity::Sell,
            State::Brokering { .. } => return Activity::Broker,
            State::Storing { .. } => return Activity::Warehouse,
            State::Training { .. } => return Activity::Train,
            State::Shopping { quest: 0, .. } => return Activity::CoinShop,
            State::Gathering { quest: 0, .. } => return Activity::Gather,
            State::Crafting { quest: 0, .. } => return Activity::WorkOrder,
            State::Moving { goal, .. } | State::TakingOff { goal, .. } => {
                if let Some(a) = goal_activity(goal) {
                    return a;
                }
            }
            _ => {}
        }
        if self.world.resting {
            return Activity::Rest;
        }
        if self.guide.is_some() {
            return Activity::FollowGroup;
        }
        match &self.quest_task {
            Some(Task::Grind { .. }) => return Activity::Grind,
            Some(t) if t.quest() != 0 => return Activity::Quest,
            _ => {}
        }
        if self.brain.as_ref().is_some_and(|b| b.work_order().is_some()) {
            return Activity::WorkOrder;
        }
        if matches!(self.state, State::Attacking { .. } | State::Looting { .. } | State::Moving { goal: Goal::Attack(_) | Goal::Loot(_), .. }) {
            return Activity::Grind;
        }
        Activity::Idle
    }

    fn describe_goal(&self, goal: &Goal) -> String {
        let q = |quest: &u32| self.quest_label(*quest);
        match goal {
            Goal::Attack(t) => format!("to attack {}", self.object_label(*t)),
            Goal::Lure(t) => format!("leading {} somewhere", self.object_label(*t)),
            Goal::Loot(c) => format!("to loot {}", self.object_label(*c)),
            Goal::Wander => "wandering".into(),
            Goal::Talk { npc, quest, .. } => format!("to talk to {} for {}", self.template_label(*npc), q(quest)),
            Goal::Use { object_id, quest } => format!("to use {} for {}", self.object_label(*object_id), q(quest)),
            Goal::Reach { quest, npc: Some(npc) } => format!("to {}'s spot for {}", self.template_label(*npc), q(quest)),
            Goal::Reach { quest, npc: None } => format!("to the quest zone of {}", q(quest)),
            Goal::Hop { object_id, hop, quest } => {
                let how = match hop {
                    Hop::Teleporter { .. } => "teleporter",
                    Hop::Portal { .. } => "portal",
                };
                let why = if *quest == 0 { String::new() } else { format!(" for {}", q(quest)) };
                format!("to the {how} {}{why}", self.object_label(*object_id))
            }
            Goal::Gather { object_id, quest: 0 } => format!("to gather {} (skill)", self.object_label(*object_id)),
            Goal::Gather { object_id, quest } => format!("to gather {} for {}", self.object_label(*object_id), q(quest)),
            Goal::Train { .. } => "to a master".into(),
            Goal::Craft { recipe, quest, .. } => format!("to craft recipe {recipe}{}", if *quest == 0 { String::new() } else { format!(" for {}", q(quest)) }),
            Goal::Approach { quest, npc } => format!("up to {} for {}", self.template_label(*npc), q(quest)),
            Goal::Rings { quest } => format!("through flying rings for {}", q(quest)),
            Goal::WindEntry { quest, id } => format!("to windstream {id} for {}", q(quest)),
            Goal::Flight { flight, .. } => format!("to the flight at {}", self.template_label(flight.npc)),
            Goal::Buy { item, count, quest, .. } => format!("to buy {count}x item {item}{}", if *quest == 0 { String::new() } else { format!(" for {}", q(quest)) }),
            Goal::Leap { leap, .. } => format!("to a {:?}", leap.kind).to_lowercase(),
            Goal::Lift { .. } => "to a lift".into(),
            Goal::FlyTo { quest } => format!("flying to a goal of {}", q(quest)),
            Goal::TakeOff { to, .. } => format!("to a take-off point (for {})", at(to)),
            Goal::Follow => "following the group".into(),
            Goal::Rally => "to the party's rally point".into(),
            Goal::Bind { .. } => "to an obelisk to bind".into(),
            Goal::SoulHeal { .. } => "to a soul healer".into(),
            Goal::Sell { object_id } => format!("to sell at {}", if *object_id == 0 { "a merchant".into() } else { self.object_label(*object_id) }),
            Goal::Warehouse { object_id } => format!("to the warehouse{}", if *object_id == 0 { String::new() } else { format!(" {}", self.object_label(*object_id)) }),
            Goal::Broker { object_id } => format!("to the broker{}", if *object_id == 0 { String::new() } else { format!(" {}", self.object_label(*object_id)) }),
            Goal::Siege { loc, .. } => format!("to the siege of fortress {loc}"),
            Goal::Dodge { .. } => "out of an area attack".into(),
            Goal::Flee { from } => format!("running from {}", self.object_label(*from)),
        }
    }

    /// (state name with details, short "doing" text).
    fn describe_state(&self, now: Instant) -> (String, String) {
        let secs = |t: &Instant| now.saturating_duration_since(*t).as_secs();
        match &self.state {
            State::Idle { .. } => ("Idle".into(), if self.world.resting { "resting".into() } else { "idle".into() }),
            State::Moving { goal, mover } => {
                let verb = if self.world.flying { "flying" } else { "walking" };
                let d = self.describe_goal(goal);
                let dest = format!(" → {}", at(&mover.destination()));
                (format!("Moving {d}{dest}"), format!("{verb} {d}"))
            }
            State::Attacking { target, since, .. } => {
                let hp = self.world.npcs.get(target).map(|n| format!(" ({} %)", n.hp_percent)).unwrap_or_default();
                (format!("Attacking {} for {} s", self.object_label(*target), secs(since)), format!("attacking {}{hp}", self.object_label(*target)))
            }
            State::Looting { corpse, .. } => ("Looting".into(), format!("looting {}", self.object_label(*corpse))),
            State::Dead { since, revive_sent, res_taken } => {
                let how = if res_taken.is_some() {
                    ", resurrection taken"
                } else if revive_sent.is_some() {
                    ", reviving at the obelisk"
                } else {
                    ""
                };
                (format!("Dead for {} s{how}", secs(since)), format!("dead {} s", secs(since)))
            }
            State::Talking(t) => (
                format!("Talking to {} about {}", self.object_label(t.object_id), self.quest_label(t.quest)),
                format!("talking to {}", self.template_label(t.npc)),
            ),
            State::Using { quest, .. } => ("Using a quest object".into(), format!("using an object for {}", self.quest_label(*quest))),
            State::Flying { started, .. } => (format!("On a flight transport for {} s", secs(started)), "on a flight transport".into()),
            State::Hopping { object_id, .. } => ("Hopping".into(), format!("using {}", self.object_label(*object_id))),
            State::Returning { skill, .. } => ("Returning".into(), if *skill == 243 { "casting Return".into() } else { "casting Escape".into() }),
            State::Teleporting { .. } => ("Teleporting".into(), "teleporting".into()),
            State::Gathering { object_id, since, .. } => (format!("Gathering for {} s", secs(since)), format!("gathering {}", self.object_label(*object_id))),
            State::Windstream(w) => (format!("In windstream {}", w.id), "riding a windstream".into()),
            State::Binding { .. } => ("Binding".into(), "binding at an obelisk".into()),
            State::SoulHealing { .. } => ("SoulHealing".into(), "at a soul healer".into()),
            State::Leaping { leap, .. } => (format!("Leaping ({:?})", leap.kind), format!("{:?}", leap.kind).to_lowercase()),
            State::Lifting { part, .. } => (format!("On a lift ({part:?})"), "on a lift".into()),
            State::TakingOff { goal, .. } => (format!("Taking off {}", self.describe_goal(goal)), "taking off".into()),
            State::Shopping { item, count, stage, .. } => (format!("Shopping ({stage:?})"), format!("buying {count}x item {item}")),
            State::Selling { stage, .. } => (format!("Selling ({stage:?})"), "selling".into()),
            State::Brokering { stage, .. } => (format!("Brokering ({stage:?})"), "at the broker".into()),
            State::Storing { stage, .. } => (format!("Storing ({stage:?})"), "at the warehouse".into()),
            State::Crafting { recipe, .. } => ("Crafting".into(), format!("crafting recipe {recipe}")),
            State::Training { skill, stage, .. } => (format!("Training skill {skill} ({stage:?})"), "at a master".into()),
        }
    }

    fn describe_task(&self, task: &Task) -> String {
        let q = |quest: &u32| self.quest_label(*quest);
        let npcs = |ids: &[u32]| ids.iter().take(3).map(|n| self.template_label(*n)).collect::<Vec<_>>().join(", ");
        match task {
            Task::Talk { quest, npc, accept: true } => format!("pick up {} from {}", q(quest), self.template_label(*npc)),
            Task::Talk { quest, npc, .. } => format!("talk to {} for {}", self.template_label(*npc), q(quest)),
            Task::Kill { quest, npcs: n } => format!("kill {} for {}", npcs(n), q(quest)),
            Task::Use { quest, npcs: n } => format!("use {} for {}", npcs(n), q(quest)),
            Task::Gather { quest, npcs: n } => format!("gather {} for {}", npcs(n), q(quest)),
            Task::Approach { quest, npc } => format!("walk up to {} for {}", self.template_label(*npc), q(quest)),
            Task::UseItem { quest, item } => format!("use item {item} for {}", q(quest)),
            Task::EquipItem { quest, item } => format!("equip item {item} for {}", q(quest)),
            Task::Visit { quest, zone, .. } => format!("visit {zone} for {}", q(quest)),
            Task::Escort { quest, to } => format!("escort to {} for {}", at(to), q(quest)),
            Task::Rings { quest, rings } => format!("fly through {} rings for {}", rings.len(), q(quest)),
            Task::Windstream { quest, id } => format!("ride windstream {id} for {}", q(quest)),
            Task::CastSkill { quest, skill, .. } => format!("cast skill {skill} for {}", q(quest)),
            Task::Report { quest } => format!("hand in {}", q(quest)),
            Task::Travel { quest, npc, .. } => format!("travel via {} for {}", self.template_label(*npc), q(quest)),
            Task::Buy { quest, item, count, .. } => format!("buy {count}x item {item} for {}", q(quest)),
            Task::Craft { quest, recipe } => format!("craft recipe {recipe} for {}", q(quest)),
            Task::Grind { npcs: n, at: p } => format!("hunt {} at {}", npcs(n), at(p)),
        }
    }

    fn focus(&self, activity: Activity) -> String {
        if let Some(kind) = self.jobs.running() {
            return format!("job: {}", kind.name());
        }
        match &self.quest_task {
            Some(Task::Grind { npcs, .. }) => format!("grind: {}", npcs.first().map(|n| self.template_label(*n)).unwrap_or_default()),
            Some(t) if t.quest() != 0 => self.quest_label(t.quest()),
            _ => match activity {
                Activity::Idle => String::new(),
                a => a.name().to_string(),
            },
        }
    }

    fn group_view(&self) -> Option<GroupView> {
        let g = self.world.group.as_ref()?;
        let mut members: Vec<MemberView> = g
            .members
            .values()
            .map(|m| {
                let name = m.info.name.clone().unwrap_or_default();
                MemberView {
                    object_id: m.info.object_id,
                    bot: !name.is_empty() && COORD.is_bot_name(&name),
                    name,
                    class: class_name(m.info.class_id as u32).to_string(),
                    level: m.info.level,
                    hp_pct: pct(m.info.hp, m.info.max_hp),
                    mp_pct: pct(m.info.mp, m.info.max_mp),
                    map_id: m.info.map_id,
                    online: m.online,
                    flying: m.info.flying,
                }
            })
            .collect();
        members.sort_by_key(|m| m.object_id);
        Some(GroupView { id: g.id, leader: g.leader, alliance: g.alliance, members, following: self.guide })
    }

    fn effect_views(&self, now: Instant) -> Vec<EffectView> {
        self.world
            .effects
            .iter()
            .map(|e| EffectView {
                skill: e.skill,
                name: self.view_data().and_then(|d| d.skills.get(e.skill)).map(|t| t.name.clone()).unwrap_or_else(|| format!("skill {}", e.skill)),
                level: e.level,
                secs_left: e.left(now).map(|d| d.as_secs() as u32),
                debuff: e.is_debuff(),
                own: e.effector == self.world.me,
            })
            .collect()
    }

    pub(super) fn status_detail(&self) -> BotDetail {
        let now = Instant::now();
        let w = &self.world;
        let activity = self.activity();
        let (state, doing) = self.describe_state(now);
        let goal = match &self.state {
            State::Moving { goal, .. } | State::TakingOff { goal, .. } => Some(self.describe_goal(goal)),
            _ => None,
        };
        let target_id = match &self.state {
            State::Attacking { target, .. } | State::Moving { goal: Goal::Attack(target), .. } => Some(*target),
            _ => w.target,
        };
        let (jobs_ran, jobs_waiting) = self.jobs.summary(now);
        let summary = BotSummary {
            index: self.index,
            account: String::new(),
            name: self.name.clone(),
            class: class_name(self.class_seen as u32).to_string(),
            race: format!("{:?}", self.race),
            level: w.stats.level,
            exp_pct: w.exp.filter(|(_, need)| *need > 0).map(|(have, need)| (have as f64 * 100.0 / need as f64) as f32),
            conn: Conn::InWorld,
            map_id: w.world_id,
            map_name: self.map_label(w.world_id),
            map_type: self.view_data().and_then(|d| d.travel.maps.get(&w.world_id)).map(|m| m.world_type.clone()).unwrap_or_default(),
            x: w.position.x,
            y: w.position.y,
            z: w.position.z,
            hp: w.stats.hp,
            max_hp: w.stats.max_hp,
            mp: w.stats.mp,
            max_mp: w.stats.max_mp,
            dp: w.dp,
            fp: w.fp,
            max_fp: w.max_fp,
            flying: w.flying || w.on_transport,
            dead: w.dead || matches!(self.state, State::Dead { .. }),
            resting: w.resting,
            group_role: match &w.group {
                None => GroupRole::Solo,
                Some(g) if g.leader == w.me => GroupRole::Leader,
                Some(_) => GroupRole::Member,
            },
            activity,
            motion: motion_of(&self.state, w.flying),
            doing,
            focus: self.focus(activity),
            // (filled in by the board)
            deaths: None,
            xp_gained: None,
            group: w.group.as_ref().map(|g| g.id),
        };
        BotDetail {
            summary,
            state,
            goal,
            task: self.quest_task.as_ref().map(|t| self.describe_task(t)),
            job: self.jobs.running().map(|k| k.name().to_string()),
            jobs_waiting,
            jobs_ran,
            target: target_id.and_then(|t| self.target_view(t)),
            attacked_by: w.attacked_by.and_then(|(id, at)| Some((self.target_view(id)?, now.saturating_duration_since(at).as_secs() as u32))),
            targeted_by: w.targeting_me(super::aggro::TARGETED_FRESH).count() as u32,
            group: self.group_view(),
            effects: self.effect_views(now),
            abnormals: w.abnormals,
            heading: w.position.heading,
            ground_speed: w.ground_speed,
            fly_speed: w.fly_speed,
            on_transport: w.on_transport,
            bind_point: w.bind_point.map(|(map, p)| format!("{} ({map}) {}", self.map_label(map), at(&p))),
            spirit: self.spirit_view(),
            pvp: self.pvp.mode().name().to_string(),
            kinah: w.item_count(KINAH),
            free_slots: self.free_slots() as u32,
            quests_active: w.quests.len() as u32,
            kills: 0,
            deaths: 0,
            xp_gained: w.exp_gained,
            session_s: now.saturating_duration_since(self.entered_at).as_secs(),
            activity_s: Default::default(),
            motion_s: Default::default(),
        }
    }

    /// Puts our death here on the board; `killer` as `on_event` found it.
    pub(super) fn publish_death(&self, killer: Option<u32>) {
        let w = &self.world;
        let killer = match killer.and_then(|k| w.npcs.get(&k)) {
            Some(n) if n.info.player => "a player".to_string(),
            Some(n) => self.template_label(n.info.template_id),
            None => String::new(),
        };
        let p = w.position;
        let name = self.name.clone();
        STATUS.note_death(DeathView { at_s: 0.0, index: self.index, name, level: w.stats.level as u16, map_id: w.world_id, x: p.x, y: p.y, z: p.z, killer });
    }

    /// Puts our status on the board (`STATUS_EVERY`).
    pub(super) fn publish_status(&mut self) {
        self.status_at = Instant::now();
        STATUS.publish(self.index, self.status_detail());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn motions() {
        let now = Instant::now();
        assert_eq!(motion_of(&State::Attacking { target: 1, since: now, next_hit: now }, false), Motion::Fighting);
        assert_eq!(motion_of(&State::Dead { since: now, revive_sent: None, res_taken: None }, false), Motion::Dead);
        assert_eq!(motion_of(&State::Idle { until: now + Duration::from_secs(1) }, false), Motion::Idle);
        assert_eq!(motion_of(&State::Binding { since: now }, false), Motion::Npc);
        assert_eq!(motion_of(&State::Teleporting { until: now }, false), Motion::Teleporting);
    }

    #[test]
    fn walks_count_as_what_they_are_for() {
        assert_eq!(goal_activity(&Goal::Sell { object_id: 0 }), Some(Activity::Sell));
        assert_eq!(goal_activity(&Goal::Siege { loc: 1131, on_foot: true }), Some(Activity::Siege));
        assert_eq!(goal_activity(&Goal::Follow), Some(Activity::FollowGroup));
        assert_eq!(goal_activity(&Goal::Gather { object_id: 5, quest: 0 }), Some(Activity::Gather));
        assert_eq!(goal_activity(&Goal::Gather { object_id: 5, quest: 1006 }), None, "a quest's gathering is the quest");
        assert_eq!(goal_activity(&Goal::Talk { object_id: 1, npc: 2, quest: 3 }), None);
        assert_eq!(JobKind::WorkOrder.activity(), Activity::WorkOrder);
    }
}
