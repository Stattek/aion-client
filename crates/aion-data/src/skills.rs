//! `skills/skill_templates.xml`: the fields a client needs to decide when and how to use a skill.

use std::collections::HashMap;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::motion::attr;
use crate::{read, DataError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    Active,
    Passive,
    Toggle,
    Charge,
    Provoked,
    Maintain,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    /// Category this skill belongs to.
    pub category: String,
    /// Required category of the previous skill (follow-ups only).
    pub precategory: Option<String>,
    /// Window in ms after the previous skill.
    pub time_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkillMotion {
    pub name: String,
    pub speed: u32,
    pub delay: u32,
    pub instant: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkillTemplate {
    pub id: u16,
    pub name: String,
    pub level: u8,
    /// `group`: the skill's line across ranks (stigmas give skills by group).
    pub group: String,
    pub activation: Activation,
    /// `skillsubtype`: ATTACK, HEAL, BUFF, DEBUFF, …
    pub sub_type: String,
    /// Cooldown in 100 ms units.
    pub cooldown: u32,
    /// Skills with the same id share one cooldown.
    pub cooldown_id: Option<u16>,
    /// Cast time in ms (`duration`; 0 = instant).
    pub cast_ms: u32,
    /// m/s; non-zero for projectiles.
    pub ammo_speed: f32,
    /// TARGET, ME, TARGETORME, …
    pub first_target: String,
    /// ENEMY, FRIEND, …
    pub target_relation: String,
    /// meters; `None` uses the weapon range.
    pub range: Option<f32>,
    pub mp_cost: u32,
    pub hp_cost: u32,
    pub dp_cost: u32,
    pub chain: Option<Chain>,
    /// Allowed main-hand weapon groups (`weapon` start condition).
    pub weapons: Option<Vec<String>>,
    /// First start condition the client logic doesn't evaluate (the skill should be skipped).
    pub unsupported_condition: Option<String>,
    pub move_casting: bool,
    pub motion: Option<SkillMotion>,
    /// Passive that lets the player equip a weapon group, an armour type or shields.
    pub mastery: Option<Mastery>,
    /// Passive that lets the player hold a one-handed weapon in the off-hand (`<wpndual>`,
    /// `WeaponDualEffect`).
    pub dual_wield: bool,
    /// `counter_skill`: usable only for 5 s after the player dodged, parried, blocked or resisted
    /// an attack (`Skill.canUseSkill`; the server ignores the cast silently otherwise).
    pub counter: Option<Counter>,
    /// Items the skill uses up (`<actions><itemuse itemid count>`, e.g. Bandage Heal's
    /// bandages); without them the server refuses it with 1300018.
    pub items: Vec<(u32, u32)>,
    /// Only while riding the mech (`<useconditions><ride_robot/>`, the server's
    /// `isInRobotMode`): most Aethertech skills; cancelled otherwise (1300023).
    pub ride_robot: bool,
    /// Gets the Aethertech into the mech (`<effects><riderobot>`: Embark, a toggle).
    pub mounts_robot: bool,
    /// A Spiritmaster's summon (`<effects><summon npc_id>`, `skillsubtype="SUMMON"`): the spirit's
    /// NPC template and which spirit it is.
    pub summon: Option<(u32, Spirit)>,
    /// A spirit command (`<petorderuseultraskill>`): the spirit casts a skill (SM_SUMMON_USESKILL →
    /// CM_SUMMON_CASTSPELL). Without a spirit the server casts it to no effect, silently.
    pub pet_order: bool,
    /// The spirit command uses the spirit up (`release="true"`: Command: Kamikaze).
    pub pet_release: bool,
    /// Gives the spirit up for the effect (`<petorderunsummon>`: Spirit's Empowerment).
    pub unsummons: bool,
    /// How long the effect lasts, ms: the largest `duration`/`duration2` in `<effects>` (0 = none
    /// given). Buffs of 5 min and more are kept up; shorter ones go out in fights.
    pub buff_ms: u32,
    /// `target_type="AREA"`: also hits what stands around the target.
    pub area: bool,
    /// How long it puts the target to sleep, ms (`<sleep duration2>`; 0 = it doesn't). Any damage
    /// wakes it (`SleepEffect`: `setCancelOnDmg`).
    pub sleep_ms: u32,
    /// How long it roots the target, ms (`<root duration2>`; 0 = it doesn't). It can't walk but
    /// still hits what it reaches; a hit on it frees it, 9 times in 10 for the Mage's Root
    /// (`RootEffect`, `resistchance`).
    pub root_ms: u32,
    /// Its effects do damage (`<spellatk…>`, `<skillatk…>`).
    pub damages: bool,
    /// Its effects keep damage off its target: a shield, dodging, parrying, blocking or resisting,
    /// more max HP (which of the short buffs goes first when several monsters are on us).
    pub defensive: bool,
    /// `target_status`: the `AbnormalState` bits its target must have one of (0 = any state will
    /// do): Remove Shock wants us stunned, knocked back, … The server drops the cast without a
    /// word otherwise (`TargetStatusProperty`).
    pub target_status: u64,
}

/// The server's `AbnormalState` bits that `target_status` names.
fn abnormal_bit(name: &str) -> u64 {
    match name {
        "FEAR" => 1 << 9,
        "STUN" => 1 << 12,
        "STUMBLE" => 1 << 14,
        "STAGGER" => 1 << 15,
        "OPENAERIAL" => 1 << 16,
        "SPIN" => 1 << 19,
        "BIND" => 1 << 20,
        _ => 0,
    }
}

/// A Spiritmaster's spirit, by its summon skill's `group` (Lava is FIRE and Tempest WATER by
/// element, so the element doesn't tell them apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Spirit {
    Earth,
    Fire,
    Water,
    Wind,
    /// Lava (Asmodians), level 50.
    Magma,
    /// Elyos, level 50.
    Tempest,
}

impl Spirit {
    pub fn from_group(group: &str) -> Option<Self> {
        Some(match group {
            "EL_SUMMON_EARTHELEMENTAL" => Spirit::Earth,
            "EL_SUMMON_FIREELEMENTAL" => Spirit::Fire,
            "EL_SUMMON_WATERELEMENTAL" => Spirit::Water,
            "EL_SUMMON_WINDELEMENTAL" => Spirit::Wind,
            "EL_SUMMON_MAGMAELEMENTAL" => Spirit::Magma,
            "EL_SUMMON_TEMPESTELEMENTAL" => Spirit::Tempest,
            _ => return None,
        })
    }
}

/// What a counter skill waits for (`counter_skill`; `AttackStatus.getBaseStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Counter {
    Dodge,
    Parry,
    Block,
    Resist,
}

