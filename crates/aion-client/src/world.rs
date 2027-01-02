//! World state built from server packets: own character, nearby NPCs, target, loot, quests,
//! the open NPC dialog, the inventory and the group.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aion_proto::game::sm::{
    creature_state, door_state, effect_slot, emotion, group_event, loot_status, quest_status, AbnormalEffect, Application, GroupLoot, GroupMember, ItemState, NpcInfo, QuestEntry, Recruitment, ServerPacket, SiegeLoc, StatsInfo,
};
use aion_proto::game::types::Position;

/// An aggressive NPC this close to a target joins the fight; each one costs as much as this
/// many meters of extra distance when choosing targets.
const PACK_RADIUS: f32 = 8.0;
const PACK_PENALTY: f32 = 15.0;

/// How long damage taken counts for "who is tanking".
const DAMAGE_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// `STR_GUILD_INVITE_DO_YOU_ACCEPT_INVITATION`: the question a legion invite comes as
/// (`LegionService.invitePlayerToLegion`).
pub const LEGION_INVITE: u32 = 80001;

/// A group invite's question code, and an alliance's (SM_QUESTION_WINDOW).
pub const GROUP_INVITE: u32 = 60000;
pub const ALLIANCE_INVITE: u32 = 70000;

/// Our party: a group (SM_GROUP_INFO / SM_GROUP_MEMBER_INFO) or an alliance (SM_ALLIANCE_INFO /
/// SM_ALLIANCE_MEMBER_INFO), which is all the same to us but for how it is left and its chat
/// channel.
#[derive(Debug, Clone, Default)]
pub struct Group {
    pub id: u32,
    pub leader: u32,
    pub alliance: bool,
    /// Other members (not us).
    pub members: HashMap<u32, Member>,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub info: GroupMember,
    pub online: bool,
    /// HP lost recently `(when, amount)`, from successive member updates.
    pub damage: Vec<(Instant, u32)>,
    /// The NPC this member last attacked or cast at, and when.
    pub target: Option<(u32, Instant)>,
    /// The NPC that last hit this member, and when.
    pub attacked_by: Option<(u32, Instant)>,
}

impl Member {
    pub fn hp_percent(&self) -> u32 {
        if self.info.max_hp == 0 {
            100
        } else {
            self.info.hp * 100 / self.info.max_hp
        }
    }

    /// Its HP percent from a packet about a fight, which comes before the next SM_GROUP_MEMBER_INFO.
    fn hp_seen(&mut self, percent: u32) {
        // (rounded down: what we know stands when it rounds to the same)
        if self.info.max_hp == 0 || self.hp_percent() == percent {
            return;
        }
        // (0 % may be a little: that it died comes with SM_GROUP_MEMBER_INFO)
        let hp = ((self.info.max_hp as u64 * percent as u64 / 100) as u32).max(1);
        if hp < self.info.hp {
            self.damage.retain(|(t, _)| t.elapsed() < DAMAGE_WINDOW);
            self.damage.push((Instant::now(), self.info.hp - hp));
        }
        self.info.hp = hp;
    }

    /// HP lost in the last 10 s.
    pub fn recent_damage(&self) -> u32 {
        self.damage.iter().filter(|(t, _)| t.elapsed() < DAMAGE_WINDOW).map(|(_, d)| d).sum()
    }
}

#[derive(Debug, Clone)]
pub struct Npc {
    pub info: NpcInfo,
    /// Where it was at its last SM_MOVE (or spawn).
    pub position: Position,
    /// Where that move takes it: the server walks it there without telling us more, so it is
    /// somewhere between `position` and this.
    pub destination: Option<Position>,
    /// When `position` and `destination` came.
    pub moved: Instant,
    pub hp_percent: u8,
    pub dead: bool,
    /// Loot sparkle is on (SM_LOOT_STATUS ENABLE) and nobody looted it yet.
    pub lootable: bool,
    /// Its `AbnormalState` bits (SM_ABNORMAL_EFFECT): stunned, stumbled, airborne, …
    pub abnormals: u32,
    /// Its buffs and debuffs, from the same packet, runes included. Who cast them the server doesn't say for monsters
    /// (`effector` 0).
    pub effects: Vec<Effect>,
    /// Whom it is on and when we last saw that: SM_LOOKATOBJECT (`None` when it looks at nothing) and
    /// its attacks.
    pub target: Option<(u32, Instant)>,
    pub seen: Instant,
}

/// A player of our race in sight whom we can't attack (group members included, not us).
#[derive(Debug, Clone)]
pub struct Friend {
    pub object_id: u32,
    pub name: String,
    pub race: u8,
    pub class_id: u32,
    /// 0 when SM_PLAYER_INFO didn't tell.
    pub level: u8,
    pub position: Position,
    pub hp_percent: u32,
    /// Known once we select it, and for group members; 0 before.
    pub max_hp: u32,
    pub dead: bool,
    pub flying: bool,
    /// Sitting down to rest.
    pub resting: bool,
    /// Its buffs and debuffs (SM_ABNORMAL_EFFECT).
    pub effects: Vec<Effect>,
    /// Its `AbnormalState` bits, from the same packet.
    pub abnormals: u32,
    pub seen: Instant,
    /// When it last hit an NPC (or enemy player) or was hit by one.
    pub last_fight: Option<Instant>,
    /// The NPC that last hit it, and when.
    pub attacked_by: Option<(u32, Instant)>,
    /// HP lost recently `(when, percent)`.
    pub damage: Vec<(Instant, u32)>,
}

impl Friend {
    /// HP lost in the last 10 s, in percent.
    pub fn recent_damage(&self) -> u32 {
        self.damage.iter().filter(|(t, _)| t.elapsed() < DAMAGE_WINDOW).map(|(_, d)| d).sum()
    }

    fn hp_seen(&mut self, percent: u32) {
        if percent < self.hp_percent {
            self.damage.retain(|(t, _)| t.elapsed() < DAMAGE_WINDOW);
            self.damage.push((Instant::now(), self.hp_percent - percent));
        }
        self.hp_percent = percent;
        // (0 is no proof of death, the percent is rounded down: SM_EMOTION DIE tells)
        if percent > 0 {
            self.dead = false;
        }
    }
}

/// A cast that is under way (SM_CASTSPELL) by someone who isn't on our side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnemyCast {
    pub caster: u32,
    pub skill_id: u16,
    pub level: u8,
    /// `None`: at a point on the ground.
    pub target: Option<u32>,
    pub started: Instant,
    pub lands: Instant,
}

/// A cast can end without any packet (the caster is stunned): forgotten this long after it should
/// have landed.
const CAST_OVERDUE: Duration = Duration::from_millis(500);

/// How long what an NPC was last seen on counts for `World::foes_of`.
const TARGET_WINDOW: Duration = Duration::from_secs(10);

/// `CreatureState`: FLYING, and none of the other stances that share its bit (dead, chair, shop).
fn is_flying(state: u16) -> bool {
    state & 0b1110 == 0b0010
}

/// `CreatureState`: RESTING while standing on the ground (not dead, on a chair, or looting).
fn is_resting(state: u16) -> bool {
    state & 0b1111 == 0b0101
}

impl Npc {
    /// Where it is now, by its speed: `position` is where its current walk began, and the server says
    /// nothing more until it stops or turns (2026-12-26: 111 casts "too far" at where one had been).
    pub fn position_now(&self) -> Position {
        let Some(to) = self.destination.filter(|_| self.info.speed > 0.0) else { return self.position };
        let way = self.position.distance(&to);
        let gone = self.info.speed * self.moved.elapsed().as_secs_f32();
        if gone >= way {
            return Position { heading: self.position.heading, ..to };
        }
        let part = |a: f32, b: f32| a + (b - a) * gone / way;
        Position { x: part(self.position.x, to.x), y: part(self.position.y, to.y), z: part(self.position.z, to.z), heading: self.position.heading }
    }

    /// The farthest it can be from `from` now: positions along its current move lie between
    /// the last reported one and the destination. For timings the server checks against its
    /// own (exact) position, like projectile flight times.
    pub fn max_distance(&self, from: &Position) -> f32 {
        let d = self.position.distance(from);
        self.destination.map_or(d, |to| d.max(to.distance(from)))
    }
}

/// An SM_PLAYER_INFO about us farther than this (m) from where we were: a teleport on the same map.
const MOVED_AWAY: f32 = 5.0;

#[derive(Debug, Clone, Default)]
pub struct World {
    pub me: u32,
    pub world_id: u32,
    /// World id as the client reports it (SM_PLAYER_SPAWN; CM_MOVE_IN_AIR carries it).
    pub client_world_id: u32,
    pub position: Position,
    pub stats: StatsInfo,
    /// Divine power (SM_STATUPDATE_DP); 0 until the server says.
    pub dp: u32,
    /// Experience within the level and what the level takes (SM_STATUPDATE_EXP); `None` until
    /// the server says.
    pub exp: Option<(u64, u64)>,
    /// Experience lost by dying that a soul healer gives back.
    pub exp_recoverable: u64,
    /// Experience gained since entering the world (sum of the bar's rises, level-ups included).
    pub exp_gained: u64,
    pub dead: bool,
    /// Dead, we may rise where we fell, by a rebirth that was on us (SM_DIE; CM_REVIVE `REBIRTH`).
    pub can_rise: bool,
    pub npcs: HashMap<u32, Npc>,
    /// Our race (0 Elyos, 1 Asmodians), from the SM_PLAYER_INFO about us.
    race: Option<u8>,
    /// Players of our race in sight, but for those we may attack (they are in `npcs`).
    pub friends: HashMap<u32, Friend>,
    /// Casts under way by others than our side, by caster; ask `enemy_casts_now`, a cast that was
    /// broken off can still be in here.
    pub enemy_casts: HashMap<u32, EnemyCast>,
    pub target: Option<u32>,
    /// Corpse whose drop list is open, with the items still to take (those that need no
    /// confirmation).
    pub open_loot: Option<(u32, Vec<aion_proto::game::sm::LootItem>)>,
    /// Corpses whose drop list was already handled (most recent last).
    pub loot_taken: Vec<u32>,
    /// Set when the server moved us (spawn/teleport); the bot must send CM_LEVEL_READY again
    /// for SM_PLAYER_SPAWN.
    pub respawned: bool,
    /// Where SM_PLAYER_SPAWN put us, until the SM_PLAYER_INFO about us that answers our
    /// CM_LEVEL_READY: that one is no same-map teleport (TODO 34.11).
    spawn_info_due: Option<Position>,
    /// Quests in progress (status START, REWARD or LOCKED).
    pub quests: HashMap<u32, QuestEntry>,
    /// Completed quests and how often.
    pub completed: HashMap<u32, u8>,
    /// Quests the server said can't be repeated yet, and until when at least (`can_take_again`):
    /// from the list at login (`None`: we don't know), or completed since.
    pub repeat_wait: HashMap<u32, Option<std::time::Instant>>,
    /// Quests startable on this map `(id, level reached)` (SM_NEARBY_QUESTS).
    pub nearby_quests: Vec<(u32, bool)>,
    /// The map `nearby_quests` was sent for (`None` after a map change until the new list comes).
    pub nearby_quests_map: Option<u32>,
    /// Last SM_DIALOG_WINDOW, if a window is open.
    pub dialog: Option<Dialog>,
    /// Inventory: object id → (item id, count).
    pub inventory: HashMap<u32, (u32, u64)>,
    /// The character warehouse, as `inventory`: the server sends all of it at login and every
    /// change after that, so nothing has to be remembered between sessions.
    pub warehouse: HashMap<u32, (u32, u64)>,
    /// Its slots (24, and 8 per expansion); 0 until the server says.
    pub warehouse_slots: usize,
    /// Soul-bound / identified state of equipment in the inventory or worn.
    pub item_states: HashMap<u32, ItemState>,
    /// Gatherables and static objects in sight: object id → (template id, position).
    pub gatherables: HashMap<u32, (u32, Position)>,
    /// Doors of this map seen so far: static id → open. Kept when they go out of sight (their
    /// last state is the best guess), dropped with the map.
    pub doors: HashMap<u32, bool>,
    /// Flight time left and maximum, in seconds of flight (SM_FLY_TIME).
    pub fp: u32,
    pub max_fp: u32,
    /// Flying (own SM_EMOTION FLY until LAND), and the speed the server gave with it.
    pub flying: bool,
    pub fly_speed: Option<f32>,
    /// Our movement speed on the ground (and gliding) as the server last gave it, slows such as soul
    /// sickness included: first in our own SM_PLAYER_INFO, then every own SM_EMOTION carries the speed of
    /// the current movement mode, and CHANGE_SPEED (35) comes whenever it changes
    /// (`PlayerGameStats.updateSpeedInfo`). 0: we can't move at all.
    pub ground_speed: Option<f32>,
    /// On a flight transport or windstream (own START_FLYTELEPORT until LAND_FLYTELEPORT): the
    /// emotions in between carry its speed, not ours.
    pub on_transport: bool,
    /// Sitting (own SIT until STAND, death or a revive): the server's resting state.
    pub resting: bool,
    pub group: Option<Group>,
    /// Own HP lost recently (for "who is tanking").
    pub damage: Vec<(Instant, u32)>,
    /// The NPC (or enemy player) that last hit us, and when.
    pub attacked_by: Option<(u32, Instant)>,
    /// NPCs whose target is us (SM_LOOKATOBJECT), since when: aggro seen before the first hit.
    pub targeted_by: HashMap<u32, Instant>,
    /// Obelisk bind point `(map, position)`: where CM_REVIVE BIND_POINT brings us.
    pub bind_point: Option<(u32, Position)>,
    /// Kisks of our race seen (and the one we are bound to), by object id (SM_KISK_UPDATE).
    pub kisks: HashMap<u32, KiskInfo>,
    /// The kisk we are bound to, until it is destroyed, used up or its time is over.
    pub kisk: Option<BoundKisk>,
    /// SM_DIE: seconds left of the kisk we may revive at (0: none).
    pub kisk_revive: u32,
    /// When the fortresses take on their `next_state` (SM_FORTRESS_STATUS); `None` until the first one
    /// after login.
    pub next_siege_state_at: Option<Instant>,
    /// Fortresses, artifacts and outposts by location id: owner, under siege (SM_SIEGE_LOCATION_INFO
    /// at login and after captures, SM_SIEGE_LOCATION_STATE when sieges start or end).
    pub sieges: HashMap<u32, SiegeLoc>,
    /// SM_PRICES: (prices %, modifier %, taxes %) services are charged at (`service_price`).
    pub prices: Option<(u8, u8, u8)>,
    /// Equipped items: object id → slot mask.
    pub equipped: HashMap<u32, u64>,
    /// Every skill we know (SM_SKILL_LIST), passives included (masteries decide what we may equip).
    pub known_skills: std::collections::HashSet<u16>,
    /// Skill id → its level (SM_SKILL_LIST): gathering skills (30002 essencetapping, 30003
    /// aethertapping, …) count up to the hundreds.
    pub skill_levels: HashMap<u16, u16>,
    /// Recipes we know: SM_RECIPE_LIST (asked for with CM_RECIPE_LIST), SM_LEARN_RECIPE, SM_RECIPE_DELETE.
    pub recipes: std::collections::HashSet<u32>,
    /// Instance entries used and their cooldowns (SM_INSTANCE_INFO): player (we and team members
    /// the server told us about) → cooldown id (`instance_cooltimes.xml`) → state.
    pub instance_entries: HashMap<u32, HashMap<u32, InstanceEntryState>>,
    /// Our own buffs and debuffs (SM_ABNORMAL_STATE), with when each ends (`None`: no end shown).
    pub effects: Vec<Effect>,
    /// The `AbnormalState` bit set from the last SM_ABNORMAL_STATE (stun, root, sleep, …).
    pub abnormals: u64,
    /// Our toggles that are on (mantras, the mech), as SM_SKILL_ACTIVATION tells; none after a death.
    pub toggles: std::collections::HashSet<u16>,
    /// Others' mantras (SM_MANTRA_EFFECT): (whose, the aura's effect) → when it last worked.
    mantras: HashMap<(u32, u16), Instant>,
    /// Our summon (a Spiritmaster's spirit), from SM_SUMMON_PANEL until SM_SUMMON_OWNER_REMOVE.
    pub summon: Option<OwnSummon>,
}

