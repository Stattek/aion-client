//! World state built from server packets: own character, nearby NPCs, target, loot.

use std::collections::HashMap;
use std::time::Instant;

use aion_proto::game::sm::{emotion, loot_status, NpcInfo, ServerPacket, StatsInfo};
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
    /// A cutscene started; moves are ignored until CM_PLAY_MOVIE_END is sent.
    MovieStarted(aion_proto::game::sm::PlayMovie),
}

impl World {
    pub fn new(me: u32, world_id: u32, position: Position) -> Self {
        Self { me, world_id, position, ..Default::default() }
    }

    pub fn hp_percent(&self) -> u32 {
        if self.stats.max_hp == 0 {
            100
        } else {
            self.stats.hp * 100 / self.stats.max_hp
        }
    }

    pub fn apply(&mut self, packet: &ServerPacket) -> Option<WorldEvent> {
        match packet {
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
            ServerPacket::PlayerSpawn { world_id, position, .. } => {
                self.world_id = *world_id;
                self.position = *position;
                self.dead = false;
                self.respawned = true;
                self.npcs.clear();
                self.target = None;
                self.open_loot = None;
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