impl Counter {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "DODGE" => Counter::Dodge,
            "PARRY" => Counter::Parry,
            "BLOCK" => Counter::Block,
            "RESIST" => Counter::Resist,
            _ => return None,
        })
    }
}

impl SkillTemplate {
    fn new(id: u16) -> Self {
        Self {
            id,
            name: String::new(),
            level: 1,
            group: String::new(),
            activation: Activation::Other,
            sub_type: String::new(),
            cooldown: 0,
            cooldown_id: None,
            cast_ms: 0,
            ammo_speed: 0.0,
            first_target: String::new(),
            target_relation: String::new(),
            range: None,
            mp_cost: 0,
            hp_cost: 0,
            dp_cost: 0,
            chain: None,
            weapons: None,
            unsupported_condition: None,
            move_casting: true,
            motion: None,
            mastery: None,
            dual_wield: false,
            counter: None,
            ride_robot: false,
            mounts_robot: false,
            items: Vec::new(),
            summon: None,
            pet_order: false,
            pet_release: false,
            unsummons: false,
            buff_ms: 0,
            area: false,
            sleep_ms: 0,
            root_ms: 0,
            damages: false,
            defensive: false,
            target_status: 0,
        }
    }

    pub fn is_offensive(&self) -> bool {
        // (SUMMONHOMING: Wind/Cyclone Servant, servants the server runs that go for the target)
        self.target_relation == "ENEMY" && self.first_target == "TARGET" && matches!(self.sub_type.as_str(), "ATTACK" | "DEBUFF" | "SUMMONHOMING")
    }