/// STR_BINDSTONE_IS_DESTROYED / _IS_REMOVED: the kisk we are bound to was destroyed, or is used up or
/// its time over.
const KISK_DESTROYED: u32 = 1300802;
const KISK_REMOVED: u32 = 1300803;

/// A kisk as the last SM_KISK_UPDATE had it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KiskInfo {
    pub creator: u32,
    /// `KiskUpdate::use_mask`.
    pub use_mask: u32,
    pub members: u32,
    pub max_members: u32,
    pub revives: u32,
    pub expires: Instant,
}

impl KiskInfo {
    fn new(k: &aion_proto::game::sm::KiskUpdate, now: Instant) -> Self {
        Self { creator: k.creator, use_mask: k.use_mask, members: k.members, max_members: k.max_members, revives: k.revives, expires: now + Duration::from_secs(k.seconds as u64) }
    }

    pub fn stands(&self, now: Instant) -> bool {
        self.revives > 0 && now < self.expires
    }
}

/// The kisk we are bound to (SM_BIND_POINT_INFO kind 4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundKisk {
    pub object_id: u32,
    pub map: u32,
    pub position: Position,
}

/// Our summon. It is also in `npcs` (SM_NPC_INFO with us as the creator) while in sight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnSummon {
    pub object_id: u32,
    /// Its NPC template (0 until its SM_NPC_INFO came).
    pub npc_id: u32,
    pub level: u16,
    pub hp: u32,
    pub max_hp: u32,
}

impl OwnSummon {
    pub fn hp_percent(&self) -> u32 {
        if self.max_hp == 0 {
            100
        } else {
            (self.hp as u64 * 100 / self.max_hp as u64) as u32
        }
    }
}

/// `AbnormalState.DISEASE`: no heal of HP works, spell or potion (`CreatureLifeStats.increaseHp`).
/// (2026-12-28: 571 cast five in vain in its last fight.)
pub const DISEASE: u32 = 1 << 7;

/// One of our own effects (SM_ABNORMAL_STATE).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effect {
    pub skill: u16,
    pub level: u8,
    /// Who cast it.
    pub effector: u32,
    /// `effect_slot`: BUFF, DEBUFF, CHANT, …
    pub slot: u8,
    pub ends: Option<Instant>,
}

impl Effect {
    /// A debuff (the DEBUFF slot; soul sickness, SPEC2, counts too).
    pub fn is_debuff(&self) -> bool {
        matches!(self.slot, effect_slot::DEBUFF | effect_slot::SPEC2)
    }

    pub fn left(&self, now: Instant) -> Option<Duration> {
        self.ends.map(|e| e.saturating_duration_since(now))
    }
}

/// SM_ABNORMAL_STATE as the client applies it (`SM_ABNORMAL_STATE_Handler` 0x1036e030): the effects
/// in the slots of `slots` (`1 << slot`) go, then the packet's are added.
fn apply_effects(effects: &mut Vec<Effect>, slots: u8, new: &[AbnormalEffect], now: Instant) {
    effects.retain(|e| e.slot >= 8 || slots & (1 << e.slot) == 0);
    effects.extend(new.iter().map(|e| Effect {
        skill: e.skill,
        level: e.level,
        effector: e.effector,
        slot: e.slot,
        ends: (e.remaining_ms as i32 > 0).then(|| now + Duration::from_millis(e.remaining_ms as u64)),
    }));
}

/// One instance's entry count of a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceEntryState {
    /// When the count resets; `None`: no cooldown running.
    pub reset_at: Option<Instant>,
    pub used: u32,
    /// Entries allowed until the reset (0 = no limit).
    pub max: u32,
}

impl InstanceEntryState {
    /// How long the instance stays shut for the player: every entry is used and the reset is
    /// still ahead (`PortalCooldownList.isPortalUseDisabled`). Coming back into the group's own
    /// instance is not an entry.
    pub fn blocked_for(&self, now: Instant) -> Option<Duration> {
        let left = self.reset_at?.checked_duration_since(now).filter(|d| !d.is_zero())?;
        (self.max > 0 && self.used >= self.max).then_some(left)
    }
}

/// An open NPC dialog page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialog {
    pub object_id: u32,
    pub page: u16,
    pub quest_id: u32,
}

/// Something the bot may want to react to, produced while applying a packet.
#[derive(Debug, Clone, PartialEq)]
pub enum WorldEvent {
    /// An NPC turned on us (SM_LOOKATOBJECT with us as its target).
    TargetedBy(u32),
    NpcDied(u32),
    /// Our summon is out (SM_SUMMON_PANEL).
    SummonUp(u32),
    /// Our summon is gone (SM_SUMMON_OWNER_REMOVE, or we changed maps).
    SummonGone(u32),
    /// A spirit command queued a skill for our summon (SM_SUMMON_USESKILL): carry it out.
    SummonOrder { summon: u32, skill: u16, level: u8, target: u32 },
    NpcRemoved(u32),
    LootAvailable(u32),
    LootListOpened(u32),
    /// A roll or bid for a drop opened (SM_GROUP_LOOT with no player): answer with CM_GROUP_LOOT
    /// within 17 s (roll) or 32 s (bid), else the server takes it as a pass.
    RollOffered(GroupLoot),
    /// A roll or bid ended: we won the item (the server puts it in the cube, or leaves it on the
    /// corpse for us when the cube is full), someone else did, or everyone passed (the item is
    /// free for all on the corpse again).
    RollEnded { corpse: u32, item_id: u32, won: bool, passed: bool },
    IDied,
    Respawned,
    /// Someone cast a resurrection on us (SM_RESURRECT): answer CM_REVIVE `SKILL` to take it.
    ResurrectOffered { by: String },
    /// Alive again where we died (SM_EMOTION RESURRECT): a skill resurrection we took. A revive at
    /// the bind point sends it too, then the teleport (`Respawned`).
    Resurrected,
    AttackRejected(u8),
    HpChanged,
    /// A quest was added, advanced, completed or abandoned.
    /// With what we had of it before, if anything (`World::quests` holds the new entry by then).
    QuestChanged(QuestEntry, Option<QuestEntry>),
    /// A group member offers us a quest (SM_QUEST_ACTION type 5).
    QuestShareOffer { quest: u32, sharer: u32 },
    /// SM_DIALOG_WINDOW (page 0 = closed).
    DialogPage(Dialog),
    /// Own use bar on an object started (`Some(ms)`) or ended/cancelled (`None`).
    UseBar { target: u32, time_ms: Option<u32> },
    /// The server started a teleport with an animation (answer CM_TELEPORT_ANIMATION_DONE).
    TeleportStarted,
    /// A teleporter's destination map is open.
    TeleportMap { npc: u32 },
    /// SM_WINDSTREAM.
    Windstream { state: u32, success: bool },
    /// Own gathering progress (SM_GATHER_UPDATE action).
    Gather(u8),
    /// Own crafting progress (SM_CRAFT_UPDATE action).
    Craft(u8),
    /// Own item use cast started (`Some(ms)`) or done.
    ItemUse { item_id: u32, cast_ms: u32 },
    /// Any other yes/no question (e.g. 160012: bind at this obelisk for `params[0]` kinah).
    Question { code: u32, sender_id: u32 },
    /// The obelisk bind point changed.
    BindPointChanged,
    /// We are bound to this kisk now.
    KiskBound(u32),
    /// SM_KISK_UPDATE of a kisk that stands.
    KiskUpdated(u32),
    /// A kisk is gone (destroyed, used up, its time over).
    KiskGone(u32),
    /// A siege location's owner or siege state changed (after the full list at login).
    SiegeChanged(u32),
    /// Someone invites us to a group (answer with CM_QUESTION_RESPONSE `code`, `sender_id`).
    GroupInvite { inviter: String, code: u32, sender_id: u32 },
    /// Someone asks us into their legion (SM_QUESTION_WINDOW `LEGION_INVITE`: legion name,
    /// legion level, inviter): answer with CM_QUESTION_RESPONSE.
    LegionInvite { legion: String, inviter: String, sender_id: u32 },
    /// Joined, left, or the members or leader changed.
    GroupChanged,
    Recruitments(Vec<Recruitment>),
    Applications(Vec<Application>),
    /// The server confirmed our take-off (SM_EMOTION FLY).
    TookOff,
    /// We landed: answer to CM_EMOTION LAND, or the server ended the flight.
    Landed,
    /// A cutscene started; moves are ignored until CM_PLAY_MOVIE_END is sent.
    MovieStarted(aion_proto::game::sm::PlayMovie),
}

/// `AbnormalState` bits the retail client doesn't walk with (0x10280210): `HARD_CC`, which keeps us where
/// we are, and fear and confusion, where the server walks us about. (Not sanctuary: it walks on.)
pub const HELD: u64 = 1 << 2 | 1 << 3 | 1 << 4 | 1 << 6 | 1 << 9 | 1 << 11 | 1 << 12 | 1 << 13 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 19 | 1 << 22 | 1 << 25 | 1 << 26;
/// Those of them the client sends no CM_MOVE at all in, not even a stop (0x1001c807, 0x10069ae0): charmed,
/// thrown, pulled, spun, feared, confused. The server knows where we are then.
const CARRIED: u64 = 1 << 6 | 1 << 9 | 1 << 11 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 19 | 1 << 22;
/// What nobody glides with: held, a snare, no flying (client, 0x10280820), or moved back (server, `CANT_GLIDE`).
const NO_GLIDE: u64 = HELD | 1 << 17 | 1 << 23 | 1 << 24;
/// The server refuses to let anyone glide at this speed or less (`FlyController.MIN_GLIDE_SPEED`).
const MIN_GLIDE_SPEED: f32 = 5.999;

/// Someone's mantra counts as on for this long after SM_MANTRA_EFFECT, which comes every 6.5 s
/// (one missed is no sign that it went off).
const MANTRA_SEEN: Duration = Duration::from_millis(14_000);

impl World {
    /// Whether the mantra with this aura effect of a player in sight is on (ours: see `toggles`).
    pub fn mantra_seen(&self, player: u32, aura: u16) -> bool {
        self.mantras.get(&(player, aura)).is_some_and(|t| t.elapsed() < MANTRA_SEEN)
    }

    /// Held where we are, or walked about by the server: no moves of our own.
    pub fn held(&self) -> bool {
        self.abnormals & HELD != 0
    }

    /// Moved by others or by the server: not even a stop is sent.
    pub fn carried(&self) -> bool {
        self.abnormals & CARRIED != 0
    }

    /// Whether our speed and what is on us let us glide (`FlyController.canGlide`).
    pub fn can_glide(&self) -> bool {
        self.abnormals & NO_GLIDE == 0 && self.ground_speed.is_none_or(|v| v > MIN_GLIDE_SPEED)
    }

    /// Our speed from a packet about ourselves, by our state in it: the server sets us flying before it
    /// sends the flying speed, so that one comes before FLY (2026-12-25: taken for the ground speed).
    fn own_speed(&mut self, state: u16, speed: f32) {
        if !speed.is_finite() || speed < 0.0 {
            return;
        }
        if state & creature_state::FLYING == 0 {
            self.ground_speed = Some(speed);
        } else if !self.on_transport && state & creature_state::RESTING == 0 {
            // (a transport's speed isn't ours)
            self.fly_speed = Some(speed);
        }
    }

    pub fn new(me: u32, world_id: u32, position: Position) -> Self {
        Self { me, world_id, client_world_id: world_id, position, ..Default::default() }
    }

