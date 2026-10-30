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
}

impl SkillTemplate {
    fn new(id: u16) -> Self {
        Self {
            id,
            name: String::new(),
            level: 1,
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
        }
    }

    pub fn is_offensive(&self) -> bool {
        self.target_relation == "ENEMY" && self.first_target == "TARGET" && matches!(self.sub_type.as_str(), "ATTACK" | "DEBUFF")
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
}

const SUPPORTED_START_CONDITIONS: &[&[u8]] = &[b"chain", b"weapon", b"mp", b"hp", b"dp"];

impl SkillData {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let mut reader = Reader::from_str(&text);
        let mut data = SkillData::default();
        let mut cur: Option<SkillTemplate> = None;
        let mut section: Vec<u8> = Vec::new();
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
                        if is_start {
                            cur = Some(s);
                        } else {
                            data.skills.insert(id, s);
                        }
                        continue;
                    }
                    let Some(s) = cur.as_mut() else { continue };
                    match tag.as_slice() {
                        b"startconditions" | b"useconditions" | b"endconditions" | b"effects" if is_start => section = tag.clone(),
                        b"properties" => {
                            s.first_target = attr(&e, b"first_target").unwrap_or_default();
                            s.target_relation = attr(&e, b"target_relation").unwrap_or_default();
                            s.range = attr(&e, b"first_target_range").and_then(|v| v.parse().ok());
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
                        _ if section == b"useconditions" && tag == b"move_casting" => {
                            s.move_casting = attr(&e, b"allow").as_deref() != Some("false");
                        }
                        _ if section == b"endconditions" => {
                            let value = attr(&e, b"value").and_then(|v| v.parse().ok()).unwrap_or(0);
                            match tag.as_slice() {
                                b"mp" => s.mp_cost = value,
                                b"hp" => s.hp_cost = value,
                                b"dp" => s.dp_cost = value,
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
                    b"startconditions" | b"useconditions" | b"endconditions" | b"effects" => section.clear(),
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(data)
    }

    pub fn iter(&self) -> impl Iterator<Item = &SkillTemplate> {
        self.skills.values()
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