    /// Only holds an enemy (sleep, root) and does no damage: wasted on the one being fought, since
    /// the next hit ends it. (Fear isn't one: the monster runs off and may bring others.)
    pub fn is_hold(&self) -> bool {
        self.is_offensive() && self.sub_type == "DEBUFF" && (self.sleep_ms > 0 || self.root_ms > 0) && !self.damages
    }

    /// A spirit command at an enemy: our spirit casts its skill at the target.
    pub fn is_spirit_command(&self) -> bool {
        self.pet_order && !self.pet_release && self.target_relation == "ENEMY" && self.first_target == "TARGET"
    }

    /// A heal for our spirit (`first_target="MYPET"`).
    pub fn is_pet_heal(&self) -> bool {
        self.sub_type == "HEAL" && self.first_target == "MYPET" && !self.pet_order
    }

    /// A buff for our spirit (`first_target="MYPET"`).
    pub fn is_pet_buff(&self) -> bool {
        self.sub_type == "BUFF" && self.first_target == "MYPET" && !self.pet_order
    }

    /// A buff that lasts 5 min or more: kept up, in fights or not.
    pub fn is_long_buff(&self) -> bool {
        self.buff_ms >= LONG_BUFF_MS
    }

    pub fn is_self_heal(&self) -> bool {
        self.sub_type == "HEAL" && matches!(self.first_target.as_str(), "ME" | "TARGETORME")
    }

    /// A heal that can be cast on another player (a group member).
    pub fn is_friend_heal(&self) -> bool {
        self.sub_type == "HEAL" && matches!(self.first_target.as_str(), "TARGET" | "TARGETORME") && matches!(self.target_relation.as_str(), "FRIEND" | "MYPARTY" | "ALL")
    }

    pub fn is_self_buff(&self) -> bool {
        self.sub_type == "BUFF" && matches!(self.first_target.as_str(), "ME" | "TARGETORME")
    }

    /// Key of the cooldown timer this skill uses.
    pub fn cooldown_key(&self) -> u32 {
        self.cooldown_id.map(|c| 0x1_0000 | c as u32).unwrap_or(self.id as u32)
    }
}

/// Buffs lasting this long (ms) or more are kept up; shorter ones go out in fights.
pub const LONG_BUFF_MS: u32 = 5 * 60 * 1000;

/// What a mastery passive allows (`wpnmastery weapon=…`, `armormastery armor=…`, `shieldmastery`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mastery {
    /// An item group (`SWORD`, `GREATSWORD`, …).
    Weapon(String),
    /// An armour type (`CLOTHES`, `LEATHER`, `CHAIN`, `PLATE`, `ROBE`).
    Armor(String),
    Shield,
}

#[derive(Debug, Default)]
pub struct SkillData {
    skills: HashMap<u16, SkillTemplate>,
    /// Skill ids per `group`.
    groups: HashMap<String, Vec<u16>>,
}

const SUPPORTED_START_CONDITIONS: &[&[u8]] = &[b"chain", b"weapon", b"mp", b"hp", b"dp"];