    /// Living enemies that target us now (`targeted_by`), the first time each did within `fresh`.
    pub fn targeting_me(&self, fresh: Duration) -> impl Iterator<Item = &Npc> + '_ {
        self.targeted_by
            .iter()
            .filter(move |(_, at)| at.elapsed() < fresh)
            .filter_map(|(id, _)| self.npcs.get(id))
            // (a soul healer or merchant looks at whom it talks to)
            .filter(|n| !n.dead && n.hp_percent > 0 && (n.info.is_attackable() || n.info.is_enemy_player()))
    }

    /// How many living NPCs are on `id`, as far as we saw within 10 s.
    pub fn foes_of(&self, id: u32) -> usize {
        self.npcs.values().filter(|n| !n.dead && n.hp_percent > 0 && n.target.is_some_and(|(t, at)| t == id && at.elapsed() < TARGET_WINDOW)).count()
    }

    /// Where someone is: we, an NPC, a friend, or a group member on this map.
    pub fn position_of(&self, id: u32) -> Option<Position> {
        if id == self.me {
            return Some(self.position);
        }
        self.npcs.get(&id).map(|n| n.position).or_else(|| self.friends.get(&id).map(|f| f.position)).or_else(|| {
            let m = self.group.as_ref()?.members.get(&id)?;
            (m.online && m.info.map_id == self.world_id).then_some(m.info.position)
        })
    }

    /// `enemy_casts` that haven't landed yet, or should have only just now.
    pub fn enemy_casts_now(&self) -> impl Iterator<Item = &EnemyCast> + '_ {
        let now = Instant::now();
        self.enemy_casts.values().filter(move |c| now < c.lands + CAST_OVERDUE)
    }

    /// We, our group, a friend, or something one of us summoned.
    fn on_our_side(&self, id: u32) -> bool {
        let player = |id: u32| id == self.me || self.friends.contains_key(&id) || self.group.as_ref().is_some_and(|g| g.members.contains_key(&id));
        player(id) || self.summon.is_some_and(|s| s.object_id == id) || self.npcs.get(&id).is_some_and(|n| n.info.creator != 0 && player(n.info.creator))
    }

    /// A skill took its caster somewhere: the server has them there now, and says so nowhere else.
    fn dashed(&mut self, id: u32, at: Position) {
        if id == self.me {
            self.position = at;
        } else if let Some(npc) = self.npcs.get_mut(&id) {
            npc.position = at;
            npc.destination = None;
        } else {
            if let Some(f) = self.friends.get_mut(&id) {
                f.position = at;
            }
            if let Some(m) = self.group.as_mut().and_then(|g| g.members.get_mut(&id)) {
                m.info.position = at;
            }
        }
    }

    /// Everything the server doesn't take back itself when it moves us.
    fn forget_sight(&mut self) {
        self.npcs.clear();
        self.friends.clear();
        self.enemy_casts.clear();
        self.gatherables.clear();
        self.targeted_by.clear();
    }

    /// Someone's HP percent (not ours) from a packet about a fight.
    fn hp_seen(&mut self, id: u32, percent: u8) {
        // (our spirit's heals come only this way, SM_SUMMON_UPDATE when it is hit: 2026-12-26 a Spiritmaster
        // healed a whole one for half an hour, with its own HP)
        if let Some(own) = self.summon.as_mut().filter(|s| s.object_id == id && s.hp_percent() != percent as u32) {
            own.hp = (own.max_hp as u64 * percent as u64 / 100) as u32;
        }
        if let Some(npc) = self.npcs.get_mut(&id) {
            npc.hp_percent = percent;
            return;
        }
        if let Some(f) = self.friends.get_mut(&id) {
            f.hp_seen(percent as u32);
        }
        if let Some(m) = self.group.as_mut().and_then(|g| g.members.get_mut(&id)) {
            m.hp_seen(percent as u32);
        }
    }

    pub fn hp_percent(&self) -> u32 {
        if self.stats.max_hp == 0 {
            100
        } else {
            self.stats.hp * 100 / self.stats.max_hp
        }
    }

    /// Quest state, `None` if not started (or abandoned).
    pub fn quest(&self, id: u32) -> Option<&QuestEntry> {
        self.quests.get(&id)
    }

    pub fn is_completed(&self, id: u32) -> bool {
        self.completed.contains_key(&id)
    }

    /// Whether the server lets us take the completed quest `id` again (`QuestState.canRepeat`): fewer
    /// than `max_repeat` times done (255: no limit) and, with a cycle of `days`, not since its last
    /// reset. The offers of this map say so for sure.
    pub fn can_take_again(&self, id: u32, max_repeat: u32, days: u8) -> bool {
        let count = self.completed.get(&id).copied().unwrap_or(0) as u32;
        if max_repeat != 255 && count >= max_repeat {
            return false;
        }
        if days == 0 || self.nearby_quests_map == Some(self.world_id) && self.nearby_quests.contains(&(id, true)) {
            return true;
        }
        match self.repeat_wait.get(&id) {
            None => true,
            Some(None) => false,
            Some(Some(done)) => done.elapsed().as_secs() >= days as u64 * 24 * 3600,
        }
    }

    /// What the server charges for a service (teleport, flight) of `base` kinah in the data:
    /// SM_PRICES's percentages (sent on entering the world), rounded down after each like the
    /// server does; the data price before it came.
    pub fn service_price(&self, base: u64) -> u64 {
        let (p, m, t) = self.prices.map_or((100, 100, 100), |(p, m, t)| (p as u64, m as u64, t as u64));
        base * p / 100 * m / 100 * t / 100
    }

    /// The kisk we are bound to is gone, or `id`.
    fn kisk_gone(&mut self, id: Option<u32>) -> Option<WorldEvent> {
        let id = id.or(self.kisk.map(|k| k.object_id))?;
        self.kisks.remove(&id);
        if self.kisk.is_some_and(|k| k.object_id == id) {
            self.kisk = None;
        }
        Some(WorldEvent::KiskGone(id))
    }

    /// The kisk we are bound to, when it still stands with revives left, as far as we know.
    pub fn bound_kisk(&self) -> Option<(BoundKisk, KiskInfo)> {
        let k = self.kisk?;
        let info = self.kisks.get(&k.object_id).copied()?;
        info.stands(Instant::now()).then_some((k, info))
    }

    pub fn item_count(&self, item_id: u32) -> u64 {
        self.inventory.values().filter(|(id, _)| *id == item_id).map(|(_, n)| n).sum()
    }

    /// How long an instance (by its cooldown id) stays shut for a player, as far as the server
    /// told us: ourselves always (the full list comes at login), team members once they entered
    /// something or we asked (CM_INSTANCE_INFO). `None`: open, or not known.
    pub fn entry_blocked(&self, player: u32, cooltime_id: u32) -> Option<Duration> {
        self.instance_entries.get(&player)?.get(&cooltime_id)?.blocked_for(Instant::now())
    }

    /// `entry_blocked` for ourselves.
    pub fn my_entry_blocked(&self, cooltime_id: u32) -> Option<Duration> {
        self.entry_blocked(self.me, cooltime_id)
    }

    pub fn is_leader(&self) -> bool {
        self.group.as_ref().is_some_and(|g| g.leader == self.me)
    }

    /// Whether a member is on our map, in the same copy of it.
    pub fn is_here(&self, m: &GroupMember) -> bool {
        m.map_id == self.world_id && m.copy == self.client_world_id
    }

    fn took_damage(&mut self, new_hp: u32) {
        if new_hp < self.stats.hp {
            self.damage.push((Instant::now(), self.stats.hp - new_hp));
            self.damage.retain(|(t, _)| t.elapsed() < DAMAGE_WINDOW);
        }
    }

    /// Whether we lost HP within `d` (whoever or whatever did it: spells, damage over time).
    pub fn damaged_within(&self, d: Duration) -> bool {
        self.damage.iter().any(|(t, _)| t.elapsed() < d)
    }

    /// Own HP lost in the last 10 s.
    pub fn recent_damage(&self) -> u32 {
        self.damage.iter().filter(|(t, _)| t.elapsed() < DAMAGE_WINDOW).map(|(_, d)| d).sum()
    }

    /// Who attacks what among the group, from SM_ATTACK / SM_CASTSPELL_RESULT.
    fn track_fights(&mut self, attacker: u32, target: u32) {
        let now = Instant::now();
        let target_is_npc = self.npcs.contains_key(&target);
        let attacker_is_npc = self.npcs.contains_key(&attacker);
        if attacker_is_npc && target == self.me {
            self.attacked_by = Some((attacker, now));
        }
        if target_is_npc {
            if let Some(f) = self.friends.get_mut(&attacker) {
                f.last_fight = Some(now);
            }
        }
        if attacker_is_npc {
            if let Some(f) = self.friends.get_mut(&target) {
                f.last_fight = Some(now);
                f.attacked_by = Some((attacker, now));
            }
        }
        let Some(g) = self.group.as_mut() else { return };
        if target_is_npc {
            if let Some(m) = g.members.get_mut(&attacker) {
                m.target = Some((target, now));
            }
        }
        if attacker_is_npc {
            if let Some(m) = g.members.get_mut(&target) {
                m.attacked_by = Some((attacker, now));
            }
        }
    }

    fn apply_group(&mut self, packet: &ServerPacket) -> Option<WorldEvent> {
        match packet {
            ServerPacket::GroupInfo { group_id, leader_id, alliance } => {
                match self.group.as_mut() {
                    Some(g) if g.id == *group_id => g.leader = *leader_id,
                    // (a group taken into an alliance: the server takes us out of the group
                    // first, SM_LEAVE_GROUP_MEMBER, so this is a new party either way)
                    _ => self.group = Some(Group { id: *group_id, leader: *leader_id, alliance: *alliance, members: HashMap::new() }),
                }
                Some(WorldEvent::GroupChanged)
            }
            ServerPacket::GroupMemberInfo(m) if m.object_id != self.me => {
                // not in a group: a late update after SM_LEAVE_GROUP_MEMBER must not bring it back
                // with no leader (joining and logging in start with SM_GROUP_INFO)
                let g = self.group.as_mut()?;
                // about another group the server still counts us in (it makes one per invite answered
                // at the same moment): not our members. (An alliance's carry their sub-group's id.)
                if !g.alliance && m.group_id != g.id {
                    return None;
                }
                if m.event == group_event::LEAVE {
                    g.members.remove(&m.object_id);
                    self.instance_entries.remove(&m.object_id);
                    return Some(WorldEvent::GroupChanged);
                }
                let new = !g.members.contains_key(&m.object_id);
                let entry = g.members.entry(m.object_id).or_insert_with(|| Member {
                    info: m.clone(),
                    online: true,
                    damage: Vec::new(),
                    target: None,
                    attacked_by: None,
                });
                // (one who goes offline is sent with 0 of 0: no damage)
                if m.max_hp > 0 && m.hp < entry.info.hp && entry.info.map_id == m.map_id {
                    entry.damage.push((Instant::now(), entry.info.hp - m.hp));
                    entry.damage.retain(|(t, _)| t.elapsed() < DAMAGE_WINDOW);
                }
                let name = entry.info.name.take();
                entry.info = m.clone();
                if entry.info.name.is_none() {
                    entry.info.name = name;
                }
                // (0 max HP: offline, whatever the event: an offline member is sent when somebody
                // joins and when the alliance's groups change)
                entry.online = m.event != group_event::DISCONNECTED && m.max_hp > 0;
                if let Some(f) = self.friends.get_mut(&m.object_id).filter(|_| m.max_hp > 0) {
                    f.max_hp = m.max_hp;
                    f.hp_seen((m.hp as u64 * 100 / m.max_hp as u64) as u32);
                }
                new.then_some(WorldEvent::GroupChanged)
            }
            ServerPacket::LeftGroup => {
                self.group = None;
                let me = self.me;
                self.instance_entries.retain(|player, _| *player == me);
                Some(WorldEvent::GroupChanged)
            }
            ServerPacket::QuestionWindow { code: code @ (GROUP_INVITE | ALLIANCE_INVITE), params, sender_id } => {
                Some(WorldEvent::GroupInvite { inviter: params.first().cloned().unwrap_or_default(), code: *code, sender_id: *sender_id })
            }
            ServerPacket::QuestionWindow { code: LEGION_INVITE, params, sender_id } => Some(WorldEvent::LegionInvite {
                legion: params.first().cloned().unwrap_or_default(),
                inviter: params.get(2).cloned().unwrap_or_default(),
                sender_id: *sender_id,
            }),
            ServerPacket::QuestionWindow { code, sender_id, .. } => Some(WorldEvent::Question { code: *code, sender_id: *sender_id }),
            ServerPacket::BindPoint { kind: 4, map_id, position, kisk } => {
                if *kisk == 0 {
                    return self.kisk_gone(None);
                }
                let new = BoundKisk { object_id: *kisk, map: *map_id, position: *position };
                // (sent again when one goes whose time is over: `KiskService.removeKisk`)
                (self.kisk.replace(new) != Some(new)).then_some(WorldEvent::KiskBound(*kisk))
            }
            ServerPacket::KiskUpdate(k) => {
                if k.revives == 0 || k.seconds == 0 {
                    return self.kisk_gone(Some(k.object_id));
                }
                self.kisks.insert(k.object_id, KiskInfo::new(k, Instant::now()));
                Some(WorldEvent::KiskUpdated(k.object_id))
            }
            // (to those bound to it)
            ServerPacket::SystemMessage { msg_id: KISK_DESTROYED | KISK_REMOVED, .. } => self.kisk_gone(None),
            ServerPacket::BindPoint { kind: 0, map_id, position, .. } => {
                let new = Some((*map_id, *position));
                let changed = self.bind_point.is_some() && self.bind_point != new;
                self.bind_point = new;
                changed.then_some(WorldEvent::BindPointChanged)
            }
            ServerPacket::Recruitments(list) => Some(WorldEvent::Recruitments(list.clone())),
            ServerPacket::Applications(list) => Some(WorldEvent::Applications(list.clone())),
            ServerPacket::Attack { attacker, target, .. } => {
                self.track_fights(*attacker, *target);
                None
            }
            ServerPacket::CastSpellResult { effector, target: Some(target), .. } => {
                self.track_fights(*effector, *target);
                None
            }
            _ => None,
        }
    }

    pub fn apply(&mut self, packet: &ServerPacket) -> Option<WorldEvent> {
        if let Some(ev) = self.apply_group(packet) {
            return Some(ev);
        }
        // a monster that starts to walk, run or fight tells its new speed (`position_now`)
        if let ServerPacket::Emotion { sender, speed, emotion: e, .. } = packet {
            if let Some(npc) = self.npcs.get_mut(sender).filter(|n| *e != emotion::DIE && *speed > 0.0 && n.info.speed != *speed) {
                let at = npc.position_now();
                npc.position = at;
                npc.moved = Instant::now();
                npc.info.speed = *speed;
            }
        }
        if let ServerPacket::Emotion { sender, emotion: e, state, speed, .. } = packet {
            // (not DIE: the state is a dead one's)
            if *sender == self.me && *e != emotion::DIE {
                self.own_speed(*state, *speed);
            }
        }
        match packet {
            ServerPacket::QuestList { quests } => {
                for q in quests {
                    self.quests.insert(q.quest_id, *q);
                }
            }
            ServerPacket::QuestCompletedList { replace, quests } => {
                if *replace {
                    self.completed.clear();
                    self.repeat_wait.clear();
                }
                for &(id, count, again) in quests {
                    self.completed.insert(id, count.max(1));
                    if !again {
                        self.repeat_wait.insert(id, None);
                    }
                    // (a repeat in progress is in both lists)
                    if !self.quests.get(&id).is_some_and(|q| matches!(q.status, quest_status::START | quest_status::REWARD)) {
                        self.quests.remove(&id);
                    }
                }
            }
            ServerPacket::QuestAction { kind: 1 | 2, quest } => {
                let before = if quest.status == quest_status::COMPLETE {
                    let count = self.completed.entry(quest.quest_id).or_insert(0);
                    *count = count.saturating_add(1);
                    self.repeat_wait.insert(quest.quest_id, Some(std::time::Instant::now()));
                    self.quests.remove(&quest.quest_id)
                } else {
                    self.quests.insert(quest.quest_id, *quest)
                };
                return Some(WorldEvent::QuestChanged(*quest, before));
            }
            ServerPacket::QuestShareOffer { quest_id, sharer, .. } => return Some(WorldEvent::QuestShareOffer { quest: *quest_id, sharer: *sharer }),
            ServerPacket::QuestAction { kind: 3, quest } => {
                let before = self.quests.remove(&quest.quest_id);
                return Some(WorldEvent::QuestChanged(*quest, before));
            }
            ServerPacket::NearbyQuests { quests } => {
                self.nearby_quests = quests.clone();
                self.nearby_quests_map = Some(self.world_id);
            }
            ServerPacket::DialogWindow { object_id, page, quest_id } => {
                let d = Dialog { object_id: *object_id, page: *page, quest_id: *quest_id };
                self.dialog = (*page != 0).then_some(d);
                return Some(WorldEvent::DialogPage(d));
            }
            ServerPacket::InventoryItems { replace, items } => {
                if *replace {
                    self.inventory.clear();
                    self.equipped.clear();
                    self.item_states.clear();
                }
                for i in items {
                    self.inventory.insert(i.object_id, (i.item_id, i.count));
                    if let Some(st) = i.state {
                        self.item_states.insert(i.object_id, st);
                    }
                    if i.equipped != 0 {
                        self.equipped.insert(i.object_id, i.equipped);
                    } else {
                        self.equipped.remove(&i.object_id);
                    }
                }
            }
            ServerPacket::InventoryUpdate { object_id, count, equipped, state } => {
                if let (Some(entry), Some(count)) = (self.inventory.get_mut(object_id), count) {
                    entry.1 = *count;
                }
                if let Some(st) = state {
                    self.item_states.insert(*object_id, *st);
                }
                match equipped {
                    Some(0) => {
                        self.equipped.remove(object_id);
                    }
                    Some(slot) => {
                        self.equipped.insert(*object_id, *slot);
                    }
                    None => {}
                }
            }
            ServerPacket::WarehouseItems { replace, expansions, items } => {
                if *replace {
                    self.warehouse.clear();
                }
                if let Some(n) = expansions {
                    self.warehouse_slots = 24 + 8 * *n as usize;
                }
                self.warehouse.extend(items.iter().map(|i| (i.object_id, (i.item_id, i.count))));
            }
            ServerPacket::WarehouseUpdate { object_id, count } => {
                if let (Some(entry), Some(count)) = (self.warehouse.get_mut(object_id), count) {
                    entry.1 = *count;
                }
            }
            ServerPacket::WarehouseDelete { object_id } => {
                self.warehouse.remove(object_id);
            }
            ServerPacket::DeleteItem { object_id } => {
                self.inventory.remove(object_id);
                self.item_states.remove(object_id);
                self.equipped.remove(object_id);
            }
            ServerPacket::SkillList { skills } => {
                self.known_skills.extend(skills.iter().map(|(id, _)| *id));
                self.skill_levels.extend(skills.iter().copied());
            }
            ServerPacket::SkillRemove { skill_id, .. } => {
                self.known_skills.remove(skill_id);
                self.skill_levels.remove(skill_id);
            }
            ServerPacket::TeleportLoc { .. } => return Some(WorldEvent::TeleportStarted),
            ServerPacket::TeleportMap { npc, .. } => return Some(WorldEvent::TeleportMap { npc: *npc }),
            ServerPacket::Windstream { state, success } => return Some(WorldEvent::Windstream { state: *state, success: *success }),
            ServerPacket::GatherableInfo { object_id, static_id, template_id, state, position } => {
                match *state {
                    door_state::OPEN => drop(self.doors.insert(*static_id, true)),
                    door_state::CLOSED => drop(self.doors.insert(*static_id, false)),
                    _ => drop(self.gatherables.insert(*object_id, (*template_id, *position))),
                }
            }
            ServerPacket::Emotion { sender, emotion: emotion::OPEN_DOOR, .. } => drop(self.doors.insert(*sender, true)),
            ServerPacket::Emotion { sender, emotion: emotion::CLOSE_DOOR, .. } => drop(self.doors.insert(*sender, false)),
            ServerPacket::GatherUpdate { action, .. } => return Some(WorldEvent::Gather(*action)),
            ServerPacket::CraftUpdate { action, .. } => return Some(WorldEvent::Craft(*action)),
            ServerPacket::RecipeList { recipes } => self.recipes = recipes.iter().copied().collect(),
            ServerPacket::LearnRecipe { recipe } => {
                self.recipes.insert(*recipe);
            }
            ServerPacket::RecipeDelete { recipe } => {
                self.recipes.remove(recipe);
            }
            ServerPacket::ItemUsageAnimation { player, item_id, cast_ms } if *player == self.me => {
                return Some(WorldEvent::ItemUse { item_id: *item_id, cast_ms: *cast_ms });
            }
            ServerPacket::PlayerInfo { object_id, position, details } if *object_id == self.me => {
                if let Some(d) = details {
                    self.race = Some(d.race);
                    self.friends.retain(|_, f| f.race == d.race);
                }
                // (a dead player can be moved too: `teleportDeadTo`, TODO 34.20)
                if let Some(d) = details {
                    self.dead = d.dead();
                    if let Some(speed) = d.speed.filter(|_| !d.dead()) {
                        self.own_speed(d.state, speed);
                    }
                }
                // the answer to CM_LEVEL_READY after a spawn, where the spawn put us: not a move
                if self.spawn_info_due.take().is_some_and(|at| at.distance(position) < 2.0) {
                    self.position = Position { heading: self.position.heading, ..*position };
                    return None;
                }
                // moved on the same map (bind point revive, teleport): no map load, no CM_LEVEL_READY.
                // The server forgets what we saw without telling us (`PlayerController.notSee`: no
                // SM_DELETE while we aren't spawned) and sends what is in sight now after this packet:
                // kept, a guard that died meanwhile looked alive for good (2026-12-24, 1132 and 1141).
                // (in place, as for a class change, nothing is sent again)
                if self.position.distance(position) > MOVED_AWAY {
                    self.forget_sight();
                }
                self.position = Position { heading: self.position.heading, ..*position };
                self.target = None;
                self.dialog = None;
                return Some(WorldEvent::Respawned);
            }
            ServerPacket::UseObject { player, target, time_ms, action } if *player == self.me => {
                return Some(WorldEvent::UseBar { target: *target, time_ms: (*action == 1).then_some(*time_ms) });
            }
            // a player of the other race we may attack: kept among the monsters, so a fight with
            // one works like any other (it is fought back only, never picked as a target); its
            // level is 0 when the packet's tail didn't check out
            ServerPacket::PlayerInfo { object_id, position, details: Some(d) } => {
                if d.enemy {
                    self.friends.remove(object_id);
                    let info = NpcInfo { object_id: *object_id, template_id: 0, creature_type: 0, state: d.state, position: *position, hp_percent: d.hp_percent, max_hp: 0, level: d.level, player: true, creator: 0, speed: 0.0, attack_speed: 0 };
                    let dead = d.dead() || d.hp_percent == 0;
                    self.npcs.insert(*object_id, Npc { info, position: *position, destination: None, hp_percent: d.hp_percent, dead, lootable: false, abnormals: 0, effects: Vec::new(), target: None, moved: Instant::now(), seen: Instant::now() });
                    return None;
                }
                if self.npcs.get(object_id).is_some_and(|n| n.info.player) {
                    // (no longer an enemy: a duel over, a zone left)
                    self.npcs.remove(object_id);
                }
                if self.race.is_some_and(|r| r != d.race) {
                    return None;
                }
                // sent again for one we know (a class change, a new look): the rest stays, its
                // effects above all, which don't come again
                let old = self.friends.remove(object_id);
                let (max_hp, effects, abnormals, last_fight, attacked_by, damage) = old.map_or_else(Default::default, |f| (f.max_hp, f.effects, f.abnormals, f.last_fight, f.attacked_by, f.damage));
                let friend = Friend {
                    object_id: *object_id,
                    name: d.name.clone(),
                    race: d.race,
                    class_id: d.class_id as u32,
                    level: d.level,
                    position: *position,
                    hp_percent: d.hp_percent as u32,
                    max_hp,
                    dead: d.dead(),
                    flying: is_flying(d.state),
                    resting: is_resting(d.state),
                    effects,
                    abnormals,
                    seen: Instant::now(),
                    last_fight,
                    attacked_by,
                    damage,
                };
                self.friends.insert(*object_id, friend);
            }
            ServerPacket::NpcInfo(info) => {
                if info.creator == self.me && self.me != 0 {
                    if let Some(own) = self.summon.as_mut().filter(|s| s.object_id == info.object_id) {
                        own.npc_id = info.template_id;
                    }
                }
                self.npcs.insert(
                    info.object_id,
                    Npc {
                        info: info.clone(),
                        position: info.position,
                        destination: None,
                        hp_percent: info.hp_percent,
                        dead: info.hp_percent == 0,
                        lootable: false,
                        abnormals: 0,
                        effects: Vec::new(),
                        target: None,
                        seen: Instant::now(),
                        moved: Instant::now(),
                    },
                );
            }
            ServerPacket::Delete { object_id, .. } => {
                self.npcs.remove(object_id);
                self.friends.remove(object_id);
                self.enemy_casts.remove(object_id);
                self.gatherables.remove(object_id);
                if self.target == Some(*object_id) {
                    self.target = None;
                }
                return Some(WorldEvent::NpcRemoved(*object_id));
            }
            ServerPacket::Move { object_id, position, destination, .. } => {
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    // (for `position_now`)
                    npc.moved = Instant::now();
                    npc.position = *position;
                    npc.destination = *destination;
                } else if let Some(f) = self.friends.get_mut(object_id) {
                    f.position = *position;
                } else if *object_id == self.me {
                    // (fear and confusion: the server walks us about, and ignores our own moves)
                    self.position = *position;
                }
            }
            // (pulled, knocked down or back; ours too: the server has us there now)
            ServerPacket::ForcedMove { target, position, .. } => {
                let moved = |old: Position| Position { heading: old.heading, ..*position };
                if *target == self.me {
                    self.position = moved(self.position);
                } else if let Some(npc) = self.npcs.get_mut(target) {
                    npc.position = moved(npc.position);
                    npc.destination = None;
                } else {
                    if let Some(f) = self.friends.get_mut(target) {
                        f.position = moved(f.position);
                    }
                    if let Some(m) = self.group.as_mut().and_then(|g| g.members.get_mut(target)) {
                        m.info.position = moved(m.info.position);
                    }
                }
            }
            ServerPacket::CastSpell { effector, skill_id, level, target, cast_ms } if *cast_ms > 0 && !self.on_our_side(*effector) => {
                let started = Instant::now();
                self.enemy_casts.retain(|_, c| started < c.lands + CAST_OVERDUE);
                let lands = started + Duration::from_millis(*cast_ms as u64);
                self.enemy_casts.insert(*effector, EnemyCast { caster: *effector, skill_id: *skill_id, level: *level, target: *target, started, lands });
            }
            // (another skill's result isn't the end of it: a counter that went off meanwhile)
            ServerPacket::CastSpellResult { effector, skill_id, .. } | ServerPacket::SkillCancel { effector, skill_id } => {
                if self.enemy_casts.get(effector).is_some_and(|c| c.skill_id == *skill_id) {
                    self.enemy_casts.remove(effector);
                }
                if let ServerPacket::CastSpellResult { dash, moved, .. } = packet {
                    if let Some(at) = dash {
                        self.dashed(*effector, *at);
                    }
                    // (players get SM_FORCED_MOVE when it lands; 2026-12-27: a Templar pulled a monster to
                    // itself, saw it where it had been, and was "too far" 69 times)
                    for (id, at) in moved {
                        if let Some(npc) = self.npcs.get_mut(id).filter(|n| !n.info.player) {
                            npc.position = Position { heading: npc.position.heading, ..*at };
                            npc.destination = None;
                        }
                    }
                }
            }
            ServerPacket::StatsInfo(stats) if stats.object_id == self.me || self.me == 0 => {
                // (a buff that goes off at every hit sends these first, with the hit already in: Tactical
                // Retreat, 16 deaths with no damage seen before them)
                if stats.max_hp == self.stats.max_hp {
                    self.took_damage(stats.hp);
                }
                self.stats = stats.clone();
                return Some(WorldEvent::HpChanged);
            }
            ServerPacket::StatUpdateMp { mp, max_mp } => {
                self.stats.mp = *mp;
                self.stats.max_mp = *max_mp;
            }
            ServerPacket::StatUpdateDp { dp } => self.dp = *dp as u32,
            ServerPacket::StatUpdateExp { shown, recoverable, need } => {
                self.exp_recoverable = *recoverable;
                self.exp_gained += exp_gain(self.exp, (*shown, *need));
                self.exp = Some((*shown, *need));
            }
            ServerPacket::SiegeLocations { update, locs } => {
                let mut changed = None;
                for l in locs {
                    if self.sieges.insert(l.id, *l).is_some_and(|old| old != *l) || *update {
                        changed = Some(l.id);
                    }
                }
                return changed.map(WorldEvent::SiegeChanged);
            }
            ServerPacket::SiegeState { id, vulnerable } => {
                let loc = self.sieges.entry(*id).or_insert(SiegeLoc { id: *id, legion_id: 0, race: 2, vulnerable: false, can_teleport: false, next_state: 0 });
                loc.vulnerable = *vulnerable;
                return Some(WorldEvent::SiegeChanged(*id));
            }
            ServerPacket::FortressStatus { seconds, next_states } => {
                self.next_siege_state_at = Some(Instant::now() + Duration::from_secs(*seconds as u64));
                let mut changed = None;
                for (id, state) in next_states {
                    if let Some(l) = self.sieges.get_mut(id).filter(|l| l.next_state != *state) {
                        l.next_state = *state;
                        changed = Some(*id);
                    }
                }
                return changed.map(WorldEvent::SiegeChanged);
            }
            ServerPacket::FlyTime { current, max } => {
                self.fp = *current;
                self.max_fp = *max;
            }
            ServerPacket::AbnormalState { abnormals, slots, effects } => {
                self.abnormals = *abnormals;
                apply_effects(&mut self.effects, *slots, effects, Instant::now());
            }
            ServerPacket::Toggled { skill, on } => {
                if *on {
                    self.toggles.insert(*skill);
                } else {
                    self.toggles.remove(skill);
                }
            }
            // (monsters have auras too)
            ServerPacket::MantraEffect { effector, aura } if self.friends.contains_key(effector) => {
                self.mantras.retain(|_, t| t.elapsed() < MANTRA_SEEN);
                self.mantras.insert((*effector, *aura), Instant::now());
            }
            ServerPacket::CreatureState { object_id, abnormals, slots, effects } => {
                if let Some(n) = self.npcs.get_mut(object_id) {
                    n.abnormals = *abnormals;
                    apply_effects(&mut n.effects, *slots, effects, Instant::now());
                } else if let Some(f) = self.friends.get_mut(object_id) {
                    f.abnormals = *abnormals;
                    apply_effects(&mut f.effects, *slots, effects, Instant::now());
                }
            }
            ServerPacket::SummonPanel { object_id, level, hp, max_hp } => {
                let npc_id = self.npcs.get(object_id).map_or(0, |n| n.info.template_id);
                self.summon = Some(OwnSummon { object_id: *object_id, npc_id, level: *level, hp: *hp, max_hp: *max_hp });
                return Some(WorldEvent::SummonUp(*object_id));
            }
            ServerPacket::SummonUpdate { level, hp, max_hp } => {
                if let Some(own) = self.summon.as_mut() {
                    own.level = *level as u16;
                    own.hp = *hp;
                    own.max_hp = *max_hp;
                }
            }
            ServerPacket::SummonRemoved { object_id } => {
                if self.summon.is_some_and(|s| s.object_id == *object_id) {
                    self.summon = None;
                }
                return Some(WorldEvent::SummonGone(*object_id));
            }
            ServerPacket::SummonUseSkill { summon, skill, level, target } => {
                return Some(WorldEvent::SummonOrder { summon: *summon, skill: *skill, level: *level, target: *target });
            }
            ServerPacket::Emotion { sender, emotion: emotion::FLY, .. } if *sender == self.me => {
                self.flying = true;
                return Some(WorldEvent::TookOff);
            }
            ServerPacket::Emotion { sender, emotion: emotion::LAND, .. } if *sender == self.me => {
                let was = std::mem::replace(&mut self.flying, false);
                // (not the echo of our own landing)
                return was.then_some(WorldEvent::Landed);
            }
            ServerPacket::Emotion { sender, emotion: emotion::START_FLYTELEPORT, .. } if *sender == self.me => self.on_transport = true,
            // (the echo may come before a delayed landing, still at the transport's speed)
            ServerPacket::Emotion { sender, emotion: emotion::LAND_FLYTELEPORT, .. } if *sender == self.me => self.on_transport = false,
            ServerPacket::Emotion { sender, emotion: emotion::RESURRECT, .. } if *sender == self.me => {
                self.dead = false;
                self.flying = false;
                self.resting = false;
                return Some(WorldEvent::Resurrected);
            }
            ServerPacket::Emotion { sender, emotion: e @ (emotion::SIT | emotion::STAND), .. } if *sender == self.me => {
                self.resting = *e == emotion::SIT;
            }
            ServerPacket::Emotion { sender, emotion: e @ (emotion::FLY | emotion::LAND | emotion::RESURRECT), .. } => {
                if let Some(f) = self.friends.get_mut(sender) {
                    f.flying = *e == emotion::FLY;
                    f.resting = false;
                    if *e == emotion::RESURRECT {
                        f.dead = false;
                        // (how much it has comes with its next packet; not 0, that looks dead)
                        f.hp_percent = f.hp_percent.max(1);
                    }
                }
            }
            ServerPacket::Emotion { sender, emotion: e @ (emotion::SIT | emotion::STAND), .. } => {
                if let Some(f) = self.friends.get_mut(sender) {
                    f.resting = *e == emotion::SIT;
                }
            }
            ServerPacket::Prices { prices, modifier, taxes } => {
                tracing::debug!(prices, modifier, taxes, "service prices");
                self.prices = Some((*prices, *modifier, *taxes));
            }
            ServerPacket::StatUpdateHp { hp, max_hp } => {
                tracing::trace!(hp, max_hp, was = self.stats.hp, "own hp (SM_STATUPDATE_HP)");
                self.took_damage(*hp);
                self.stats.hp = *hp;
                self.stats.max_hp = *max_hp;
                return Some(WorldEvent::HpChanged);
            }
            ServerPacket::AttackStatus { object_id, percent, kind, .. } => {
                if *object_id == self.me {
                    // own HP/MP changes (damage, regeneration, heals) arrive as percentages
                    let max = if matches!(kind, 19..=23) { self.stats.max_mp } else { self.stats.max_hp };
                    let known = if matches!(kind, 19..=23) { self.stats.mp } else { self.stats.hp };
                    // the server's percent is truncated: when what we know already rounds to it,
                    // keep it (4990 -> 99 % -> 4950 was "damage" on every regen tick, and the bot
                    // never sat down, TODO 34.10); SM_STATUPDATE_HP follows with the exact value
                    if max > 0 && (known as u64 * 100 / max as u64) as u8 == *percent {
                        return Some(WorldEvent::HpChanged);
                    }
                    let value = (max as u64 * *percent as u64 / 100) as u32;
                    tracing::trace!(kind, percent, value, was_hp = self.stats.hp, max_hp = self.stats.max_hp, "own hp/mp (SM_ATTACK_STATUS)");
                    if matches!(kind, 19..=23) {
                        self.stats.mp = value;
                    } else {
                        self.took_damage(value);
                        self.stats.hp = value;
                    }
                    return Some(WorldEvent::HpChanged);
                }
                // HP-type statuses carry the HP percentage, MP ones (19..=23) the MP percentage
                if !matches!(kind, 19..=23) {
                    self.hp_seen(*object_id, *percent);
                }
            }
            ServerPacket::Attack { target, target_hp_percent, attacker, attacker_hp_percent, .. } => {
                self.hp_seen(*target, *target_hp_percent);
                self.hp_seen(*attacker, *attacker_hp_percent);
                if let Some(npc) = self.npcs.get_mut(attacker) {
                    npc.target = Some((*target, Instant::now()));
                }
            }
            ServerPacket::LookAt { object_id, target, heading } => {
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    npc.position.heading = *heading;
                    npc.target = (*target != 0).then(|| (*target, Instant::now()));
                }
                self.targeted_by.retain(|_, at| at.elapsed() < Duration::from_secs(60));
                if *target == self.me && self.me != 0 {
                    let new = self.targeted_by.insert(*object_id, Instant::now()).is_none();
                    if new && self.npcs.contains_key(object_id) {
                        return Some(WorldEvent::TargetedBy(*object_id));
                    }
                } else {
                    self.targeted_by.remove(object_id);
                }
            }
            ServerPacket::TargetSelected { object_id, hp, max_hp, .. } => {
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    if *max_hp > 0 {
                        npc.hp_percent = (*hp as u64 * 100 / *max_hp as u64) as u8;
                    }
                } else if let Some(f) = self.friends.get_mut(object_id).filter(|_| *max_hp > 0) {
                    f.max_hp = *max_hp;
                    f.hp_seen((*hp as u64 * 100 / *max_hp as u64) as u32);
                }
            }
            ServerPacket::Resurrect { name, .. } if self.dead => return Some(WorldEvent::ResurrectOffered { by: name.clone() }),
            ServerPacket::Emotion { sender, emotion: emotion::DIE, .. } => {
                if *sender == self.me {
                    self.dead = true;
                    self.toggles.clear();
                    // (the server takes us out of flight without a word; still "flying", 9 bots lay dead
                    // for the server's whole 30 min, 2026-12-25 and 26)
                    self.flying = false;
                    self.resting = false;
                    return Some(WorldEvent::IDied);
                }
                self.enemy_casts.remove(sender);
                if let Some(f) = self.friends.get_mut(sender) {
                    f.hp_seen(0);
                    f.dead = true;
                    f.flying = false;
                    f.resting = false;
                }
                if let Some(npc) = self.npcs.get_mut(sender) {
                    npc.dead = true;
                    npc.hp_percent = 0;
                    return Some(WorldEvent::NpcDied(*sender));
                }
            }
            ServerPacket::Die { kisk_seconds, revive_by_skill, .. } => {
                self.kisk_revive = *kisk_seconds;
                self.can_rise = *revive_by_skill;
                self.dead = true;
                self.toggles.clear();
                self.flying = false;
                self.resting = false;
                return Some(WorldEvent::IDied);
            }
            ServerPacket::LootStatus { object_id, status } => {
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    match *status {
                        loot_status::ENABLE => {
                            npc.lootable = true;
                            return Some(WorldEvent::LootAvailable(*object_id));
                        }
                        loot_status::DISABLE => npc.lootable = false,
                        loot_status::CLOSE_DROP_LIST => {
                            if self.open_loot.as_ref().is_some_and(|(c, _)| c == object_id) {
                                self.open_loot = None;
                            }
                        }
                        _ => {}
                    }
                }
            }
            ServerPacket::LootItemList { corpse, items } => {
                // the server re-sends the list after every CM_LOOT_ITEM; only the first one opens it
                if self.loot_taken.contains(corpse) {
                    return None;
                }
                self.loot_taken.push(*corpse);
                if self.loot_taken.len() > 64 {
                    self.loot_taken.remove(0);
                }
                let take = items.iter().filter(|i| !i.needs_confirmation).cloned().collect();
                self.open_loot = Some((*corpse, take));
                return Some(WorldEvent::LootListOpened(*corpse));
            }
            ServerPacket::GroupLoot(g) => {
                if g.player == 0 {
                    return Some(WorldEvent::RollOffered(*g));
                }
                if g.value == aion_proto::game::sm::GROUP_LOOT_RESULT {
                    // the winner's object id, or 1 when everyone passed
                    let passed = g.player == 1;
                    return Some(WorldEvent::RollEnded { corpse: g.corpse, item_id: g.item_id, won: !passed && g.player == self.me, passed });
                }
            }
            ServerPacket::InstanceInfo { update, players } => {
                let now = Instant::now();
                for p in players {
                    let known = self.instance_entries.entry(p.object_id).or_default();
                    if *update == 0 {
                        known.clear();
                    }
                    for e in &p.entries {
                        let reset_at = (e.seconds_left > 0).then(|| now + Duration::from_secs(e.seconds_left as u64));
                        known.insert(e.cooltime_id, InstanceEntryState { reset_at, used: e.used, max: e.max });
                    }
                }
            }
            ServerPacket::AttackResponse { message, .. } => return Some(WorldEvent::AttackRejected(*message)),
            ServerPacket::PlayMovie(movie) => return Some(WorldEvent::MovieStarted(*movie)),
            ServerPacket::PlayerSpawn { client_world_id, world_id, position } => {
                if self.world_id != *world_id {
                    // the old map's list; the server sends this map's after CM_LEVEL_READY
                    self.nearby_quests.clear();
                    self.nearby_quests_map = None;
                    // (a summon doesn't come along to another map: the server lets it go for the
                    // distance, `SummonController.notKnow`)
                    self.summon = None;
                }
                self.world_id = *world_id;
                self.client_world_id = *client_world_id;
                self.forget_sight();
                self.doors.clear();
                self.position = *position;
                self.spawn_info_due = Some(*position);
                self.respawned = true;
                // the old place's fight is over (TODO 34.20)
                self.attacked_by = None;
                self.damage.clear();
                self.on_transport = false;
                self.target = None;
                self.open_loot = None;
                self.dialog = None;
                return Some(WorldEvent::Respawned);
            }
            _ => {}
        }
        None
    }

    /// Nearest living attackable NPC within `max_dist` meters and `max_level` level.
    /// Live aggressive NPCs other than `except` within `radius` of `pos`: they join a fight there.
    pub fn aggressive_near(&self, pos: &Position, radius: f32, except: u32) -> usize {
        self.npcs
            .values()
            .filter(|n| n.info.object_id != except && n.info.creature_type == 8 && !n.dead && n.hp_percent > 0 && n.position.distance(pos) <= radius)
            .count()
    }

    /// Distance to a target, plus a penalty for every aggressive NPC standing next to it, so
    /// lone targets win over ones in a pack.
    fn target_cost(&self, n: &Npc) -> f32 {
        n.position.distance(&self.position) + PACK_PENALTY * self.aggressive_near(&n.position, PACK_RADIUS, n.info.object_id) as f32
    }

    /// The best attackable NPC within `max_dist`: near, and away from packs.
    pub fn nearest_attackable(&self, max_dist: f32, max_level: u8, skip: &dyn Fn(u32) -> bool) -> Option<&Npc> {
        self.npcs
            .values()
            .filter(|n| n.info.is_attackable() && !n.dead && n.hp_percent > 0 && n.info.level <= max_level)
            .filter(|n| !skip(n.info.object_id) && n.position.distance(&self.position) <= max_dist)
            .map(|n| (n, self.target_cost(n)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n)
    }

    /// Like `nearest_with_template`, for monsters to fight: near, and away from packs.
    pub fn best_target(&self, templates: &[u32], max_dist: f32, accept: &dyn Fn(&Npc) -> bool) -> Option<&Npc> {
        self.npcs
            .values()
            .filter(|n| templates.contains(&n.info.template_id) && accept(n) && n.position.distance_2d(&self.position) <= max_dist)
            .map(|n| (n, self.target_cost(n)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n)
    }

    /// Nearest NPC (dead or alive) with one of the template ids.
    pub fn nearest_with_template(&self, templates: &[u32], max_dist: f32, accept: &dyn Fn(&Npc) -> bool) -> Option<&Npc> {
        self.npcs
            .values()
            .filter(|n| templates.contains(&n.info.template_id) && accept(n))
            .map(|n| (n, n.position.distance_2d(&self.position)))
            .filter(|(_, d)| *d <= max_dist)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n)
    }

    pub fn nearest_lootable(&self, max_dist: f32) -> Option<&Npc> {
        self.npcs
            .values()
            .filter(|n| n.lootable)
            .map(|n| (n, n.position.distance(&self.position)))
            .filter(|(_, d)| *d <= max_dist)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(n, _)| n)
    }
}

