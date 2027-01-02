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
    /// So often in a row (`selfcount`, 1 as a rule), its own cooldown notwithstanding.
    pub repeats: u32,
    /// So often the previous skill must have landed (`precount`, 1 as a rule).
    pub after: u32,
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
    /// The weapon's range comes on top of `range` (`awr`, most melee skills).
    pub add_weapon_range: bool,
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
    /// The percent a weapon mastery adds to the damage, and whether to magical (`MAGICAL_ATTACK`) damage.
    pub mastery_bonus: (f32, bool),
    /// What the skill needs in the off-hand (`<lefthandweapon>`).
    pub off_hand: Option<OffHandNeed>,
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
    /// Flight time it gives back at once, `value` and `delta` (wind serums): see [`SkillTemplate::flight_refill`].
    pub flight_now: (u32, u32),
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
    /// Only there to lower it: Calming Whisper, Boon of Peace, …
    pub shed: bool,
    /// A taunt whose hate is mostly gone again after 5 s (`temp_value`: Incite Rage): to get a foe back with.
    pub taunt_burst: bool,
    /// What its instant damage is counted from.
    pub hit: HitKind,
    /// Percent of the target's max HP it takes (`<noreducespellatk percent="true">`; 0 = none), besides `hit`.
    pub hit_max_hp: u32,
    /// How its instant damage can be kept off (`None`: it does none).
    pub attack: Option<Attack>,
    /// What it keeps off whoever it is on.
    pub guard: Guard,
    /// `shared="true"`: its damage is divided among all it hits.
    pub shared_damage: bool,
    /// Takes its target out of action or holds it (stun, stumble, sleep, fear, root, pull, …), itself
    /// or by a `<subeffect>`.
    pub controls: bool,
    /// `<fear>`: its target runs from whoever cast it, and may bring others.
    pub fears: bool,
    /// `tslot`: only effects in the same slot get in each other's way.
    slot: String,
    /// A shield, protection or reflector: these conflict across slots (`Effects.CONFLICT_TYPES`).
    ward: bool,
    /// `skilltype="PHYSICAL"`.
    physical: bool,
    /// `skilltype="MAGICAL"`.
    magical: bool,
    /// `<evade>`: Remove Shock.
    evade: bool,
    /// `<subeffect skill_id>`.
    subeffects: Vec<u16>,
    /// Which mantra it is, if one (a toggle).
    pub mantra: Option<Mantra>,
    pub aura: Option<Aura>,
    /// `stack`: of two effects with one only the newer stays.
    pub stack: String,
    /// The conditions to start it that only some situations meet (`unsupported_condition` is the first).
    pub needs: Vec<Need>,
    /// How many an area skill hits at most (`target_maxcount`; 0 = not given).
    pub max_targets: u32,
    /// Leaves runes on its target (`<carvesignet>`).
    pub carves: Option<Carve>,
    /// Does its damage by the runes on the target and takes them off: the kind (`SIGNET1`) and how many count.
    pub bursts: Option<(String, u8)>,
    /// `<skillcharge value>`: cast, then let go at a later step (`ChargeData`).
    pub charge: Option<u32>,
    /// What it puts out there (a trap, a servant, a totem, an area): its NPC and how many seconds it stays.
    pub places: Option<Placed>,
    /// Takes debuffs off its target.
    pub cleanses: Vec<Cleanse>,
    /// How its own effect is taken off: `dispel_category`, `req_dispel_level` and `req_dispel_count`.
    pub dispelled_by: (Dispel, u8, u32),
    /// `AbnormalState` bits of what it does to its target (`ailments`), by the effects' names.
    pub ailments: u64,
    /// Brings the dead back (`<resurrect>`).
    pub resurrects: bool,
    /// Whoever has it may rise where they fell (`<rebirth>`), and with how many percent of their HP.
    pub rebirth: Option<u32>,
    /// Percent of the target's max MP it gives in all.
    pub mana_percent: u32,
    /// Swaps our HP and MP (`<switchhpmp>`).
    pub swaps_hp_mp: bool,
    /// Percent of its HP a healing skill takes from its target (Spirit Absorption: `value="-10"`).
    pub drains_percent: u32,
    /// The cooldown ids it ends (`<skillcooltimereset>`), from, to.
    pub resets: Option<(u16, u16)>,
    /// Takes the caster `distance` metres ahead or back (`<randommoveloc>`).
    pub leap: Option<Leap>,
    /// Makes us unseen (`<hide>`) …
    pub hides: bool,
    /// … or those who hide seen (`<search>`).
    pub reveals: bool,
    /// Flight time it gives back (`<fphealinstant>`, `<fpheal>`: seconds, or percent for some).
    pub flight_time: u32,
    /// What a toggle costs while it is on.
    pub upkeep: Option<Upkeep>,
    /// Takes its target's hits on itself (`<protect>`): within so many metres.
    pub protects: Option<f32>,
    /// A provoked effect or a second skill the caster gets with it (`penalty_skill_id`).
    pub penalty: Option<u16>,
    /// The stats it changes: name, by how much, in percent or not.
    pub changes: Vec<(String, i32, bool)>,
    /// The tags of its effects, in order: what nothing else here tells.
    pub effects: Vec<String>,
}