impl SkillData {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let mut reader = Reader::from_str(&text);
        let mut data = SkillData::default();
        let mut cur: Option<SkillTemplate> = None;
        let mut section: Vec<u8> = Vec::new();
        // Protective Shell: the server casts it whatever our state (`TargetStatusProperty`)
        let mut any_status = false;
        loop {
            let ev = reader.read_event().map_err(|e| DataError::Xml { path: path.into(), message: e.to_string() })?;
            let is_start = matches!(ev, Event::Start(_));
            match ev {
                Event::Start(e) | Event::Empty(e) => {
                    let tag = e.name().as_ref().to_vec();
                    if tag == b"skill_template" {
                        let id = attr(&e, b"skill_id").and_then(|v| v.parse().ok()).unwrap_or(0);
                        let mut s = SkillTemplate::new(id);
                        s.name = attr(&e, b"name").unwrap_or_default();
                        s.level = attr(&e, b"lvl").and_then(|v| v.parse().ok()).unwrap_or(1);
                        s.group = attr(&e, b"group").unwrap_or_default();
                        s.activation = match attr(&e, b"activation").as_deref() {
                            Some("ACTIVE") => Activation::Active,
                            Some("PASSIVE") => Activation::Passive,
                            Some("TOGGLE") => Activation::Toggle,
                            Some("CHARGE") => Activation::Charge,
                            Some("PROVOKED") => Activation::Provoked,
                            Some("MAINTAIN") => Activation::Maintain,
                            _ => Activation::Other,
                        };
                        s.sub_type = attr(&e, b"skillsubtype").unwrap_or_default();
                        s.cooldown = attr(&e, b"cooldown").and_then(|v| v.parse().ok()).unwrap_or(0);
                        s.cooldown_id = attr(&e, b"cooldownId").and_then(|v| v.parse().ok());
                        s.cast_ms = attr(&e, b"duration").and_then(|v| v.parse().ok()).unwrap_or(0);
                        s.ammo_speed = attr(&e, b"ammospeed").and_then(|v| v.parse().ok()).unwrap_or(0.0);
                        any_status = attr(&e, b"stack").as_deref() == Some("RI_PROTECTIONCURTAIN");
                        s.counter = attr(&e, b"counter_skill").as_deref().and_then(Counter::parse);
                        if is_start {
                            cur = Some(s);
                        } else {
                            data.skills.insert(id, s);
                        }
                        continue;
                    }
                    let Some(s) = cur.as_mut() else { continue };
                    // how long the effects last (`duration`: buffs and debuffs; `duration2`: the
                    // shield of Stone Skin and the like)
                    if section == b"effects" {
                        for key in [&b"duration"[..], b"duration2"] {
                            if let Some(ms) = attr(&e, key).and_then(|v| v.parse::<u32>().ok()) {
                                s.buff_ms = s.buff_ms.max(ms);
                            }
                        }
                        let lasts = || attr(&e, b"duration2").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                        match tag.as_slice() {
                            b"sleep" => s.sleep_ms = s.sleep_ms.max(lasts()),
                            b"root" => s.root_ms = s.root_ms.max(lasts()),
                            b"shield" | b"reflector" | b"protect" | b"alwaysblock" | b"alwaysdodge" | b"alwaysparry" | b"alwaysresist" => s.defensive = true,
                            // (within `<statup>`; a minus is the price of an attack buff)
                            b"change" => {
                                let stat = attr(&e, b"stat").unwrap_or_default();
                                let up = attr(&e, b"value").and_then(|v| v.parse::<i32>().ok()).is_some_and(|v| v > 0);
                                s.defensive |= up && matches!(stat.as_str(), "PHYSICAL_DEFENSE" | "EVASION" | "PARRY" | "BLOCK" | "MAGICAL_RESIST" | "MAXHP");
                            }
                            t if t.starts_with(b"spellatk") || t.starts_with(b"skillatk") => s.damages = true,
                            _ => {}
                        }
                    }
                    match tag.as_slice() {
                        b"startconditions" | b"useconditions" | b"endconditions" | b"effects" | b"actions" if is_start => section = tag.clone(),
                        b"properties" => {
                            s.first_target = attr(&e, b"first_target").unwrap_or_default();
                            s.target_relation = attr(&e, b"target_relation").unwrap_or_default();
                            s.range = attr(&e, b"first_target_range").and_then(|v| v.parse().ok());
                            s.area = attr(&e, b"target_type").as_deref() == Some("AREA");
                            if !any_status {
                                s.target_status = attr(&e, b"target_status").map_or(0, |v| v.split_whitespace().map(abnormal_bit).fold(0, |a, b| a | b));
                            }
                        }
                        b"motion" => {
                            s.motion = Some(SkillMotion {
                                name: attr(&e, b"name").unwrap_or_default(),
                                speed: attr(&e, b"speed").and_then(|v| v.parse().ok()).unwrap_or(100),
                                delay: attr(&e, b"delay").and_then(|v| v.parse().ok()).unwrap_or(0),
                                instant: attr(&e, b"instant_skill").as_deref() == Some("true"),
                            })
                        }
                        _ if section == b"startconditions" => {
                            match tag.as_slice() {
                                b"chain" => {
                                    s.chain = Some(Chain {
                                        category: attr(&e, b"category").unwrap_or_default(),
                                        precategory: attr(&e, b"precategory"),
                                        time_ms: attr(&e, b"time").and_then(|v| v.parse().ok()).unwrap_or(0),
                                    })
                                }
                                b"weapon" => s.weapons = attr(&e, b"weapon").map(|w| w.split_whitespace().map(str::to_string).collect()),
                                // what the skill needs to start (DP skills: `<dp value="2000"/>`,
                                // the server refuses them silently below it); costs come from the
                                // end conditions, the larger of the two counts
                                b"mp" | b"hp" | b"dp" => {
                                    let value = attr(&e, b"value").and_then(|v| v.parse().ok()).unwrap_or(0);
                                    let cost = match tag.as_slice() {
                                        b"mp" => &mut s.mp_cost,
                                        b"hp" => &mut s.hp_cost,
                                        _ => &mut s.dp_cost,
                                    };
                                    *cost = (*cost).max(value);
                                }
                                _ => {}
                            }
                            if !SUPPORTED_START_CONDITIONS.contains(&tag.as_slice()) && s.unsupported_condition.is_none() {
                                s.unsupported_condition = Some(String::from_utf8_lossy(&tag).into_owned());
                            }
                        }
                        b"wpnmastery" if section == b"effects" => s.mastery = attr(&e, b"weapon").map(Mastery::Weapon),
                        b"armormastery" if section == b"effects" => s.mastery = attr(&e, b"armor").map(Mastery::Armor),
                        b"shieldmastery" if section == b"effects" => s.mastery = Some(Mastery::Shield),
                        b"wpndual" if section == b"effects" => s.dual_wield = true,
                        b"itemuse" if section == b"actions" => {
                            if let Some(item) = attr(&e, b"itemid").and_then(|v| v.parse().ok()) {
                                s.items.push((item, attr(&e, b"count").and_then(|v| v.parse().ok()).unwrap_or(1)));
                            }
                        }
                        b"summon" if section == b"effects" => {
                            if let Some(npc) = attr(&e, b"npc_id").and_then(|v| v.parse().ok()) {
                                s.summon = Spirit::from_group(&s.group).map(|spirit| (npc, spirit));
                            }
                        }
                        b"petorderuseultraskill" if section == b"effects" => {
                            s.pet_order = true;
                            s.pet_release = attr(&e, b"release").as_deref() == Some("true");
                        }
                        b"petorderunsummon" if section == b"effects" => s.unsummons = true,
                        b"ride_robot" if section == b"useconditions" => s.ride_robot = true,
                        b"riderobot" if section == b"effects" => s.mounts_robot = true,
                        _ if section == b"useconditions" && tag == b"move_casting" => {
                            s.move_casting = attr(&e, b"allow").as_deref() != Some("false");
                        }
                        _ if section == b"endconditions" => {
                            let value = attr(&e, b"value").and_then(|v| v.parse().ok()).unwrap_or(0);
                            match tag.as_slice() {
                                b"mp" => s.mp_cost = s.mp_cost.max(value),
                                b"hp" => s.hp_cost = s.hp_cost.max(value),
                                b"dp" => s.dp_cost = s.dp_cost.max(value),
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                Event::End(e) => match e.name().as_ref() {
                    b"skill_template" => {
                        if let Some(s) = cur.take() {
                            data.skills.insert(s.id, s);
                        }
                    }
                    b"startconditions" | b"useconditions" | b"endconditions" | b"effects" | b"actions" => section.clear(),
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }
        for s in data.skills.values() {
            if !s.group.is_empty() {
                data.groups.entry(s.group.clone()).or_default().push(s.id);
            }
        }
        for ids in data.groups.values_mut() {
            ids.sort_unstable();
        }
        Ok(data)
    }

    /// The skills of a group (`SkillData.getSkillTemplatesByGroup`).
    pub fn in_group(&self, group: &str) -> impl Iterator<Item = &SkillTemplate> {
        self.groups.get(group).into_iter().flatten().filter_map(|id| self.skills.get(id))
    }

    pub fn iter(&self) -> impl Iterator<Item = &SkillTemplate> {
        self.skills.values()
    }

    /// Which spirit an NPC template is (the summon skill that brings it out).
    pub fn spirit_of_npc(&self, npc: u32) -> Option<Spirit> {
        self.skills.values().find_map(|t| t.summon.filter(|(n, _)| *n == npc).map(|(_, s)| s))
    }

    pub fn get(&self, id: u16) -> Option<&SkillTemplate> {
        self.skills.get(&id)
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }
}
