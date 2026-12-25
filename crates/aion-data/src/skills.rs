//! `skills/skill_templates.xml`: the fields a client needs to decide when and how to use a skill.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use quick_xml::events::{BytesStart, Event};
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
    /// Where it hits, for `target_type="AREA"`.
    pub shape: Option<AreaShape>,
    /// HP it gives at once, before the caster's heal boost; 0 for one that only heals over time, whose
    /// first tick comes after `every_ms`. (Saving Grace's `caseheal` heals at once only at half HP or
    /// less, else when the target gets there.)
    pub heal_now: u32,
    pub heal_over_time: Option<HealOverTime>,
    /// Percent of the target's max HP it gives at once (0 = none); a tick's for one that gives a
    /// percentage over time (Acquittal).
    pub heal_percent: u32,
    /// MP it gives its target in all, at once and over time (0 = none, or only a percentage).
    pub mana_now: u32,
    /// `(effectid, basiclvl)` of its effects: one with an id that is already on the target stays off
    /// under a higher level and takes the place of one no higher (`EffectController.searchConflict`).
    pub conflicts: Vec<(u32, u16)>,
    /// `<hostileup>`: 1 raises the target's hate of us, -1 lowers it, 0 has none.
    pub threat: i32,
    /// Only there to raise hate: Taunt, Incite Rage, …
    pub taunt: bool,
    /// What its instant damage is counted from.
    pub hit: HitKind,
    /// Percent of the target's max HP it takes (`<noreducespellatk percent="true">`; 0 = none), besides `hit`.
    pub hit_max_hp: u32,
    /// `shared="true"`: its damage is divided among all it hits.
    pub shared_damage: bool,
    /// Takes its target out of action or holds it (stun, stumble, sleep, fear, root, pull, …), itself
    /// or by a `<subeffect>`.
    pub controls: bool,
    /// `tslot`: only effects in the same slot get in each other's way.
    slot: String,
    /// A shield, protection or reflector: these conflict across slots (`Effects.CONFLICT_TYPES`).
    ward: bool,
    /// `skilltype="PHYSICAL"`.
    physical: bool,
    /// `<subeffect skill_id>`.
    subeffects: Vec<u16>,
}

/// Whom an area skill's circle is around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Centre {
    Caster,
    Target,
}

/// What an area skill hits (`TargetRangeProperty`), in metres and degrees. Distances are between
/// the bound radii, not the centres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AreaShape {
    /// Of the circle, and what `altitude` is counted from.
    pub centre: Centre,
    pub radius: f32,
    /// How far above or below the centre it still hits (1 when the data has none).
    pub altitude: f32,
    /// Not 0: no circle but from the caster on: a cone of `angle` this long, or without an angle a lane
    /// this long, `radius` wide in all.
    pub dist: f32,
    /// The whole angle of the cone (360: all around).
    pub angle: f32,
    /// The cone or lane is behind the caster.
    pub back: bool,
    /// Whoever is this near the centre isn't hit (0 = everyone is).
    pub inner: f32,
}

/// `<heal>`: `amount` every `every_ms`, the first time after `every_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealOverTime {
    pub amount: u32,
    pub every_ms: u32,
    pub for_ms: u32,
}

/// How a skill's instant damage is counted (`AttackUtil.calculateSkillResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HitKind {
    /// No instant damage.
    #[default]
    None,
    /// A full weapon hit, plus `percent` of the physical attack, plus `flat`.
    Weapon { percent: u32, flat: u32 },
    /// `percent` of the magical attack plus `flat`, no weapon hit.
    Magic { percent: u32, flat: u32 },
}

impl HitKind {
    /// Two damaging effects of one skill together.
    fn and(self, other: Self) -> Self {
        use HitKind::*;
        match (self, other) {
            (None, o) | (o, None) => o,
            // (the second weapon hit)
            (Weapon { percent: p, flat: f }, Weapon { percent, flat }) => Weapon { percent: p + percent + 100, flat: f + flat },
            (Magic { percent: p, flat: f }, Magic { percent, flat }) => Magic { percent: p + percent, flat: f + flat },
            (Weapon { percent, flat: f }, Magic { flat, .. }) | (Magic { flat, .. }, Weapon { percent, flat: f }) => Weapon { percent, flat: f + flat },
        }
    }
}