/// A start condition of a skill that only some situations meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The selected target is a player (`<target value="PC">`) …
    Player,
    /// … or a monster.
    Monster,
    /// 10 s since the last fight (`<combatcheck>`).
    Calm,
    TargetFlying,
    TargetOnGround,
    /// We fly …
    Flying,
    /// … or don't.
    OnGround,
    /// Transformed.
    Form,
}

/// `<carvesignet>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carve {
    /// The kind, `SIGNET1`: the `stack` of the effects.
    pub kind: String,
    pub adds: u8,
    /// It leaves the runes as they are from so many on.
    pub up_to: u8,
}

/// What `<summontrap>`, `<summonservant>`, `<summontotem>` and `<summonskillarea>` put out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub what: PlacedKind,
    pub npc: u32,
    pub secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacedKind {
    Trap,
    Servant,
    Totem,
    Area,
}

/// `dispel_category` (`DispelCategoryType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dispel {
    /// Nothing takes it off.
    #[default]
    Never,
    Buff,
    /// Whatever takes buffs or debuffs off, and what feeds on them (Ignite Aether).
    All,
    /// Any debuff cleansing does.
    Debuff,
    Physical,
    Mental,
    Stun,
    Other,
}

/// What a skill takes off its target (`<dispeldebuff…>`, `<dispel dispeltype="EFFECTTYPE">`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleanse {
    /// `Debuff`: any, `Physical`, `Mental`, or `Other`: those whose effects are in `ailments`.
    pub what: Dispel,
    pub ailments: u64,
    /// Only effects with a `req_dispel_level` no higher.
    pub level: u8,
    /// What it takes of an effect's `req_dispel_count` with each cast.
    pub power: u32,
    /// So many effects at most.
    pub count: u32,
}

/// `<randommoveloc>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Leap {
    pub back: bool,
    pub distance: f32,
}

/// `<periodicactions>` of a toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Upkeep {
    pub every_ms: u32,
    pub mp: u32,
    pub hp: u32,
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

/// What the server lets keep an attack skill's damage off (`EffectTemplate.isDodgedOrResisted`,
/// `AttackUtil.calculateSkillResult`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Attack {
    /// Its damage has an element: magic resistance goes against it, else evasion. (Not by
    /// `skilltype`: 105 areas of type MAGICAL do plain physical damage.)
    pub magical: bool,
    /// `noresist` or `cannotmiss`: neither evaded nor resisted.
    pub sure: bool,
    /// `cannotmiss`: not parried either.
    pub cannot_miss: bool,
    /// Shields see a magical hit (`HitType.MAHIT`), else a physical one. This one is by `skilltype`.
    pub spell: bool,
}

/// What a buff does against attacks (`AttackStatusObserver`, `AttackShieldObserver`, stats).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Guard {
    /// So many hits evaded, resisted or parried for certain (`alwaysdodge`, …). Normal hits use
    /// them up too.
    pub dodges: u32,
    pub resists: u32,
    pub parries: u32,
    /// More evasion, magic resistance and physical defence.
    pub evasion: u32,
    pub resistance: u32,
    pub defence: u32,
    pub shield: Option<Shield>,
}

impl Guard {
    /// It keeps something off at all.
    pub fn any(&self) -> bool {
        *self != Guard::default()
    }
}

/// `<shield>`: takes `per_hit` (percent or HP) of each hit, `total` HP in all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shield {
    pub percent: bool,
    pub per_hit: u32,
    pub total: u32,
    /// Only against magical (`true`) or physical hits.
    pub only: Option<bool>,
}

/// A parried skill still does this much (`AttackUtil.calculateSkillResult`).
const PARRIED: f32 = 0.6;
/// The most evasion and magic resistance can do (`StatCapUtil`: 300 and 900 in 1 000).
const EVASION_CAP: f32 = 0.3;
const RESISTANCE_CAP: f32 = 0.9;
/// A guard that has its answer to an attack from this share of it on (`SkillTemplate::matches`).
const MATCHES_FROM: f32 = 0.2;

/// `AbnormalState` bits in which only skills with an `<evade>` work (`CANT_ATTACK_STATE`,
/// `Skill.canUseSkill`), and those that rule out the magical and the physical ones.
const CANT_ACT: u64 = 1 << 2 | 1 << 3 | 1 << 9 | 1 << 11 | 1 << 12 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 19 | 1 << 22 | 1 << 31;
const SILENCE: u64 = 1 << 8;
const BIND: u64 = 1 << 20;