/// What the experience bar rose by between two SM_STATUPDATE_EXP `(shown, need)`: within a level
/// the difference, across a level-up the rest of the old bar plus the new one. Falls (a death's
/// loss) and the first packet count nothing.
fn exp_gain(old: Option<(u64, u64)>, new: (u64, u64)) -> u64 {
    match old {
        None => 0,
        Some((shown, need)) if need == new.1 => new.0.saturating_sub(shown),
        Some((shown, need)) if new.1 > need => need.saturating_sub(shown) + new.0,
        Some(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    /// A corpse's list opens it once (the server re-sends it after every item taken); cleared from
    /// `loot_taken` (as the bot does when it opens the corpse again), it opens it again.
    /// SM_LOOKATOBJECT: a monster turning on us is an event once, and counts until it turns away
    /// (or dies); its heading follows.
    #[test]
    fn monsters_turning_on_us() {
        let mut w = World::new(1, 1, Position::default());
        let info = NpcInfo { object_id: 70, template_id: 0, creature_type: 8, state: 0, position: Position::default(), hp_percent: 100, max_hp: 0, level: 20, player: false, creator: 0, speed: 0.0, attack_speed: 0 };
        w.npcs.insert(70, Npc { info, position: Position::default(), destination: None, hp_percent: 100, dead: false, lootable: false, abnormals: 0, effects: Vec::new(), target: None, moved: Instant::now(), seen: Instant::now() });
        let look = |target| ServerPacket::LookAt { object_id: 70, target, heading: 45 };
        assert!(matches!(w.apply(&look(1)), Some(WorldEvent::TargetedBy(70))));
        assert!(w.apply(&look(1)).is_none(), "once");
        assert_eq!(w.npcs[&70].position.heading, 45);
        assert_eq!(w.targeting_me(Duration::from_secs(20)).count(), 1);
        w.apply(&look(2));
        assert_eq!(w.targeting_me(Duration::from_secs(20)).count(), 0, "turned to someone else");
        w.apply(&look(1));
        w.npcs.get_mut(&70).unwrap().info.creature_type = 38;
        assert_eq!(w.targeting_me(Duration::from_secs(20)).count(), 0, "no enemy");
        w.npcs.get_mut(&70).unwrap().info.creature_type = 8;
        w.npcs.get_mut(&70).unwrap().dead = true;
        assert_eq!(w.targeting_me(Duration::from_secs(20)).count(), 0, "dead");
    }

    /// The kisk we are bound to: known until the server says it is gone, whichever way.
    #[test]
    fn bound_kisks() {
        use aion_proto::game::sm::KiskUpdate;
        let update = |object_id, revives, seconds| ServerPacket::KiskUpdate(KiskUpdate { object_id, creator: 5, use_mask: 4, members: 2, max_members: 6, revives, max_revives: 18, seconds });
        let bind = |kisk| ServerPacket::BindPoint { kind: 4, map_id: 400010000, position: Position::default(), kisk };
        let gone = |msg_id| ServerPacket::SystemMessage { chat_type: 0, sender: 0, msg_id, params: Vec::new() };
        let mut w = World::new(1, 400010000, Position::default());
        w.bind_point = Some((110010000, Position::default()));
        assert!(matches!(w.apply(&update(9, 18, 7200)), Some(WorldEvent::KiskUpdated(9))));
        assert!(w.bound_kisk().is_none(), "seen, not bound");
        assert!(matches!(w.apply(&bind(9)), Some(WorldEvent::KiskBound(9))));
        assert_eq!(w.bound_kisk().map(|(k, i)| (k.object_id, k.map, i.revives)), Some((9, 400010000, 18)));
        assert_eq!(w.bind_point.map(|(m, _)| m), Some(110010000), "the obelisk stays");
        w.apply(&update(9, 17, 7100));
        assert_eq!(w.bound_kisk().map(|(_, i)| i.revives), Some(17));
        // its time is over: the bind point once more, as if it stood, then the message
        assert!(w.apply(&bind(9)).is_none());
        assert!(matches!(w.apply(&gone(1300803)), Some(WorldEvent::KiskGone(9))));
        assert!(w.kisk.is_none() && w.kisks.is_empty() && w.apply(&gone(1300803)).is_none());
        // destroyed: bind point 0; used up: no revives left
        w.apply(&update(10, 18, 7200));
        w.apply(&bind(10));
        assert!(matches!(w.apply(&bind(0)), Some(WorldEvent::KiskGone(10))));
        w.apply(&update(11, 1, 7200));
        w.apply(&bind(11));
        assert!(matches!(w.apply(&update(11, 0, 5000)), Some(WorldEvent::KiskGone(11))) && w.kisk.is_none());
        // someone else's goes: ours stays
        w.apply(&update(12, 3, 7200));
        w.apply(&bind(12));
        w.apply(&update(13, 3, 7200));
        w.apply(&update(13, 3, 0));
        assert_eq!(w.bound_kisk().map(|(k, _)| k.object_id), Some(12));
        // what SM_DIE says is what we can revive at
        w.apply(&ServerPacket::Die { revive_by_skill: false, revive_by_item: false, kisk_seconds: 900 });
        assert!(w.dead && w.kisk_revive == 900);
    }

    /// The hourly status says which fortresses come under siege, and when.
    /// Repeatable quests: the server's word at login, the count and the cycle; one under way stays in the log.
    #[test]
    fn quests_to_repeat() {
        let mut w = World::new(1, 1, Position::default());
        let entry = |status| QuestEntry { quest_id: 7, status, vars: 0 };
        w.quests.insert(7, entry(quest_status::START));
        w.apply(&ServerPacket::QuestCompletedList { replace: true, quests: vec![(7, 2, true), (8, 1, false)] });
        assert!(w.quests.contains_key(&7));
        assert!(w.can_take_again(7, 3, 1) && w.can_take_again(7, 255, 0) && !w.can_take_again(7, 2, 0));
        assert!(!w.can_take_again(8, 255, 1));
        // the offers of this map know better
        w.apply(&ServerPacket::NearbyQuests { quests: vec![(8, true)] });
        assert!(w.can_take_again(8, 255, 1));
        // handed in: tomorrow again
        w.apply(&ServerPacket::QuestAction { kind: 2, quest: entry(quest_status::COMPLETE) });
        assert_eq!(w.completed[&7], 3);
        assert!(!w.can_take_again(7, 255, 1) && w.can_take_again(7, 255, 0));
    }

    #[test]
    fn announced_sieges() {
        let mut w = World::new(1, 400010000, Position::default());
        let loc = |id| SiegeLoc { id, legion_id: 0, race: 2, vulnerable: false, can_teleport: false, next_state: 0 };
        w.apply(&ServerPacket::SiegeLocations { update: false, locs: vec![loc(1131), loc(1141)] });
        assert!(w.next_siege_state_at.is_none());
        assert!(matches!(w.apply(&ServerPacket::FortressStatus { seconds: 3600, next_states: vec![(1131, 1), (1141, 0)] }), Some(WorldEvent::SiegeChanged(1131))));
        assert_eq!((w.sieges[&1131].next_state, w.sieges[&1141].next_state), (1, 0));
        assert!(w.next_siege_state_at.unwrap() > Instant::now() + Duration::from_secs(3500));
    }

    /// A quest update comes with what we had of the quest before it.
    #[test]
    fn quest_updates_carry_the_state_before() {
        let mut w = World::new(1, 1, Position::default());
        let at = |status, vars| QuestEntry { quest_id: 60, status, vars };
        let mut update = |kind, quest| match w.apply(&ServerPacket::QuestAction { kind, quest }) {
            Some(WorldEvent::QuestChanged(now, before)) => (now, before),
            e => panic!("{e:?}"),
        };
        let (taken, on) = (at(quest_status::START, 0), at(quest_status::START, 1));
        assert_eq!(update(1, taken), (taken, None));
        assert_eq!(update(2, on), (on, Some(taken)));
        assert_eq!(update(2, taken), (taken, Some(on)));
        let done = at(quest_status::COMPLETE, 0);
        assert_eq!(update(2, done), (done, Some(taken)));
        assert_eq!(update(1, taken), (taken, None));
        assert_eq!(update(3, at(quest_status::NONE, 0)).1, Some(taken));
    }

    /// The SM_PLAYER_INFO about us that answers CM_LEVEL_READY is no second respawn; a later
    /// one somewhere else (a same-map teleport) is (TODO 34.11).
    #[test]
    fn level_ready_answer_is_no_respawn() {
        let mut w = World::new(1, 1, Position::default());
        let at = Position { x: 100.0, y: 200.0, z: 50.0, heading: 0 };
        w.attacked_by = Some((70, Instant::now()));
        let spawn = ServerPacket::PlayerSpawn { client_world_id: 2, world_id: 2, position: at };
        assert!(matches!(w.apply(&spawn), Some(WorldEvent::Respawned)));
        assert!(w.attacked_by.is_none());
        let info = |position| ServerPacket::PlayerInfo { object_id: 1, position, details: None };
        assert!(w.apply(&info(at)).is_none());
        let away = Position { x: 300.0, ..at };
        assert!(matches!(w.apply(&info(away)), Some(WorldEvent::Respawned)));
        assert_eq!(w.position.x, 300.0);
    }

    /// After a same-map teleport (a revive at a kisk) only what the server sends again is there; an
    /// SM_PLAYER_INFO about us in place (a class change) forgets nothing.
    #[test]
    fn same_map_teleport_forgets_what_we_saw() {
        let mut w = World::new(1, 1, Position::default());
        let info = NpcInfo { object_id: 70, template_id: 0, creature_type: 8, state: 0, position: Position::default(), hp_percent: 14, max_hp: 0, level: 40, player: false, creator: 0, speed: 0.0, attack_speed: 0 };
        w.apply(&ServerPacket::NpcInfo(info.clone()));
        let me = |x| ServerPacket::PlayerInfo { object_id: 1, position: Position { x, ..Position::default() }, details: None };
        w.apply(&me(1.0));
        assert!(w.npcs.contains_key(&70), "in place");
        w.apply(&me(60.0));
        assert!(w.npcs.is_empty(), "elsewhere");
        w.apply(&ServerPacket::NpcInfo(info));
        assert!(w.npcs.contains_key(&70), "in sight from there too");
    }

    /// SM_ATTACK_STATUS for us: a truncated percent that matches the HP we know is no damage.
    #[test]
    fn own_hp_percent_rounding_is_no_damage() {
        let mut w = World::new(1, 1, Position::default());
        w.stats.hp = 4990;
        w.stats.max_hp = 5000;
        w.apply(&ServerPacket::AttackStatus { object_id: 1, percent: 99, kind: 0, value: 5 });
        assert_eq!(w.stats.hp, 4990);
        assert!(w.recent_damage() == 0);
        // a real drop still counts
        w.apply(&ServerPacket::AttackStatus { object_id: 1, percent: 80, kind: 0, value: 950 });
        assert_eq!(w.stats.hp, 4000);
    }

    /// Our own death emotion carries our speed (the server sends it on every SM_EMOTION); it is
    /// still a death, not a speed change (TODO 34.2).
    #[test]
    fn own_death_emotion_with_speed_is_a_death() {
        let mut w = World::new(1, 1, Position::default());
        w.resting = true;
        let die = ServerPacket::Emotion { sender: 1, emotion: emotion::DIE, state: 1, speed: 6.0, target: None };
        assert!(matches!(w.apply(&die), Some(WorldEvent::IDied)));
        assert!(w.dead && !w.resting);
    }

    #[test]
    fn loot_list_opens_again_after_a_new_open() {
        use aion_proto::game::sm::LootItem;
        let mut w = World::new(1, 1, Position::default());
        let list = ServerPacket::LootItemList { corpse: 50, items: vec![LootItem { index: 0, item_id: 1, count: 1, needs_confirmation: false }] };
        assert!(matches!(w.apply(&list), Some(WorldEvent::LootListOpened(50))));
        assert!(w.apply(&list).is_none(), "re-sent after an item");
        w.loot_taken.retain(|c| *c != 50);
        assert!(matches!(w.apply(&list), Some(WorldEvent::LootListOpened(50))));
    }

    #[test]
    fn effects_replace_their_slots() {
        let mut w = World::new(1, 1, Position::default());
        let e = |skill, slot, remaining_ms| AbnormalEffect { effector: 1, skill, level: 1, slot, remaining_ms };
        w.apply(&ServerPacket::AbnormalState { abnormals: 0, slots: 127, effects: vec![e(10, effect_slot::BUFF, 60_000), e(20, effect_slot::DEBUFF, 0)] });
        assert_eq!(w.effects.len(), 2);
        assert!(w.effects[1].is_debuff() && w.effects[1].ends.is_none());
        assert!(w.effects[0].left(Instant::now()).is_some_and(|l| l > Duration::from_secs(55)));
        // only the BUFF slot: the debuff stays
        w.apply(&ServerPacket::AbnormalState { abnormals: 0, slots: 1, effects: vec![e(11, effect_slot::BUFF, 1000)] });
        let skills: Vec<u16> = w.effects.iter().map(|e| e.skill).collect();
        assert_eq!(skills, vec![20, 11]);
        // all slots, nothing left
        w.apply(&ServerPacket::AbnormalState { abnormals: 0, slots: 127, effects: vec![] });
        assert!(w.effects.is_empty());
    }

    #[test]
    fn service_prices_follow_sm_prices() {
        let mut w = World::new(1, 1, Position::default());
        assert_eq!(w.service_price(1000), 1000, "before SM_PRICES: the data price");
        w.apply(&ServerPacket::Prices { prices: 125, modifier: 100, taxes: 112 });
        // rounded down after each factor, like PricesService.getPriceForService
        assert_eq!(w.service_price(1001), 1001 * 125 / 100 * 112 / 100);
        assert_eq!(w.service_price(1000), 1400);
    }

    use super::*;

    #[test]
    fn warehouse_contents() {
        use aion_proto::game::sm::InventoryItem;
        let item = |object_id, count| InventoryItem { object_id, item_id: 188_053_783, count, equipped: 0, state: None };
        let mut w = World::default();
        // at login a filled one, then the closing packet; an item stored; a stack grown; one taken out
        w.apply(&ServerPacket::WarehouseItems { replace: true, expansions: Some(1), items: vec![item(1, 2)] });
        w.apply(&ServerPacket::WarehouseItems { replace: false, expansions: Some(1), items: vec![] });
        w.apply(&ServerPacket::WarehouseItems { replace: false, expansions: None, items: vec![item(2, 1)] });
        w.apply(&ServerPacket::WarehouseUpdate { object_id: 1, count: Some(5) });
        assert_eq!((w.warehouse_slots, w.warehouse[&1].1, w.warehouse.len()), (32, 5, 2));
        w.apply(&ServerPacket::WarehouseDelete { object_id: 1 });
        assert!(!w.warehouse.contains_key(&1) && w.inventory.is_empty());
        // sent anew after an expansion
        w.apply(&ServerPacket::WarehouseItems { replace: true, expansions: Some(2), items: vec![item(3, 1)] });
        assert_eq!((w.warehouse_slots, w.warehouse.len()), (40, 1));
    }

    #[test]
    fn legion_invites_are_told_apart_from_other_questions() {
        let mut w = World::new(1, 1, Position::default());
        let ask = |code, params: &[&str]| ServerPacket::QuestionWindow { code, params: params.iter().map(|p| p.to_string()).collect(), sender_id: 0 };
        // legion name, legion level, inviter
        assert_eq!(
            w.apply(&ask(LEGION_INVITE, &["Daevas", "3", "Stattek"])),
            Some(WorldEvent::LegionInvite { legion: "Daevas".into(), inviter: "Stattek".into(), sender_id: 0 })
        );
        assert_eq!(w.apply(&ask(LEGION_INVITE, &[])), Some(WorldEvent::LegionInvite { legion: String::new(), inviter: String::new(), sender_id: 0 }));
        assert!(matches!(w.apply(&ask(60000, &["Bob"])), Some(WorldEvent::GroupInvite { code: GROUP_INVITE, .. })));
        // an alliance invite is a party invite like a group's, answered with its own code
        assert!(matches!(w.apply(&ask(70000, &["Bob"])), Some(WorldEvent::GroupInvite { code: ALLIANCE_INVITE, .. })));
        // and an alliance is our party: its members as a group's, the kind kept for leaving it
        w.apply(&ServerPacket::GroupInfo { group_id: 9, leader_id: 2, alliance: true });
        assert!(w.group.as_ref().is_some_and(|g| g.alliance && g.leader == 2));
        assert!(matches!(w.apply(&ask(160027, &[])), Some(WorldEvent::Question { code: 160027, .. })));
    }

    #[test]
    fn enemy_players_are_tracked_like_monsters() {
        use aion_proto::game::sm::PlayerDetails;
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let info = |object_id, enemy, state| ServerPacket::PlayerInfo {
            object_id,
            position: at(5.0),
            details: Some(PlayerDetails { enemy, race: 1, class_id: 9, state, name: "Gank".into(), hp_percent: 90, level: 33, abyss_rank: 1, target: 0, speed: None }),
        };
        let hit = |attacker, target| ServerPacket::Attack { attacker, target, target_hp_percent: 80, attacker_hp_percent: 90, counter: 0 };
        let mut w = World::new(1, 400010000, at(0.0));
        // a friendly player is nobody to us; their hits (a duel we didn't see start) don't count
        w.apply(&info(50, false, 1));
        assert!(w.npcs.is_empty());
        w.apply(&hit(50, 1));
        assert_eq!(w.attacked_by, None);
        // an enemy one is kept: not a target for hunting, but known when it hits us
        w.apply(&info(60, true, 1));
        let n = &w.npcs[&60];
        assert!(n.info.is_enemy_player() && !n.info.is_attackable() && !n.dead && n.hp_percent == 90 && n.info.level == 33);
        assert!(w.best_target(&[], 40.0, &|n| n.info.is_attackable()).is_none());
        w.apply(&hit(60, 1));
        assert_eq!(w.attacked_by.map(|(id, _)| id), Some(60));
        // our hits, its moves and its death are followed
        w.apply(&hit(1, 60));
        assert_eq!(w.npcs[&60].hp_percent, 80);
        w.apply(&ServerPacket::Emotion { sender: 60, emotion: emotion::DIE, state: 1, speed: 0.0, target: None });
        assert!(w.npcs[&60].dead);
        // seen again alive, then no enemy any more (the zone left), then one seen dead
        w.apply(&info(60, true, 1));
        assert!(!w.npcs[&60].dead);
        w.apply(&info(60, false, 1));
        assert!(w.npcs.is_empty());
        w.apply(&info(61, true, 7));
        assert!(w.npcs[&61].dead);
        w.apply(&ServerPacket::Delete { object_id: 61, animation: 0 });
        assert!(w.npcs.is_empty());
    }

    fn player(object_id: u32, race: u8, enemy: bool, state: u16) -> ServerPacket {
        use aion_proto::game::sm::PlayerDetails;
        let details = PlayerDetails { enemy, race, class_id: 10, state, name: "Pal".into(), hp_percent: 90, level: 50, abyss_rank: 1, target: 0, speed: None };
        ServerPacket::PlayerInfo { object_id, position: Position { x: 5.0, ..Position::default() }, details: Some(details) }
    }

    fn npc(object_id: u32, creator: u32) -> ServerPacket {
        ServerPacket::NpcInfo(NpcInfo { object_id, template_id: 9, creature_type: 8, state: 0, position: Position::default(), hp_percent: 100, max_hp: 0, level: 50, player: false, creator, speed: 0.0, attack_speed: 0 })
    }

    fn emote(sender: u32, emotion: u8) -> ServerPacket {
        ServerPacket::Emotion { sender, emotion, state: 1, speed: 6.0, target: None }
    }

    #[test]
    fn friends_in_sight() {
        let mut w = World::new(1, 1, Position::default());
        // before we know our race everyone we can't attack is one; then only our race
        w.apply(&player(50, 0, false, 1));
        w.apply(&player(51, 1, false, 1));
        assert_eq!(w.friends.len(), 2);
        w.apply(&player(1, 0, false, 1));
        assert!(w.friends.len() == 1 && w.friends.contains_key(&50));
        w.apply(&player(51, 1, false, 1));
        w.apply(&player(52, 1, true, 1));
        assert!(w.friends.len() == 1 && w.friends.contains_key(&50) && w.npcs.len() == 1);
        // its HP, but not its mana
        let status = |kind, percent| ServerPacket::AttackStatus { object_id: 50, percent, kind, value: 1 };
        w.apply(&status(0, 60));
        w.apply(&status(20, 10));
        assert_eq!((w.friends[&50].hp_percent, w.friends[&50].recent_damage()), (60, 30));
        w.apply(&ServerPacket::TargetSelected { object_id: 50, level: 50, max_hp: 8000, hp: 4000 });
        assert_eq!((w.friends[&50].hp_percent, w.friends[&50].max_hp), (50, 8000));
        // its effects, by slot; the packet for a class change has none and takes none
        let e = |skill, slot, remaining_ms| AbnormalEffect { effector: 9, skill, level: 1, slot, remaining_ms };
        let state = |slots, effects| ServerPacket::CreatureState { object_id: 50, abnormals: 0, slots, effects };
        w.apply(&state(127, vec![e(10, effect_slot::BUFF, 60_000), e(20, effect_slot::DEBUFF, u32::MAX)]));
        assert!(w.friends[&50].effects[1].ends.is_none(), "-1: no end");
        w.apply(&state(1, vec![e(11, effect_slot::BUFF, 60_000)]));
        w.apply(&player(50, 0, false, 1));
        assert_eq!(w.friends[&50].effects.iter().map(|e| e.skill).collect::<Vec<_>>(), [20, 11]);
        assert_eq!((w.friends[&50].hp_percent, w.friends[&50].max_hp), (90, 8000));
        w.apply(&ServerPacket::CreatureState { object_id: 50, abnormals: DISEASE, slots: 0, effects: vec![] });
        assert_eq!(w.friends[&50].abnormals, DISEASE);
        w.apply(&player(50, 0, false, 1));
        assert_eq!(w.friends[&50].abnormals, DISEASE, "kept when it is shown again");
        // sitting down to rest: seen happening, or on coming into sight
        w.apply(&emote(50, emotion::SIT));
        assert!(w.friends[&50].resting && !w.resting);
        w.apply(&emote(50, emotion::STAND));
        assert!(!w.friends[&50].resting);
        w.apply(&player(50, 0, false, 0b10_0101));
        assert!(w.friends[&50].resting, "weapon drawn or not");
        w.apply(&player(50, 0, false, 7));
        assert!(!w.friends[&50].resting, "dead");
        w.apply(&player(50, 0, false, 5));
        // flying, dead, alive again
        w.apply(&emote(50, emotion::FLY));
        assert!(w.friends[&50].flying && !w.friends[&50].resting);
        assert!(w.apply(&emote(50, emotion::DIE)).is_none());
        assert!(w.friends[&50].dead && !w.friends[&50].flying && w.friends[&50].hp_percent == 0);
        w.apply(&emote(50, emotion::RESURRECT));
        assert!(!w.friends[&50].dead && w.friends[&50].hp_percent > 0);
        w.apply(&emote(50, emotion::DIE));
        w.apply(&status(0, 25));
        assert!(!w.friends[&50].dead, "HP again");
        w.apply(&player(50, 0, false, 7));
        assert!(w.friends[&50].dead && !w.friends[&50].flying, "seen dead");
        // a duel makes it an enemy, its end a friend again
        w.apply(&player(50, 0, true, 1));
        assert!(w.friends.is_empty() && w.npcs.contains_key(&50));
        w.apply(&player(50, 0, false, 1));
        assert!(w.friends.contains_key(&50) && !w.npcs.contains_key(&50));
        w.apply(&ServerPacket::Delete { object_id: 50, animation: 0 });
        assert!(w.friends.is_empty());
        w.apply(&player(50, 0, false, 1));
        w.apply(&ServerPacket::PlayerSpawn { client_world_id: 2, world_id: 2, position: Position::default() });
        assert!(w.friends.is_empty());
    }

    #[test]
    fn who_fights_whom() {
        let hit = |attacker, target| ServerPacket::Attack { attacker, target, target_hp_percent: 80, attacker_hp_percent: 100, counter: 0 };
        let look = |object_id, target| ServerPacket::LookAt { object_id, target, heading: 0 };
        let mut w = World::new(1, 1, Position::default());
        w.apply(&npc(70, 0));
        w.apply(&npc(71, 0));
        w.apply(&player(50, 0, false, 1));
        w.apply(&look(70, 50));
        assert_eq!((w.foes_of(50), w.foes_of(1)), (1, 0));
        w.apply(&hit(71, 50));
        assert_eq!(w.foes_of(50), 2);
        let f = &w.friends[&50];
        assert!(f.attacked_by.is_some_and(|(id, _)| id == 71) && f.last_fight.is_some() && f.hp_percent == 80);
        w.apply(&look(71, 1));
        w.apply(&look(70, 0));
        assert_eq!((w.foes_of(50), w.foes_of(1), w.npcs[&70].target), (0, 1, None));
        w.apply(&emote(71, emotion::DIE));
        assert_eq!(w.foes_of(1), 0, "dead");
        if let Some(old) = Instant::now().checked_sub(Duration::from_secs(11)) {
            w.npcs.get_mut(&70).unwrap().target = Some((1, old));
            assert_eq!(w.foes_of(1), 0, "long ago");
        }
    }

    #[test]
    fn members_hp_between_updates() {
        let mut w = World::new(1, 1, Position::default());
        w.apply(&ServerPacket::GroupInfo { group_id: 7, leader_id: 2, alliance: false });
        w.apply(&member(2, group_event::MOVEMENT));
        let hp = |w: &World| (w.group.as_ref().unwrap().members[&2].info.hp, w.group.as_ref().unwrap().members[&2].recent_damage());
        w.apply(&ServerPacket::AttackStatus { object_id: 2, percent: 40, kind: 0, value: -60 });
        assert_eq!(hp(&w), (40, 60));
        w.apply(&ServerPacket::AttackStatus { object_id: 2, percent: 5, kind: 19, value: -60 });
        assert_eq!(hp(&w), (40, 60), "mana");
        w.apply(&ServerPacket::AttackStatus { object_id: 2, percent: 0, kind: 0, value: -40 });
        assert_eq!(hp(&w), (1, 99), "not dead yet");
        // in sight it is a friend as well, and the next update sets both
        w.apply(&player(2, 0, false, 1));
        w.apply(&member(2, group_event::MOVEMENT));
        assert_eq!((hp(&w), w.friends[&2].hp_percent, w.friends[&2].max_hp), ((100, 99), 100, 100));
    }

    #[test]
    fn heals_of_our_spirit_count() {
        let mut w = World::new(1, 1, Position::default());
        w.apply(&ServerPacket::SummonPanel { object_id: 71, level: 33, hp: 4000, max_hp: 4000 });
        w.apply(&npc(71, 1));
        w.apply(&ServerPacket::SummonUpdate { level: 33, hp: 1234, max_hp: 4000 });
        let status = |object_id, percent| ServerPacket::AttackStatus { object_id, percent, kind: 0, value: 1 };
        w.apply(&status(71, 30));
        assert_eq!(w.summon.unwrap().hp, 1234, "the same, rounded down");
        w.apply(&status(70, 10));
        assert_eq!(w.summon.unwrap().hp, 1234, "another's");
        w.apply(&status(71, 81));
        assert_eq!(w.summon.unwrap().hp_percent(), 81);
    }

    #[test]
    fn enemy_casts_come_and_go() {
        let cast = |effector, cast_ms| ServerPacket::CastSpell { effector, skill_id: 17553, level: 1, target: Some(1), cast_ms };
        let result = |effector, skill_id| ServerPacket::CastSpellResult { effector, target: Some(1), skill_id, level: 1, cooldown: 0, hit_time: 0, chain_success: false, dash: None, moved: vec![] };
        let mut w = World::new(1, 1, Position::default());
        w.apply(&npc(70, 0));
        w.apply(&npc(71, 50));
        w.apply(&player(50, 0, false, 1));
        // not ours, a friend's or a friend's summon's, and none without a cast time
        for (id, ms) in [(1, 2000), (50, 2000), (71, 2000), (70, 0)] {
            w.apply(&cast(id, ms));
        }
        assert!(w.enemy_casts.is_empty());
        w.apply(&cast(70, 2500));
        let c = *w.enemy_casts_now().next().unwrap();
        assert_eq!((c.caster, c.skill_id, c.target, c.lands - c.started), (70, 17553, Some(1), Duration::from_millis(2500)));
        w.apply(&result(70, 8690));
        assert_eq!(w.enemy_casts.len(), 1, "another skill's result");
        w.apply(&result(70, 17553));
        assert!(w.enemy_casts.is_empty());
        w.apply(&cast(70, 2500));
        w.apply(&ServerPacket::SkillCancel { effector: 70, skill_id: 17553 });
        assert!(w.enemy_casts.is_empty());
        w.apply(&cast(70, 2500));
        w.apply(&emote(70, emotion::DIE));
        assert!(w.enemy_casts.is_empty());
        // ended without a packet
        w.apply(&cast(70, 2500));
        if let Some(old) = Instant::now().checked_sub(Duration::from_millis(600)) {
            w.enemy_casts.get_mut(&70).unwrap().lands = old;
            assert_eq!(w.enemy_casts_now().count(), 0);
            w.apply(&cast(72, 1000));
            assert!(!w.enemy_casts.contains_key(&70), "swept");
        }
    }

    /// A walking monster is on its way, not where the walk began.
    #[test]
    fn where_a_walking_monster_is() {
        let at = |x| Position { x, ..Position::default() };
        let mut w = World::new(1, 1, Position::default());
        w.apply(&npc(70, 0));
        w.apply(&ServerPacket::Emotion { sender: 70, emotion: emotion::CHANGE_SPEED, state: 1, speed: 2.0, target: None });
        assert!(w.npcs[&70].info.speed == 2.0 && w.ground_speed.is_none());
        w.apply(&ServerPacket::Move { object_id: 70, position: at(0.0), move_type: 0, destination: Some(at(10.0)), platform: None });
        let after = |w: &mut World, secs| {
            let Some(then) = Instant::now().checked_sub(Duration::from_secs(secs)) else { return f32::NAN };
            w.npcs.get_mut(&70).unwrap().moved = then;
            w.npcs[&70].position_now().x
        };
        assert!((after(&mut w, 3) - 6.0).abs() < 0.2);
        assert_eq!(after(&mut w, 20), 10.0);
        w.npcs.get_mut(&70).unwrap().info.speed = 0.0;
        assert_eq!(after(&mut w, 3), 0.0, "speed not known");
        w.npcs.get_mut(&70).unwrap().destination = None;
        assert_eq!(after(&mut w, 3), 0.0);
    }

    /// Dying in the air ends the flight, and a new map alone doesn't bring us back to life.
    #[test]
    fn dead_in_the_air() {
        let mut w = World::new(1, 1, Position::default());
        w.apply(&emote(1, emotion::FLY));
        assert!(w.flying);
        w.apply(&emote(1, emotion::DIE));
        assert!(w.dead && !w.flying);
        w.apply(&emote(1, emotion::RESURRECT));
        assert!(!w.dead);
    }

    /// The server ending our flight is an event, the echo of our own landing isn't.
    #[test]
    fn landings_by_the_server() {
        let mut w = World::new(1, 1, Position::default());
        w.apply(&emote(1, emotion::FLY));
        assert!(matches!(w.apply(&emote(1, emotion::LAND)), Some(WorldEvent::Landed)));
        w.apply(&emote(1, emotion::FLY));
        w.flying = false;
        assert!(w.apply(&emote(1, emotion::LAND)).is_none());
    }

    /// Damage that shows in our stats first counts once; a lower maximum is no damage. And a member in
    /// another copy of our map isn't here.
    #[test]
    fn damage_in_stats_and_other_copies() {
        let mut w = World::new(1, 310100000, Position::default());
        let stats = |hp, max_hp| ServerPacket::StatsInfo(StatsInfo { object_id: 1, hp, max_hp, ..Default::default() });
        w.apply(&stats(1000, 1000));
        w.apply(&stats(700, 1000));
        assert_eq!(w.recent_damage(), 300);
        w.apply(&stats(700, 1000));
        w.apply(&stats(500, 800));
        assert_eq!(w.recent_damage(), 300);

        let ServerPacket::GroupMemberInfo(mut m) = member(2, group_event::MOVEMENT) else { panic!() };
        (m.map_id, m.copy) = (310100000, 310100001);
        assert!(!w.is_here(&m));
        w.client_world_id = 310100001;
        assert!(w.is_here(&m));
    }

    /// Where a cast put its caster and its target (Aether Leash, Retreating Slash).
    #[test]
    fn places_after_casts() {
        let at = |x| Position { x, y: 1.0, z: 2.0, heading: 9 };
        let mut w = World::new(1, 1, Position::default());
        w.apply(&npc(70, 0));
        w.npcs.get_mut(&70).unwrap().destination = Some(at(90.0));
        let result = |effector, dash, moved| ServerPacket::CastSpellResult { effector, target: Some(70), skill_id: 3123, level: 1, cooldown: 0, hit_time: 0, chain_success: false, dash, moved };
        w.apply(&result(1, Some(at(5.0)), vec![(70, at(6.0)), (1, at(50.0))]));
        assert_eq!((w.position.x, w.npcs[&70].position.x, w.npcs[&70].destination), (5.0, 6.0, None));
        w.apply(&result(70, Some(at(8.0)), vec![]));
        assert_eq!((w.position.x, w.npcs[&70].position.x), (5.0, 8.0));
    }

    #[test]
    fn toggles_and_others_mantras() {
        let mut w = World::new(1, 1, Position::default());
        let toggled = |skill, on| ServerPacket::Toggled { skill, on };
        w.apply(&toggled(1809, true));
        w.apply(&toggled(1657, true));
        w.apply(&toggled(1809, false));
        assert!(w.toggles.contains(&1657) && w.toggles.len() == 1);
        // a death ends them, with or without a word
        w.apply(&ServerPacket::Emotion { sender: 1, emotion: emotion::DIE, state: 0, speed: 0.0, target: None });
        assert!(w.toggles.is_empty());
        // another Chanter's, and nobody's we don't see
        w.apply(&player(50, 0, false, 1));
        for effector in [50, 51] {
            w.apply(&ServerPacket::MantraEffect { effector, aura: 8998 });
        }
        assert!(w.mantra_seen(50, 8998) && !w.mantra_seen(50, 8979) && !w.mantra_seen(51, 8998));
        if let Some(old) = Instant::now().checked_sub(MANTRA_SEEN) {
            w.mantras.insert((50, 8998), old);
            assert!(!w.mantra_seen(50, 8998));
        }
    }

    /// The server's speed is ours as it is, on the ground and in the air.
    #[test]
    fn own_speeds() {
        let mut w = World::new(1, 1, Position::default());
        let speed = |emotion, state, speed| ServerPacket::Emotion { sender: 1, emotion, state, speed, target: None };
        w.apply(&speed(emotion::CHANGE_SPEED, 1, 0.6));
        assert_eq!((w.ground_speed, w.can_glide()), (Some(0.6), false));
        // the flying speed comes before FLY
        w.apply(&speed(emotion::CHANGE_SPEED, 1 | creature_state::FLYING, 4.5));
        assert_eq!((w.ground_speed, w.fly_speed, w.flying), (Some(0.6), Some(4.5), false));
        w.apply(&speed(emotion::FLY, 1 | creature_state::FLYING, 4.5));
        assert!(w.flying);
        w.apply(&speed(emotion::LAND, 1, 0.0));
        assert_eq!((w.ground_speed, w.fly_speed), (Some(0.0), Some(4.5)));
        // a transport's is not ours, and dying changes nothing
        w.on_transport = true;
        w.apply(&speed(emotion::CHANGE_SPEED, 1 | creature_state::FLYING, 12.0));
        w.apply(&speed(emotion::DIE, 7, 3.0));
        assert_eq!((w.ground_speed, w.fly_speed), (Some(0.0), Some(4.5)));
        // at login
        let details = aion_proto::game::sm::PlayerDetails { enemy: false, race: 1, class_id: 9, state: 1, name: "Me".into(), hp_percent: 90, level: 0, abyss_rank: 1, target: 0, speed: Some(7.08) };
        w.apply(&ServerPacket::PlayerInfo { object_id: 1, position: Position::default(), details: Some(details) });
        assert!(w.ground_speed == Some(7.08) && w.can_glide());
        w.abnormals = 1 << 17;
        assert!(!w.can_glide() && !w.held(), "snared");
        w.abnormals = 1 << 4;
        assert!(w.held() && !w.carried(), "rooted");
        w.abnormals = 1 << 9;
        assert!(w.held() && w.carried(), "feared");
        w.abnormals = 1 << 31;
        assert!(!w.held(), "in a sanctuary the client walks on");
        // feared: where the server walks us
        w.apply(&ServerPacket::Move { object_id: 1, position: Position { x: 9.0, ..Position::default() }, move_type: 0, destination: None, platform: None });
        assert_eq!(w.position.x, 9.0);
    }

    #[test]
    fn forced_moves_and_positions() {
        let at = |x| Position { x, y: 1.0, z: 2.0, heading: 0 };
        let mut w = World::new(1, 1, Position { heading: 30, ..Position::default() });
        w.apply(&npc(70, 0));
        w.apply(&player(50, 0, false, 1));
        w.apply(&ServerPacket::GroupInfo { group_id: 7, leader_id: 2, alliance: false });
        w.apply(&member(2, group_event::MOVEMENT));
        w.npcs.get_mut(&70).unwrap().destination = Some(at(90.0));
        for (i, id) in [1, 70, 50, 2].into_iter().enumerate() {
            w.apply(&ServerPacket::ForcedMove { caster: 70, target: id, position: at(10.0 + i as f32) });
            assert_eq!(w.position_of(id).map(|p| (p.x, p.z)), Some((10.0 + i as f32, 2.0)), "{id}");
        }
        assert!(w.position.heading == 30 && w.npcs[&70].destination.is_none());
        w.apply(&ServerPacket::Move { object_id: 50, position: at(40.0), move_type: 0, destination: None, platform: None });
        assert_eq!(w.position_of(50).unwrap().x, 40.0);
        assert!(w.position_of(99).is_none());
        w.world_id = 5;
        assert!(w.position_of(2).is_none(), "a member on another map");
    }

    /// Offline members come with no HP, under several events; going offline is no damage.
    #[test]
    fn offline_members() {
        let mut w = World::new(1, 1, Position::default());
        w.apply(&ServerPacket::GroupInfo { group_id: 7, leader_id: 2, alliance: false });
        let mut send = |event, max_hp| {
            let ServerPacket::GroupMemberInfo(mut m) = member(2, event) else { panic!() };
            (m.max_hp, m.hp) = (max_hp, max_hp);
            w.apply(&ServerPacket::GroupMemberInfo(m));
            let m = &w.group.as_ref().unwrap().members[&2];
            (m.online, m.damage.len())
        };
        assert_eq!(send(group_event::MOVEMENT, 100), (true, 0));
        assert_eq!(send(group_event::DISCONNECTED, 0), (false, 0));
        assert_eq!(send(7, 0), (false, 0));
        assert_eq!(send(5, 0), (false, 0));
        assert_eq!(send(13, 100), (true, 0));
    }

    fn member(object_id: u32, event: u8) -> ServerPacket {
        ServerPacket::GroupMemberInfo(GroupMember {
            group_id: 7,
            object_id,
            max_hp: 100,
            hp: 100,
            max_mp: 100,
            mp: 100,
            map_id: 1,
            copy: 1,
            position: Position::default(),
            class_id: 0,
            level: 10,
            event,
            flying: false,
            name: None,
        })
    }

    #[test]
    fn member_updates_after_leaving_dont_bring_the_group_back() {
        let mut w = World::new(1, 1, Position::default());
        // before any SM_GROUP_INFO
        assert!(w.apply(&member(2, group_event::MOVEMENT)).is_none());
        assert!(w.group.is_none());

        w.apply(&ServerPacket::GroupInfo { group_id: 7, leader_id: 2, alliance: false });
        w.apply(&member(2, group_event::MOVEMENT));
        assert!(w.group.as_ref().unwrap().members.contains_key(&2));

        w.apply(&ServerPacket::LeftGroup);
        assert!(w.group.is_none());
        for event in [group_event::MOVEMENT, group_event::LEAVE] {
            w.apply(&member(2, event));
            assert!(w.group.is_none());
        }
    }

    #[test]
    fn members_of_another_group_arent_ours() {
        let mut w = World::new(1, 1, Position::default());
        w.apply(&ServerPacket::GroupInfo { group_id: 8, leader_id: 1, alliance: false });
        assert!(w.apply(&member(2, group_event::MOVEMENT)).is_none());
        assert!(w.group.as_ref().unwrap().members.is_empty());
        // an alliance's members come with the id of their part of it
        w.apply(&ServerPacket::GroupInfo { group_id: 9, leader_id: 1, alliance: true });
        w.apply(&member(2, group_event::MOVEMENT));
        assert!(w.group.as_ref().unwrap().members.contains_key(&2));
    }

    #[test]
    fn instance_entries_and_cooldowns() {
        use aion_proto::game::sm::{InstanceEntries, InstanceEntry};
        let info = |update, object_id, entries: &[(u32, i32, u32, u32)]| ServerPacket::InstanceInfo {
            update,
            players: vec![InstanceEntries {
                object_id,
                name: "x".into(),
                entries: entries.iter().map(|&(cooltime_id, seconds_left, max, used)| InstanceEntry { cooltime_id, seconds_left, max, used }).collect(),
            }],
        };
        let mut w = World::new(1, 1, Position::default());
        // login: every instance; 8 has 4 of 5 entries used, 9 is used up, 3 has no limit
        w.apply(&info(2, 1, &[(8, 3600, 5, 4), (9, 3600, 2, 2), (3, 0, 0, 0)]));
        assert_eq!(w.my_entry_blocked(8), None);
        assert!(w.my_entry_blocked(9).is_some_and(|d| d > Duration::from_secs(3590)));
        assert_eq!(w.my_entry_blocked(3), None);
        assert_eq!(w.my_entry_blocked(77), None);
        // the fifth entry: the server sends just that instance
        w.apply(&info(2, 1, &[(8, 3600, 5, 5)]));
        assert!(w.my_entry_blocked(8).is_some());
        assert!(w.my_entry_blocked(9).is_some(), "other instances are kept");
        // used up but the reset has passed
        w.apply(&info(2, 1, &[(9, 0, 2, 2)]));
        assert_eq!(w.my_entry_blocked(9), None);
        // a team member's entries, forgotten when they leave
        w.apply(&ServerPacket::GroupInfo { group_id: 7, leader_id: 2, alliance: false });
        w.apply(&member(2, group_event::MOVEMENT));
        w.apply(&info(2, 2, &[(8, 600, 5, 5)]));
        assert!(w.entry_blocked(2, 8).is_some());
        w.apply(&member(2, group_event::LEAVE));
        assert_eq!(w.entry_blocked(2, 8), None);
        // update 0 replaces the player's list
        w.apply(&info(0, 1, &[(3, 0, 0, 0)]));
        assert_eq!(w.my_entry_blocked(8), None);
    }

    #[test]
    fn roll_events() {
        let mut w = World::new(10, 1, Position::default());
        let g = GroupLoot { group: 7, index: 2, count: 1, item_id: 100, corpse: 50, mode: 2, player: 0, value: 1 };
        assert_eq!(w.apply(&ServerPacket::GroupLoot(g)), Some(WorldEvent::RollOffered(g)));
        // someone's roll: nothing to do
        assert_eq!(w.apply(&ServerPacket::GroupLoot(GroupLoot { player: 2, value: 55, ..g })), None);
        let end = |player| ServerPacket::GroupLoot(GroupLoot { player, value: aion_proto::game::sm::GROUP_LOOT_RESULT, ..g });
        assert_eq!(w.apply(&end(1)), Some(WorldEvent::RollEnded { corpse: 50, item_id: 100, won: false, passed: true }));
        assert_eq!(w.apply(&end(10)), Some(WorldEvent::RollEnded { corpse: 50, item_id: 100, won: true, passed: false }));
        assert_eq!(w.apply(&end(2)), Some(WorldEvent::RollEnded { corpse: 50, item_id: 100, won: false, passed: false }));
    }

    #[test]
    fn experience_gained() {
        assert_eq!(exp_gain(None, (500, 1000)), 0);
        assert_eq!(exp_gain(Some((500, 1000)), (800, 1000)), 300);
        // a death takes some back
        assert_eq!(exp_gain(Some((800, 1000)), (700, 1000)), 0);
        // level-up: the rest of the old bar and what is on the new one
        assert_eq!(exp_gain(Some((800, 1000)), (50, 2500)), 250);
        let mut w = World::default();
        w.apply(&ServerPacket::StatUpdateExp { shown: 10, recoverable: 0, need: 400 });
        w.apply(&ServerPacket::StatUpdateExp { shown: 390, recoverable: 0, need: 400 });
        w.apply(&ServerPacket::StatUpdateExp { shown: 20, recoverable: 0, need: 1033 });
        assert_eq!((w.exp_gained, w.exp), (410, Some((20, 1033))));
    }
}
