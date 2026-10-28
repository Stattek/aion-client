//! World state built from server packets: own character, nearby NPCs, target, loot, quests,
//! the open NPC dialog and the inventory.

use std::collections::HashMap;
use std::time::Instant;

use aion_proto::game::sm::{emotion, loot_status, quest_status, NpcInfo, QuestEntry, ServerPacket, StatsInfo};
use aion_proto::game::types::Position;

#[derive(Debug, Clone)]
pub struct Npc {
    pub info: NpcInfo,
    pub position: Position,
    pub hp_percent: u8,
    pub dead: bool,
    /// Loot sparkle is on (SM_LOOT_STATUS ENABLE) and nobody looted it yet.
    pub lootable: bool,
    pub seen: Instant,
}

#[derive(Debug, Clone, Default)]
pub struct World {
    pub me: u32,
    pub world_id: u32,
    /// World id as the client reports it (SM_PLAYER_SPAWN; CM_MOVE_IN_AIR carries it).
    pub client_world_id: u32,
    pub position: Position,
    pub stats: StatsInfo,
    pub dead: bool,
    pub npcs: HashMap<u32, Npc>,
    pub target: Option<u32>,
    /// Corpse whose drop list is open, with the item indices still to take.
    pub open_loot: Option<(u32, Vec<u8>)>,
    /// Corpses whose drop list was already handled (most recent last).
    pub loot_taken: Vec<u32>,
    /// Set when the server moved us (spawn/teleport); the bot must send CM_LEVEL_READY again
    /// for SM_PLAYER_SPAWN.
    pub respawned: bool,
    /// Quests in progress (status START, REWARD or LOCKED).
    pub quests: HashMap<u32, QuestEntry>,
    /// Completed quests and how often.
    pub completed: HashMap<u32, u8>,
    /// Quests startable on this map `(id, level reached)` (SM_NEARBY_QUESTS).
    pub nearby_quests: Vec<(u32, bool)>,
    /// Last SM_DIALOG_WINDOW, if a window is open.
    pub dialog: Option<Dialog>,
    /// Inventory: object id → (item id, count).
    pub inventory: HashMap<u32, (u32, u64)>,
    /// Gatherables and static objects in sight: object id → (template id, position).
    pub gatherables: HashMap<u32, (u32, Position)>,
    /// Flight time left and maximum, in seconds of flight (SM_FLY_TIME).
    pub fp: u32,
    pub max_fp: u32,
    /// Flying (own SM_EMOTION FLY until LAND), and the speed the server gave with it.
    pub flying: bool,
    pub fly_speed: Option<f32>,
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
    NpcDied(u32),
    NpcRemoved(u32),
    LootAvailable(u32),
    LootListOpened(u32),
    IDied,
    Respawned,
    AttackRejected(u8),
    HpChanged,
    /// A quest was added, advanced, completed or abandoned.
    QuestChanged(QuestEntry),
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
    /// Own item use cast started (`Some(ms)`) or done.
    ItemUse { item_id: u32, cast_ms: u32 },
    /// The server confirmed our take-off (SM_EMOTION FLY).
    TookOff,
    /// We landed: answer to CM_EMOTION LAND, or the server ended the flight.
    Landed,
    /// A cutscene started; moves are ignored until CM_PLAY_MOVIE_END is sent.
    MovieStarted(aion_proto::game::sm::PlayMovie),
}