/// Whether those `AbnormalState` bits keep us from acting at all, Remove Shock aside.
pub fn cant_act(abnormals: u64) -> bool {
    abnormals & CANT_ACT != 0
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

/// The `AbnormalState` bit of an effect, by its tag or its `EffectType` (case aside); 0 for one without.
fn ailment(name: &[u8]) -> u64 {
    match name.to_ascii_lowercase().as_slice() {
        b"buffbind" | b"bind" => BIND,
        b"buffsilence" | b"silence" => SILENCE,
        b"poison" => 1 << 0,
        b"bleed" => 1 << 1,
        b"paralyze" => 1 << 2,
        b"sleep" => 1 << 3,
        b"root" | b"simpleroot" => 1 << 4,
        b"blind" => 1 << 5,
        b"disease" => 1 << 7,
        b"fear" => 1 << 9,
        b"curse" => 1 << 10,
        b"stun" => 1 << 12,
        b"petrification" => 1 << 13,
        b"stumble" => 1 << 14,
        b"stagger" => 1 << 15,
        b"openaerial" => 1 << 16,
        b"snare" => 1 << 17,
        b"slow" => 1 << 18,
        b"spin" => 1 << 19,
        b"confuse" => 1 << 11,
        b"deform" => 1 << 21,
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
            add_weapon_range: false,
            mp_cost: 0,
            hp_cost: 0,
            dp_cost: 0,
            chain: None,
            weapons: None,
            unsupported_condition: None,
            move_casting: true,
            motion: None,
            mastery: None,
            mastery_bonus: (0.0, false),
            off_hand: None,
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
            flight_now: (0, 0),
            heal_over_time: None,
            heal_percent: 0,
            mana_now: 0,
            conflicts: Vec::new(),
            threat: 0,
            taunt: false,
            shed: false,
            taunt_burst: false,
            hit: HitKind::None,
            hit_max_hp: 0,
            attack: None,
            guard: Guard::default(),
            shared_damage: false,
            controls: false,
            fears: false,
            slot: String::new(),
            ward: false,
            physical: false,
            magical: false,
            evade: false,
            subeffects: Vec::new(),
            mantra: None,
            aura: None,
            stack: String::new(),
            needs: Vec::new(),
            max_targets: 0,
            carves: None,
            bursts: None,
            charge: None,
            places: None,
            cleanses: Vec::new(),
            dispelled_by: (Dispel::Never, 0, 0),
            ailments: 0,
            resurrects: false,
            rebirth: None,
            mana_percent: 0,
            swaps_hp_mp: false,
            drains_percent: 0,
            resets: None,
            leap: None,
            hides: false,
            reveals: false,
            flight_time: 0,
            upkeep: None,
            protects: None,
            penalty: None,
            changes: Vec::new(),
            effects: Vec::new(),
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
        self.effects.push(String::from_utf8_lossy(tag).into_owned());
        self.ailments |= ailment(tag);
        let small = |key: &[u8]| num(key).clamp(0, u8::MAX as i32) as u8;
        let placed = |what| Some(Placed { what, npc: num(b"npc_id").max(0) as u32, secs: num(b"time").max(0) as u32 });
        let cleanse = |what| Cleanse { what, ailments: 0, level: small(b"dispel_level"), power: num(b"power").saturating_add(num(b"dpower").saturating_mul(level)).max(0) as u32, count: amount };
        match tag {
            b"carvesignet" => self.carves = attr(e, b"signet").map(|kind| Carve { kind, adds: small(b"signet_increment").max(1), up_to: small(b"signet_cap") }),
            b"signetburst" => self.bursts = attr(e, b"signet").map(|kind| (kind, small(b"signetlvl"))),
            b"summontrap" => self.places = placed(PlacedKind::Trap),
            b"summonservant" => self.places = placed(PlacedKind::Servant),
            b"summontotem" => self.places = placed(PlacedKind::Totem),
            b"summonskillarea" => self.places = placed(PlacedKind::Area),
            b"dispeldebuff" => self.cleanses.push(cleanse(Dispel::Debuff)),
            b"dispeldebuffphysical" => self.cleanses.push(cleanse(Dispel::Physical)),
            b"dispeldebuffmental" => self.cleanses.push(cleanse(Dispel::Mental)),
            // (its `<effecttype>`s follow)
            b"dispel" if attr(e, b"dispeltype").as_deref() == Some("EFFECTTYPE") => {
                self.cleanses.push(Cleanse { what: Dispel::Other, ailments: 0, level: small(b"dispel_level"), power: num(b"power").max(0) as u32, count: num(b"count").max(0) as u32 })
            }
            b"resurrect" | b"resurrectpos" => self.resurrects = true,
            b"rebirth" => self.rebirth = Some(num(b"resurrect_percent").max(0) as u32),
            b"mphealinstant" | b"procmphealinstant" if percent => self.mana_percent += amount,
            b"mpheal" if percent => self.mana_percent += amount * (num(b"duration2").max(0) / num(b"checktime").max(1)) as u32,
            b"switchhpmp" => self.swaps_hp_mp = true,
            b"healinstant" if percent && value < 0 => self.drains_percent = value.unsigned_abs(),
            b"skillcooltimereset" => self.resets = Some((num(b"first_cd").clamp(0, u16::MAX as i32) as u16, num(b"last_cd").clamp(0, u16::MAX as i32) as u16)),
            b"randommoveloc" => self.leap = Some(Leap { back: num(b"direction") == 1, distance: num(b"distance") as f32 }),
            b"hide" => self.hides = true,
            b"search" => self.reveals = true,
            b"fphealinstant" | b"fpheal" => self.flight_time += amount,
            b"protect" => self.protects = Some(num(b"radius") as f32),
            _ => {}
        }
        self.shared_damage |= is(b"shared");
        self.controls |= CONTROLS.contains(&tag);
        self.fears |= tag == b"fear";
        self.ward |= matches!(tag, b"shield" | b"protect" | b"reflector" | b"mpshield");
        if INSTANT_DAMAGE.contains(&tag) {
            // (the first one decides: without it none of the others lands, `Effect.initialize`)
            if self.attack.is_none() {
                self.attack = Some(Attack {
                    magical: attr(e, b"element").is_some_and(|v| v != "NONE"),
                    sure: is(b"noresist") || is(b"cannotmiss"),
                    cannot_miss: is(b"cannotmiss"),
                    spell: self.magical && tag != b"noreducespellatk",
                });
            }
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
            b"procfphealinstant" if !percent => self.flight_now = (num(b"value").max(0) as u32, num(b"delta").max(0) as u32),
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
            b"hostileup" => {
                self.threat = if value < 0 { -1 } else { 1 };
                self.taunt_burst = num(b"temp_value") > 0;
            }
            b"evade" => self.evade = true,
            b"alwaysdodge" => self.guard.dodges += amount,
            b"alwaysresist" => self.guard.resists += amount,
            b"alwaysparry" => self.guard.parries += amount,
            b"shield" => {
                // (the few that work by chance, or only against hits from behind, … don't count)
                let only = match attr(e, b"hittype").as_deref() {
                    None | Some("EVERYHIT" | "SKILL") => Some(None),
                    Some("PHHIT") => Some(Some(false)),
                    Some("MAHIT") => Some(Some(true)),
                    _ => None,
                };
                let certain = attr(e, b"hittypeprob2").is_none_or(|v| v == "100");
                if let Some(only) = only.filter(|_| certain) {
                    let per_hit = num(b"hitvalue").saturating_add(num(b"hitdelta").saturating_mul(level)).max(0) as u32;
                    self.guard.shield = Some(Shield { percent, per_hit, total: amount, only });
                }
            }
            _ => {}
        }
    }

    /// The whole template is read.
    fn finish(&mut self, dot: bool) {
        let harmless = self.hit == HitKind::None && self.hit_max_hp == 0 && !dot && !self.damages;
        let only_hate = self.target_relation == "ENEMY" && harmless && self.sub_type != "ATTACK";
        self.taunt = only_hate && self.threat > 0;
        self.shed = only_hate && self.threat < 0;
        self.taunt_burst &= self.taunt;
    }

    pub fn is_offensive(&self) -> bool {
        // (SUMMONHOMING: Wind/Cyclone Servant, servants the server runs that go for the target)
        // (NONE: Aether's Hold, Magic Fist, Aegis Breaker, … do damage all the same)
        let strikes = self.sub_type == "NONE" && self.hit != HitKind::None;
        self.target_relation == "ENEMY" && self.first_target == "TARGET" && (strikes || matches!(self.sub_type.as_str(), "ATTACK" | "DEBUFF" | "SUMMONHOMING"))
    }

    /// Only holds an enemy (sleep, root) and does no damage: wasted on the one being fought, since
    /// the next hit ends it. (Fear isn't one: the monster runs off and may bring others.)
    pub fn is_hold(&self) -> bool {
        self.is_offensive() && self.sub_type == "DEBUFF" && (self.sleep_ms > 0 || self.root_ms > 0) && !self.damages
    }

    /// Fears all around an enemy, or around ourselves without one (`TARGETORME`): Fear Shriek.
    pub fn is_fear_shriek(&self) -> bool {
        self.fears && self.area && self.target_relation == "ENEMY" && self.first_target == "TARGETORME"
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

    /// Seconds of flight time it gives back when used at `level` (items cast theirs at the level they name).
    pub fn flight_refill(&self, level: u8) -> Option<u32> {
        let (value, delta) = self.flight_now;
        Some(value + delta * level as u32).filter(|secs| *secs > 0)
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

    /// The share of `damage` it keeps off whoever it is on, for an attack of this kind: 1 is all.
    /// Reflectors, more HP and resistance to stuns keep none off.
    pub fn keeps_off(&self, attack: Attack, damage: f32) -> f32 {
        let g = &self.guard;
        let by_chance = self.wards_off(attack);
        if by_chance >= 1.0 || damage <= 0.0 {
            return by_chance;
        }
        let mut left = 1.0 - by_chance;
        if !attack.magical {
            if g.parries > 0 && !attack.cannot_miss {
                left *= PARRIED;
            }
            left *= 1.0 - (g.defence as f32 / 10.0 / damage).min(1.0);
        }
        if let Some(s) = g.shield.filter(|s| s.only.is_none_or(|spell| spell == attack.spell)) {
            let taken = if s.percent { damage * s.per_hit as f32 / 100.0 } else { s.per_hit as f32 };
            left *= 1.0 - (taken.min(s.total as f32) / damage).min(1.0);
        }
        1.0 - left
    }

    /// How likely it makes us evade (physical) or resist (magical) the attack.
    fn wards_off(&self, attack: Attack) -> f32 {
        let g = &self.guard;
        let (certain, more, cap) = if attack.magical { (g.resists, g.resistance, RESISTANCE_CAP) } else { (g.dodges, g.evasion, EVASION_CAP) };
        if attack.sure {
            0.0
        } else if certain > 0 {
            1.0
        } else {
            // (at most: the chance is ours less its accuracy, below 0 for many; we don't know ours)
            (more as f32 / 1000.0).min(cap) / 2.0
        }
    }

    /// Whether it is the answer to this kind of attack: evasion to a physical one, magic resistance
    /// to a magical one.
    pub fn matches(&self, attack: Attack) -> bool {
        self.wards_off(attack) >= MATCHES_FROM
    }

    /// Whether the server lets it be cast with those `AbnormalState` bits on us
    /// (`PlayerRestrictions.canUseSkill`).
    pub fn works_in(&self, abnormals: u64) -> bool {
        self.evade || !(cant_act(abnormals) || (self.magical && abnormals & SILENCE != 0) || (self.physical && abnormals & BIND != 0))
    }

    pub fn is_self_buff(&self) -> bool {
        // (Empyrean Blessing has no subtype; Spend Success and Nature's Favor are called heals)
        let by_stats = matches!(self.sub_type.as_str(), "NONE" | "HEAL") && self.first_target == "ME" && self.target_relation != "ENEMY" && !self.changes.is_empty() && !self.heals();
        (self.sub_type == "BUFF" || by_stats) && matches!(self.first_target.as_str(), "ME" | "TARGETORME")
    }

    /// A toggle that doesn't show as an effect (`tslot="NOSHOW"`), mantras aside: only one or two of these are on at
    /// once, by class (`EffectController.addEffect`).
    pub fn takes_toggle_slot(&self) -> bool {
        self.activation == Activation::Toggle && self.slot == "NOSHOW" && self.sub_type != "CHANT"
    }

    /// Key of the cooldown timer this skill uses.
    pub fn cooldown_key(&self) -> u32 {
        self.cooldown_id.map(|c| 0x1_0000 | c as u32).unwrap_or(self.id as u32)
    }
}

/// A Chanter's mantras: toggles whose aura works on the group (`AuraEffect`: every 6.5 s, on whoever
/// is near enough). At most 3 are on at once, one more ends the oldest; they cost nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Mantra {
    /// Speed.
    Celerity,
    /// Defence, parry, block, evasion.
    Shield,
    /// Some HP every 3 s, more from heals.
    Revival,
    /// Flying speed.
    Wind,
    /// Attack, magic boost, magical accuracy, some defence.
    Invincibility,
    /// Critical hits, and fewer of them taken.
    Hit,
}

impl Mantra {
    pub const ALL: [Mantra; 6] = [Mantra::Celerity, Mantra::Shield, Mantra::Revival, Mantra::Wind, Mantra::Invincibility, Mantra::Hit];

    fn from_group(group: &str) -> Option<Self> {
        Some(match group {
            "CH_CHANT_IMPROVEDMOVE" => Self::Celerity,
            "CH_CHANT_IMPROVEDDEFEND" => Self::Shield,
            "CH_CHANT_REGENERATION" => Self::Revival,
            "CH_CHANT_WINDYWINGS" => Self::Wind,
            "CH_CHANT_INVINCIBLE" => Self::Invincibility,
            "CH_CHANT_IMPROVEDCRITICAL" => Self::Hit,
            _ => return None,
        })
    }
}

/// `<aura>`: what a toggle does to the group around its caster.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aura {
    /// The effect everyone gets (its caster is the receiver, not the Chanter: `applyAuraTo`).
    pub skill: u16,
    /// How far it reaches, and how far up or down, in metres.
    pub range: f32,
    pub altitude: f32,
}

/// Buffs lasting this long (ms) or more are kept up; shorter ones go out in fights.
pub const LONG_BUFF_MS: u32 = 5 * 60 * 1000;

/// A skill's `<lefthandweapon>` (`LeftHandCondition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffHandNeed {
    Shield,
    /// A second weapon, or a two-hander.
    Dual,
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

/// `skills/skill_charge.xml`: a charged skill is cast, held, and let go (CM_USE_CHARGE_SKILL): the longer, the later
/// the step that goes off (`CreatureController.useChargeSkill`). Times are at a cast speed of 1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Charge {
    /// Not let go before this.
    pub min_ms: u32,
    /// How long each step takes, and the skill that goes off in it. The last one does from the end of the one
    /// before on.
    pub steps: Vec<(u32, u16)>,
}