/// Effects that take their target out of action or hold it where it is.
const CONTROLS: &[&[u8]] =
    &[b"stun", b"stumble", b"stagger", b"paralyze", b"sleep", b"fear", b"root", b"simpleroot", b"pulled", b"spin", b"openaerial", b"confuse", b"petrification"];

/// Effects that do damage at once (the server's `DamageEffect`s).
const INSTANT_DAMAGE: &[&[u8]] = &[
    b"skillatk", b"skillatkdraininstant", b"spellatkinstant", b"spellatkdraininstant", b"noreducespellatk", b"procatk_instant", b"delaydamage", b"carvesignet", b"signetburst",
    b"dash", b"backdash", b"movebehind", b"deathblow", b"dispelbuffcounteratk",
];

/// Cooldown ids that don't make effects replace each other (`EffectController.checkEffectCooldownId`:
/// 1 never, 6 only from the tenth on).
const SHARED_COOLDOWNS: [u16; 2] = [1, 6];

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
            shape: None,
            heal_now: 0,
            heal_over_time: None,
            heal_percent: 0,
            mana_now: 0,
            conflicts: Vec::new(),
            threat: 0,
            taunt: false,
            hit: HitKind::None,
            hit_max_hp: 0,
            shared_damage: false,
            controls: false,
            slot: String::new(),
            ward: false,
            physical: false,
            subeffects: Vec::new(),
        }
    }

    /// One effect of `<effects>` (`e`: its position, which every effect has and nothing inside one).
    fn read_effect(&mut self, tag: &[u8], e: &BytesStart, dot: &mut bool) {
        let num = |key: &[u8]| attr(e, key).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
        let is = |key: &[u8]| attr(e, key).as_deref() == Some("true");
        // `EffectTemplate.calculateBaseValue`
        let level = self.level as i32;
        let value = num(b"value").saturating_add(num(b"delta").saturating_mul(level));
        let amount = value.max(0) as u32;
        let percent = is(b"percent");
        let id = num(b"effectid");
        if id > 0 {
            self.conflicts.push((id as u32, num(b"basiclvl").clamp(0, u16::MAX as i32) as u16));
        }
        self.shared_damage |= is(b"shared");
        self.controls |= CONTROLS.contains(&tag);
        self.ward |= matches!(tag, b"shield" | b"protect" | b"reflector" | b"mpshield");
        if INSTANT_DAMAGE.contains(&tag) {
            // (`dispelbuffcounteratk`: `value` is how many buffs it takes off)
            let amount = if tag == b"dispelbuffcounteratk" { num(b"hitvalue").max(0) as u32 } else { amount };
            if tag == b"noreducespellatk" && percent {
                self.hit_max_hp += amount;
            } else {
                let (percent, flat) = if attr(e, b"mode").as_deref() == Some("PERCENT") { (amount, 0) } else { (0, amount) };
                let weapon = self.physical && tag != b"noreducespellatk" && attr(e, b"element").is_none_or(|v| v == "NONE");
                self.hit = self.hit.and(if weapon { HitKind::Weapon { percent, flat } } else { HitKind::Magic { percent, flat } });
            }
        }
        match tag {
            b"spellatk" | b"spellatkdrain" | b"poison" | b"bleed" => *dot = true,
            b"healinstant" | b"prochealinstant" if percent => self.heal_percent += amount,
            b"healinstant" | b"prochealinstant" => self.heal_now += amount,
            b"caseheal" => match (attr(e, b"type").as_deref(), percent) {
                (Some("HP"), true) => self.heal_percent += amount,
                (Some("HP"), false) => self.heal_now += amount,
                (Some("MP"), false) => self.mana_now += amount,
                _ => {}
            },
            // (`heal_over_time` has no percentages)
            b"heal" if percent => self.heal_percent = self.heal_percent.max(amount),
            b"heal" => {
                let (every_ms, for_ms) = (num(b"checktime").max(0) as u32, num(b"duration2").max(0) as u32);
                if amount > 0 && every_ms > 0 {
                    let more = self.heal_over_time.filter(|h| (h.every_ms, h.for_ms) == (every_ms, for_ms)).map_or(0, |h| h.amount);
                    self.heal_over_time = Some(HealOverTime { amount: amount + more, every_ms, for_ms });
                }
            }
            b"mphealinstant" | b"procmphealinstant" if !percent => self.mana_now += amount,
            b"mpheal" if !percent => self.mana_now += amount * (num(b"duration2").max(0) / num(b"checktime").max(1)) as u32,
            // (Taunt: `value="1"`, the hate is in `hopb`)
            b"hostileup" => self.threat = if value < 0 { -1 } else { 1 },
            _ => {}
        }
    }

    /// The whole template is read.
    fn finish(&mut self, dot: bool) {
        let harmless = self.hit == HitKind::None && self.hit_max_hp == 0 && !dot && !self.damages;
        self.taunt = self.target_relation == "ENEMY" && self.threat > 0 && harmless && self.sub_type != "ATTACK";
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

    /// Gives HP, at once or over time.
    fn heals(&self) -> bool {
        (self.heal_now > 0 || self.heal_percent > 0 || self.heal_over_time.is_some()) && self.target_relation != "ENEMY"
    }

    /// Can be cast on another player (a group member).
    fn for_friends(&self) -> bool {
        matches!(self.first_target.as_str(), "TARGET" | "TARGETORME") && matches!(self.target_relation.as_str(), "FRIEND" | "MYPARTY" | "ALL")
    }

    /// A heal for ourselves, whatever its subtype (Healing Burst has none, Second Wind is a BUFF).
    pub fn is_self_heal(&self) -> bool {
        self.heals() && matches!(self.first_target.as_str(), "ME" | "TARGETORME")
    }

    /// A heal that can be cast on another player (a group member).
    pub fn is_friend_heal(&self) -> bool {
        self.heals() && self.for_friends()
    }

    /// Gives another player mana and no HP (the Bards' Resonating Melody).
    pub fn is_mana_song(&self) -> bool {
        self.mana_now > 0 && !self.heals() && self.for_friends()
    }

    /// A long buff that can be cast on another player, in the group or not.
    pub fn is_friend_buff(&self) -> bool {
        self.sub_type == "BUFF" && self.for_friends() && self.target_relation != "MYPARTY" && self.is_long_buff() && !self.area && self.unsupported_condition.is_none()
    }

    /// Its effects and those of `on` with the same id, as (our level, its level).
    fn shared_effects<'a>(&'a self, on: &'a SkillTemplate) -> impl Iterator<Item = (u16, u16)> + 'a {
        let meet = self.slot == on.slot || (self.ward && on.ward);
        self.conflicts.iter().filter(move |_| meet).flat_map(|&(id, lvl)| on.conflicts.iter().filter(move |(i, _)| *i == id).map(move |&(_, l)| (lvl, l)))
    }

    /// The server refuses it while `on` is on the target (`EffectController.isConflicting`).
    pub fn beaten_by(&self, on: &SkillTemplate) -> bool {
        self.shared_effects(on).any(|(ours, its)| its > ours)
    }

    /// It ends `on`, when `on` is on the target: the same effect no higher, or two buffs with one
    /// cooldown (Robe of Flame and Robe of Cold, `EffectController.checkEffectCooldownId`).
    pub fn replaces(&self, on: &SkillTemplate) -> bool {
        let same_cooldown = || {
            self.sub_type == "BUFF"
                && on.sub_type == "BUFF"
                && self.slot == on.slot
                && self.slot != "NOSHOW"
                && self.cooldown_id.is_some_and(|c| !SHARED_COOLDOWNS.contains(&c) && on.cooldown_id == Some(c))
        };
        !self.beaten_by(on) && (self.shared_effects(on).next().is_some() || same_cooldown())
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
        // it does damage over time
        let mut dot = false;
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
                        s.slot = attr(&e, b"tslot").unwrap_or_default();
                        s.physical = attr(&e, b"skilltype").as_deref() == Some("PHYSICAL");
                        dot = false;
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
                        if attr(&e, b"e").is_some() {
                            s.read_effect(&tag, &e, &mut dot);
                        } else if tag == b"subeffect" {
                            s.subeffects.extend(attr(&e, b"skill_id").and_then(|v| v.parse::<u16>().ok()));
                        }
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
                            let metres = |key: &[u8]| attr(&e, key).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
                            s.shape = s.area.then(|| AreaShape {
                                centre: if s.first_target == "ME" { Centre::Caster } else { Centre::Target },
                                radius: metres(b"effective_range"),
                                altitude: Some(metres(b"effective_altitude")).filter(|a| *a > 0.0).unwrap_or(1.0),
                                dist: metres(b"effective_dist"),
                                angle: metres(b"effective_angle"),
                                back: attr(&e, b"direction").as_deref() == Some("BACK"),
                                inner: metres(b"ineffective_range"),
                            });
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
                        if let Some(mut s) = cur.take() {
                            s.finish(dot);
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
        // (a subeffect's own subeffects aren't followed: none of them controls)
        let controlling: HashSet<u16> = data.skills.values().filter(|s| s.controls).map(|s| s.id).collect();
        for s in data.skills.values_mut() {
            s.controls |= s.subeffects.iter().any(|id| controlling.contains(id));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> Option<SkillData> {
        let dir = std::env::var_os("AION_STATIC_DATA")?;
        Some(SkillData::load(&Path::new(&dir).join("skills/skill_templates.xml")).unwrap())
    }

    #[test]
    fn heals_and_mana() {
        let Some(data) = data() else { return };
        let s = |id| data.get(id).unwrap();
        for (id, now) in [(1843, 594), (3951, 1353), (1852, 2709), (3925, 1917)] {
            let t = s(id);
            assert_eq!((t.heal_now, t.heal_percent, t.heal_over_time, t.mana_now), (now, 0, None, 0), "{}", t.name);
            assert!(t.is_friend_heal() && t.is_self_heal() && !t.is_mana_song(), "{}", t.name);
        }
        // Recovery Spell: at once, then every 2 s
        assert_eq!((s(1858).heal_now, s(1858).heal_over_time), (771, Some(HealOverTime { amount: 771, every_ms: 2000, for_ms: 6000 })));
        // Light of Rejuvenation heals over time only
        assert!(s(3939).is_friend_heal());
        assert_eq!((s(3939).heal_now, s(3939).heal_over_time), (0, Some(HealOverTime { amount: 30, every_ms: 2000, for_ms: 30_000 })));
        // Word of Life, for the group: `value` + `delta` × level
        assert_eq!(s(1729).heal_over_time.map(|h| h.amount), Some(315 + 14 * 3));
        assert!(s(1729).is_self_heal() && !s(1729).is_friend_heal());
        // Second Wind, a BUFF: 35 % of max HP
        assert_eq!((s(648).heal_now, s(648).heal_percent, s(648).is_self_heal()), (0, 35, true));
        // Acquittal, 20 % every 2 s
        assert_eq!((s(4220).heal_percent, s(4220).is_self_heal()), (20, true));
        for id in (4375..=4380).chain(4567..=4568) {
            let t = s(id);
            assert!(t.is_mana_song() && !t.is_friend_heal() && !t.is_self_heal() && t.heal_now == 0, "{id} {}", t.name);
        }
        assert_eq!((s(4375).mana_now, s(4567).mana_now), (765 + 15 * 240, 1086));
        // Reverse Condition swaps HP and MP; Gain Mana is for oneself
        assert!(!s(3904).is_self_heal() && !s(3904).is_friend_heal() && !s(3904).is_mana_song());
        assert!(!s(1192).is_self_heal() && !s(1192).is_mana_song() && s(1192).mana_now > 0);
    }

    #[test]
    fn buffs_in_each_others_way() {
        let Some(data) = data() else { return };
        let s = |id| data.get(id).unwrap();
        // Blessing of Rock, Protectorate's Prayer, Blessing of Guardianship, Etude: strongest first
        let line = [1756, 1689, 1684, 4449].map(s);
        for (i, strong) in line.iter().enumerate() {
            assert!(strong.is_friend_buff(), "{}", strong.name);
            assert!(strong.conflicts.iter().any(|(id, _)| *id == 916601));
            assert!(strong.replaces(strong) && !strong.beaten_by(strong), "cast again");
            for weak in &line[i + 1..] {
                assert!(weak.beaten_by(strong) && !weak.replaces(strong), "{} under {}", weak.name, strong.name);
                assert!(strong.replaces(weak) && !strong.beaten_by(weak), "{} over {}", strong.name, weak.name);
            }
        }
        // Robe of Flame and Robe of Cold: one cooldown, one robe
        let (flame, cold) = (s(1296), s(1238));
        assert!(flame.replaces(cold) && cold.replaces(flame) && !flame.beaten_by(cold) && !cold.beaten_by(flame));
        assert!(!flame.is_friend_buff(), "only for oneself");
        assert!(!flame.replaces(line[0]) && !line[0].replaces(flame));
    }

    #[test]
    fn hate() {
        let Some(data) = data() else { return };
        let s = |id| data.get(id).unwrap();
        assert!(s(2981).taunt && s(2981).threat == 1, "Taunt");
        assert!(s(2945).taunt && s(2945).threat == 1, "Incite Rage");
        assert!(!s(517).taunt && s(517).threat == 1, "Mocking Blast hits too");
        assert!(!s(1477).taunt && s(1477).threat == -1, "Boon of Peace");
        assert_eq!(s(2864).threat, 0);
    }

    #[test]
    fn what_boss_skills_do() {
        let Some(data) = data() else { return };
        let s = |id| data.get(id).unwrap();
        // Wide Area Wrathful Strike II: stumbles by its subeffect 8218
        let t = s(17553);
        assert_eq!(t.shape, Some(AreaShape { centre: Centre::Target, radius: 17.0, altitude: 17.0, dist: 0.0, angle: 0.0, back: false, inner: 0.0 }));
        assert_eq!((t.hit, t.controls), (HitKind::Weapon { percent: 60, flat: 0 }, true));
        // Wrath of Deity General: one target
        assert_eq!((s(18009).shape, s(18009).hit, s(18009).controls), (None, HitKind::Weapon { percent: 0, flat: 100_000 }, false));
        // Decrease Attack, Ranged Blindness
        for id in [17387, 17576] {
            assert!(s(id).shape.is_some() && s(id).hit == HitKind::None && !s(id).controls, "{id}");
        }
        assert!(matches!(s(1282).hit, HitKind::Magic { .. }), "Flame Bolt");
        // Brandish Tail: the half circle behind; Flame Trap: not right at it
        let tail = s(19563).shape.unwrap();
        assert!(tail.back && (tail.dist, tail.angle) == (15.0, 180.0));
        assert_eq!(s(20970).shape.map(|a| (a.centre, a.inner, a.radius)), Some((Centre::Caster, 28.0, 45.0)));
        assert!(s(20898).shared_damage && !s(17553).shared_damage, "Absolute Pain");
        assert_eq!((s(20430).hit, s(20430).hit_max_hp), (HitKind::None, 90), "Fatal Fury");
        // no area without a shape, and none with a height of 0
        assert!(data.iter().all(|t| t.area == t.shape.is_some() && t.shape.is_none_or(|a| a.altitude > 0.0)));
    }

    #[test]
    fn hits_add_up() {
        let (w, m) = (|percent, flat| HitKind::Weapon { percent, flat }, |percent, flat| HitKind::Magic { percent, flat });
        assert_eq!(HitKind::None.and(m(10, 5)), m(10, 5));
        assert_eq!(w(60, 0).and(w(0, 50)), w(160, 50), "two weapon hits");
        assert_eq!(m(0, 616).and(m(0, 183)), m(0, 799));
        assert_eq!(m(0, 100).and(w(20, 5)), w(20, 105));
    }
}