impl World {
    pub fn new(me: u32, world_id: u32, position: Position) -> Self {
        Self { me, world_id, client_world_id: world_id, position, ..Default::default() }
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

    pub fn item_count(&self, item_id: u32) -> u64 {
        self.inventory.values().filter(|(id, _)| *id == item_id).map(|(_, n)| n).sum()
    }

    pub fn apply(&mut self, packet: &ServerPacket) -> Option<WorldEvent> {
        match packet {
            ServerPacket::QuestList { quests } => {
                for q in quests {
                    self.quests.insert(q.quest_id, *q);
                }
            }
            ServerPacket::QuestCompletedList { replace, quests } => {
                if *replace {
                    self.completed.clear();
                }
                for &(id, count) in quests {
                    self.completed.insert(id, count.max(1));
                    self.quests.remove(&id);
                }
            }
            ServerPacket::QuestAction { kind: 1 | 2, quest } => {
                if quest.status == quest_status::COMPLETE {
                    self.quests.remove(&quest.quest_id);
                    *self.completed.entry(quest.quest_id).or_insert(0) += 1;
                } else {
                    self.quests.insert(quest.quest_id, *quest);
                }
                return Some(WorldEvent::QuestChanged(*quest));
            }
            ServerPacket::QuestAction { kind: 3, quest } => {
                self.quests.remove(&quest.quest_id);
                return Some(WorldEvent::QuestChanged(*quest));
            }
            ServerPacket::NearbyQuests { quests } => self.nearby_quests = quests.clone(),
            ServerPacket::DialogWindow { object_id, page, quest_id } => {
                let d = Dialog { object_id: *object_id, page: *page, quest_id: *quest_id };
                self.dialog = (*page != 0).then_some(d);
                return Some(WorldEvent::DialogPage(d));
            }
            ServerPacket::InventoryItems { replace, items } => {
                if *replace {
                    self.inventory.clear();
                }
                for i in items {
                    self.inventory.insert(i.object_id, (i.item_id, i.count));
                }
            }
            ServerPacket::InventoryUpdate { object_id, count: Some(count) } => {
                if let Some(entry) = self.inventory.get_mut(object_id) {
                    entry.1 = *count;
                }
            }
            ServerPacket::DeleteItem { object_id } => {
                self.inventory.remove(object_id);
            }
            ServerPacket::TeleportLoc { .. } => return Some(WorldEvent::TeleportStarted),
            ServerPacket::TeleportMap { npc, .. } => return Some(WorldEvent::TeleportMap { npc: *npc }),
            ServerPacket::Windstream { state, success } => return Some(WorldEvent::Windstream { state: *state, success: *success }),
            ServerPacket::GatherableInfo { object_id, template_id, position } => {
                self.gatherables.insert(*object_id, (*template_id, *position));
            }
            ServerPacket::GatherUpdate { action, .. } => return Some(WorldEvent::Gather(*action)),
            ServerPacket::ItemUsageAnimation { player, item_id, cast_ms } if *player == self.me => {
                return Some(WorldEvent::ItemUse { item_id: *item_id, cast_ms: *cast_ms });
            }
            ServerPacket::PlayerInfo { object_id, position } if *object_id == self.me => {
                // moved on the same map (bind point revive, teleport): no map load, no CM_LEVEL_READY
                self.position = Position { heading: self.position.heading, ..*position };
                self.dead = false;
                self.target = None;
                self.dialog = None;
                return Some(WorldEvent::Respawned);
            }
            ServerPacket::UseObject { player, target, time_ms, action } if *player == self.me => {
                return Some(WorldEvent::UseBar { target: *target, time_ms: (*action == 1).then_some(*time_ms) });
            }
            ServerPacket::NpcInfo(info) => {
                self.npcs.insert(
                    info.object_id,
                    Npc {
                        info: info.clone(),
                        position: info.position,
                        hp_percent: info.hp_percent,
                        dead: info.hp_percent == 0,
                        lootable: false,
                        seen: Instant::now(),
                    },
                );
            }
            ServerPacket::Delete { object_id, .. } => {
                self.npcs.remove(object_id);
                self.gatherables.remove(object_id);
                if self.target == Some(*object_id) {
                    self.target = None;
                }
                return Some(WorldEvent::NpcRemoved(*object_id));
            }
            ServerPacket::Move { object_id, position, .. } => {
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    npc.position = *position;
                }
            }
            ServerPacket::StatsInfo(stats) if stats.object_id == self.me || self.me == 0 => {
                self.stats = stats.clone();
                return Some(WorldEvent::HpChanged);
            }
            ServerPacket::StatUpdateMp { mp, max_mp } => {
                self.stats.mp = *mp;
                self.stats.max_mp = *max_mp;
            }
            ServerPacket::FlyTime { current, max } => {
                self.fp = *current;
                self.max_fp = *max;
            }
            ServerPacket::Emotion { sender, emotion: emotion::FLY, speed, .. } if *sender == self.me => {
                self.flying = true;
                self.fly_speed = Some(*speed);
                return Some(WorldEvent::TookOff);
            }
            ServerPacket::Emotion { sender, emotion: emotion::LAND, .. } if *sender == self.me => {
                self.flying = false;
                return Some(WorldEvent::Landed);
            }
            ServerPacket::StatUpdateHp { hp, max_hp } => {
                self.stats.hp = *hp;
                self.stats.max_hp = *max_hp;
                return Some(WorldEvent::HpChanged);
            }
            ServerPacket::AttackStatus { object_id, percent, kind, .. } => {
                if *object_id == self.me {
                    // own HP/MP changes (damage, regeneration, heals) arrive as percentages
                    let max = if matches!(kind, 19..=23) { self.stats.max_mp } else { self.stats.max_hp };
                    let value = (max as u64 * *percent as u64 / 100) as u32;
                    if matches!(kind, 19..=23) {
                        self.stats.mp = value;
                    } else {
                        self.stats.hp = value;
                    }
                    return Some(WorldEvent::HpChanged);
                }
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    // HP-type statuses carry the HP percentage, MP ones (19..=23) the MP percentage
                    if !matches!(kind, 19..=23) {
                        npc.hp_percent = *percent;
                    }
                }
            }
            ServerPacket::Attack { target, target_hp_percent, attacker, attacker_hp_percent } => {
                if let Some(npc) = self.npcs.get_mut(target) {
                    npc.hp_percent = *target_hp_percent;
                }
                if let Some(npc) = self.npcs.get_mut(attacker) {
                    npc.hp_percent = *attacker_hp_percent;
                }
            }
            ServerPacket::TargetSelected { object_id, hp, max_hp, .. } => {
                if let Some(npc) = self.npcs.get_mut(object_id) {
                    if *max_hp > 0 {
                        npc.hp_percent = (*hp as u64 * 100 / *max_hp as u64) as u8;
                    }
                }
            }
            ServerPacket::Emotion { sender, emotion: emotion::DIE, .. } => {
                if *sender == self.me {
                    self.dead = true;
                    return Some(WorldEvent::IDied);
                }
                if let Some(npc) = self.npcs.get_mut(sender) {
                    npc.dead = true;
                    npc.hp_percent = 0;
                    return Some(WorldEvent::NpcDied(*sender));
                }
            }
            ServerPacket::Die { .. } => {
                self.dead = true;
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
                let take = items.iter().filter(|i| !i.needs_confirmation).map(|i| i.index).collect();
                self.open_loot = Some((*corpse, take));
                return Some(WorldEvent::LootListOpened(*corpse));
            }
            ServerPacket::AttackResponse { message, .. } => return Some(WorldEvent::AttackRejected(*message)),
            ServerPacket::PlayMovie(movie) => return Some(WorldEvent::MovieStarted(*movie)),
            ServerPacket::PlayerSpawn { client_world_id, world_id, position } => {
                self.world_id = *world_id;
                self.client_world_id = *client_world_id;
                self.gatherables.clear();
                self.position = *position;
                self.dead = false;
                self.respawned = true;
                self.npcs.clear();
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
    pub fn nearest_attackable(&self, max_dist: f32, max_level: u8, skip: &dyn Fn(u32) -> bool) -> Option<&Npc> {
        self.npcs
            .values()
            .filter(|n| n.info.is_attackable() && !n.dead && n.hp_percent > 0 && n.info.level <= max_level)
            .filter(|n| !skip(n.info.object_id))
            .map(|n| (n, n.position.distance(&self.position)))
            .filter(|(_, d)| *d <= max_dist)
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