#[derive(Debug, Default)]
pub struct ChargeData {
    charges: HashMap<u32, Charge>,
}

impl ChargeData {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let mut reader = Reader::from_str(&text);
        let mut data = ChargeData::default();
        let mut id = 0;
        loop {
            let ev = reader.read_event().map_err(|e| DataError::Xml { path: path.into(), message: e.to_string() })?;
            match ev {
                Event::Start(e) | Event::Empty(e) => {
                    let num = |key: &[u8]| attr(&e, key).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                    match e.name().as_ref() {
                        b"charge" => {
                            id = num(b"id");
                            data.charges.insert(id, Charge { min_ms: num(b"min_time"), steps: Vec::new() });
                        }
                        b"skill" => {
                            if let Some(c) = data.charges.get_mut(&id) {
                                c.steps.push((num(b"time"), num(b"id") as u16));
                            }
                        }
                        _ => {}
                    }
                }
                Event::Eof => return Ok(data),
                _ => {}
            }
        }
    }

    /// The charge of a skill (`SkillTemplate::charge`).
    pub fn of(&self, t: &SkillTemplate) -> Option<&Charge> {
        self.charges.get(&t.charge?)
    }
}

#[derive(Debug, Default)]
pub struct SkillData {
    skills: HashMap<u16, SkillTemplate>,
    /// Skill ids per `group`.
    groups: HashMap<String, Vec<u16>>,
    charges: ChargeData,
}

