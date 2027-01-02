//! Skill selection and timing driven by the server's static data.
//!
//! The rules mirror what the server enforces (`Skill.updateHitTime`, `PlayerController.useSkill`,
//! `CM_CASTSPELL` "too early" audit): hit times from motion data, no new skill before the
//! previous animation's last hit, cooldowns per cooldown id, chain follow-ups only inside the
//! previous skill's chain window and only after a successful chain.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::crowd::{Crowd, Foe, AREA_MARGIN};
use aion_data::skills::{cant_act, Attack, Centre};
use aion_data::{weapon_key, Activation, BodyType, Counter, GameData, Mantra, OffHandNeed, SkillTemplate, Spirit};
use tracing::debug;

use aion_proto::game::types::Position;

use crate::world::DISEASE;
pub use areas::Mark;
pub use charge::{hits, let_go, Charging, Grip, LetGo};
pub use getaway::{Means, Way, ROOTED, SNARED};
pub use kinds::{kind, Kind};
pub use rescue::{Ailment, Body, Heir, Plight, Purse, Relief, Sufferer, Ward};
pub use servants::{SpiritAround, BURN_REACH, PIQUE_REACH};
pub use stealth::{hide_of, Hide};
pub use toggles::Moment;

// each kind's own rules (TODO 85)
mod areas;
mod charge;
mod getaway;
mod kinds;
mod mana;
mod purpose;
mod rescue;
mod servants;
mod stealth;
mod toggles;
mod traps;

/// Starting weapon group per class (`player_initial_data.xml`); specializations inherit it.
/// The static name of a weapon item group.
pub fn static_weapon_group(group: &str) -> Option<&'static str> {
    const GROUPS: [&str; 13] = ["SWORD", "GREATSWORD", "DAGGER", "MACE", "ORB", "SPELLBOOK", "POLEARM", "STAFF", "BOW", "HARP", "GUN", "CANNON", "KEYBLADE"];
    GROUPS.iter().copied().find(|g| *g == group)
}

/// The starting class of a class id (advanced classes are their starting class + 1 or + 2).
pub fn starting_class_of(class_id: u32) -> u32 {
    match class_id {
        0..=2 => 0,
        3..=5 => 3,
        6..=8 => 6,
        9..=11 => 9,
        12..=14 => 12,
        _ => 15,
    }
}

pub fn starting_weapon_group(class_id: u32) -> &'static str {
    match class_id {
        0..=2 => "SWORD",
        3..=5 => "DAGGER",
        6..=8 => "SPELLBOOK",
        9..=11 => "MACE",
        12..=14 => "GUN",
        _ => "HARP",
    }
}

/// Hit delay for CM_ATTACK. Retail sends the attack animation's time-to-hit (plus projectile
/// flight), read from its animation files; that data isn't in the server's static data, so
/// this is an estimate. It must stay well below the attack interval: the observers' clients
/// queue the swing to land at this time (`SM_ATTACK_Handler` → `CharacterObject` vtable +0x438).
pub fn auto_attack_hit_ms(attack_speed_ms: u16) -> u16 {
    ((attack_speed_ms as f32 * 0.35).round() as u16).clamp(200, 700)
}

/// After a refusal for our abnormal state (1300066) no other skill for this long, only those that
/// work in it: healers tried several a second (2026-12-24).
const ABNORMAL_WAIT: Duration = Duration::from_secs(1);

/// Skill refusals the server reports with SM_SYSTEM_MESSAGE (`SM_SYSTEM_MESSAGE.STR_SKILL_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// 1300030: no line of sight.
    Obstacle,
    /// 1300013: target dead, wrong relation, …
    InvalidTarget,
    /// 1300022, 1402920 (the first target's range, `FirstTargetRangeProperty`)
    TooFar,
    /// 1300015
    NotEnoughMp,
    /// 1300021
    NotReady,
    /// 1300026, 1300006
    CantCast,
    /// 1300066: stunned, asleep, … (`Player.canAttack`): only Remove Shock and the like work.
    Abnormal,
    /// 1300023 `STR_SKILL_CANCELED`: the cast was interrupted (a hit, a move).
    Interrupted,
    /// 1300018 `STR_SKILL_NOT_ENOUGH_ITEM`: an item the skill uses up is missing.
    NotEnoughItem,
    /// 1300107: a follow-up without the skill it follows. Went unmapped until 2026-12-25: each one
    /// cost 3 s of waiting, a fifth of the healers' time at Sulfur's boss.
    NoChain,
    /// 1300062, 1300063: silenced (no magical skills) or bound (no physical ones). Went unmapped until
    /// 2026-12-27: 3 s of waiting each, then the same skill again.
    Sealed,
}

impl Refusal {
    pub fn from_msg_id(id: u32) -> Option<Self> {
        Some(match id {
            1300030 => Refusal::Obstacle,
            1300013 | 1300024 | 1300089 | 1300011 => Refusal::InvalidTarget,
            1300022 | 1402920 => Refusal::TooFar,
            1300015 => Refusal::NotEnoughMp,
            1300021 => Refusal::NotReady,
            1300026 | 1300006 => Refusal::CantCast,
            1300066 => Refusal::Abnormal,
            1300023 => Refusal::Interrupted,
            1300018 => Refusal::NotEnoughItem,
            1300107 => Refusal::NoChain,
            1300062 | 1300063 => Refusal::Sealed,
            _ => return None,
        })
    }
}

/// What the skill book would use a skill for (stigmas are chosen by it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkillUse {
    Buff,
    FriendHeal,
    SelfHeal,
    Attack,
    /// A spirit command, or a heal or buff for the spirit (Spiritmasters).
    Spirit,
    /// One with its own rules.
    Special(Kind),
}

/// Whether a buff should go out now. `left`: how long it still runs on its target (`None`: not on,
/// or not known); `since`: since we last cast it. A long one (`SkillTemplate::is_long_buff`, 5 min
/// and more) is kept up: missing or under `BUFF_REFRESH` left. A short one only in a fight and
/// only when it isn't on (2026-11-28: bots cast 15-30 s buffs while walking about, gone before the
/// next fight). Either way not again before half its time (or 10 s) since the last cast, in case
/// it never shows as an effect.
fn buff_due(t: &SkillTemplate, left: Option<Duration>, since: Option<Duration>, in_fight: bool) -> bool {
    let guard = Duration::from_millis((t.buff_ms as u64 / 2).max(10_000));
    if since.is_some_and(|s| s < guard) {
        return false;
    }
    if t.is_long_buff() {
        left.is_none_or(|l| l < BUFF_REFRESH)
    } else {
        in_fight && left.is_none()
    }
}

/// What a chosen skill is aimed at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SkillTarget {
    Me,
    Enemy,
    /// Another player (a group member being healed).
    Friend,
    /// Our summon (`first_target="MYPET"`: a spirit's heal or buff).
    Pet,
    /// A certain player: dead to be brought back, a member to protect or cleanse. Selected first like `Other`.
    Player(u32),
    /// A place on the ground (`first_target="POINT"`): CM_CASTSPELL goes at it.
    Place(Position),
    /// Another monster on us (its object id, from `Context::others`): put to sleep or rooted while
    /// we finish the target. The server casts at the selected target: select it first, and the
    /// enemy again once the cast is out.
    Other(u32),
}

/// How we want the target to feel about us (tanks hold elites and bosses, the others don't take
/// them from the tank): which attacks go first. What does nothing but taunt or shed hate goes by
/// `Context::take` and `Context::shed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hate {
    #[default]
    Any,
    /// It should be on us: attacks that raise hate first.
    Take,
    /// A tank has it, or is to.
    Leave,
    /// It is on us and a tank is near: attacks that lower its hate first, none that raise it.
    Shed,
}

/// A monster to taunt, or whose hate of us to lower.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HateFoe {
    pub id: u32,
    pub distance: f32,
    /// Worth a taunt that is ready again only after a minute (`SkillTemplate::taunt_burst`).
    pub burst: bool,
}

/// An area taunt goes out for so many, or for one worth a `burst`.
const ROAR_FOR: usize = 2;

/// Someone to heal (`SkillBook::choose_heal`).
#[derive(Debug, Clone, Copy)]
pub struct Wound<'a> {
    pub distance: f32,
    pub hp: u32,
    pub max_hp: u32,
    pub me: bool,
    /// In our group: party-only heals work.
    pub same_team: bool,
    /// Close to dying: the biggest heal that lands in time.
    pub urgent: bool,
    /// The next big hit is due then: a heal should be out by it.
    pub lands_within: Option<Duration>,
    /// The skills whose effects are on it: no second heal over time.
    pub effects: &'a [u16],
    /// How many of our group within `PARTY_HEAL_RANGE` (we included) are hurt.
    pub team_hurt: usize,
    /// Nobody of a group of ours is within `PARTY_HEAL_RANGE`: what is for the group is for us.
    pub alone: bool,
    /// HP the heals over time on it will still give (`SkillBook::still_heals`), where a second heal is
    /// to wait for them; 0 where it isn't.
    pub coming: u32,
    /// HP it lost in the last seconds, and may lose again while those run.
    pub losing: u32,
}

/// Party heals start from us and reach this far.
pub const PARTY_HEAL_RANGE: f32 = 20.0;
/// So many hurt at once: a party heal, when no one is about to die.
pub const PARTY_HEAL_FROM: usize = 3;
/// Word of Life already from so many on: it takes no cast time, and it is for nothing else.
pub const WORD_OF_LIFE_FROM: usize = 2;
/// Heals with a longer cooldown (100 ms units) are kept for the urgent.
pub const EMERGENCY_COOLDOWN: u32 = 300;
/// Above this HP percent a heal over time is enough of a heal to go out.
const HEAL_SLOWLY_FROM: u32 = 60;

/// A monster on us besides the target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Other {
    pub id: u32,
    pub distance: f32,
    pub hp_percent: u32,
}

#[derive(Debug, Clone)]
pub struct Choice {
    pub skill_id: u16,
    pub level: u8,
    pub name: String,
    pub target: SkillTarget,
    pub hit_time_ms: u16,
    pub cast_ms: u32,
    pub range: f32,
}

/// How long after a dodge/parry/block/resist a counter skill is tried. The server allows 5 s
/// from when it sent the SM_ATTACK; the margin covers the way there and back.
pub const COUNTER_WINDOW: Duration = Duration::from_millis(4000);
/// How long a sent Embark waits for SM_RIDE_ROBOT before it may be cast again (a second cast
/// of the toggle would take us back out).
pub const MOUNT_WAIT: Duration = Duration::from_secs(5);

/// Another monster is rooted only from this far (m): a rooted one still hits what it reaches, and
/// it comes a few meters closer before the root lands. Nearer ones are put to sleep.
pub const ROOT_MIN_DISTANCE: f32 = 8.0;
/// Another monster with less HP (percent) isn't held: someone is fighting it, and the next hit
/// would end the hold.
pub const HOLD_MIN_HP: u32 = 80;
/// Casts longer than this (ms) wait behind the others while something hits us. 2026-12-22,
/// level 40+ Sorcerers: 5 % of the 1 s casts were cancelled, 10 % at 1.5 s, 13 % at 2 s.
pub const SHORT_CAST_MS: u32 = 1000;
/// In a fight the next buff waits for an attack skill, or this long without one (auto-attacks go
/// out meanwhile).
pub const BUFF_PAUSE: Duration = Duration::from_secs(3);

/// A big hit on its way that we can't get away from (`SkillBook::choose_shelter`).
#[derive(Debug, Clone, Copy)]
pub struct Blow {
    pub attack: Attack,
    /// HP it takes from us.
    pub damage: f32,
    /// Until it lands.
    pub left: Duration,
}

/// What a shelter is to the blow it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShelterKind {
    /// We evade a physical attack.
    Evade,
    /// We resist a magical one.
    Resist,
    /// Something that helps against any (a shield, a parry).
    General,
    /// Stunned or in the air: Remove Shock, the only thing the server allows, to shelter after it.
    BreakFree,
}

#[derive(Debug, Clone)]
pub struct Shelter {
    pub choice: Choice,
    pub kind: ShelterKind,
    /// Too early by this: it is to run on past a second attack.
    pub wait: Duration,
}

/// A second attack comes this long after the first (Sulfur's boss: Aerial Thrust, then Crashing
/// Wind Strike 2.5 to 3 s later): a shelter is to last until then if it can.
const FOLLOW_UP: Duration = Duration::from_millis(3500);
/// But never later than this before the hit, besides its own delay.
const SHELTER_LATEST: Duration = Duration::from_millis(1000);
/// The way of a cast to the server.
const SHELTER_LAG: Duration = Duration::from_millis(150);
/// The server refuses a skill sooner than 350 ms after the last one began (1300021, and we then held the
/// refused one back for 5 s), however short that one was (Retreating Slash, Perfect Parry).
const SKILL_INTERVAL: Duration = Duration::from_millis(400);

/// A buff counts as a shelter from this share of the damage on that it keeps off, and is saved for
/// big hits from this one on.
const SHELTERS_FROM: f32 = 0.1;
pub const WORTH_SAVING: f32 = 0.2;

/// How long before the hit a buff goes out that lasts `lasts` and takes `delay` to work.
fn shelter_lead(lasts: Duration, delay: Duration) -> Duration {
    lasts.saturating_sub(FOLLOW_UP).max(SHELTER_LATEST + delay)
}

/// How far from the target a skill can go out, with a weapon that reaches `attack_range`: like the
/// server (`FirstTargetRangeProperty`), but for the body sizes it adds (1 m for them at most, and
/// none where the weapon's range comes on top).
fn skill_reach(t: &SkillTemplate, attack_range: f32) -> f32 {
    match t.range {
        Some(r) if t.add_weapon_range => r + attack_range.max(1.0),
        Some(r) => r + 1.0,
        None => attack_range + 1.0,
    }
}

/// Which attacks may go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attacks {
    Any,
    /// Not the slow ones that are ready again at once (`is_filler`).
    NoFillers,
    /// Only what follows up the attack just made.
    FollowUps,
}

/// A slow attack that is ready again at once, like Smite (1.5 s, every 2 s): something to throw from
/// afar all day. With a weapon in reach the time is better spent hitting. Not Sword Storm or the
/// Aethertechs' big hits: slow too, but strong and rare.
fn is_filler(t: &SkillTemplate) -> bool {
    t.cast_ms >= 1000 && t.cooldown < 100
}

/// What a heal gives over time, all in all.
fn slowly(t: &SkillTemplate) -> u32 {
    t.heal_over_time.as_ref().map_or(0, |h| h.amount * (h.for_ms / h.every_ms.max(1)))
}

/// Word of Quickness: cast times halved, for the group. The skill data as we read it doesn't tell that
/// effect, so it goes by the skill's group.
const QUICKNESS: &str = "CH_ZEST";

/// The Chanters' skills, by their group (the other classes' group buffs go out as they always did).
fn is_chanter_skill(t: &SkillTemplate) -> bool {
    t.group.starts_with("CH_")
}

/// A Chanter's short buff for the whole group around it (Word of Inspiration, Elemental Screen, …).
fn is_group_word(t: &SkillTemplate) -> bool {
    is_chanter_skill(t) && t.is_self_buff() && t.first_target == "ME" && t.target_relation == "MYPARTY" && !t.is_long_buff()
}

/// Rage Spell: more physical attack for 30 min, but heals with a cast time take a fifth longer.
pub fn is_rage_spell(t: &SkillTemplate) -> bool {
    t.group == "CH_NIGHTWISH"
}

/// Word of Life: a group Word that only heals, over time. (Block Curtain heals too, but is a shield.)
fn is_word_of_life(t: &SkillTemplate) -> bool {
    is_group_word(t) && t.is_self_heal() && t.guard.shield.is_none()
}

/// Heals for players only (`<target value="PC">`: Sympathetic Heal, Ripple of Purification), and that is all we heal.
fn for_players(t: &SkillTemplate) -> bool {
    t.is_friend_heal() || (t.is_self_heal() && t.target_relation == "MYPARTY")
}

/// Protective Ward: a Chanter's short shield for itself.
fn is_ward(t: &SkillTemplate) -> bool {
    is_chanter_skill(t) && is_own_shield(t)
}

/// A short shield for ourselves alone, at once.
fn is_own_shield(t: &SkillTemplate) -> bool {
    t.is_self_buff() && t.guard.shield.is_some() && t.cast_ms == 0 && !t.is_long_buff() && t.target_relation != "MYPARTY"
}

/// Whether a group Word is worth its mana (300 MP and more) in this fight; `tough`: a hard one.
/// (Until 2026-12-31 they went out like any buff of our own, Word of Quickness for a lone Chanter too.)
fn wants_word(t: &SkillTemplate, party: &PartyNear, tough: bool) -> bool {
    if is_word_of_life(t) {
        false // (a heal: `choose_heal`)
    } else if t.group == QUICKNESS {
        tough && party.casters > 0
    } else {
        tough || party.members > 0
    }
}

/// Skills that slow their target by half or more at once and from afar, by group (the skill data as we
/// read it doesn't tell a snare): Binding Word, Entangling Shot, Freeze, Chain of Earth, Adagio. Not those
/// that pull the target to us (Aether Leash) or need it next to us.
const SNARES: [&str; 5] = ["CH_SWORDBIND", "RA_ENTANGLESHOT", "WI_FROZENCORE", "EL_EARTHGRAB", "BA_SONGOFWEIGHT"];