const SUPPORTED_START_CONDITIONS: &[&[u8]] = &[b"chain", b"weapon", b"mp", b"hp", b"dp", b"lefthandweapon"];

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
        // within an `<effecttype>`
        let mut in_type = false;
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
                        s.mantra = Mantra::from_group(&s.group).filter(|_| s.activation == Activation::Toggle);
                        s.slot = attr(&e, b"tslot").unwrap_or_default();
                        s.stack = attr(&e, b"stack").unwrap_or_default();
                        s.penalty = attr(&e, b"penalty_skill_id").and_then(|v| v.parse().ok());
                        s.dispelled_by = (
                            match attr(&e, b"dispel_category").as_deref() {
                                None | Some("NONE" | "NEVER") => Dispel::Never,
                                Some("BUFF") => Dispel::Buff,
                                Some("ALL") => Dispel::All,
                                Some("DEBUFF") => Dispel::Debuff,
                                Some("DEBUFF_PHYSICAL") => Dispel::Physical,
                                Some("DEBUFF_MENTAL") => Dispel::Mental,
                                Some("STUN") => Dispel::Stun,
                                Some(_) => Dispel::Other,
                            },
                            attr(&e, b"req_dispel_level").and_then(|v| v.parse().ok()).unwrap_or(0),
                            attr(&e, b"req_dispel_count").and_then(|v| v.parse().ok()).unwrap_or(0),
                        );
                        s.physical = attr(&e, b"skilltype").as_deref() == Some("PHYSICAL");
                        s.magical = attr(&e, b"skilltype").as_deref() == Some("MAGICAL");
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
                                let value = attr(&e, b"value").and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                                let up = value > 0;
                                s.changes.push((stat.clone(), value, attr(&e, b"func").as_deref() == Some("PERCENT")));
                                if matches!(s.mastery, Some(Mastery::Weapon(_))) && attr(&e, b"func").as_deref() == Some("PERCENT") {
                                    s.mastery_bonus = (value as f32, stat == "MAGICAL_ATTACK");
                                }
                                if up && attr(&e, b"func").as_deref() == Some("ADD") {
                                    match stat.as_str() {
                                        "EVASION" => s.guard.evasion += value as u32,
                                        "MAGICAL_RESIST" => s.guard.resistance += value as u32,
                                        "PHYSICAL_DEFENSE" => s.guard.defence += value as u32,
                                        _ => {}
                                    }
                                }
                                s.defensive |= up && matches!(stat.as_str(), "PHYSICAL_DEFENSE" | "EVASION" | "PARRY" | "BLOCK" | "MAGICAL_RESIST" | "MAXHP");
                            }
                            t if t.starts_with(b"spellatk") || t.starts_with(b"skillatk") => s.damages = true,
                            _ => {}
                        }
                    }
                    if tag == b"periodicactions" {
                        s.upkeep = Some(Upkeep { every_ms: attr(&e, b"checktime").and_then(|v| v.parse().ok()).unwrap_or(0), ..Default::default() });
                    }
                    match tag.as_slice() {
                        b"startconditions" | b"useconditions" | b"endconditions" | b"effects" | b"actions" | b"periodicactions" if is_start => section = tag.clone(),
                        b"effecttype" if section == b"effects" => in_type = is_start,
                        b"properties" => {
                            s.first_target = attr(&e, b"first_target").unwrap_or_default();
                            s.target_relation = attr(&e, b"target_relation").unwrap_or_default();
                            s.range = attr(&e, b"first_target_range").and_then(|v| v.parse().ok());
                            s.add_weapon_range = attr(&e, b"awr").as_deref() == Some("true");
                            s.max_targets = attr(&e, b"target_maxcount").and_then(|v| v.parse().ok()).unwrap_or(0);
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
                                        repeats: attr(&e, b"selfcount").and_then(|v| v.parse().ok()).unwrap_or(1),
                                        after: attr(&e, b"precount").and_then(|v| v.parse().ok()).unwrap_or(1),
                                    })
                                }
                                b"lefthandweapon" => s.off_hand = attr(&e, b"type").map(|t| if t == "SHIELD" { OffHandNeed::Shield } else { OffHandNeed::Dual }),
                                b"skillcharge" => s.charge = attr(&e, b"value").and_then(|v| v.parse().ok()),
                                b"combatcheck" => s.needs.push(Need::Calm),
                                b"targetflying" => s.needs.push(if attr(&e, b"restriction").as_deref() == Some("GROUND") { Need::TargetOnGround } else { Need::TargetFlying }),
                                b"selfflying" => s.needs.push(if attr(&e, b"restriction").as_deref() == Some("GROUND") { Need::OnGround } else { Need::Flying }),
                                b"form" => s.needs.push(Need::Form),
                                b"target" => match attr(&e, b"value").as_deref() {
                                    Some("PC") => s.needs.push(Need::Player),
                                    Some("NPC") => s.needs.push(Need::Monster),
                                    _ => {}
                                },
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
                        b"mpuse" | b"hpuse" if section == b"periodicactions" => {
                            let cost = attr(&e, b"value").and_then(|v| v.parse().ok()).unwrap_or(0);
                            let up = s.upkeep.get_or_insert_default();
                            if tag == b"mpuse" {
                                up.mp += cost;
                            } else {
                                up.hp += cost;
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
                        b"aura" if section == b"effects" => {
                            let metres = |key: &[u8]| attr(&e, key).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
                            s.aura = attr(&e, b"skill_id").and_then(|v| v.parse().ok()).map(|skill| Aura { skill, range: metres(b"distance"), altitude: metres(b"distance_z") });
                        }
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
                Event::Text(text) if in_type => {
                    if let Some(c) = cur.as_mut().and_then(|s| s.cleanses.last_mut()).filter(|c| c.what == Dispel::Other) {
                        c.ailments |= ailment(text.as_ref().trim_ascii());
                    }
                }
                Event::End(e) => match e.name().as_ref() {
                    b"effecttype" => in_type = false,
                    b"skill_template" => {
                        if let Some(mut s) = cur.take() {
                            s.finish(dot);
                            data.skills.insert(s.id, s);
                        }
                    }
                    b"startconditions" | b"useconditions" | b"endconditions" | b"effects" | b"actions" | b"periodicactions" => section.clear(),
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

    pub fn with_charges(self, charges: ChargeData) -> Self {
        Self { charges, ..self }
    }

    /// The steps of a charged skill.
    pub fn charge(&self, t: &SkillTemplate) -> Option<&Charge> {
        self.charges.of(t)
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
        // wind serums, by the level their item casts them at
        assert_eq!([(9911, 1), (9911, 5), (10201, 1), (10257, 12), (10661, 6)].map(|(id, l)| s(id).flight_refill(l)), [12, 60, 30, 70, 84].map(Some));
        assert_eq!(s(1843).flight_refill(1), None);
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
    fn mantras() {
        let Some(data) = data() else { return };
        let of = |id: u16| data.get(id).unwrap();
        for (id, kind, aura) in [
            (1809, Mantra::Celerity, 8998),
            (1657, Mantra::Shield, 8979),
            (1746, Mantra::Revival, 8990),
            (1648, Mantra::Wind, 9038),
            (1714, Mantra::Invincibility, 8989),
            (4645, Mantra::Hit, 9107),
        ] {
            let t = of(id);
            assert_eq!((t.mantra, t.aura.map(|a| a.skill)), (Some(kind), Some(aura)), "{}", t.name);
            assert_eq!(t.aura.map(|a| (a.range, a.altitude)), Some((25.0, 10.0)), "{}", t.name);
            assert_eq!((t.mp_cost, t.cast_ms), (0, 0), "{}", t.name);
            // the effect itself is none, and no buff to cast
            assert!(of(aura).mantra.is_none() && !t.is_self_buff(), "{}", t.name);
        }
        assert!(of(1758).mantra.is_none(), "Word of Quickness");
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
        assert!(s(3010).taunt && s(3010).area && !s(3010).taunt_burst, "Provoking Roar");
        assert!(s(2945).taunt_burst && !s(2981).taunt_burst && !s(517).taunt_burst);
        // Boon of Peace, Memory Manipulation, Calming Whisper, Stability, Ode to Friendship
        assert!([1477, 1984, 3273, 3878, 4450].into_iter().all(|id| s(id).shed && !s(id).taunt));
        assert!(!s(2981).shed && !s(3369).shed && !s(3369).taunt, "Ripclaw Strike is an attack");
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

    /// What keeps the areas of Sulfur's boss off, by the server's rules.
    #[test]
    fn answers_to_boss_skills() {
        let Some(data) = data() else { return };
        let s = |id| data.get(id).unwrap();
        let physical = Attack::default();
        // Wrathful Strike, Aerial Thrust, Crashing Wind Strike, Crippling Cut: evaded like any hit
        for id in [17553, 17991, 17994, 17556] {
            assert_eq!(s(id).attack, Some(physical), "{id}");
        }
        // Swoon, Soul Freeze: resisted
        let magical = Attack { magical: true, spell: true, ..physical };
        for id in [17988, 17999] {
            assert_eq!(s(id).attack, Some(magical), "{id}");
        }
        assert_eq!(s(20430).attack.map(|a| (a.magical, a.sure, a.spell)), Some((true, true, false)), "Fatal Fury");
        let sure = Attack { sure: true, ..physical };
        // Focused Evasion does both, but nothing against an attack that always lands
        for (a, off) in [(physical, 1.0), (magical, 1.0), (sure, 0.0)] {
            assert_eq!((s(3195).keeps_off(a, 2000.0), s(3195).matches(a)), (off, off > 0.0), "{a:?}");
        }
        // Spelldodging: magical only; Wall of Steel parries 4 parts in 10 of a physical one
        assert!(s(3272).matches(magical) && s(3272).keeps_off(physical, 2000.0) == 0.0);
        assert!((s(706).keeps_off(physical, 2000.0) - 0.4).abs() < 1e-4 && !s(706).matches(physical));
        assert_eq!(s(706).keeps_off(Attack { cannot_miss: true, ..sure }, 2000.0), 0.0);
        assert_eq!(s(706).keeps_off(magical, 2000.0), 0.0);
        // Iron Skin halves anything; Boon of Iron-Clad only takes physical hits
        for a in [physical, magical, sure] {
            assert!((s(3127).keeps_off(a, 2000.0) - 0.5).abs() < 1e-4 && !s(3127).matches(a));
        }
        assert_eq!((s(1446).keeps_off(sure, 2000.0), s(1446).keeps_off(magical, 2000.0)), (1.0, 0.0));
        // Aether Armor: 800 magic resistance; Holy Shield only strikes back
        assert!(s(2938).matches(magical) && s(2938).keeps_off(physical, 2000.0) == 0.0);
        assert_eq!(s(2966).keeps_off(physical, 2000.0), 0.0);
    }

    #[test]
    fn what_works_when_held() {
        let Some(data) = data() else { return };
        let s = |id| data.get(id).unwrap();
        let (airborne, rooted, silenced) = (1 << 16, 1 << 4, 1 << 8);
        assert!(s(283).works_in(airborne) && !s(3195).works_in(airborne), "Remove Shock only");
        assert!(s(3195).works_in(rooted) && !s(3195).works_in(silenced));
        assert!(cant_act(airborne) && !cant_act(rooted) && !cant_act(silenced));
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