/// The others of our group, alive and within `PARTY_HEAL_RANGE`: whom our group Words reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PartyNear {
    pub members: usize,
    /// Of those, the ones whose skills take time to cast.
    pub casters: usize,
}

/// Situation the skill choice depends on.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub hp_percent: u32,
    pub mp: u32,
    /// Divine power: DP skills need theirs (the server ignores the cast silently otherwise).
    pub dp: u32,
    /// Distance to the enemy target, if there is one.
    pub target_distance: Option<f32>,
    /// The farthest the target can be (it may be walking somewhere): projectile flight times
    /// use it, since the server keeps a client hit time that is too long but flags a short one.
    pub target_max_distance: Option<f32>,
    /// Weapon attack range (meters) from SM_STATS_INFO.
    pub attack_range: f32,
    /// Inventory (object id → (template id, count)): skills that use up items need them.
    pub inventory: &'a HashMap<u32, (u32, u64)>,
    /// In a fight (a target engaged or something hitting us): short buffs go out only then.
    pub in_fight: bool,
    /// Sitting to recover, nobody to fight: only heals, anything else would have us stand up.
    pub resting: bool,
    /// Our summon's HP percent, `None` without one: spirit commands need it.
    pub summon_hp: Option<u32>,
    /// How long one of our own effects (by skill id) still runs (`World.effects`; `None`: not on
    /// us, `Duration::MAX`: on with no end shown).
    pub buff_left: &'a dyn Fn(u16) -> Option<Duration>,
    /// The other monsters on us, besides the target.
    pub others: &'a [Other],
    /// Something hit us in the last seconds: long casts are likely to be cancelled.
    pub hit_lately: bool,
    /// Our own `AbnormalState` bits (`World.abnormals`): Remove Shock and the like need one set.
    pub abnormals: u64,
    /// The target's `AbnormalState` bits: some attacks need it stunned, stumbled or airborne.
    pub target_abnormals: u64,
    /// The skills whose effects are on us: a buff that a stronger one of them keeps off isn't cast.
    pub on_me: &'a [u16],
    pub hate: Hate,
    /// Monsters to get off somebody, the most urgent first (only for a tank in a party; never players).
    pub take: &'a [HateFoe],
    /// Monsters to get off us, the same way (only for the others in a party).
    pub shed: &'a [HateFoe],
    /// How far off the nearest enemy player is: no area taunt that would hit them.
    pub enemy_player: Option<f32>,
    pub attacks: Attacks,
    /// Who our group Words are for.
    pub party: PartyNear,
    /// The target is a tough one: an elite, far above our level or a player.
    pub tough: bool,
    /// A Chanter out for damage, with the mana for it: Rage Spell goes out, between fights.
    pub rage: bool,
    /// Members count on our heals: buffs and attacks leave the mana for two (`SkillBook::heal_reserve`).
    pub keep_for_heals: bool,
    /// Who stands around the fight: fears and area skills go by it. `None`: they go out like any other attack.
    pub crowd: Option<&'a Crowd>,
    pub scene: Scene<'a>,
}

/// More of the situation: what the kinds of skills that came with TODO 85 go by.
#[derive(Debug, Clone, Copy)]
pub struct Scene<'a> {
    pub mp_percent: u32,
    /// The most HP we can have (0: not known).
    pub max_hp: u32,
    /// The target's HP percent.
    pub target_hp: u32,
    /// The skills in effect on the target, runes among them.
    pub target_effects: &'a [u16],
    /// The target is an enemy player.
    pub pvp: bool,
    pub flying: bool,
    /// Flight time left, percent.
    pub flight_percent: u32,
    /// In a group or alliance, near or not.
    pub in_party: bool,
    /// Our level (0: not known).
    pub level: u8,
    /// The living monsters in this fight (on us or the group, the target among them), wherever they are, and
    /// enemy players who fight us.
    pub foes: &'a [Other],
    /// When we last fought or were hit (`None`: not since we came in).
    pub since_fight: Option<Duration>,
    /// Our toggles that are on (`World.toggles`).
    pub toggles: &'a [u16],
}

impl Default for Scene<'_> {
    fn default() -> Self {
        Scene { mp_percent: 100, max_hp: 0, target_hp: 100, target_effects: &[], pvp: false, flying: false, flight_percent: 100, in_party: false, level: 0, foes: &[], since_fight: None, toggles: &[] }
    }
}

/// Whether an attack brings nobody along who isn't in the fight yet: an area skill hits nobody else, and one
/// that is feared runs into nobody and can be fought on (`Crowd::may_fear`); one nearly dead isn't feared. At a
/// player any may go out, but no fear on a fear.
fn leaves_others_be(t: &SkillTemplate, crowd: Option<&Crowd>) -> bool {
    let Some(c) = crowd else { return true };
    if t.fears && (c.feared || (!c.player && (c.dying || !c.may_fear()))) {
        return false;
    }
    c.player || t.shape.as_ref().is_none_or(|s| c.in_area(s) == 0)
}

/// A long buff is cast again once it has less than this left.
pub const BUFF_REFRESH: Duration = Duration::from_secs(30);

/// Whether the inventory holds what a skill uses up.
fn has_items(t: &SkillTemplate, inventory: &HashMap<u32, (u32, u64)>) -> bool {
    t.items.iter().all(|&(item, count)| inventory.values().filter(|(tpl, _)| *tpl == item).map(|(_, n)| n).sum::<u64>() >= count as u64)
}

/// A cast at our spirit refused for where it is: not again for this long, twice as long each time (16 times at
/// most) …
const SPIRIT_WAIT: Duration = Duration::from_secs(5);
/// … and after so many in a row it is out of reach.
const SPIRIT_REFUSALS: u32 = 3;

/// The chain as the server counts it (`ChainSkills`).
#[derive(Debug, Clone)]
struct LastChain {
    category: String,
    /// How often in a row.
    times: u32,
    at: Instant,
}

#[derive(Debug)]
struct Pending {
    skill_id: u16,
    sent: Instant,
    cast_ms: u32,
    /// A hold on another monster: its id, when it lands after the cast (ms), how long it lasts (ms).
    hold: Option<(u32, u32, u32)>,
    /// At our spirit.
    pet: bool,
    /// A charged skill: `cast_ms` is how long we mean to hold it.
    charge: Option<charge::Hold>,
}

/// A monster we put to sleep or rooted.
#[derive(Debug)]
struct Held {
    lands: Instant,
    until: Instant,
}

/// What the off-hand holds besides a two-hander.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffHand {
    Empty,
    Shield,
    Weapon,
}

#[derive(Debug)]
pub struct SkillBook {
    data: Arc<GameData>,
    body: BodyType,
    weapon_group: &'static str,
    weapon_key: &'static str,
    off_hand: OffHand,
    /// Every skill learned (id, level), as SM_SKILL_LIST gives them.
    learned: Vec<(u16, u8)>,
    /// The usable active ones with the current weapon.
    known: Vec<(u16, u8)>,
    /// Those of a `Kind` that has its own rules: never in `known`.
    special: Vec<(u16, u8)>,
    cooldown_until: HashMap<u32, Instant>,
    disabled_until: HashMap<u16, Instant>,
    next_skill_at: Instant,
    /// The server refused a skill for our abnormal state: until then only what works in it (`ABNORMAL_WAIT`).
    unable_until: Instant,
    pending: Option<Pending>,
    last_chain: Option<LastChain>,
    last_buff: HashMap<u16, Instant>,
    /// Consecutive unanswered casts per skill.
    failures: HashMap<u16, u32>,
    /// When we last dodged, parried, blocked or resisted a hit (counter skills).
    last_counter: HashMap<Counter, Instant>,
    /// In the mech (SM_RIDE_ROBOT): `ride_robot` skills work only then.
    riding: bool,
    /// When we last cast the mech's toggle (Embark): not again until the server answered, or
    /// it would take us back out.
    mount_sent: Option<Instant>,
    /// When the last buff went out, until an attack skill follows it (`BUFF_PAUSE`).
    buff_sent: Option<Instant>,
    /// The monsters we hold, by object id.
    held: HashMap<u32, Held>,
    /// The cast we broke off ourselves (`break_off`): its cancel doesn't hold the skill back.
    broken_off: Option<u16>,
    /// The big hits we save our defensive buffs for, with their damage (`save_for`).
    saving_for: Vec<(Attack, f32)>,
    /// A shelter goes out then: nothing else before it, it would come too late behind the animation.
    quiet_until: Instant,
    /// Casts at our spirit in a row refused for where it is.
    spirit_refusals: u32,
}

impl SkillBook {
    pub fn new(data: Arc<GameData>, asmodian: bool, female: bool, class_id: u32) -> Self {
        let weapon_group = starting_weapon_group(class_id);
        Self {
            data,
            body: BodyType::new(asmodian, female),
            weapon_group,
            weapon_key: weapon_key(weapon_group, false),
            off_hand: OffHand::Empty,
            learned: Vec::new(),
            known: Vec::new(),
            special: Vec::new(),
            cooldown_until: HashMap::new(),
            disabled_until: HashMap::new(),
            next_skill_at: Instant::now(),
            unable_until: Instant::now(),
            pending: None,
            last_chain: None,
            last_buff: HashMap::new(),
            failures: HashMap::new(),
            last_counter: HashMap::new(),
            riding: false,
            mount_sent: None,
            buff_sent: None,
            held: HashMap::new(),
            broken_off: None,
            saving_for: Vec::new(),
            quiet_until: Instant::now(),
            spirit_refusals: 0,
        }
    }

    /// SM_RIDE_ROBOT for us: in the mech (`true`) or out of it.
    pub fn set_riding(&mut self, riding: bool) {
        self.riding = riding;
        self.mount_sent = None;
    }

    pub fn riding(&self) -> bool {
        self.riding
    }

    /// Whether a skill can go off now as far as the mech goes.
    fn mech_ok(&self, t: &SkillTemplate) -> bool {
        !t.ride_robot || self.riding
    }

    /// The mech's toggle (Embark) to get in, when we have it, aren't in, hold the weapon it wants
    /// (a KEYBLADE), have the MP and it is ready. Call [`Self::on_sent`] after sending it.
    pub fn mount_choice(&self, mp: u32) -> Option<Choice> {
        if self.riding || self.busy() || self.mount_sent.is_some_and(|t| t.elapsed() < MOUNT_WAIT) {
            return None;
        }
        let now = Instant::now();
        let (t, level) = self
            .learned
            .iter()
            .filter_map(|&(id, level)| self.data.skills.get(id).map(|t| (t, level)))
            .filter(|(t, _)| t.mounts_robot && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group)))
            .filter(|(t, _)| self.ready(t, now) && t.mp_cost <= mp)
            .max_by_key(|(t, _)| t.level)?;
        Some(Choice {
            skill_id: t.id,
            level,
            name: t.name.clone(),
            target: SkillTarget::Me,
            hit_time_ms: 0,
            cast_ms: t.cast_ms,
            range: 0.0,
        })
    }

    /// The mantras we learned, each in its highest rank. Toggles: which are on is in `World.toggles`.
    pub fn mantras(&self) -> Vec<&SkillTemplate> {
        let learned = || self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id));
        Mantra::ALL.iter().filter_map(|&m| learned().filter(|t| t.mantra == Some(m)).max_by_key(|t| t.level)).collect()
    }

    /// A mantra to cast now. Never one that is on: the server takes that for cheating. Call
    /// [`Self::on_sent`] after sending it.
    pub fn mantra_choice(&self, mantra: Mantra) -> Option<Choice> {
        if self.busy() {
            return None;
        }
        let now = Instant::now();
        let t = self.mantras().into_iter().find(|t| t.mantra == Some(mantra))?;
        let weapon_ok = t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group));
        if !weapon_ok || !self.ready(t, now) || now < self.unable_until {
            return None;
        }
        let (hit, _) = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, 0.0).unwrap_or((0, 0));
        let level = self.learned.iter().find(|&&(id, _)| id == t.id).map_or(1, |&(_, l)| l);
        Some(Choice {
            skill_id: t.id,
            level,
            name: t.name.clone(),
            target: SkillTarget::Me,
            hit_time_ms: hit.min(u16::MAX as u32) as u16,
            cast_ms: t.cast_ms,
            range: 0.0,
        })
    }

    /// Whether we have a mech to get into at all (with the weapon in hand).
    pub fn has_mech(&self) -> bool {
        self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id)).any(|t| t.mounts_robot && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group)))
    }

    fn usable(&self, t: &SkillTemplate) -> bool {
        // (`<target value="PC">` of Word of Instigation, Elemental Screen and Block Curtain: always met by a
        // skill that starts from us, `TargetCondition`)
        // (`<target value="NPC">` of Boon of Peace and Stability: always met by an area skill)
        let condition_ok = t.unsupported_condition.as_deref().is_none_or(|c| c == "target" && (is_group_word(t) || (t.shed && t.area) || for_players(t)));
        t.activation == Activation::Active
            && condition_ok
            && kinds::kind(t).is_none()
            && t.weapons.as_ref().is_none_or(|w| w.iter().any(|g| g == self.weapon_group))
            && t.off_hand.is_none_or(|need| self.off_hand_ok(need))
            && (t.is_offensive() || t.is_fear_shriek() || t.is_self_heal() || t.is_self_buff() || t.is_friend_heal() || t.is_mana_song() || t.is_spirit_command() || t.is_pet_heal() || t.is_pet_buff() || t.taunt || t.shed)
            // (giving the spirit up for an effect, or using it up: never; summons have their own
            // way, `summon_choice`)
            && !t.unsummons
            && !t.pet_release
            && t.summon.is_none()
    }

    /// `LeftHandCondition`: a two-hander fills the off-hand too.
    fn off_hand_ok(&self, need: OffHandNeed) -> bool {
        match need {
            OffHandNeed::Shield => self.off_hand == OffHand::Shield,
            OffHandNeed::Dual => self.off_hand == OffHand::Weapon || matches!(aion_data::group_gear(self.weapon_group), Some((_, aion_data::Gear::Weapon { two_hand: true }))),
        }
    }

    /// What we would cast a skill for with the weapon in hand, if anything.
    pub fn would_use(&self, t: &SkillTemplate) -> Option<SkillUse> {
        // (taunts and the like only work in a party: no stigma slot for them)
        if let Some(kind) = kinds::kind(t).filter(|_| self.special_usable(t)) {
            return Some(SkillUse::Special(kind));
        }
        if !self.usable(t) || t.taunt || t.shed {
            return None;
        }
        Some(if t.is_spirit_command() || t.is_pet_heal() || t.is_pet_buff() {
            SkillUse::Spirit
        } else if t.is_offensive() || t.is_fear_shriek() {
            SkillUse::Attack
        } else if t.is_self_heal() {
            SkillUse::SelfHeal
        } else if t.is_friend_heal() || t.is_mana_song() {
            SkillUse::FriendHeal
        } else {
            SkillUse::Buff
        })
    }

    /// SM_SKILL_REMOVE: a skill we no longer have (a stigma taken off).
    pub fn forget(&mut self, skill_id: u16) {
        self.learned.retain(|&(id, _)| id != skill_id);
        self.known.retain(|&(id, _)| id != skill_id);
        self.special.retain(|&(id, _)| id != skill_id);
        if self.pending.as_ref().is_some_and(|p| p.skill_id == skill_id) {
            self.pending = None;
        }
    }

    /// The weapon group skills are checked against (`SWORD`, `GREATSWORD`, …).
    pub fn weapon_group(&self) -> &'static str {
        self.weapon_group
    }

    /// The equipped weapon changed group: skills and hit times follow it.
    pub fn set_weapon(&mut self, group: &str) {
        let Some(g) = static_weapon_group(group) else { return };
        if g == self.weapon_group {
            return;
        }
        debug!(from = self.weapon_group, to = g, "weapon group");
        self.weapon_group = g;
        self.weapon_key = weapon_key(g, self.off_hand == OffHand::Weapon);
        self.refresh_known();
    }

    /// The off-hand changed: shield and two-weapon skills follow it.
    pub fn set_off_hand(&mut self, off: OffHand) {
        if off != self.off_hand {
            debug!(from = ?self.off_hand, to = ?off, "off-hand");
            self.off_hand = off;
            self.weapon_key = weapon_key(self.weapon_group, off == OffHand::Weapon);
            self.refresh_known();
        }
    }

    fn refresh_known(&mut self) {
        self.known = self.highest(|t| self.usable(t));
        self.special = self.highest(|t| self.special_usable(t));
    }

    /// The learned skills that are `usable`, each in its highest rank.
    fn highest(&self, usable: impl Fn(&SkillTemplate) -> bool) -> Vec<(u16, u8)> {
        let usable: Vec<(u16, u8)> = self.learned.iter().copied().filter(|&(id, _)| self.data.skills.get(id).is_some_and(&usable)).collect();
        // only the highest rank of each skill (same name and group: Healing Light I-VI), the one
        // the retail client casts. With every rank known they tie everywhere: heals took rank I
        // (110 HP for a level-40 Chanter, 2026-11-27) and buffs went out once per rank.
        let rank = |id: u16| self.data.skills.get(id).map(|t| (t.name.as_str(), t.group.as_str(), t.level));
        usable
            .iter()
            .copied()
            .filter(|&(id, _)| {
                let Some((name, group, level)) = rank(id) else { return true };
                !usable.iter().any(|&(other, _)| other != id && rank(other).is_some_and(|(n, g, l)| n == name && g == group && (l, other) > (level, id)))
            })
            .collect()
    }

    /// Applies SM_SKILL_LIST (full list or additions).
    pub fn learn(&mut self, skills: &[(u16, u16)]) {
        for &(id, level) in skills {
            let level = level.min(255) as u8;
            match self.learned.iter_mut().find(|(k, _)| *k == id) {
                // a skill the server raised (same id, higher level)
                Some(entry) => entry.1 = entry.1.max(level),
                None => self.learned.push((id, level)),
            }
            let Some(t) = self.data.skills.get(id) else { continue };
            if self.usable(t) && !self.known.iter().any(|&(k, _)| k == id) {
                debug!(id, name = t.name, "usable skill");
            }
        }
        self.refresh_known();
    }

    pub fn known(&self) -> impl Iterator<Item = &SkillTemplate> {
        self.known.iter().filter_map(|&(id, _)| self.data.skills.get(id))
    }

    /// The skills of the kinds with their own rules (`kinds::kind`), each in its highest rank.
    pub fn special(&self) -> impl Iterator<Item = &SkillTemplate> {
        self.special.iter().filter_map(|&(id, _)| self.data.skills.get(id))
    }

    /// Whether a skill, known or special, could go out at once: nothing under way, off cooldown, in its chain, in the
    /// mech if it takes one, paid for, and allowed with what is on us. (No distance, no target, no `Need`.)
    pub fn can_cast(&self, t: &SkillTemplate, ctx: &Context) -> bool {
        let now = Instant::now();
        !self.busy()
            && now >= self.unable_until
            && now >= self.quiet_until
            && self.ready(t, now)
            && self.mech_ok(t)
            && self.chain_ok(t, now)
            && self.counter_ok(t, now)
            && t.works_in(ctx.abnormals)
            && t.mp_cost <= ctx.mp
            && t.dp_cost <= ctx.dp
            && has_items(t, ctx.inventory)
    }

    /// Casting or still inside the previous skill's animation.
    pub fn busy(&self) -> bool {
        self.pending.is_some() || Instant::now() < self.next_skill_at
    }

    pub fn is_casting(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.sent.elapsed() < Duration::from_millis(p.cast_ms as u64))
    }

    /// How long our cast still takes, if one is under way.
    pub fn cast_left(&self) -> Option<Duration> {
        let p = self.pending.as_ref()?;
        Duration::from_millis(p.cast_ms as u64).checked_sub(p.sent.elapsed()).filter(|d| !d.is_zero())
    }

    /// We are about to move out of our own cast: the server cancels it. The skill may go out again
    /// at once, unlike one a hit interrupted.
    pub fn break_off(&mut self) {
        if let Some(p) = self.pending.take_if(|p| p.cast_ms > 0) {
            self.broken_off = Some(p.skill_id);
            self.next_skill_at = Instant::now() + Duration::from_millis(300);
        }
    }

    /// From how far to go on fighting a target `distance` away: `distance` itself while an attack
    /// that reaches it is ready within `wait`, else the reach of the longest one that is; `None`
    /// when there is none but the weapon.
    pub fn next_range(&self, distance: f32, mp: u32, wait: Duration, crowd: Option<&Crowd>) -> Option<f32> {
        let by = Instant::now() + wait;
        let reach = self
            .known()
            .filter(|t| t.is_offensive() && !t.is_hold() && t.mp_cost <= mp && t.dp_cost == 0 && t.target_status == 0 && t.counter.is_none())
            .filter(|t| t.chain.as_ref().is_none_or(|c| c.precategory.is_none()) && self.mech_ok(t) && self.ready(t, by) && leaves_others_be(t, crowd))
            .filter_map(|t| t.range)
            .filter(|&r| r >= 10.0)
            .reduce(f32::max)?;
        Some(if reach + 1.0 >= distance { distance } else { reach })
    }

    /// Longest range among usable offensive skills, if the class fights at range (not the holds,
    /// which never go at the target: a Gladiator's Ankle Snare reaches 25 m).
    pub fn preferred_range(&self) -> Option<f32> {
        // (nor by one that needs divine power: a Ranger's Aether Arrow, 30 m, every 30 min at best)
        self.known().filter(|t| t.is_offensive() && !t.is_hold() && t.dp_cost == 0).filter_map(|t| t.range).filter(|&r| r >= 10.0).reduce(f32::max)
    }

    fn ready(&self, t: &SkillTemplate, now: Instant) -> bool {
        (self.cooldown_until.get(&t.cooldown_key()).is_none_or(|&u| now >= u) || self.repeats(t, now))
            && self.disabled_until.get(&t.id).is_none_or(|&u| now >= u)
    }

    /// Whether a learned skill of any kind (also ones never chosen for fights, like Return) is
    /// off cooldown and not held back after a refusal or cancel.
    pub fn ready_to_cast(&self, skill_id: u16) -> bool {
        self.learned.iter().any(|&(id, _)| id == skill_id) && self.data.skills.get(skill_id).is_some_and(|t| self.ready(t, Instant::now()))
    }

    /// A skill's cast time (ms) from its template.
    pub fn cast_ms(&self, skill_id: u16) -> Option<u32> {
        self.data.skills.get(skill_id).map(|t| t.cast_ms)
    }

    /// The chain skill we cast last, if `t` can still follow it up: how long ago is within its window.
    fn chain_before(&self, t: &SkillTemplate, now: Instant) -> Option<&LastChain> {
        let c = t.chain.as_ref()?;
        // (the server gives 1.5 s more than the data says, and 3 s where it says nothing,
        // `ChainCondition.getActivationWindow`; less some for the way there)
        let window = if c.time_ms == 0 { 2500 } else { c.time_ms + 1000 };
        self.last_chain.as_ref().filter(|l| now.duration_since(l.at) < Duration::from_millis(window as u64))
    }

    /// Whether `t` can go off once more right after itself, its cooldown notwithstanding (`selfcount`: Rapidfire,
    /// Steady Fire, …).
    fn repeats(&self, t: &SkillTemplate, now: Instant) -> bool {
        t.chain.as_ref().is_some_and(|c| c.repeats > 1 && self.chain_before(t, now).is_some_and(|l| l.category == c.category && l.times < c.repeats))
    }

    fn chain_ok(&self, t: &SkillTemplate, now: Instant) -> bool {
        let Some(c) = t.chain.as_ref() else { return true };
        let Some(pre) = c.precategory.as_ref() else { return true };
        self.repeats(t, now) || self.chain_before(t, now).is_some_and(|l| l.category == *pre && l.times >= c.after)
    }

    /// Whether `t` only goes off now, as the next step of a chain or once more: 2 for a repeat (it costs no cooldown, and
    /// the chain goes on after the last), 1 for a follow-up, 0 for neither.
    fn follows_up(&self, t: &SkillTemplate, now: Instant) -> u8 {
        if self.repeats(t, now) {
            2
        } else {
            t.chain.as_ref().is_some_and(|c| c.precategory.is_some()) as u8
        }
    }

    /// Counter skills only right after the matching dodge/parry/block/resist.
    fn counter_ok(&self, t: &SkillTemplate, now: Instant) -> bool {
        t.counter.is_none_or(|c| self.last_counter.get(&c).is_some_and(|at| now.duration_since(*at) < COUNTER_WINDOW))
    }

    /// We fended off a hit (SM_ATTACK counter flag on us): counter skills open up.
    pub fn on_counter(&mut self, counter: Counter) {
        self.last_counter.insert(counter, Instant::now());
    }

    /// Whether we put this monster to sleep or rooted it, and nothing has ended that yet.
    pub fn is_held(&self, id: u32) -> bool {
        let now = Instant::now();
        self.held.get(&id).is_some_and(|h| now < h.until)
    }

    /// The monsters we hold now (`is_held`): not the next to fight while another is on us.
    pub fn held(&self) -> Vec<u32> {
        let now = Instant::now();
        self.held.iter().filter(|(_, h)| now < h.until).map(|(id, _)| *id).collect()
    }

    /// A hit between two creatures (SM_ATTACK, SM_CASTSPELL_RESULT), either way round: one we held
    /// that hits or is hit isn't held any more (resisted, woken, or it reaches us from its root).
    /// Not before the hold lands: it swings on until then.
    pub fn on_hit(&mut self, attacker: u32, target: u32) {
        let now = Instant::now();
        for id in [attacker, target] {
            if self.held.get(&id).is_some_and(|h| now >= h.lands) {
                debug!(id, "hold over");
                self.held.remove(&id);
            }
        }
    }

    /// Another monster on us to hold, and with what: the nearest first, an instant skill before one
    /// with a cast time, then the longest hold. Area sleeps are left out (they turn whatever else
    /// stands there on us), and those that follow up a chain on the target.
    fn hold_choice<'t>(&self, candidates: &[&'t SkillTemplate], ctx: &Context) -> Option<(&'t SkillTemplate, Other)> {
        let mut others: Vec<Other> = ctx.others.iter().copied().filter(|o| o.hp_percent >= HOLD_MIN_HP && !self.is_held(o.id)).collect();
        others.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        others.into_iter().find_map(|o| {
            candidates
                .iter()
                .copied()
                .filter(|t| t.is_hold() && !t.area && t.target_status == 0 && t.chain.as_ref().is_none_or(|c| c.precategory.is_none()))
                .filter(|t| o.distance <= t.range.unwrap_or(ctx.attack_range) + 1.0)
                .filter(|t| t.sleep_ms > 0 || o.distance >= ROOT_MIN_DISTANCE)
                .min_by_key(|t| (t.cast_ms, u32::MAX - t.sleep_ms.max(t.root_ms)))
                .map(|t| (t, o))
        })
    }

    /// A skill that does nothing but change hate, and for whom: a tank's taunts, the others' ways to get
    /// rid of a monster. One around us (Provoking Roar, Boon of Peace) hits nobody outside the fight, and
    /// wakes none we hold.
    fn hate_choice<'t>(&self, candidates: &[&'t SkillTemplate], ctx: &Context, holding: bool) -> Option<(&'t SkillTemplate, HateFoe)> {
        let plain = |t: &SkillTemplate| t.target_status == 0 && t.chain.as_ref().is_none_or(|c| c.precategory.is_none());
        let quiet = |t: &SkillTemplate| {
            t.shape.as_ref().is_none_or(|s| !holding && ctx.crowd.is_none_or(|c| c.in_area(s) == 0) && !(t.taunt && ctx.enemy_player.is_some_and(|d| d <= s.radius + AREA_MARGIN)))
        };
        let at_one = |t: &SkillTemplate, f: &HateFoe| t.first_target == "TARGET" && f.distance <= skill_reach(t, ctx.attack_range);
        // (circles around us only, no cones: no telling whom those hit)
        let around = |t: &SkillTemplate| t.shape.filter(|s| s.centre == Centre::Caster && s.dist == 0.0).map(|s| s.radius);
        let in_it = |foes: &[HateFoe], r: f32| foes.iter().copied().filter(|f| f.distance <= r).collect::<Vec<_>>();

        let taunts: Vec<&SkillTemplate> = candidates.iter().copied().filter(|t| t.taunt && plain(t) && quiet(t)).collect();
        let roar = taunts.iter().find_map(|t| Some((*t, in_it(ctx.take, around(t)?))));
        if let Some((t, foes)) = roar.as_ref().filter(|(_, foes)| foes.len() >= ROAR_FOR) {
            return Some((t, foes[0]));
        }
        let single = ctx.take.iter().find_map(|f| {
            let t = taunts.iter().copied().filter(|t| at_one(t, f) && (f.burst || !t.taunt_burst)).min_by_key(|t| (t.taunt_burst, t.id))?;
            Some((t, *f))
        });
        // (the Roar for a single tough one when nothing else is ready)
        let taunt = single.or_else(|| roar.and_then(|(t, foes)| Some((t, *foes.iter().find(|f| f.burst)?))));
        taunt.or_else(|| {
            ctx.shed.iter().find_map(|f| {
                let works = |t: &SkillTemplate| at_one(t, f) || around(t).is_some_and(|r| f.distance <= r);
                let t = candidates.iter().copied().find(|t| t.shed && plain(t) && quiet(t) && works(t))?;
                Some((t, *f))
            })
        })
    }

    /// A fear for one enemy and whom it is for: another on us before the target (`None`), which we go on
    /// killing then; none that is nearly dead. An instant one first while something hits us, else the one that is ready again soonest.
    fn fear_choice<'t>(&self, candidates: &[&'t SkillTemplate], ctx: &Context, c: &Crowd) -> Option<(&'t SkillTemplate, Option<Foe>)> {
        let fear = |distance: f32| {
            candidates
                .iter()
                .copied()
                .filter(|t| t.fears && t.is_offensive() && !t.area && t.target_status == 0 && t.chain.as_ref().is_none_or(|c| c.precategory.is_none()))
                .filter(|t| distance <= skill_reach(t, ctx.attack_range))
                .min_by_key(|t| (if ctx.hit_lately { t.cast_ms } else { 0 }, t.cooldown, t.id))
        };
        let other = (!c.player).then(|| c.on_us.iter().filter(|f| !f.dying).find_map(|f| Some((fear(f.at.distance(&c.me))?, Some(*f))))).flatten();
        other.or_else(|| Some((fear(ctx.target_distance.filter(|_| c.player || (c.target_on_us && !c.dying))?)?, None)))
    }

    /// Picks the next skill, or `None` to keep auto-attacking.
    pub fn choose(&self, ctx: &Context) -> Option<Choice> {
        self.choose_with(ctx, |_| None)
    }

    /// The same, with `special` asked for a skill of a `Kind` after our heals and buffs and before the attacks, in a fight
    /// or not. It is told whether the next step of a chain is ready among the attacks: that one is lost if it waits.
    pub fn choose_with(&self, ctx: &Context, special: impl FnOnce(bool) -> Option<Choice>) -> Option<Choice> {
        if self.busy() {
            return None;
        }
        let now = Instant::now();
        let affordable = |t: &SkillTemplate| t.mp_cost <= ctx.mp && t.dp_cost <= ctx.dp && has_items(t, ctx.inventory);
        let candidates: Vec<&SkillTemplate> =
            self.known().filter(|t| self.ready(t, now) && affordable(t) && self.mech_ok(t) && self.chain_ok(t, now) && self.counter_ok(t, now)).collect();

        let make = |t: &SkillTemplate, target: SkillTarget, distance: f32| {
            let (hit, _) = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, distance).unwrap_or((0, 0));
            let level = self.known.iter().find(|&&(id, _)| id == t.id).map(|&(_, l)| l).unwrap_or(1);
            Choice {
                skill_id: t.id,
                level,
                name: t.name.clone(),
                target,
                hit_time_ms: hit.min(u16::MAX as u32) as u16,
                cast_ms: t.cast_ms,
                range: t.range.unwrap_or(ctx.attack_range),
            }
        };

        // stunned or knocked back: Remove Shock, the only thing that works then. At any other time
        // the server ignores it, and we waited 3 s for an answer (2026-12-22: 947 casts, 3.5 s to
        // the next one, most of them at the start of a fight)
        if let Some(t) = candidates.iter().find(|t| t.is_self_buff() && t.target_status & ctx.abnormals != 0) {
            return Some(make(t, SkillTarget::Me, 0.0));
        }
        if now < self.unable_until {
            return None;
        }
        if ctx.hp_percent < 50 && ctx.abnormals & DISEASE as u64 == 0 {
            // a heal with a cast time is cancelled by every hit taken: only out of a fight
            let castable = |t: &&&SkillTemplate| t.cast_ms == 0 || ctx.target_distance.is_none();
            // (one that heals over time does so already: again it gives next to nothing, as in `choose_heal`;
            // the group Words that heal have their own rules)
            let running = |t: &SkillTemplate| slowly(t) > t.heal_now && ctx.on_me.contains(&t.id);
            if let Some(t) = candidates.iter().filter(|t| t.is_self_heal() && !is_group_word(t) && !running(t)).find(castable) {
                return Some(make(t, SkillTarget::Me, 0.0));
            }
        }
        // (2026-12-25: 591 buffs stood bots up within 30 s of sitting down, 115 did not sit again)
        if ctx.resting {
            return None;
        }
        // a shelter is about to go out (`keep_quiet`)
        if now < self.quiet_until {
            return None;
        }
        // members count on our heals: what follows leaves the mana for them (2026-12-31: Chanters were
        // often at 26 to 30 % mana while healing); without a skill we go on hitting
        let reserve = if ctx.keep_for_heals { self.heal_reserve() } else { 0 };
        let candidates: Vec<&SkillTemplate> = candidates.into_iter().filter(|t| t.mp_cost == 0 || ctx.mp >= t.mp_cost.saturating_add(reserve)).collect();
        // (held by us: an area skill would wake it)
        let holding = self.held.values().any(|h| now < h.until);
        // a monster off our healer, or off us (not ahead of the follow-up of an opener)
        if ctx.target_distance.is_some() && ctx.attacks != Attacks::FollowUps {
            if let Some((t, foe)) = self.hate_choice(&candidates, ctx, holding) {
                return Some(make(t, SkillTarget::Other(foe.id), foe.distance));
            }
        }
        // a player: feared before anything else
        if let Some(c) = ctx.crowd.filter(|c| c.player && !c.feared && ctx.attacks != Attacks::FollowUps) {
            if let Some((t, None)) = self.fear_choice(&candidates, ctx, c) {
                return Some(make(t, SkillTarget::Enemy, ctx.target_max_distance.unwrap_or(0.0)));
            }
        }
        // too many on us, or too hurt: all of them feared at once, if there are two
        let overwhelmed = ctx.crowd.filter(|c| ctx.target_distance.is_some() && !c.player && c.overwhelmed(ctx.hp_percent));
        if let Some(c) = overwhelmed {
            let all = candidates.iter().filter(|t| t.is_fear_shriek()).find_map(|t| Some((*t, c.fear_all_at(t.shape.as_ref()?, t.range.unwrap_or(0.0))?)));
            match all {
                Some((t, Some(foe))) => return Some(make(t, SkillTarget::Other(foe.id), foe.at.distance(&c.me))),
                Some((t, None)) => return Some(make(t, SkillTarget::Enemy, c.target.distance(&c.me))),
                None => {}
            }
        }
        // a second monster on us: asleep or rooted while we finish the first (2026-12-22: the
        // level 40+ Sorcerers cast Root and Curse of Roots at the monster they were fighting, and
        // 35 of 43 were followed by damage on it within 4 s, which ends them)
        if ctx.target_distance.is_some() {
            if let Some((t, other)) = self.hold_choice(&candidates, ctx) {
                return Some(make(t, SkillTarget::Other(other.id), other.distance));
            }
        }
        // (those next to us can't be rooted) one of them feared, the target if there is no other
        if let Some((t, foe)) = overwhelmed.and_then(|c| self.fear_choice(&candidates, ctx, c)) {
            return Some(match foe {
                Some(f) => make(t, SkillTarget::Other(f.id), f.at.distance(&ctx.crowd.map_or(f.at, |c| c.me))),
                None => make(t, SkillTarget::Enemy, ctx.target_max_distance.unwrap_or(0.0)),
            });
        }
        // in a fight one buff at a time, with an attack in between (2026-12-22: a Ranger with two
        // monsters on it cast nine in 8 s before its first attack, and died 8 s later); with
        // several on us those that keep damage off go first
        let buff_turn = !ctx.in_fight || self.buff_sent.is_none_or(|at| now.duration_since(at) >= BUFF_PAUSE);
        let several = !ctx.others.is_empty();
        let due = |t: &&&SkillTemplate| t.target_status == 0 && !self.buff_wasted(t, ctx.on_me) && buff_due(t, (ctx.buff_left)(t.id), self.since_buff(t.id, now), ctx.in_fight);
        // (a Chanter's Words by whom they reach; its shield, 10 s every 2 min, once something hits us, and then
        // before the rest)
        // (the next step of a chain goes out now or never: no pause before it)
        let turn = |t: &SkillTemplate| buff_turn || t.chain.as_ref().is_some_and(|c| c.precategory.is_some());
        let worth_it = |t: &SkillTemplate| self.serves(t, ctx, &candidates) && (!is_group_word(t) || wants_word(t, &ctx.party, ctx.tough || several)) && (!is_ward(t) || ctx.hit_lately) && (!is_rage_spell(t) || (ctx.rage && !ctx.in_fight));
        let buffs = candidates.iter().filter(|t| turn(t) && t.is_self_buff() && !self.saved(t) && worth_it(t));
        if let Some(t) = buffs.filter(due).min_by_key(|t| (!is_ward(t), several && !t.defensive)) {
            return Some(make(t, SkillTarget::Me, 0.0));
        }
        // the spirit: healed below half (not when we are, it costs our HP), its buffs kept up like ours
        // (no effect list for it: by the time since the last one)
        if ctx.hp_percent >= 50 && ctx.summon_hp.is_some_and(|hp| hp < 50) {
            if let Some(t) = candidates.iter().find(|t| t.is_pet_heal()) {
                return Some(make(t, SkillTarget::Pet, 0.0));
            }
        }
        if ctx.summon_hp.is_some() {
            let since = |t: &SkillTemplate| self.since_buff(t.id, now);
            if let Some(t) = candidates.iter().filter(|t| buff_turn && t.is_pet_buff()).find(|t| buff_due(t, None, since(t), ctx.in_fight)) {
                return Some(make(t, SkillTarget::Pet, 0.0));
            }
        }
        let attack = self.attack_choice(ctx, &candidates, holding);
        let follows = attack.as_ref().and_then(|c| self.data.skills.get(c.skill_id)).is_some_and(|t| self.follows_up(t, now) > 0);
        special(follows).or(attack)
    }

    /// An attack at the target out of the `candidates`. `holding`: a monster we hold is near.
    fn attack_choice(&self, ctx: &Context, candidates: &[&SkillTemplate], holding: bool) -> Option<Choice> {
        let now = Instant::now();
        let dist = ctx.target_distance?;
        let in_range = |t: &SkillTemplate| dist <= skill_reach(t, ctx.attack_range);
        let allowed = |t: &SkillTemplate| match ctx.attacks {
            Attacks::Any => true,
            Attacks::NoFillers => !is_filler(t),
            Attacks::FollowUps => t.chain.as_ref().is_some_and(|c| c.precategory.is_some()),
        };
        // spirit commands only with a spirit out: without one the server casts them to no
        // effect (`PetOrderUseUltraSkillEffect`)
        // no holds at the one we fight (the next hit ends them), no area skills while we hold
        // another (they would wake it)
        // a tank takes the target, the others leave it to the tank (what only changes hate: `hate_choice`)
        let hate_ok = |t: &SkillTemplate| {
            !t.taunt
                && !t.shed
                && match ctx.hate {
                    Hate::Any | Hate::Leave => true,
                    Hate::Take => t.threat >= 0,
                    Hate::Shed => t.threat <= 0,
                }
        };
        let wanted = |t: &SkillTemplate| match ctx.hate {
            Hate::Take => t.threat > 0,
            Hate::Shed => t.threat < 0,
            _ => false,
        };
        let attack = |t: &SkillTemplate| (t.is_offensive() && !t.is_hold() && !(t.area && holding) && hate_ok(t) && leaves_others_be(t, ctx.crowd)) || (t.is_spirit_command() && ctx.summon_hp.is_some());
        // chain follow-ups first (they expire), then, while something hits us, short casts before
        // long ones, then the skill with the longest cooldown
        // (an attack that needs the target stunned, stumbled, … only then, and at once, it doesn't
        // last: the server drops it without a word otherwise and we waited 3 s; 2026-12-22: Springing
        // Slice 324 of 421 times, Crashing Blow 211 of 315)
        let state_ok = |t: &SkillTemplate| t.target_status == 0 || t.target_status & ctx.target_abnormals != 0;
        let offensive = candidates.iter().filter(|t| attack(t) && in_range(t) && state_ok(t) && allowed(t) && self.strikes_now(t, ctx, candidates));
        let short = |t: &SkillTemplate| !ctx.hit_lately || t.cast_ms <= SHORT_CAST_MS;
        let best = offensive.max_by_key(|t| (wanted(t), self.follows_up(t, now).max((t.target_status != 0) as u8), short(t), t.cooldown, t.id))?;
        let choice = self.choice_of(best, SkillTarget::Enemy, ctx.target_max_distance.unwrap_or(dist).max(dist));
        Some(Choice { range: best.range.unwrap_or(ctx.attack_range), ..choice })
    }

    /// Whether a buff would be lost on someone with the skills `on` in effect, or take the place of
    /// a better one of ours: only one of those that share an effect stays, the stronger (the server
    /// refuses the weaker without a word), and of two with one cooldown the newer (2026-12-24:
    /// Chanters cast both their blessings in turn, Sorcerers both their robes).
    fn buff_wasted(&self, t: &SkillTemplate, on: &[u16]) -> bool {
        if on.iter().filter(|&&id| id != t.id).filter_map(|&id| self.data.skills.get(id)).any(|o| t.beaten_by(o)) {
            return true;
        }
        t.is_long_buff()
            && self.known().any(|k| {
                k.id != t.id && k.is_long_buff() && k.is_self_buff() && k.dp_cost == 0 && (t.beaten_by(k) || (k.replaces(t) && t.replaces(k) && (k.level, k.id) > (t.level, t.id)))
            })
    }

    /// The big hits (and what they take) to save defensive buffs for: `choose` leaves alone those
    /// that help against one of them. Empty: none are saved.
    pub fn save_for(&mut self, blows: Vec<(Attack, f32)>) {
        self.saving_for = blows;
    }

    /// Whether a buff is kept for a big hit. (Not one that follows up a chain: it would only expire.)
    fn saved(&self, t: &SkillTemplate) -> bool {
        !t.is_long_buff()
            && t.cast_ms == 0
            && t.chain.as_ref().is_none_or(|c| c.precategory.is_none())
            && self.saving_for.iter().any(|(attack, damage)| t.keeps_off(*attack, *damage) >= WORTH_SAVING)
    }

    /// Nothing but heals for `wait`: a shelter goes out then.
    pub fn keep_quiet(&mut self, wait: Duration) {
        self.quiet_until = Instant::now() + wait;
    }

    /// Whether one of the buffs `on` us (skill, how long it still runs) shelters us from the blow.
    pub fn sheltered_from(&self, blow: &Blow, on: &[(u16, Duration)]) -> bool {
        on.iter()
            .filter(|(_, left)| *left > blow.left)
            .filter_map(|(id, _)| self.data.skills.get(*id))
            .any(|t| !t.is_long_buff() && t.keeps_off(blow.attack, blow.damage) >= WORTH_SAVING)
    }

    /// A short buff that keeps a big hit off when there is no getting out of its way: one that
    /// evades or resists it before a general one, then the one that takes the most off, unless it
    /// would come too late. Held (`abnormals`), what the server still allows.
    pub fn choose_shelter(&self, blow: &Blow, mp: u32, abnormals: u64, on_me: &[u16], inventory: &HashMap<u32, (u32, u64)>) -> Option<Shelter> {
        let now = Instant::now();
        if self.busy() {
            return None;
        }
        let ready = |t: &SkillTemplate| {
            t.is_self_buff()
                && t.cast_ms == 0
                && t.works_in(abnormals)
                && self.ready(t, now)
                && self.mech_ok(t)
                && self.chain_ok(t, now)
                && self.counter_ok(t, now)
                && t.mp_cost <= mp
                && t.dp_cost == 0
                && has_items(t, inventory)
        };
        // (it also takes off what the follow-ups add against whoever is in the air or down: 71 to
        // 81 % of the boss's attack)
        if cant_act(abnormals) {
            let t = self.known().find(|t| t.target_status & abnormals != 0 && ready(t))?;
            return Some(Shelter { choice: self.choice_of(t, SkillTarget::Me, 0.0), kind: ShelterKind::BreakFree, wait: Duration::ZERO });
        }
        if now < self.unable_until {
            return None;
        }
        // (`instant_skill`: works at once, else when its animation hits, `Skill.endCast`)
        let delay = |t: &SkillTemplate| {
            if t.motion.as_ref().is_some_and(|m| m.instant) {
                return Duration::ZERO;
            }
            Duration::from_millis(self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, 0.0).map_or(0, |(hit, _)| hit as u64))
        };
        let percent = |t: &SkillTemplate| (t.keeps_off(blow.attack, blow.damage) * 100.0) as u32;
        let t = self
            .known()
            .filter(|t| !t.is_long_buff() && t.target_status == 0 && ready(t))
            .filter(|t| t.keeps_off(blow.attack, blow.damage) >= SHELTERS_FROM && delay(t) + SHELTER_LAG <= blow.left)
            .filter(|t| !on_me.contains(&t.id) && !self.buff_wasted(t, on_me))
            // (about as good: the one that is ready again sooner)
            .max_by_key(|t| (t.matches(blow.attack), percent(t) / 10, std::cmp::Reverse((t.cooldown, t.id))))?;
        let kind = match (t.matches(blow.attack), blow.attack.magical) {
            (true, false) => ShelterKind::Evade,
            (true, true) => ShelterKind::Resist,
            _ => ShelterKind::General,
        };
        let wait = blow.left.saturating_sub(shelter_lead(Duration::from_millis(t.buff_ms as u64), delay(t)));
        Some(Shelter { choice: self.choice_of(t, SkillTarget::Me, 0.0), kind, wait })
    }

    /// The mana for two of our best heals (the one that gives the most, none of the big ones kept for the
    /// urgent): what a healer's buffs and attacks leave in a group.
    pub fn heal_reserve(&self) -> u32 {
        let heals = self.known().filter(|t| t.is_friend_heal() && t.dp_cost == 0 && t.cooldown < EMERGENCY_COOLDOWN);
        heals.max_by_key(|t| (t.heal_now + slowly(t), t.id)).map_or(0, |t| 2 * t.mp_cost)
    }

    /// The HP that the heals over time among the effects `on` someone (skill, how long it still runs) will
    /// still give, before the caster's heal boost.
    pub fn still_heals(&self, on: &[(u16, Duration)]) -> u32 {
        on.iter()
            .filter_map(|(id, left)| self.data.skills.get(*id).and_then(|t| t.heal_over_time).map(|h| (h, left)))
            .map(|(h, left)| h.amount * ((left.as_millis().min(h.for_ms as u128) as u32) / h.every_ms.max(1)))
            .sum()
    }

    /// For a run from someone `distance` away: a skill that slows it by half or more, ready, paid for, in
    /// reach and without a cast time; one that does nothing else first. Goes at the selected target
    /// (`SkillTarget::Enemy`): select the chaser before. Mana kept for heals doesn't count here.
    pub fn snare_choice(&self, distance: f32, attack_range: f32, mp: u32, abnormals: u64, inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until {
            return None;
        }
        let t = self
            .known()
            .filter(|t| t.is_offensive() && SNARES.contains(&t.group.as_str()) && t.cast_ms == 0 && t.target_status == 0 && t.works_in(abnormals))
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && self.chain_ok(t, now) && self.counter_ok(t, now))
            .filter(|t| t.mp_cost <= mp && t.dp_cost == 0 && has_items(t, inventory) && distance <= skill_reach(t, attack_range))
            .min_by_key(|t| (t.damages, t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Enemy, distance))
    }

    /// For a run under blows: a short shield for ourselves that is ready and isn't on (`on_me`), like
    /// Protective Ward.
    pub fn ward_choice(&self, mp: u32, abnormals: u64, on_me: &[u16], inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until {
            return None;
        }
        let t = self
            .known()
            .filter(|t| is_own_shield(t) && t.target_status == 0 && t.works_in(abnormals) && !on_me.contains(&t.id) && !self.buff_wasted(t, on_me))
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && self.chain_ok(t, now) && self.counter_ok(t, now))
            .filter(|t| t.mp_cost <= mp && t.dp_cost == 0 && has_items(t, inventory))
            .min_by_key(|t| (t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// The long buffs we can cast on others.
    pub fn friend_buffs(&self) -> impl Iterator<Item = &SkillTemplate> {
        self.known().filter(|t| t.is_friend_buff())
    }

    /// A long buff for another player `distance` away that has `on` (skill, how long it still runs)
    /// in effect: one it lacks, that nothing on it keeps off, leaving us `keep_mp`.
    pub fn choose_friend_buff(&self, mp: u32, keep_mp: u32, distance: f32, on: &[(u16, Duration)], inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until {
            return None;
        }
        // (one that would only take the place of an equal or weaker one still running waits too,
        // unless it is the stronger)
        let has = |t: &SkillTemplate| {
            on.iter().filter(|(_, left)| *left > BUFF_REFRESH).filter_map(|(id, _)| self.data.skills.get(*id)).any(|o| o.id == t.id || t.beaten_by(o) || (t.replaces(o) && !o.beaten_by(t)))
        };
        let t = self
            .friend_buffs()
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && self.chain_ok(t, now) && t.dp_cost == 0 && mp >= t.mp_cost + keep_mp && has_items(t, inventory))
            .filter(|t| distance <= t.range.unwrap_or(15.0) && !has(t) && !self.friend_buffs().any(|k| k.id != t.id && t.beaten_by(k)))
            .max_by_key(|t| (t.level, t.id))?;
        Some(self.choice_of(t, SkillTarget::Friend, distance))
    }

    fn choice_of(&self, t: &SkillTemplate, target: SkillTarget, distance: f32) -> Choice {
        let (hit, _) = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, distance).unwrap_or((0, 0));
        Choice {
            skill_id: t.id,
            level: self.learned.iter().find(|&&(id, _)| id == t.id).map(|&(_, l)| l).unwrap_or(1),
            name: t.name.clone(),
            target,
            hit_time_ms: hit.min(u16::MAX as u32) as u16,
            cast_ms: t.cast_ms,
            range: t.range.unwrap_or(25.0),
        }
    }

    fn since_buff(&self, id: u16, now: Instant) -> Option<Duration> {
        self.last_buff.get(&id).map(|at| now.duration_since(*at))
    }

    /// The spirits we can summon (Spiritmasters), from the summon skills learned.
    pub fn spirits(&self) -> Vec<Spirit> {
        let mut v: Vec<Spirit> = self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id)).filter_map(|t| t.summon.map(|(_, s)| s)).collect();
        v.sort_by_key(|s| *s as u8);
        v.dedup();
        v
    }

    /// Those of them that `dp` divine power is enough for (the Lava and Tempest Spirit take 2,000, every 30 min),
    /// off cooldown.
    pub fn spirits_now(&self, dp: u32) -> Vec<Spirit> {
        let now = Instant::now();
        let summons = || self.learned.iter().filter_map(|&(id, _)| self.data.skills.get(id));
        self.spirits().into_iter().filter(|s| summons().any(|t| t.summon.is_some_and(|(_, o)| o == *s) && t.dp_cost <= dp && self.ready(t, now))).collect()
    }

    /// The highest rank of `spirit`'s summon, when learned, ready and paid for (4.5 s cast: out of
    /// fights). Call [`Self::on_sent`] after sending it.
    pub fn summon_choice(&self, spirit: Spirit, mp: u32, dp: u32) -> Option<Choice> {
        if self.busy() {
            return None;
        }
        let now = Instant::now();
        let (t, level) = self
            .learned
            .iter()
            .filter_map(|&(id, level)| self.data.skills.get(id).map(|t| (t, level)))
            .filter(|(t, _)| t.summon.is_some_and(|(_, s)| s == spirit))
            .filter(|(t, _)| self.ready(t, now) && t.mp_cost <= mp && t.dp_cost <= dp)
            .max_by_key(|(t, _)| (t.level, t.id))?;
        Some(Choice { skill_id: t.id, level, name: t.name.clone(), target: SkillTarget::Me, hit_time_ms: 0, cast_ms: t.cast_ms, range: 0.0 })
    }

    /// A new spirit came out: its buffs aren't on it yet.
    pub fn spirit_summoned(&mut self) {
        let data = self.data.clone();
        self.last_buff.retain(|id, _| !data.skills.get(*id).is_some_and(|t| t.is_pet_buff()));
        self.disabled_until.retain(|id, _| !data.skills.get(*id).is_some_and(|t| t.is_pet_heal()));
        self.spirit_refusals = 0;
    }

    /// Our skills don't get to the spirit where it is, time and again.
    pub fn spirit_out_of_reach(&self) -> bool {
        self.spirit_refusals >= SPIRIT_REFUSALS
    }

    /// Whether we know a heal that can be cast on others.
    pub fn has_friend_heal(&self) -> bool {
        self.known().any(|t| t.is_friend_heal())
    }

    /// A heal for `w`: someone else (`Friend`) or ourselves (`Me`; also a party heal, which starts
    /// from us). Someone about to die gets the biggest instant one, else the most HP for its time;
    /// the others what fits the wound, and never one of the big ones with a long cooldown.
    /// (Until 2026-12-25 the shortest cast went first, whatever it healed: slow heals over time on
    /// members at 30 %, and the Bards' mana songs.) None for someone the heals over time on it (`coming`)
    /// will see through, unless it is urgent.
    pub fn choose_heal(&self, mp: u32, w: &Wound, inventory: &HashMap<u32, (u32, u64)>) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until {
            return None;
        }
        let missing = w.max_hp.saturating_sub(w.hp).max(1);
        // (2026-12-31: Healing Light 0.7 s after Word of Revival, at 76 to 78 % HP)
        let missing = if w.urgent { missing } else { missing.min((missing + w.losing).saturating_sub(w.coming)) };
        if missing == 0 {
            return None;
        }
        let percent = w.hp * 100 / w.max_hp.max(1);
        let at_once = |t: &SkillTemplate| t.heal_now + t.heal_percent * w.max_hp / 100;
        // (0.8 s: the animation and the way there)
        let secs = |t: &SkillTemplate| t.cast_ms as f32 / 1000.0 + 0.8;
        let party = |t: &SkillTemplate| t.first_target == "ME" && t.target_relation == "MYPARTY";
        let usable: Vec<&SkillTemplate> = self
            .known()
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && self.chain_ok(t, now) && t.mp_cost <= mp && t.dp_cost == 0 && has_items(t, inventory))
            .filter(|t| {
                if party(t) {
                    let reached = w.me || (w.same_team && w.distance <= PARTY_HEAL_RANGE);
                    let enough = if is_word_of_life(t) {
                        // (alone it is a heal like another, and one no hit cancels)
                        if w.alone { w.team_hurt >= 1 } else { w.team_hurt >= WORD_OF_LIFE_FROM && !w.urgent }
                    } else {
                        // (Block Curtain is a shield first)
                        w.team_hurt >= PARTY_HEAL_FROM && !w.urgent && !is_group_word(t)
                    };
                    return reached && enough;
                }
                let mine = w.me && t.is_self_heal();
                let theirs = t.is_friend_heal() && (w.me || w.same_team || t.target_relation != "MYPARTY");
                (mine || theirs) && w.distance <= t.range.unwrap_or(25.0)
            })
            // (one that heals over time first of all does so already: Word of Revival again gives next to
            // nothing for its mana. 2026-12-31: Chanters at 3 to 30 % HP cast it every 5 s)
            .filter(|t| !w.effects.contains(&t.id) || at_once(t) >= slowly(t).max(1))
            .collect();
        let aim = |t: &SkillTemplate| if w.me || party(t) { SkillTarget::Me } else { SkillTarget::Friend };
        let pick = if w.urgent {
            let big = usable.iter().filter(|t| t.cast_ms == 0 && at_once(t) >= w.max_hp * 15 / 100).max_by_key(|t| (at_once(t).min(missing), std::cmp::Reverse(t.cooldown)));
            let in_time = |t: &&&SkillTemplate| w.lands_within.is_none_or(|d| Duration::from_millis(t.cast_ms as u64 + 300) <= d);
            let rate = |a: &&&SkillTemplate, b: &&&SkillTemplate| {
                let r = |t: &SkillTemplate| at_once(t).min(missing) as f32 / secs(t);
                r(a).total_cmp(&r(b))
            };
            big.or_else(|| usable.iter().filter(|t| at_once(t) > 0).filter(in_time).max_by(rate))
                .or_else(|| usable.iter().filter(|t| at_once(t) > 0).max_by(rate))
                .or_else(|| usable.first())
        } else {
            let score = |t: &SkillTemplate| {
                let many = if party(t) { w.team_hurt as f32 } else { 1.0 };
                let now_hp = at_once(t).min(missing);
                let later = slowly(t).min(missing - now_hp) as f32 * 0.5;
                many * (now_hp as f32 + later) / secs(t) / (t.mp_cost.max(40) as f32).sqrt()
            };
            usable
                .iter()
                // (Word of Life gives its HP within 10 s)
                .filter(|t| is_word_of_life(t) || (t.cooldown < EMERGENCY_COOLDOWN && (at_once(t) > 0 || percent >= HEAL_SLOWLY_FROM)))
                .max_by(|a, b| score(a).total_cmp(&score(b)))
        }?;
        Some(self.choice_of(pick, aim(pick), w.distance))
    }

    /// A Bard's song that gives mana (it costs none): for someone low on it, `me` or not.
    pub fn choose_mana_song(&self, distance: f32, me: bool) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until {
            return None;
        }
        let t = self
            .known()
            .filter(|t| t.is_mana_song() && self.ready(t, now) && self.chain_ok(t, now) && t.dp_cost == 0 && distance <= t.range.unwrap_or(25.0))
            .max_by_key(|t| (t.mana_now, t.id))?;
        Some(self.choice_of(t, if me { SkillTarget::Me } else { SkillTarget::Friend }, distance))
    }

    /// Call right after sending the CM_CASTSPELL for `choice`.
    pub fn on_sent(&mut self, choice: &Choice) {
        let now = Instant::now();
        let hold = match choice.target {
            SkillTarget::Other(id) => self.data.skills.get(choice.skill_id).map(|t| (id, choice.hit_time_ms as u32, t.sleep_ms.max(t.root_ms))),
            _ => None,
        };
        self.pending = Some(Pending { skill_id: choice.skill_id, sent: now, cast_ms: choice.cast_ms, hold, pet: choice.target == SkillTarget::Pet, charge: charge::Hold::of(&self.data, choice) });
        if matches!(choice.target, SkillTarget::Enemy | SkillTarget::Other(_) | SkillTarget::Place(_)) {
            self.buff_sent = None;
        }
        if let Some(t) = self.data.skills.get(choice.skill_id) {
            // (one for someone else says nothing about ours)
            if (t.is_self_buff() || t.is_pet_buff()) && !matches!(choice.target, SkillTarget::Friend | SkillTarget::Player(_)) {
                self.last_buff.insert(t.id, now);
                self.buff_sent = Some(now);
            }
            if t.mounts_robot {
                self.mount_sent = Some(now);
            }
        }
    }

    /// Own SM_CASTSPELL_RESULT.
    pub fn on_result(&mut self, skill_id: u16, cooldown_100ms: u32, chain_success: bool) {
        let now = Instant::now();
        let mut next = now;
        // (a charge is answered with the id of the step it was let go at)
        if let Some(p) = self.pending.take_if(|p| p.answered_by(skill_id)) {
            self.failures.remove(&p.skill_id);
            next = p.sent + SKILL_INTERVAL;
            if p.pet {
                self.spirit_refusals = 0;
            }
            // (a taunt at another monster holds nothing)
            let holds = self.data.skills.get(skill_id).is_none_or(|t| !t.taunt && !t.shed);
            if let Some((id, hit_ms, lasts_ms)) = p.hold.filter(|_| holds) {
                // (300 ms for the way there and back)
                let lands = now + Duration::from_millis(hit_ms as u64 + 300);
                self.held.retain(|_, h| now < h.until);
                self.held.insert(id, Held { lands, until: now + Duration::from_millis((hit_ms + lasts_ms) as u64) });
            }
        }
        self.failures.remove(&skill_id);
        let data = self.data.clone();
        let Some(t) = data.skills.get(skill_id) else { return };
        // (`Skill.endCast`: once more in a chain starts no new cooldown)
        let repeat = self.repeats(t, now);
        if !repeat {
            let cd = if cooldown_100ms > 0 { cooldown_100ms } else { t.cooldown };
            self.cooldown_until.insert(t.cooldown_key(), now + Duration::from_millis(cd as u64 * 100));
        }
        let last_hit = self.data.skill_hit_times(t, self.body, self.weapon_key, 1.0, 0.0).map(|(_, l)| l).unwrap_or(500);
        self.next_skill_at = next.max(now + Duration::from_millis(last_hit as u64 + 150));
        // like the server (`Skill.endCast`): what landed is the new chain, a skill without a
        // category ends the one before; a follow-up used it up either way
        if chain_success {
            self.last_chain = t.chain.as_ref().map(|c| {
                // (`ChainCondition.validate`: a follow-up starts the count anew, and so does a repeating one that is through)
                let anew = !repeat && (c.precategory.is_some() || c.repeats > 1);
                let times = self.last_chain.take().filter(|l| l.category == c.category && !anew).map_or(0, |l| l.times);
                LastChain { category: c.category.clone(), times: times + 1, at: now }
            });
        } else if !repeat && t.chain.as_ref().is_some_and(|c| c.precategory.is_some()) {
            self.last_chain = None;
        }
        if let Some((from, to)) = t.resets {
            self.cooldown_until.retain(|key, _| !(from..=to).any(|id| *key == (0x1_0000 | id as u32)));
        }
    }

    /// The server refused the pending cast with a system message. Returns the reason if the
    /// message is a skill refusal (the caller decides what to do with the target; `None` for a
    /// hold on another monster).
    pub fn on_system_message(&mut self, msg_id: u32) -> Option<Refusal> {
        let reason = Refusal::from_msg_id(msg_id)?;
        // (also for an auto-attack, which has no cast pending)
        if reason == Refusal::Abnormal {
            self.unable_until = Instant::now() + ABNORMAL_WAIT;
        }
        if reason == Refusal::Interrupted && self.pending.is_none() && self.broken_off.is_some() {
            return None; // the cast we moved out of ourselves
        }
        let p = self.pending.take()?;
        debug!(skill = p.skill_id, ?reason, "cast refused");
        self.next_skill_at = Instant::now() + Duration::from_millis(300);
        match reason {
            // our MP or cooldown view was off: back off this skill for a moment
            // (or another kind of skill still works)
            Refusal::NotEnoughMp | Refusal::NotReady | Refusal::Sealed => {
                self.disabled_until.insert(p.skill_id, Instant::now() + Duration::from_secs(5));
            }
            // don't restart it under every blow
            Refusal::Interrupted => {
                self.disabled_until.insert(p.skill_id, Instant::now() + Duration::from_secs(8));
            }
            // our inventory view was off (the choice checks the items)
            Refusal::NotEnoughItem => {
                self.disabled_until.insert(p.skill_id, Instant::now() + Duration::from_secs(60));
            }
            Refusal::NoChain => self.last_chain = None,
            _ => {}
        }
        // the spirit is behind a wall or too far: says nothing about the caller's target either, and at once
        // again it is refused again (404 did nothing else for 15 h, 67,881 times, 2026-12-26)
        if p.pet && matches!(reason, Refusal::Obstacle | Refusal::TooFar | Refusal::InvalidTarget) {
            self.spirit_refusals += 1;
            let wait = SPIRIT_WAIT * 2u32.pow((self.spirit_refusals - 1).min(4));
            self.disabled_until.insert(p.skill_id, Instant::now() + wait);
            return None;
        }
        // a hold on another monster: says nothing about the target the caller fights, only that
        // this one can't be held from here now
        if p.hold.is_some() {
            let until = Instant::now() + Duration::from_secs(8);
            let entry = self.disabled_until.entry(p.skill_id).or_insert(until);
            *entry = until.max(*entry);
            return None;
        }
        Some(reason)
    }

    /// Own SM_SKILL_CANCEL (interrupted cast, e.g. by a hit): that skill waits a while, so a
    /// heal isn't restarted under every blow.
    pub fn on_cancel(&mut self, skill_id: u16) {
        // (a charge let go out of reach: the step's id)
        let skill_id = self.pending.as_ref().filter(|p| p.answered_by(skill_id)).map_or(skill_id, |p| p.skill_id);
        if self.broken_off.take_if(|id| *id == skill_id).is_some() {
            return;
        }
        if self.pending.as_ref().is_some_and(|p| p.skill_id == skill_id) {
            self.pending = None;
            self.next_skill_at = Instant::now() + Duration::from_millis(500);
        }
        self.disabled_until.insert(skill_id, Instant::now() + Duration::from_secs(8));
    }

    /// SM_SKILL_COOLDOWN entries `(skill id, remaining seconds)`.
    pub fn on_cooldowns(&mut self, cooldowns: &[(u16, u32)]) {
        let now = Instant::now();
        for &(id, secs) in cooldowns {
            if let Some(t) = self.data.skills.get(id) {
                self.cooldown_until.insert(t.cooldown_key(), now + Duration::from_secs(secs as u64));
            }
        }
    }

    /// Gives up on a cast the server never answered. That usually means the target is out of
    /// sight or range (the caller should drop the target); after three unanswered casts in a row
    /// the skill itself is skipped for two minutes (missing weapon, unmet condition, …).
    /// Returns the skill id of a cast that was given up (not of a hold on another monster).
    pub fn tick(&mut self) -> Option<u16> {
        let p = self.pending.as_ref()?;
        if p.sent.elapsed() <= Duration::from_millis(p.cast_ms as u64 + 3000) {
            return None;
        }
        let id = p.skill_id;
        let on_other = p.hold.is_some();
        self.pending = None;
        self.next_skill_at = Instant::now() + Duration::from_millis(300);
        let n = self.failures.entry(id).or_insert(0);
        *n += 1;
        if *n >= 3 {
            debug!(skill = id, "3 unanswered casts, disabling skill for 2 min");
            self.disabled_until.insert(id, Instant::now() + Duration::from_secs(120));
            self.failures.remove(&id);
        } else {
            debug!(skill = id, "no SM_CASTSPELL_RESULT");
        }
        // (a hold on another monster: nothing wrong with the target)
        if on_other {
            return None;
        }
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    use aion_proto::game::types::Position;

    /// Against the server data (`AION_STATIC_DATA`): Aethertech skills want the mech, Embark gets
    /// us in, and only with a keyblade in hand and while we aren't in already.
    #[test]
    fn aethertech_gets_into_its_mech() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let cinder = data.skills.get(2807).unwrap();
        assert!(cinder.ride_robot && !cinder.mounts_robot, "Cinder Cannon");
        let embark = data.skills.get(2767).unwrap();
        assert!(embark.mounts_robot && embark.activation == Activation::Toggle, "Embark");
        assert_eq!(embark.weapons.as_deref(), Some(&["KEYBLADE".to_string()][..]));
        let mut book = SkillBook::new(data, false, false, 13);
        book.learn(&[(2767, 1), (2807, 1)]);
        assert!(book.mount_choice(10_000).is_none(), "not with the Engineer's gun");
        book.set_weapon("KEYBLADE");
        let c = book.mount_choice(10_000).expect("Embark");
        assert_eq!((c.skill_id, c.target), (2767, SkillTarget::Me));
        assert!(book.mount_choice(0).is_none(), "MP");
        book.on_sent(&c);
        book.pending = None;
        assert!(book.mount_choice(10_000).is_none(), "sent: wait for SM_RIDE_ROBOT, a second cast would take us out");
        book.set_riding(true);
        assert!(book.mount_choice(10_000).is_none(), "in already");
        assert!(book.mech_ok(data_skill(&book, 2807)));
        book.set_riding(false);
        assert!(!book.mech_ok(data_skill(&book, 2807)));
        assert!(book.mount_choice(10_000).is_some(), "out again: back in");
    }

    /// Against the server data: a Chanter knowing Healing Light I-V heals with V (290-ish HP, not
    /// I's 110), and buffs only with the highest rank of each (2026-11-27: every rank tied, so
    /// heals took rank I and Protectorate's Prayer was cast once per rank).
    #[test]
    fn highest_rank_only() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 11);
        book.learn(&[(1838, 1), (1839, 1), (1840, 1), (1841, 1), (1842, 1), (1685, 1), (1686, 1), (1687, 1)]);
        let heal = book.choose_heal(10_000, &wound(500, 10.0), &HashMap::new()).expect("a heal");
        assert_eq!((heal.skill_id, heal.name.as_str()), (1842, "Healing Light"));
        let me = book.choose_heal(10_000, &Wound { me: true, ..wound(500, 0.0) }, &HashMap::new()).expect("a heal");
        // out of a fight: healed when hurt, but no heal works while diseased
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let hurt = |abnormals| Context {
            hp_percent: 40,
            mp: 10_000,
            dp: 0,
            target_distance: None,
            target_max_distance: None,
            attack_range: 2.0,
            inventory: &inv,
            in_fight: false,
            resting: true,
            summon_hp: None,
            buff_left: &none,
            others: &[],
            hit_lately: false,
            abnormals,
            target_abnormals: 0,
            on_me: &[],
            hate: Hate::Any,
            take: &[],
            shed: &[],
            enemy_player: None,
            attacks: Attacks::Any,
            party: PartyNear::default(),
            tough: false,
            rage: false,
            keep_for_heals: false,
            crowd: None,
            scene: Scene::default(),
        };
        assert!(book.choose(&hurt(0)).is_some());
        assert!(book.choose(&hurt(DISEASE as u64)).is_none());
        assert_eq!(me.skill_id, 1842);
        let ids: Vec<u16> = book.known().map(|t| t.id).collect();
        assert!(ids.contains(&1687) && !ids.contains(&1686) && !ids.contains(&1685) && !ids.contains(&1838), "{ids:?}");
        // a rank learned later (a level up) replaces the one before
        book.learn(&[(1843, 1)]);
        assert_eq!(book.choose_heal(10_000, &wound(500, 10.0), &HashMap::new()).map(|c| c.skill_id), Some(1843));
    }

    /// Against the server data (TODO 32): a long buff (Stone Skin, 5 min) is kept up, in fights
    /// or not, and cast again only when it is about to run out; a short one (Soaring Sonnet, 15 s)
    /// only in a fight and only when it isn't on.
    #[test]
    fn buffs_kept_up_or_saved_for_fights() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let long = data.skills.get(1155).unwrap();
        let short = data.skills.get(4580).unwrap();
        let s = Duration::from_secs;
        // long: missing or nearly out → yes; on with time left → no; just cast → no (guard)
        assert!(buff_due(long, None, None, false));
        assert!(buff_due(long, Some(s(20)), Some(s(280)), false));
        assert!(!buff_due(long, Some(s(200)), Some(s(100)), true));
        assert!(!buff_due(long, None, Some(s(30)), false), "never shows as an effect: not again at once");
        // short: only in a fight, only when it isn't on
        assert!(!buff_due(short, None, None, false));
        assert!(buff_due(short, None, None, true));
        assert!(!buff_due(short, Some(s(5)), Some(s(10)), true));
        assert!(buff_due(short, None, Some(s(16)), true));
    }

    /// Against the server data: Spirit Erosion only with a spirit out (without one the server
    /// casts it to no effect); summons and Spirit's Empowerment never from `choose`; the spirit's
    /// heal below half; the summon picked by spirit, highest rank.
    #[test]
    fn spirit_skills_need_a_spirit() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 8);
        // Spirit Erosion, Summon: Fire Spirit I/II, Summon: Earth Spirit, Spirit's Empowerment,
        // Replenish Element
        book.learn(&[(3643, 1), (3707, 1), (3709, 1), (3645, 1), (3541, 1), (3630, 1)]);
        let known: Vec<u16> = book.known().map(|t| t.id).collect();
        assert!(known.contains(&3643) && !known.contains(&3707) && !known.contains(&3541), "{known:?}");
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = |summon_hp| Context {
            hp_percent: 100,
            mp: 10_000,
            dp: 0,
            target_distance: Some(10.0),
            target_max_distance: None,
            attack_range: 2.0,
            inventory: &inv,
            in_fight: true,
            resting: false,
            summon_hp,
            buff_left: &none,
            others: &[],
            hit_lately: false,
            abnormals: 0,
            target_abnormals: 0,
            on_me: &[],
            hate: Hate::Any,
            take: &[],
            shed: &[],
            enemy_player: None,
            attacks: Attacks::Any,
            party: PartyNear::default(),
            tough: false,
            rage: false,
            keep_for_heals: false,
            crowd: None,
            scene: Scene::default(),
        };
        assert!(book.choose(&ctx(None)).is_none_or(|c| c.skill_id != 3643));
        assert_eq!(book.choose(&ctx(Some(100))).map(|c| c.skill_id), Some(3643));
        let heal = book.choose(&ctx(Some(30))).unwrap();
        assert_eq!((heal.skill_id, heal.target), (3630, SkillTarget::Pet));
        assert_ne!(book.choose(&Context { hp_percent: 40, ..ctx(Some(30)) }).map(|c| c.skill_id), Some(3630), "it costs our HP");
        // it is behind a wall: something else meanwhile, and nothing about the enemy
        for n in 1..=3 {
            book.on_sent(&heal);
            assert_eq!(book.on_system_message(1300030), None);
            book.next_skill_at = Instant::now();
            assert_ne!(book.choose(&ctx(Some(30))).map(|c| c.skill_id), Some(3630));
            assert_eq!(book.spirit_out_of_reach(), n == 3);
        }
        book.spirit_summoned();
        assert!(!book.spirit_out_of_reach());
        assert_eq!(book.choose(&ctx(Some(30))).map(|c| c.skill_id), Some(3630), "a new one");
        assert_eq!(book.spirits(), vec![Spirit::Earth, Spirit::Fire]);
        assert_eq!(book.summon_choice(Spirit::Fire, 10_000, 0).map(|c| c.skill_id), Some(3709));
        assert!(book.summon_choice(Spirit::Water, 10_000, 0).is_none());
    }

    /// A group member with `hp` of 2000 HP.
    fn wound(hp: u32, distance: f32) -> Wound<'static> {
        Wound { distance, hp, max_hp: 2000, me: false, same_team: true, urgent: false, lands_within: None, effects: &[], team_hurt: 1, alone: false, coming: 0, losing: 0 }
    }

    /// Against the server data: a Bard heals with Soothing Melody, its follow-up only after one that
    /// landed, and never with the mana songs; Hymn of Rejuvenation is kept for the urgent.
    #[test]
    fn bards_heal_with_heals() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 16);
        // Resonating Melody, Resonant Counterpoint, Soothing Melody, Soothing Counterpoint, the Hymn
        book.learn(&[(4375, 1), (4567, 1), (4343, 1), (4354, 1), (4531, 1)]);
        let inv = HashMap::new();
        let pick = |book: &SkillBook, w: &Wound| book.choose_heal(10_000, w, &inv).map(|c| c.skill_id);
        assert_eq!(pick(&book, &wound(1000, 10.0)), Some(4343));
        assert_eq!(pick(&book, &Wound { urgent: true, ..wound(400, 10.0) }), Some(4531));
        assert_eq!(book.choose_mana_song(10.0, false).map(|c| c.skill_id), Some(4375));
        book.on_result(4343, 0, false);
        book.next_skill_at = Instant::now();
        assert_ne!(pick(&book, &wound(1000, 10.0)), Some(4354), "it didn't land");
        book.on_result(4343, 0, true);
        book.next_skill_at = Instant::now();
        assert_eq!(pick(&book, &wound(1000, 10.0)), Some(4354));
        let c = book.choose_heal(10_000, &wound(1000, 10.0), &inv).unwrap();
        book.on_sent(&c);
        assert_eq!(book.on_system_message(1300107), Some(Refusal::NoChain));
        book.next_skill_at = Instant::now();
        assert_ne!(pick(&book, &wound(1000, 10.0)), Some(4354), "the chain is over");
    }

    /// Against the server data: a Cleric's Flash of Recovery is for the urgent, a heal over time
    /// for small wounds and not twice.
    #[test]
    fn clerics_keep_the_big_heal() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 10);
        // Flash of Recovery, Healing Light, Light of Rejuvenation
        book.learn(&[(3951, 1), (1843, 1), (3942, 1)]);
        let inv = HashMap::new();
        let pick = |w: &Wound| book.choose_heal(10_000, w, &inv).map(|c| c.skill_id);
        assert_eq!(pick(&Wound { urgent: true, ..wound(500, 10.0) }), Some(3951));
        assert_eq!(pick(&wound(900, 10.0)), Some(1843));
        assert_eq!(pick(&Wound { effects: &[3942], ..wound(1400, 10.0) }), Some(1843));
        assert_eq!(pick(&Wound { me: true, urgent: true, ..wound(500, 0.0) }), Some(3951));
    }

    /// Against the server data: of our own blessings only the strongest goes out, on others too, and
    /// none on someone who has a stronger one.
    #[test]
    fn one_blessing_each() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 11);
        // Blessing of Guardianship, Protectorate's Prayer V
        book.learn(&[(1684, 1), (1689, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let calm = Context { in_fight: false, target_distance: None, ..fight(&inv, &none, &[]) };
        assert_eq!(book.choose(&calm).map(|c| c.skill_id), Some(1689));
        assert!(book.choose(&Context { resting: true, ..calm }).is_none(), "once rested");
        assert!(book.choose(&Context { on_me: &[1756], ..calm }).is_none(), "Blessing of Rock is stronger");
        let hour = Duration::from_secs(3600);
        let on = |on: &[(u16, Duration)]| book.choose_friend_buff(1000, 600, 10.0, on, &inv).map(|c| c.skill_id);
        assert_eq!(on(&[]), Some(1689));
        assert_eq!(on(&[(1684, hour)]), Some(1689), "weaker: replaced");
        assert_eq!(on(&[(1689, hour)]), None);
        assert_eq!(on(&[(1689, Duration::from_secs(5))]), Some(1689), "nearly out");
        assert_eq!(on(&[(1756, hour)]), None);
        assert!(book.choose_friend_buff(620, 600, 10.0, &[], &inv).is_none(), "mana kept");
    }

    /// Against the server data: Retreating Slash hits after 0.1 s, but the server takes no skill for
    /// 350 ms; bound or silenced, only the refused skill waits.
    #[test]
    fn not_faster_than_the_server_allows() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, false, false, 5);
        let choice = |id| Choice { skill_id: id, level: 1, name: String::new(), target: SkillTarget::Enemy, hit_time_ms: 100, cast_ms: 0, range: 3.0 };
        let sent = Instant::now();
        book.on_sent(&choice(1092));
        book.on_result(1092, 100, false);
        assert!(book.next_skill_at >= sent + SKILL_INTERVAL);
        book.on_sent(&choice(1783));
        assert_eq!(book.on_system_message(1300063), Some(Refusal::Sealed));
        assert!(!book.is_casting() && book.pending.is_none());
        assert!(book.disabled_until.contains_key(&1783) && Instant::now() >= book.unable_until);
    }

    /// A cast we moved out of ourselves may go out again; one a hit cancelled waits.
    #[test]
    fn a_cast_broken_off_is_not_held_back() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, false, false, 7);
        book.learn(&[(1425, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let c = book.choose(&fight(&inv, &none, &[])).unwrap();
        book.on_sent(&c);
        assert!(book.cast_left().is_some());
        book.break_off();
        assert_eq!(book.on_system_message(1300023), None);
        book.on_cancel(1425);
        assert!(book.ready_to_cast(1425) && !book.is_casting());
        book.on_sent(&c);
        book.on_cancel(1425);
        assert!(!book.ready_to_cast(1425));
    }

    /// A fight at 10 m from the target, full HP, all the MP and nothing else going on.
    /// A skill book with every rank of the class's own skills (not of other classes) of these `names`.
    pub(super) fn book(class: u32, weapon: &str, off: OffHand, names: &[&str]) -> Option<SkillBook> {
        static DATA: std::sync::OnceLock<Option<Arc<GameData>>> = std::sync::OnceLock::new();
        let load = || Some(Arc::new(GameData::load(std::path::Path::new(&std::env::var_os("AION_STATIC_DATA")?)).unwrap()));
        let data = DATA.get_or_init(load).clone()?;
        let prefixes: &[&str] = match class {
            1 => &["FI_", "WA_"],
            2 => &["KN_", "WA_"],
            4 => &["AS_", "SC_"],
            5 => &["RA_", "SC_"],
            7 => &["WI_", "MA_"],
            8 => &["EL_", "MA_"],
            10 => &["PR_", "CL_"],
            11 => &["CH_", "PR_", "CL_"],
            13 => &["RI_", "EN_"],
            14 => &["GU_", "EN_"],
            _ => &["BA_", "AR_"],
        };
        let mine = |t: &SkillTemplate| prefixes.iter().any(|p| t.group.starts_with(p));
        let bare = |name: &str| name.trim().trim_end_matches(['I', 'V', 'X']).trim().to_string();
        // (what a charged skill turns into is never learned)
        let steps: Vec<u16> = data.skills.iter().filter_map(|t| data.skills.charge(t)).flat_map(|c| c.steps.iter().map(|(_, id)| *id)).filter(|id| data.skills.get(*id).is_some_and(|t| t.activation != Activation::Charge)).collect();
        let skills: Vec<(u16, u16)> = data.skills.iter().filter(|t| mine(t) && !steps.contains(&t.id) && names.iter().any(|n| t.name.trim() == *n || bare(&t.name) == *n)).map(|t| (t.id, t.level as u16)).collect();
        for name in names {
            assert!(skills.iter().any(|(id, _)| data.skills.get(*id).is_some_and(|t| t.name.trim() == *name || bare(&t.name) == *name)), "no {name}");
        }
        let mut b = SkillBook::new(data, class == 8, false, class);
        b.set_weapon(weapon);
        b.set_off_hand(off);
        b.set_riding(class == 13);
        b.learn(&skills);
        Some(b)
    }

    pub(super) fn fight<'a>(inventory: &'a HashMap<u32, (u32, u64)>, buff_left: &'a dyn Fn(u16) -> Option<Duration>, others: &'a [Other]) -> Context<'a> {
        Context {
            hp_percent: 100,
            mp: 10_000,
            dp: 0,
            target_distance: Some(10.0),
            target_max_distance: None,
            attack_range: 2.0,
            inventory,
            in_fight: true,
            resting: false,
            summon_hp: None,
            buff_left,
            others,
            hit_lately: false,
            abnormals: 0,
            target_abnormals: 0,
            on_me: &[],
            hate: Hate::Any,
            take: &[],
            shed: &[],
            enemy_player: None,
            attacks: Attacks::Any,
            party: PartyNear::default(),
            tough: false,
            rage: false,
            keep_for_heals: false,
            crowd: None,
            scene: Scene::default(),
        }
    }

    /// Against the server data (TODO 80): a Spiritmaster's area skills and fears with others around, when it is
    /// overwhelmed, and against a player.
    #[test]
    fn fears_and_area_skills_in_a_crowd() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        const FEAR: u16 = 3775;
        const CURSE: u16 = 3591;
        const SHRIEK: u16 = 3589;
        const BLADE: u16 = 3848;
        const SAND: u16 = 3744;
        const BOLT: u16 = 1282;
        for (id, fears, area) in [(FEAR, true, false), (CURSE, true, false), (SHRIEK, true, true), (BLADE, false, true), (SAND, false, true), (BOLT, false, false)] {
            let t = data.skills.get(id).unwrap();
            assert_eq!((t.fears, t.area, t.is_fear_shriek()), (fears, area, id == SHRIEK), "{id}");
        }
        assert_eq!(data.skills.iter().filter(|t| t.is_fear_shriek()).count(), 1, "nobody else's");
        let inv = HashMap::new();
        let none = |_: u16| None;
        let pick = |skills: &[u16], crowd: &Crowd, hp_percent: u32| {
            let mut book = SkillBook::new(data.clone(), false, false, 8);
            book.learn(&skills.iter().map(|&s| (s, 1)).collect::<Vec<_>>());
            book.choose(&Context { crowd: Some(crowd), hp_percent, ..fight(&inv, &none, &[]) }).map(|c| (c.skill_id, c.target))
        };
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let alone = Crowd { target: at(10.0), target_on_us: true, ..Crowd::default() };
        let enemy = |id| Some((id, SkillTarget::Enemy));
        // nobody else about: as before
        assert_eq!(pick(&[BLADE, BOLT], &alone, 100), enemy(BLADE));
        assert_eq!(pick(&[FEAR, BOLT], &alone, 100), enemy(FEAR));
        // one it would run into, or that stands in the area
        let ahead = Crowd { unpulled: vec![at(20.0)], ..alone.clone() };
        assert_eq!(pick(&[BLADE, SAND, FEAR, CURSE, SHRIEK, BOLT], &ahead, 100), enemy(BOLT));
        assert_eq!(pick(&[BLADE, SAND, BOLT], &ahead, 10), enemy(BOLT), "no area skill however hurt");
        let behind = Crowd { unpulled: vec![at(-5.0)], ..alone.clone() };
        assert_eq!(pick(&[BLADE, FEAR, BOLT], &behind, 100), enemy(FEAR), "15 m from the target, but not in its way");
        let beside = Crowd { unpulled: vec![Position { y: 8.0, ..at(10.0) }], ..alone.clone() };
        assert_eq!(pick(&[FEAR, BOLT], &beside, 100), enemy(BOLT), "we would stand about till it is over");
        let dying = Crowd { dying: true, ..alone.clone() };
        assert_eq!((pick(&[FEAR, BOLT], &dying, 100), pick(&[FEAR, BOLT], &dying, 40)), (enemy(BOLT), enemy(BOLT)), "nearly dead: kill it");
        // overwhelmed
        assert_eq!(pick(&[FEAR, BOLT], &ahead, 49), enemy(FEAR));
        assert_eq!(pick(&[FEAR, BOLT], &ahead, 50), enemy(BOLT));
        let foe = |id, x| Foe { id, at: at(x), dying: false };
        let two = Crowd { on_us: vec![foe(7, 3.0)], ..ahead.clone() };
        assert_eq!(pick(&[FEAR, SHRIEK, BOLT], &two, 60), enemy(BOLT));
        assert_eq!(pick(&[FEAR, SHRIEK, BOLT], &two, 40), enemy(SHRIEK));
        assert_eq!(pick(&[FEAR, BOLT], &two, 40), Some((FEAR, SkillTarget::Other(7))), "the target is being killed");
        let three = Crowd { on_us: vec![foe(7, 3.0), foe(8, 4.0)], ..ahead.clone() };
        assert_eq!(pick(&[FEAR, SHRIEK, BOLT], &three, 100), enemy(SHRIEK));
        let feared = Crowd { feared: true, target_on_us: false, ..alone.clone() };
        assert_eq!(pick(&[FEAR, BOLT], &feared, 10), enemy(BOLT), "no fear on a fear");
        // a player: first, whoever is about; area skills as ever
        let player = Crowd { player: true, ..ahead.clone() };
        assert_eq!(pick(&[BLADE, SAND, FEAR, BOLT], &player, 100), enemy(FEAR));
        assert_eq!(pick(&[BLADE, FEAR, BOLT], &Crowd { feared: true, ..player.clone() }, 100), enemy(BLADE));
        // … and no standing about for an area skill that can't go out
        let mut book = SkillBook::new(data.clone(), false, false, 8);
        book.learn(&[(BLADE, 1)]);
        assert_eq!(book.next_range(20.0, 5000, Duration::ZERO, None), Some(20.0));
        assert_eq!(book.next_range(20.0, 5000, Duration::ZERO, Some(&ahead)), None);
    }

    /// Against the server data: a Chanter's staff (2 m) comes on top of the 1 m of its melee skills
    /// (2026-12-26: from 2 to 3 m it cast nothing but Smite), a dagger's 1.5 m too.
    #[test]
    fn the_weapon_adds_to_the_reach() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = GameData::load(std::path::Path::new(&dir)).unwrap();
        // Meteor Strike, Infernal Blaze
        let (melee, afar) = (data.skills.get(1783).unwrap(), data.skills.get(1819).unwrap());
        assert_eq!((skill_reach(melee, 2.0), skill_reach(melee, 1.5), skill_reach(afar, 2.0)), (3.0, 2.5, 26.0));
    }

    /// Against the server data: a melee class's attacks. Smite only when anything goes; after the
    /// opener only its follow-up.
    #[test]
    fn no_fillers_in_melee() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        // Smite and Infernal Blaze; not Sword Storm, slow but strong
        assert!(is_filler(data.skills.get(4013).unwrap()) && !is_filler(data.skills.get(1819).unwrap()));
        assert!(!is_filler(data.skills.get(3125).unwrap()));
        let mut book = SkillBook::new(data, false, false, 11);
        book.learn(&[(4013, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let pick = |book: &SkillBook, attacks| book.choose(&Context { attacks, ..fight(&inv, &none, &[]) }).map(|c| c.skill_id);
        assert_eq!(pick(&book, Attacks::Any), Some(4013));
        assert_eq!((pick(&book, Attacks::NoFillers), pick(&book, Attacks::FollowUps)), (None, None));
        // Infernal Blaze opens, and is no follow-up itself
        book.learn(&[(1819, 1)]);
        assert_eq!((pick(&book, Attacks::NoFillers), pick(&book, Attacks::FollowUps)), (Some(1819), None));
    }

    /// Lets the next skill go out at once (no animation or answer to wait for).
    pub(super) fn answered(book: &mut SkillBook, id: u16) {
        book.on_result(id, 0, false);
        book.next_skill_at = Instant::now();
    }

    /// The same, and it opens up the next step of its chain.
    pub(super) fn landed(book: &mut SkillBook, id: u16) {
        book.on_result(id, 0, true);
        book.next_skill_at = Instant::now();
    }

    /// Against the server data: what only changes hate goes out for the monsters named, never by itself.
    #[test]
    fn taunts_and_sheds() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        const TAUNT: u16 = 2981;
        const RAGE: u16 = 2945;
        const ROAR: u16 = 3010;
        let inv = HashMap::new();
        let none = |_: u16| None;
        let base = fight(&inv, &none, &[]);
        let book = |class, skills: &[u16]| {
            let mut b = SkillBook::new(data.clone(), false, false, class);
            b.learn(&skills.iter().map(|&s| (s, 1)).collect::<Vec<_>>());
            b
        };
        let pick = |b: &SkillBook, ctx: &Context| b.choose(ctx).map(|c| (c.skill_id, c.target));
        let foe = |id, distance, burst| HateFoe { id, distance, burst };
        let other = |skill, id| Some((skill, SkillTarget::Other(id)));
        let tank = book(2, &[TAUNT, RAGE, ROAR]);
        for hate in [Hate::Any, Hate::Take, Hate::Leave, Hate::Shed] {
            assert_eq!(pick(&tank, &Context { hate, ..base }), None, "{hate:?}: nobody to taunt");
        }
        let one = [foe(7, 12.0, false)];
        assert_eq!(pick(&tank, &Context { take: &one, ..base }), other(TAUNT, 7));
        assert_eq!(pick(&tank, &Context { take: &one, target_distance: None, ..base }), None, "not in a fight");
        assert_eq!(pick(&tank, &Context { take: &one, attacks: Attacks::FollowUps, ..base }), None);
        assert_eq!(pick(&tank, &Context { take: &[foe(7, 17.0, true)], ..base }), None, "15 m + 1");
        // the other kinds: for a tough one only, or several
        let others = book(2, &[RAGE, ROAR]);
        assert_eq!(pick(&others, &Context { take: &[foe(7, 5.0, false)], ..base }), None);
        assert_eq!(pick(&others, &Context { take: &[foe(7, 5.0, true)], ..base }), other(RAGE, 7));
        assert_eq!(pick(&book(2, &[ROAR]), &Context { take: &[foe(7, 5.0, true)], ..base }), other(ROAR, 7));
        let two = [foe(7, 8.0, false), foe(8, 3.0, false)];
        assert_eq!(pick(&tank, &Context { take: &two, ..base }), other(ROAR, 7));
        assert_eq!(pick(&tank, &Context { take: &[two[0], foe(8, 8.5, false)], ..base }), other(TAUNT, 7), "one in its 8 m");
        // not with one outside the fight, or an enemy player, in its area
        let at = |x: f32| Position { x, y: 0.0, z: 0.0, heading: 0 };
        let by = Crowd { target: at(3.0), unpulled: vec![at(-9.0)], ..Crowd::default() };
        assert_eq!(pick(&tank, &Context { take: &two, crowd: Some(&by), ..base }), other(TAUNT, 7));
        assert_eq!(pick(&tank, &Context { take: &two, enemy_player: Some(9.0), ..base }), other(TAUNT, 7));
        assert_eq!(pick(&tank, &Context { take: &two, enemy_player: Some(11.0), ..base }), other(ROAR, 7));
        // a taunt at another monster doesn't count as holding it
        let mut b = book(2, &[TAUNT]);
        let c = b.choose(&Context { take: &one, ..base }).unwrap();
        b.on_sent(&c);
        b.on_result(TAUNT, 0, false);
        assert!(b.held().is_empty());
        // sheds: Calming Whisper, Stability, Ode to Friendship, Boon of Peace (5 m around us)
        for (class, skill) in [(4, 3273), (10, 3878), (7, 1477)] {
            let b = book(class, &[skill]);
            let near = [foe(7, 4.0, false)];
            assert_eq!(pick(&b, &Context { hate: Hate::Shed, ..base }), None, "{skill}");
            assert_eq!(pick(&b, &Context { take: &near, ..base }), None, "{skill} is no taunt");
            assert_eq!(pick(&b, &Context { shed: &near, ..base }), other(skill, 7));
        }
        assert_eq!(pick(&book(7, &[1477]), &Context { shed: &[foe(7, 6.0, false)], ..base }), None);
        assert!(data.skills.get(2945).is_some_and(|t| tank.would_use(t).is_none()), "no stigma slot for it");
    }

    /// Against the server data (TODO 38): the second monster is held, not the one we fight: Root
    /// for one still coming, Curse of Roots (a sleep) for one next to us; no area skills meanwhile;
    /// the hold is over once it is hit or hits us, but not by a swing before it landed.
    #[test]
    fn holds_the_second_monster() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        assert!(data.skills.get(1328).unwrap().is_hold() && data.skills.get(1417).unwrap().is_hold());
        assert!(!data.skills.get(1179).unwrap().is_hold(), "Freeze does damage");
        let area = data.skills.iter().find(|t| t.id == 1339).unwrap();
        assert!(area.area && area.is_hold(), "Sleeping Storm");
        let mut book = SkillBook::new(data, false, false, 7);
        // Root, Curse of Roots, Flame Cage
        book.learn(&[(1328, 1), (1417, 1), (1515, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let pick = |book: &SkillBook, others: &[Other]| book.choose(&fight(&inv, &none, others)).map(|c| (c.skill_id, c.target));
        let at = |distance, hp_percent| [Other { id: 77, distance, hp_percent }];
        assert_eq!(pick(&book, &[]), Some((1515, SkillTarget::Enemy)), "alone: no hold on the one we fight");
        assert_eq!(pick(&book, &at(12.0, 100)), Some((1328, SkillTarget::Other(77))));
        assert_eq!(pick(&book, &at(3.0, 100)), Some((1417, SkillTarget::Other(77))), "rooted it would still hit us");
        assert_eq!(pick(&book, &at(40.0, 100)), Some((1515, SkillTarget::Enemy)), "out of reach");
        assert_eq!(pick(&book, &at(3.0, 50)), Some((1515, SkillTarget::Enemy)), "someone is fighting it");
        let walking = Context { target_distance: None, ..fight(&inv, &none, &[]) };
        assert!(book.choose(&Context { others: &at(3.0, 100), ..walking }).is_none(), "no target yet");

        let hold = book.choose(&fight(&inv, &none, &at(3.0, 100))).unwrap();
        book.on_sent(&hold);
        assert_eq!(book.on_system_message(1300013), None, "not about the target we fight");
        assert!(!book.ready_to_cast(1417), "waits a while");
        book.disabled_until.clear();
        book.on_sent(&hold);
        assert!(!book.is_held(77) && book.held().is_empty(), "not before the cast is out");
        answered(&mut book, 1417);
        assert!(book.is_held(77));
        assert_eq!(book.held(), vec![77]);
        assert_eq!(pick(&book, &at(3.0, 100)), Some((1515, SkillTarget::Enemy)), "held: finish the first");
        book.on_hit(77, 1);
        assert!(book.is_held(77), "a swing before it landed");
        book.held.get_mut(&77).unwrap().lands = Instant::now();
        book.on_hit(5, 6);
        assert!(book.is_held(77), "others fighting");
        book.on_hit(1, 77);
        assert!(!book.is_held(77) && book.held().is_empty(), "hit: awake");
    }

    /// Against the server data: refused for an abnormal state, no attack or heal for a moment, but
    /// Remove Shock goes out.
    #[test]
    fn waits_out_an_abnormal_state() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let status = data.skills.get(283).unwrap().target_status;
        let mut book = SkillBook::new(data, false, false, 7);
        // Remove Shock, Flame Cage
        book.learn(&[(283, 1), (1515, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = fight(&inv, &none, &[]);
        let attack = book.choose(&ctx).unwrap();
        assert_eq!(attack.skill_id, 1515);
        book.on_sent(&attack);
        assert_eq!(book.on_system_message(1300066), Some(Refusal::Abnormal));
        book.next_skill_at = Instant::now();
        assert!(book.choose(&ctx).is_none(), "not again at once");
        let stunned = Context { abnormals: status & status.wrapping_neg(), ..fight(&inv, &none, &[]) };
        assert_eq!(book.choose(&stunned).map(|c| c.skill_id), Some(283));
        book.unable_until = Instant::now();
        assert_eq!(book.choose(&ctx).map(|c| c.skill_id), Some(1515));
    }

    /// Against the server data (TODO 38): an area skill waits while another monster is held.
    #[test]
    fn no_area_skills_on_a_hold() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        // any area attack a book can cast outright
        let area = data
            .skills
            .iter()
            .filter(|t| t.is_offensive() && t.area && t.sub_type == "ATTACK" && t.activation == Activation::Active)
            .filter(|t| t.unsupported_condition.is_none() && t.weapons.is_none() && t.chain.is_none() && t.counter.is_none())
            .filter(|t| t.items.is_empty() && t.dp_cost == 0 && !t.ride_robot && !t.pet_order && !t.unsummons && t.mp_cost < 10_000)
            .filter(|t| t.range.is_some_and(|r| r >= 10.0))
            .min_by_key(|t| t.id)
            .expect("an area attack")
            .id;
        let mut book = SkillBook::new(data, false, false, 7);
        book.learn(&[(area, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        assert_eq!(book.choose(&fight(&inv, &none, &[])).map(|c| c.skill_id), Some(area));
        let now = Instant::now();
        book.held.insert(77, Held { lands: now, until: now + Duration::from_secs(20) });
        assert!(book.choose(&fight(&inv, &none, &[])).is_none());
        book.on_hit(1, 77);
        assert_eq!(book.choose(&fight(&inv, &none, &[])).map(|c| c.skill_id), Some(area));
    }

    /// Against the server data (TODO 38): while something hits us, Soul Freeze (1 s) before
    /// Delayed Blast (2 s, the longer cooldown), which still goes out when nothing shorter is ready.
    #[test]
    fn short_casts_under_attack() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let (long, short) = (data.skills.get(1425).unwrap(), data.skills.get(1387).unwrap());
        assert!(long.cast_ms > SHORT_CAST_MS && short.cast_ms <= SHORT_CAST_MS && long.cooldown > short.cooldown);
        let mut book = SkillBook::new(data, false, false, 7);
        book.learn(&[(1425, 1), (1387, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let calm = fight(&inv, &none, &[]);
        let hit = Context { hit_lately: true, ..calm };
        assert_eq!(book.choose(&calm).map(|c| c.skill_id), Some(1425));
        assert_eq!(book.choose(&hit).map(|c| c.skill_id), Some(1387));
        answered(&mut book, 1387);
        assert_eq!(book.choose(&hit).map(|c| c.skill_id), Some(1425));
    }

    /// Against the server data (TODO 38): an attack that needs its target stunned, stumbled or the
    /// like goes out only then, and then first.
    #[test]
    fn attacks_that_need_a_state() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let t = data
            .skills
            .iter()
            .filter(|t| t.is_offensive() && !t.is_hold() && t.target_status != 0 && t.activation == Activation::Active)
            .filter(|t| t.unsupported_condition.is_none() && t.weapons.is_none() && t.chain.is_none() && t.counter.is_none())
            .filter(|t| t.items.is_empty() && t.dp_cost == 0 && !t.ride_robot && !t.pet_order && !t.unsummons && t.mp_cost < 10_000)
            .min_by_key(|t| t.id)
            .expect("an attack on a stunned target");
        let (id, status) = (t.id, t.target_status);
        let mut book = SkillBook::new(data, false, false, 7);
        // with Flame Cage
        book.learn(&[(id, 1), (1515, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = Context { target_distance: Some(1.0), ..fight(&inv, &none, &[]) };
        assert_eq!(book.choose(&ctx).map(|c| c.skill_id), Some(1515));
        let lowest = status & status.wrapping_neg();
        assert_eq!(book.choose(&Context { target_abnormals: lowest, ..ctx }).map(|c| c.skill_id), Some(id));
    }

    /// Against the server data (TODO 38): in a fight a buff, an attack, the next buff; outside one
    /// they still follow each other; Remove Shock only while stunned.
    #[test]
    fn buffs_between_attacks() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let shock = data.skills.get(283).unwrap();
        assert_eq!(shock.target_status, 1 << 12 | 1 << 14 | 1 << 15 | 1 << 16 | 1 << 19, "Remove Shock");
        let mut book = SkillBook::new(data, false, false, 7);
        // Stone Skin and Robe of Cold (buffs), Flame Cage, Remove Shock
        book.learn(&[(1155, 1), (1239, 1), (1515, 1), (283, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = fight(&inv, &none, &[]);
        let first = book.choose(&ctx).unwrap();
        assert_eq!(first.target, SkillTarget::Me);
        assert_ne!(first.skill_id, 283, "not stunned");
        let stunned = Context { abnormals: 1 << 12, ..ctx };
        assert_eq!(book.choose(&stunned).map(|c| c.skill_id), Some(283));
        book.on_sent(&first);
        answered(&mut book, first.skill_id);
        let attack = book.choose(&ctx).unwrap();
        assert_eq!(attack.skill_id, 1515, "an attack before the next buff");
        let calm = Context { in_fight: false, target_distance: None, ..ctx };
        assert!(data_skill(&book, 1239).is_long_buff() == book.choose(&calm).is_some(), "outside fights the long ones follow at once");
        book.on_sent(&attack);
        answered(&mut book, 1515);
        let second = book.choose(&ctx).unwrap();
        assert_eq!(second.target, SkillTarget::Me);
        assert_ne!(second.skill_id, first.skill_id);
    }

    /// Against the server data (TODO 38): with several monsters on us the buff that keeps damage
    /// off goes first, whatever order they were learned in.
    #[test]
    fn defensive_buffs_first_against_several() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let id = |name: &str| data.skills.iter().filter(|t| t.name == name && t.is_self_buff() && t.activation == Activation::Active && t.chain.is_none()).map(|t| t.id).min().unwrap();
        let (wisdom, dodge) = (id("Empyrean Wisdom"), id("Illusion"));
        assert!(!data.skills.get(wisdom).unwrap().defensive && data.skills.get(dodge).unwrap().defensive);
        let mut book = SkillBook::new(data, false, false, 7);
        book.learn(&[(wisdom, 1), (dodge, 1)]);
        let inv = HashMap::new();
        let none = |_: u16| None;
        assert_eq!(book.choose(&fight(&inv, &none, &[])).map(|c| c.skill_id), Some(wisdom));
        let others = [Other { id: 77, distance: 3.0, hp_percent: 100 }];
        assert_eq!(book.choose(&fight(&inv, &none, &others)).map(|c| c.skill_id), Some(dodge));
    }

    /// The answer to the attack goes out first, a general one when it isn't ready or can't work,
    /// and Remove Shock when we are in the air.
    #[test]
    fn shelters_that_match() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let attack = |id: u16| data.skills.get(id).unwrap().attack.unwrap();
        let (strike, swoon) = (attack(17553), attack(17988));
        let inv = HashMap::new();
        let blow = |attack, ms| Blow { attack, damage: 2000.0, left: Duration::from_millis(ms) };
        let pick = |book: &SkillBook, b: Blow, abnormals| book.choose_shelter(&b, 5000, abnormals, &[], &inv).map(|s| (s.choice.skill_id, s.kind, s.wait));
        // a Templar with a sword: Focused Evasion, Spelldodging, Iron Skin, Holy Shield (only strikes back), Remove Shock
        let mut book = SkillBook::new(data.clone(), false, false, 2);
        book.learn(&[(3195, 1), (3272, 1), (3127, 1), (2966, 1), (283, 1)]);
        let now = Duration::ZERO;
        assert_eq!(pick(&book, blow(strike, 1000), 0), Some((3195, ShelterKind::Evade, now)));
        // 5 s long: 1.5 s before the hit, to last past the next one
        assert_eq!(pick(&book, blow(strike, 2500), 0), Some((3195, ShelterKind::Evade, Duration::from_millis(1000))));
        assert!(pick(&book, blow(swoon, 1000), 0).is_some_and(|(_, kind, _)| kind == ShelterKind::Resist));
        let sure = Attack { sure: true, ..strike };
        assert_eq!(pick(&book, blow(sure, 1000), 0), Some((3127, ShelterKind::General, now)));
        assert_eq!(pick(&book, blow(strike, 1000), 1 << 16), Some((283, ShelterKind::BreakFree, now)));
        assert!(pick(&book, blow(strike, 100), 0).is_none(), "too late");
        // its buffs are left alone while saved for the boss, not otherwise
        let none = |_: u16| None;
        assert!(book.choose(&fight(&inv, &none, &[])).is_some_and(|c| c.target == SkillTarget::Me));
        book.save_for(vec![(strike, 2000.0), (swoon, 2000.0)]);
        let saved = book.choose(&fight(&inv, &none, &[]));
        assert!(saved.as_ref().is_none_or(|c| ![3195, 3272, 3127].contains(&c.skill_id)), "{saved:?}");
        // used up: the general one
        book.save_for(Vec::new());
        answered(&mut book, 3195);
        assert_eq!(pick(&book, blow(strike, 1000), 0), Some((3127, ShelterKind::General, now)));
        let on = [(3195, Duration::from_secs(4))];
        assert!(book.sheltered_from(&blow(strike, 1000), &on) && !book.sheltered_from(&blow(sure, 1000), &on));
        assert!(!book.sheltered_from(&blow(strike, 4500), &on), "over before it lands");
    }

    #[test]
    fn shelters_last_past_the_second_attack() {
        let ms = Duration::from_millis;
        assert_eq!(shelter_lead(ms(5000), ms(0)), ms(1500));
        assert_eq!(shelter_lead(ms(10_000), ms(0)), ms(6500));
        assert_eq!(shelter_lead(ms(3000), ms(400)), ms(1400), "too short for both: the first one");
    }

    /// A Chanter's book on the server data with these skills; `None` without the data.
    fn chanter(skills: &[u16]) -> Option<SkillBook> {
        let dir = std::env::var_os("AION_STATIC_DATA")?;
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let mut book = SkillBook::new(data, true, false, 11);
        book.learn(&skills.iter().map(|&id| (id, 1)).collect::<Vec<_>>());
        Some(book)
    }

    /// Against the server data: Word of Quickness only for a caster of the group in a tough fight; the
    /// other Words for any member, alone only when it gets tough.
    #[test]
    fn group_words_go_where_they_help() {
        let Some(quick) = chanter(&[1758]) else { return };
        let inv = HashMap::new();
        let none = |_: u16| None;
        let two = [Other { id: 77, distance: 3.0, hp_percent: 100 }];
        let pick = |book: &SkillBook, members, casters, tough| {
            let ctx = Context { party: PartyNear { members, casters }, tough, ..fight(&inv, &none, &[]) };
            book.choose(&ctx).map(|c| c.skill_id)
        };
        assert_eq!(pick(&quick, 1, 1, true), Some(1758));
        assert_eq!((pick(&quick, 1, 1, false), pick(&quick, 2, 0, true), pick(&quick, 0, 0, true)), (None, None, None));
        // Inspiration, Protection, Instigation, Elemental Screen, Block Curtain
        for id in [1579, 1755, 1909, 1834, 1813] {
            let book = chanter(&[id]).unwrap();
            assert!(is_group_word(data_skill(&book, id)), "{id}");
            assert_eq!(pick(&book, 1, 0, false), Some(id), "{id}: a member near");
            assert_eq!(pick(&book, 0, 0, false), None, "{id}: alone");
            assert_eq!(pick(&book, 0, 0, true), Some(id), "{id}: alone, a tough one");
            assert_eq!(book.choose(&fight(&inv, &none, &two)).map(|c| c.skill_id), Some(id), "{id}: alone, two on us");
            let calm = Context { party: PartyNear { members: 1, casters: 1 }, in_fight: false, target_distance: None, ..fight(&inv, &none, &[]) };
            assert!(book.choose(&calm).is_none(), "{id}: no fight");
        }
        // (another class's group shield goes out as before)
        assert!(!is_group_word(data_skill(&quick, 2922)) && !is_ward(data_skill(&quick, 2922)), "Empyrean Providence");
    }

    /// Against the server data: Word of Life is a heal, for two hurt or for us alone, never a buff.
    #[test]
    fn word_of_life_for_the_hurt() {
        let Some(book) = chanter(&[1734]) else { return };
        assert!(is_word_of_life(data_skill(&book, 1734)) && !is_word_of_life(data_skill(&book, 1813)));
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = Context { party: PartyNear { members: 3, casters: 1 }, tough: true, hp_percent: 40, ..fight(&inv, &none, &[]) };
        assert!(book.choose(&ctx).is_none());
        let pick = |w: &Wound| book.choose_heal(10_000, w, &inv).map(|c| (c.skill_id, c.target));
        let two = Wound { team_hurt: 2, ..wound(1000, 10.0) };
        assert_eq!(pick(&two), Some((1734, SkillTarget::Me)));
        assert_eq!(pick(&Wound { effects: &[1734], ..two }), None, "on already");
        assert_eq!(pick(&Wound { distance: 22.0, ..two }), None, "out of its reach");
        assert_eq!(pick(&wound(1000, 10.0)), None, "one only");
        let me = Wound { me: true, ..wound(1000, 0.0) };
        assert_eq!((pick(&me), pick(&Wound { alone: true, ..me })), (None, Some((1734, SkillTarget::Me))));
        // Block Curtain is no heal
        let curtain = chanter(&[1813]).unwrap();
        assert!(curtain.choose_heal(10_000, &Wound { team_hurt: 5, ..wound(1000, 10.0) }, &inv).is_none());
    }

    /// Against the server data: with a group to heal, buffs and attacks leave the mana for two heals, and
    /// heals don't.
    #[test]
    fn mana_kept_for_heals() {
        // Healing Light, Word of Inspiration, Infernal Blaze
        let Some(book) = chanter(&[1850, 1579, 1819]) else { return };
        let inv = HashMap::new();
        let none = |_: u16| None;
        let reserve = book.heal_reserve();
        assert_eq!(reserve, 2 * data_skill(&book, 1850).mp_cost);
        let (word, blaze) = (data_skill(&book, 1579).mp_cost, data_skill(&book, 1819).mp_cost);
        assert!(blaze > 0 && blaze < word);
        let pick = |mp, keep_for_heals| {
            let ctx = Context { mp, keep_for_heals, party: PartyNear { members: 1, casters: 0 }, ..fight(&inv, &none, &[]) };
            book.choose(&ctx).map(|c| c.skill_id)
        };
        assert_eq!(pick(reserve + word, true), Some(1579));
        assert_eq!(pick(reserve + word - 1, true), Some(1819));
        assert_eq!(pick(reserve + blaze - 1, true), None, "auto-attacks");
        assert_eq!(pick(blaze, false), Some(1819), "nobody to heal");
        assert_eq!(book.choose_heal(reserve / 2, &wound(1000, 10.0), &inv).map(|c| c.skill_id), Some(1850));
        assert_eq!(chanter(&[1819]).unwrap().heal_reserve(), 0);
    }

    /// Against the server data: Word of Revival first, Healing Light only for what it will not give.
    #[test]
    fn healing_light_when_revival_is_not_enough() {
        let Some(mut book) = chanter(&[1745, 1850]) else { return };
        let inv = HashMap::new();
        let s = Duration::from_secs;
        let total = book.still_heals(&[(1745, s(38))]);
        assert_eq!(total, slowly(data_skill(&book, 1745)));
        assert_eq!(book.still_heals(&[(1745, s(19)), (1850, s(10))]), total / 19 * 9, "half over; the other heals at once");
        assert_eq!(book.still_heals(&[(1745, Duration::MAX)]), total);
        let hurt = |hp| Wound { max_hp: 5000, ..wound(hp, 10.0) };
        let pick = |book: &SkillBook, w: &Wound| book.choose_heal(10_000, w, &inv).map(|c| c.skill_id);
        assert_eq!((pick(&book, &hurt(3800)), pick(&book, &hurt(2500))), (Some(1745), Some(1745)));
        answered(&mut book, 1745);
        let on = |hp| Wound { effects: &[1745], coming: total, ..hurt(hp) };
        assert_eq!(pick(&book, &on(3800)), None, "it will do");
        assert_eq!(pick(&book, &on(2500)), Some(1850), "2 500 missing");
        assert_eq!(pick(&book, &Wound { losing: 1500, ..on(3800) }), Some(1850), "it loses more than it gets");
        assert_eq!(pick(&book, &Wound { urgent: true, ..on(3800) }), Some(1850));
        assert_eq!(pick(&book, &hurt(3800)), Some(1850), "someone without it, while it isn't ready");
        // about to die: not again while it runs, on others or us
        book.cooldown_until.clear();
        let Some(slow) = chanter(&[1745]) else { return };
        for me in [false, true] {
            let dying = Wound { urgent: true, me, ..hurt(500) };
            assert_eq!(pick(&slow, &dying), Some(1745));
            assert_eq!(pick(&slow, &Wound { effects: &[1745], ..dying }), None);
            assert_eq!(pick(&book, &Wound { effects: &[1745], ..dying }), Some(1850), "the other one");
        }
        // ourselves, from `choose`: not again while it runs
        let none = |_: u16| None;
        let low = Context { hp_percent: 45, ..fight(&inv, &none, &[]) };
        assert_eq!(book.choose(&low).map(|c| c.skill_id), Some(1745));
        assert!(book.choose(&Context { on_me: &[1745], ..low }).is_none());
    }

    /// Against the server data: Rage Spell for a Chanter out for damage, before the fight.
    #[test]
    fn rage_for_damage() {
        let Some(book) = chanter(&[1561]) else { return };
        assert!(is_rage_spell(data_skill(&book, 1561)) && data_skill(&book, 1561).is_long_buff());
        let inv = HashMap::new();
        let none = |_: u16| None;
        let calm = Context { target_distance: None, in_fight: false, ..fight(&inv, &none, &[]) };
        assert!(book.choose(&calm).is_none(), "healing");
        assert_eq!(book.choose(&Context { rage: true, ..calm }).map(|c| c.skill_id), Some(1561));
        assert!(book.choose(&Context { rage: true, in_fight: true, ..calm }).is_none(), "in a fight");
    }

    /// Against the server data: Protective Ward once we are hit, before other buffs, and on a run.
    #[test]
    fn wards_when_hit() {
        // Word of Inspiration, Protective Ward
        let Some(mut book) = chanter(&[1579, 1698]) else { return };
        let inv = HashMap::new();
        let none = |_: u16| None;
        let ctx = Context { tough: true, ..fight(&inv, &none, &[]) };
        assert_eq!(book.choose(&ctx).map(|c| c.skill_id), Some(1579));
        assert_eq!(book.choose(&Context { hit_lately: true, ..ctx }).map(|c| c.skill_id), Some(1698));
        let ward = |book: &SkillBook, mp, on: &[u16]| book.ward_choice(mp, 0, on, &inv).map(|c| (c.skill_id, c.target));
        assert_eq!(ward(&book, 5000, &[]), Some((1698, SkillTarget::Me)));
        assert_eq!((ward(&book, 100, &[]), ward(&book, 5000, &[1698])), (None, None));
        answered(&mut book, 1698);
        assert_eq!(ward(&book, 5000, &[]), None, "not ready");
    }

    /// Against the server data: Binding Word for whoever comes after us, in reach, paid for and ready.
    #[test]
    fn snares_a_chaser() {
        // Binding Word, Infernal Blaze
        let Some(mut book) = chanter(&[1575, 1819]) else { return };
        let inv = HashMap::new();
        let snare = |book: &SkillBook, distance, mp| book.snare_choice(distance, 2.0, mp, 0, &inv).map(|c| (c.skill_id, c.target));
        assert_eq!(snare(&book, 20.0, 5000), Some((1575, SkillTarget::Enemy)));
        assert_eq!((snare(&book, 30.0, 5000), snare(&book, 20.0, 100)), (None, None));
        assert!(book.snare_choice(20.0, 2.0, 5000, 1 << 12, &inv).is_none(), "stunned");
        answered(&mut book, 1575);
        assert_eq!(snare(&book, 20.0, 5000), None, "not ready");
    }

    /// Below half health: a heal over time that still runs on us doesn't go out again, whatever healer we
    /// are; another one does. (The Bards' hymn heals more at once than over time: chosen all the same.)
    #[test]
    fn heals_over_time_run_out_first() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = Arc::new(GameData::load(std::path::Path::new(&dir)).unwrap());
        let (inv, none) = (HashMap::new(), |_: u16| None);
        let chosen = |class, known: &[(u16, u16)], on: &[u16]| {
            let mut book = SkillBook::new(data.clone(), false, false, class);
            book.learn(known);
            let ctx = Context { hp_percent: 40, mp: 5000, target_distance: None, in_fight: false, on_me: on, ..fight(&inv, &none, &[]) };
            book.choose(&ctx).map(|c| c.skill_id)
        };
        // Word of Revival and Healing Light, Light of Rejuvenation and Flash of Recovery
        for (class, slow, direct) in [(11, 1745, 1850), (10, 3939, 3951)] {
            assert_eq!(chosen(class, &[(slow, 1)], &[]), Some(slow), "not on yet");
            assert_eq!(chosen(class, &[(slow, 1)], &[slow]), None);
            assert_eq!(chosen(class, &[(slow, 1), (direct, 1)], &[slow]), Some(direct));
        }
        // Hymn of Rejuvenation (Hymn of Thanksgiving only follows another skill)
        assert_eq!((chosen(16, &[(4537, 1)], &[]), chosen(16, &[(4537, 1)], &[4537])), (Some(4537), Some(4537)));
    }

    fn data_skill(book: &SkillBook, id: u16) -> &SkillTemplate {
        book.data.skills.get(id).unwrap()
    }

    use super::*;

    #[test]
    fn auto_attack_hit_time_stays_below_interval() {
        assert_eq!(auto_attack_hit_ms(1500), 525);
        assert!(auto_attack_hit_ms(5000) < 5000);
        assert_eq!(starting_weapon_group(9), "MACE");
    }
}
