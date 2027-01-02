//! Items from `items/item_templates.xml`. Equipment: which slot an item goes in, who may wear it
//! (`restrict`: the level per class, 0 = never; `restrict_max`; `race`), what it needs (the
//! server's `ItemGroup`: mastery passives for weapon groups, armour types and shields), and a
//! score to compare items for one slot. Every item: its shop price, what may be done with it
//! (`mask`, `ItemMask`), and for potions and scrolls what using it does (`consumable`).

use std::collections::HashMap;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::motion::attr;
use crate::{read, DataError, Result};

/// Equipment slot bits (`ItemSlot`).
pub mod slot {
    pub const MAIN_HAND: u64 = 1;
    pub const SUB_HAND: u64 = 1 << 1;
    pub const HELMET: u64 = 1 << 2;
    pub const TORSO: u64 = 1 << 3;
    pub const GLOVES: u64 = 1 << 4;
    pub const BOOTS: u64 = 1 << 5;
    pub const EARRING_LEFT: u64 = 1 << 6;
    pub const EARRING_RIGHT: u64 = 1 << 7;
    pub const RING_LEFT: u64 = 1 << 8;
    pub const RING_RIGHT: u64 = 1 << 9;
    pub const NECKLACE: u64 = 1 << 10;
    pub const SHOULDER: u64 = 1 << 11;
    pub const PANTS: u64 = 1 << 12;
    pub const WINGS: u64 = 1 << 15;
    pub const WAIST: u64 = 1 << 16;
    /// Stigma slots (`ItemSlot.STIGMA1..3`, `ADV_STIGMA1..3`), filled in this order.
    pub const STIGMAS: [u64; 3] = [1 << 30, 1 << 31, 1 << 32];
    pub const ADV_STIGMAS: [u64; 3] = [1 << 33, 1 << 34, 1 << 35];
    pub const ALL_STIGMAS: u64 = 0b11_1111 << 30;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gear {
    /// `two_hand` weapons take both hands.
    Weapon { two_hand: bool },
    Shield,
    /// `armor`: the mastery it needs (`CLOTHES`, `LEATHER`, …), none for any-armour pieces.
    Armor { armor: Option<&'static str> },
    Accessory,
    /// Wings: worth their flight time alone (`ItemTemplate::flight_time`).
    Wings,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponStats {
    pub min_damage: f32,
    pub max_damage: f32,
    pub attack_speed_ms: f32,
    pub boost_magical_skill: f32,
    pub magical_accuracy: f32,
}

/// `ItemMask` bits.
pub mod mask {
    /// May be traded or put on the broker (soul-bound items aside).
    pub const TRADEABLE: u32 = 1 << 1;
    pub const SELLABLE: u32 = 1 << 2;
    pub const BREAKABLE: u32 = 1 << 6;
    /// Bound to the owner on first equip (`Equipment.soulBindItem`).
    pub const SOUL_BOUND: u32 = 1 << 7;
}

/// What a potion or scroll does when used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Consumable {
    Hp,
    Mp,
    HpMp,
    /// A wind serum: flight time back at once.
    FlightTime,
    Buff(Buff),
}

/// Buff scrolls by what they raise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Buff {
    AttackSpeed,
    CastSpeed,
    /// Running speed (read on long walks, not in fights).
    RunSpeed,
    PhysicalAttack,
    MagicalAttack,
    /// Physical defence, evasion, magic resist, anti-shock.
    Defence,
}

impl Consumable {
    /// From the template's cName: `remedy_hp_10a`, `potion_hp_10a` (the shops' serums),
    /// `potion_a_mp_…`, `remedy_hp_mp_…`; `scroll_speed_atk_…`, `scroll_speed_casting_…`,
    /// `scroll_speed_run_…`, `scroll_alchemy_NN…` (stat scrolls), `scroll_shield_all_…`. PvP, arena
    /// and instance-only potions and scrolls (`scroll_pvp_t_speed_run_…`, `scroll_l_speed_run_…`),
    /// event ones, cures, and return/form/quest scrolls are not. Wind serums are `potion_flytime_…` and
    /// `potion_a_flytime_…` (Divine), the events' too (not the arena's, `potion_pvp_flytime_…`).
    pub fn from_cname(cname: &str) -> Option<Self> {
        let c = cname.to_ascii_lowercase();
        let serum = ["shop_", "event_", "world_event_"].iter().find_map(|p| c.strip_prefix(p)).unwrap_or(&c);
        if serum.starts_with("potion_flytime_") || serum.starts_with("potion_a_flytime_") {
            return Some(Consumable::FlightTime);
        }
        // the shops' own elixirs and panaceas, `shop_remedy_hp_30a`, `shop_potion_mp_40a` (not
        // known before 2026-12-23: no bot had ever bought a potion)
        let c = c.strip_prefix("shop_").filter(|r| r.starts_with("remedy_") || r.starts_with("potion_")).unwrap_or(&c);
        for prefix in ["remedy_", "potion_a_", "potion_"] {
            if let Some(rest) = c.strip_prefix(prefix) {
                let digit = |r: &str| r.starts_with(|ch: char| ch.is_ascii_digit());
                return match () {
                    _ if rest.strip_prefix("hp_mp_").is_some_and(digit) => Some(Consumable::HpMp),
                    _ if rest.strip_prefix("hp_").is_some_and(digit) => Some(Consumable::Hp),
                    _ if rest.strip_prefix("mp_").is_some_and(digit) => Some(Consumable::Mp),
                    _ => None,
                };
            }
        }
        let buff = if c.starts_with("scroll_speed_atk_") {
            Buff::AttackSpeed
        } else if c.starts_with("scroll_speed_casting_") {
            Buff::CastSpeed
        } else if c.starts_with("scroll_speed_run_") {
            Buff::RunSpeed
        } else if c.starts_with("scroll_shield_all_") {
            Buff::Defence
        } else if let Some(n) = c.strip_prefix("scroll_alchemy_") {
            // 02 physical defence, 04 accuracy, 06 evasion, 08 physical attack, 09 magic resist,
            // 10 magical attack
            match n.get(..2)? {
                "08" => Buff::PhysicalAttack,
                "10" => Buff::MagicalAttack,
                "02" | "06" | "09" => Buff::Defence,
                _ => return None,
            }
        } else {
            return None;
        };
        Some(Consumable::Buff(buff))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemTemplate {
    pub id: u32,
    pub name: String,
    pub level: u8,
    /// `item_group` (`SWORD`, `CH_TORSO`, `RING`, …).
    pub group: String,
    /// `ELYOS` / `ASMODIANS`, or none (both).
    pub race: Option<String>,
    /// Level needed per class id (0 = the class can't use it).
    pub restrict: [u8; 17],
    pub restrict_max: Option<[u8; 17]>,
    pub weapon: Option<WeaponStats>,
    /// `<modifiers><add name value/>`.
    pub modifiers: Vec<(String, f32)>,
    /// Shop price (selling to an NPC gives a share of it).
    pub price: u64,
    /// `max_stack_count`: how many of it one cube slot holds (1 when not given).
    pub max_stack: u64,
    /// `ItemMask` bits (`mask::SELLABLE`, …).
    pub mask: u32,
    /// `COMMON`, `RARE`, `JUNK`, …
    pub quality: String,
    pub cname: String,
    /// `<actions><skilluse skillid level/>`: the skill using the item casts.
    pub use_skill: Option<(u32, u8)>,
    /// `<uselimits usedelay usedelayid/>`: items with the same delay id share the cooldown.
    pub use_delay_ms: u32,
    pub use_delay_id: u32,
    /// `<uselimits usearea>`: name prefix of the zone it works in, as in `QuestScript::use_zones` (2333's
    /// bucket: `DF2_ITEMUSEAREA_Q2333`); used elsewhere the server refuses it.
    pub use_area: Option<String>,
    /// `<stigma>`: the skill groups the stigma gives (`Stigma.getGainSkillGroups`).
    pub stigma: Option<StigmaInfo>,
    /// `<inventory id>`: 1 and 2 go to the special (quest) cube, which doesn't take the 27
    /// cube slots (`ItemStorage.getSpecialCubeItems`: extra inventory id > 0).
    pub extra_inventory: Option<u8>,
    /// `<acquisition type="REWARD" item count>`: the price in a coin shop (`npc_type="REWARD"`
    /// trade lists): `count` of item `item` (Bronze Coin 186000002, …) instead of kinah.
    pub coin_price: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StigmaInfo {
    /// `gain_skill_group1`, `gain_skill_group2`: skill template groups.
    pub groups: Vec<String>,
    /// Can be enchanted with a copy of itself (the 4.8 stigmas; inert and pre-4.8 ones can't).
    pub chargeable: bool,
}

/// Slot mask and kind of an item group (`ItemGroup`); `None` for what bots don't equip
/// (plumes, stigmas, costumes, tools, non-equipment).
pub fn group_gear(group: &str) -> Option<(u64, Gear)> {
    use slot::*;
    let armor = |kind: &'static str, part: &str| -> Option<(u64, Gear)> {
        let mask = match part {
            "TORSO" => TORSO,
            "GLOVE" => GLOVES,
            "SHOULDER" => SHOULDER,
            "PANTS" => PANTS,
            "SHOES" => BOOTS,
            _ => return None,
        };
        Some((mask, Gear::Armor { armor: Some(kind) }))
    };
    Some(match group {
        "SWORD" | "DAGGER" | "MACE" | "GUN" => (MAIN_HAND, Gear::Weapon { two_hand: false }),
        "GREATSWORD" | "ORB" | "SPELLBOOK" | "POLEARM" | "STAFF" | "BOW" | "HARP" | "CANNON" | "KEYBLADE" => {
            (MAIN_HAND, Gear::Weapon { two_hand: true })
        }
        "SHIELD" => (SUB_HAND, Gear::Shield),
        "TORSO" => (TORSO, Gear::Armor { armor: None }),
        "GLOVE" => (GLOVES, Gear::Armor { armor: None }),
        "SHOULDER" => (SHOULDER, Gear::Armor { armor: None }),
        "PANTS" => (PANTS, Gear::Armor { armor: None }),
        "SHOES" => (BOOTS, Gear::Armor { armor: None }),
        "EARRING" => (EARRING_LEFT | EARRING_RIGHT, Gear::Accessory),
        "RING" => (RING_LEFT | RING_RIGHT, Gear::Accessory),
        "NECKLACE" => (NECKLACE, Gear::Accessory),
        "BELT" => (WAIST, Gear::Accessory),
        "WING" => (WINGS, Gear::Wings),
        "HEAD" | "LT_HEADS" | "CL_HEADS" => (HELMET, Gear::Accessory),
        g => {
            let (prefix, part) = g.split_once('_')?;
            let kind = match prefix {
                "RB" => "ROBE",
                "CL" => "CLOTHES",
                "LT" => "LEATHER",
                "CH" => "CHAIN",
                "PL" => "PLATE",
                _ => return None,
            };
            return armor(kind, part);
        }
    })
}

/// Classes whose attacks are magical: all but what the server's `PlayerClass.isPhysicalClass` lists (the warrior and
/// scout lines and Chanters).
pub fn is_magical_class(class_id: u32) -> bool {
    !matches!(class_id, 0..=5 | 11)
}

/// Classes that drink mana potions: the magical ones, and Chanters, who heal.
pub fn uses_mana(class_id: u32) -> bool {
    class_id == 11 || is_magical_class(class_id)
}

impl ItemTemplate {
    /// Kept in the special cube, not one of the cube's slots.
    pub fn special_cube(&self) -> bool {
        self.extra_inventory.is_some_and(|i| i > 0)
    }

    pub fn sellable(&self) -> bool {
        self.mask & mask::SELLABLE != 0
    }

    pub fn tradeable(&self) -> bool {
        self.mask & mask::TRADEABLE != 0
    }

    /// `quality` as a rank: JUNK 0, COMMON 1, RARE 2, LEGEND 3, UNIQUE 4, EPIC 5, MYTHIC 6.
    pub fn rarity(&self) -> u8 {
        match self.quality.as_str() {
            "JUNK" => 0,
            "RARE" => 2,
            "LEGEND" => 3,
            "UNIQUE" => 4,
            "EPIC" => 5,
            "MYTHIC" => 6,
            _ => 1,
        }
    }

    /// May be discarded (CM_DELETE_ITEM).
    pub fn breakable(&self) -> bool {
        self.mask & mask::BREAKABLE != 0
    }

    /// A potion or buff scroll (it must also cast a skill).
    pub fn consumable(&self) -> Option<Consumable> {
        self.use_skill.and(Consumable::from_cname(&self.cname))
    }

    /// A stigma stone (item group `STIGMA` with its skill groups).
    pub fn is_stigma(&self) -> bool {
        self.group == "STIGMA" && self.stigma.is_some()
    }

    /// Kinah the server takes for equipping this stigma (`StigmaService.notifyEquipAction`,
    /// before the race's price modifier; 1 000 in the stigma quest's instance).
    pub fn stigma_fee(&self) -> u64 {
        match self.quality.as_str() {
            "LEGEND" => 50_000,
            "UNIQUE" => 100_000,
            _ => 25_000,
        }
    }

    pub fn gear(&self) -> Option<(u64, Gear)> {
        group_gear(&self.group)
    }

    /// Wearable by this class, level and race (`Equipment.equipItem` checks, masteries aside).
    pub fn wearable_by(&self, class_id: u32, level: u8, asmodian: bool) -> bool {
        let c = class_id as usize;
        let need = self.restrict.get(c).copied().unwrap_or(0);
        let max_ok = self.restrict_max.is_none_or(|m| m.get(c).is_none_or(|&m| m == 0 || level <= m));
        let race_ok = self.race.as_deref().is_none_or(|r| (r == "ASMODIANS") == asmodian);
        need > 0 && need <= level && max_ok && race_ok
    }

    fn modifier(&self, name: &str) -> f32 {
        self.modifiers.iter().filter(|(n, _)| n == name).map(|(_, v)| v).sum()
    }

    /// Seconds of flight the item adds.
    pub fn flight_time(&self) -> u32 {
        self.modifier("FLY_TIME").max(0.0) as u32
    }

    /// How good the item is for a class (`magical`: `is_magical_class`); comparable only
    /// within one slot. For wings the flight time, whatever else they give.
    pub fn score(&self, magical: bool) -> f32 {
        self.score_trained(magical, 0.0)
    }

    /// `score` for a wearer whose mastery of this weapon raises its damage by `percent`.
    pub fn score_trained(&self, magical: bool, percent: f32) -> f32 {
        if matches!(self.gear(), Some((_, Gear::Wings))) {
            return self.flight_time() as f32;
        }
        let defence = self.modifier("PHYSICAL_DEFENSE")
            + 0.4 * self.modifier("MAGICAL_RESIST")
            + 0.25 * self.modifier("MAXHP")
            + 0.3 * (self.modifier("EVASION") + self.modifier("PARRY") + self.modifier("BLOCK"));
        let offence = if magical {
            0.5 * self.modifier("BOOST_MAGICAL_SKILL") + 0.5 * self.modifier("MAGICAL_ACCURACY") + 0.5 * self.modifier("MAGICAL_CRITICAL") + 0.1 * self.modifier("MAXMP")
        } else {
            3.0 * self.modifier("PHYSICAL_ATTACK") + 0.5 * self.modifier("PHYSICAL_CRITICAL") + 0.5 * self.modifier("PHYSICAL_ACCURACY")
        };
        let weapon = self.weapon.map_or(0.0, |w| {
            // (skills use the damage per hit, auto-attacks the damage per second: half and half at a sword's 1.4 s)
            let hit = (w.min_damage + w.max_damage) / 2.0 * (1.0 + percent / 100.0);
            let dps = hit / (w.attack_speed_ms.max(100.0) / 1000.0);
            if magical {
                dps / 2.0 + hit / 4.0 + w.boost_magical_skill / 2.0 + w.magical_accuracy / 3.0
            } else {
                dps * 1.5 + hit
            }
        });
        defence + offence + weapon
    }
}

#[derive(Debug, Default)]
pub struct ItemData {
    pub items: HashMap<u32, ItemTemplate>,
    /// Item → the quest that using it offers (`<actions><queststart questid/>`).
    pub quest_starts: HashMap<u32, u32>,
}

fn levels(v: &str) -> Option<[u8; 17]> {
    let mut out = [0u8; 17];
    for (i, n) in v.split_whitespace().take(17).enumerate() {
        out[i] = n.parse().ok()?;
    }
    Some(out)
}

impl ItemData {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let mut reader = Reader::from_str(&text);
        let mut data = ItemData::default();
        let mut cur: Option<ItemTemplate> = None;
        let f = |e: &quick_xml::events::BytesStart, k: &[u8]| attr(e, k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        loop {
            match reader.read_event().map_err(|e| DataError::Xml { path: path.into(), message: e.to_string() })? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                    b"item_template" => {
                        if let Some(t) = cur.take() {
                            data.items.insert(t.id, t);
                        }
                        let group = attr(&e, b"item_group").unwrap_or_default();
                        cur = attr(&e, b"id").and_then(|v| v.parse().ok()).map(|id| ItemTemplate {
                            id,
                            name: attr(&e, b"name").unwrap_or_default(),
                            level: attr(&e, b"level").and_then(|v| v.parse().ok()).unwrap_or(1),
                            group,
                            race: attr(&e, b"race").filter(|r| r == "ELYOS" || r == "ASMODIANS"),
                            restrict: attr(&e, b"restrict").and_then(|v| levels(&v)).unwrap_or([1; 17]),
                            restrict_max: attr(&e, b"restrict_max").and_then(|v| levels(&v)),
                            weapon: None,
                            modifiers: Vec::new(),
                            price: attr(&e, b"price").and_then(|v| v.parse().ok()).unwrap_or(0),
                            max_stack: attr(&e, b"max_stack_count").and_then(|v| v.parse().ok()).unwrap_or(1),
                            mask: attr(&e, b"mask").and_then(|v| v.parse().ok()).unwrap_or(0),
                            quality: attr(&e, b"quality").unwrap_or_default(),
                            cname: attr(&e, b"cName").unwrap_or_default(),
                            use_skill: None,
                            use_delay_ms: 0,
                            use_delay_id: 0,
                            use_area: None,
                            stigma: None,
                            extra_inventory: None,
                            coin_price: None,
                        });
                    }
                    b"stigma" => {
                        if let Some(t) = cur.as_mut() {
                            let groups = [b"gain_skill_group1".as_slice(), b"gain_skill_group2"].iter().filter_map(|k| attr(&e, k)).collect();
                            t.stigma = Some(StigmaInfo { groups, chargeable: attr(&e, b"chargeable").as_deref() == Some("true") });
                        }
                    }
                    b"queststart" => {
                        if let (Some(t), Some(quest)) = (cur.as_ref(), attr(&e, b"questid").and_then(|v| v.parse().ok())) {
                            data.quest_starts.insert(t.id, quest);
                        }
                    }
                    b"skilluse" => {
                        if let (Some(t), Some(skill)) = (cur.as_mut(), attr(&e, b"skillid").and_then(|v| v.parse().ok())) {
                            t.use_skill = Some((skill, attr(&e, b"level").and_then(|v| v.parse().ok()).unwrap_or(1)));
                        }
                    }
                    b"inventory" => {
                        if let Some(t) = cur.as_mut() {
                            t.extra_inventory = attr(&e, b"id").and_then(|v| v.parse().ok());
                        }
                    }
                    // (an `ap` on a REWARD price isn't charged: `TradeList.calculateAbyssRewardBuyList`
                    // counts abyss points for AP and ABYSS prices only)
                    b"acquisition" if attr(&e, b"type").as_deref() == Some("REWARD") => {
                        if let (Some(t), Some(item), Some(count)) =
                            (cur.as_mut(), attr(&e, b"item").and_then(|v| v.parse().ok()), attr(&e, b"count").and_then(|v| v.parse().ok()))
                        {
                            t.coin_price = Some((item, count));
                        }
                    }
                    b"uselimits" => {
                        if let Some(t) = cur.as_mut() {
                            t.use_delay_ms = attr(&e, b"usedelay").and_then(|v| v.parse().ok()).unwrap_or(0);
                            t.use_delay_id = attr(&e, b"usedelayid").and_then(|v| v.parse().ok()).unwrap_or(0);
                            t.use_area = attr(&e, b"usearea").filter(|a| !a.is_empty());
                        }
                    }
                    b"weapon_stats" => {
                        if let Some(t) = cur.as_mut() {
                            t.weapon = Some(WeaponStats {
                                min_damage: f(&e, b"min_damage"),
                                max_damage: f(&e, b"max_damage"),
                                attack_speed_ms: f(&e, b"attack_speed"),
                                boost_magical_skill: f(&e, b"boost_magical_skill"),
                                magical_accuracy: f(&e, b"magical_accuracy"),
                            });
                        }
                    }
                    b"add" => {
                        if let (Some(t), Some(name)) = (cur.as_mut(), attr(&e, b"name")) {
                            t.modifiers.push((name, f(&e, b"value")));
                        }
                    }
                    _ => {}
                },
                Event::End(e) if e.name().as_ref() == b"item_template" => {
                    if let Some(t) = cur.take() {
                        data.items.insert(t.id, t);
                    }
                }
                _ => {}
            }
        }
        Ok(data)
    }

    pub fn get(&self, id: u32) -> Option<&ItemTemplate> {
        self.items.get(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumables_by_cname() {
        assert_eq!(Consumable::from_cname("remedy_hp_10a"), Some(Consumable::Hp));
        assert_eq!(Consumable::from_cname("potion_mp_20a"), Some(Consumable::Mp));
        assert_eq!(Consumable::from_cname("potion_a_hp_30a"), Some(Consumable::Hp));
        assert_eq!(Consumable::from_cname("remedy_hp_mp_10a"), Some(Consumable::HpMp));
        assert_eq!(Consumable::from_cname("shop_remedy_hp_30a"), Some(Consumable::Hp));
        assert_eq!(Consumable::from_cname("shop_potion_mp_40a"), Some(Consumable::Mp));
        assert_eq!(Consumable::from_cname("potion_pvp_t_hp_01"), None);
        assert_eq!(Consumable::from_cname("potion_cure_hp_10a"), None);
        for serum in ["potion_flytime_20a", "potion_flytime_60A", "potion_a_flytime_01a", "shop_potion_flytime_20a", "event_potion_flytime_20a", "world_event_potion_flytime_70a"] {
            assert_eq!(Consumable::from_cname(serum), Some(Consumable::FlightTime), "{serum}");
        }
        for other in ["potion_pvp_flytime_01a", "rec_l_al_potion_flytime_20a", "matter_option_r_flytime_30"] {
            assert_eq!(Consumable::from_cname(other), None, "{other}");
        }
        assert_eq!(Consumable::from_cname("scroll_speed_atk_30a"), Some(Consumable::Buff(Buff::AttackSpeed)));
        assert_eq!(Consumable::from_cname("scroll_speed_run_30a"), Some(Consumable::Buff(Buff::RunSpeed)));
        // the arenas' and the events' own, and the recipe
        for other in ["scroll_l_speed_run_50a", "scroll_pvp_t_speed_run_50a", "event_scroll_speed_run_30a", "rec_l_al_scroll_speed_run_30a"] {
            assert_eq!(Consumable::from_cname(other), None, "{other}");
        }
        assert_eq!(Consumable::from_cname("scroll_alchemy_10a"), Some(Consumable::Buff(Buff::MagicalAttack)));
        assert_eq!(Consumable::from_cname("scroll_alchemy_04a"), None);
        assert_eq!(Consumable::from_cname("scroll_return_df1a"), None);
        assert_eq!(Consumable::from_cname("scroll_d_q_10a"), None);
    }

    #[test]
    fn groups_and_wearing() {
        assert_eq!(group_gear("CH_TORSO"), Some((slot::TORSO, Gear::Armor { armor: Some("CHAIN") })));
        assert_eq!(group_gear("RING"), Some((slot::RING_LEFT | slot::RING_RIGHT, Gear::Accessory)));
        assert_eq!(group_gear("GREATSWORD"), Some((slot::MAIN_HAND, Gear::Weapon { two_hand: true })));
        assert_eq!(group_gear("WING"), Some((slot::WINGS, Gear::Wings)));
        assert_eq!(group_gear("STIGMA"), None);
        let mut t = ItemTemplate {
            id: 1,
            name: String::new(),
            level: 10,
            group: "RING".into(),
            race: Some("ELYOS".into()),
            restrict: [10; 17],
            restrict_max: None,
            weapon: None,
            modifiers: vec![("MAGICAL_RESIST".into(), 34.0)],
            price: 0,
            max_stack: 1,
            mask: 0,
            quality: String::new(),
            cname: String::new(),
            use_skill: None,
            use_delay_ms: 0,
            use_delay_id: 0,
            use_area: None,
            stigma: None,
            extra_inventory: None,
            coin_price: None,
        };
        assert!(t.wearable_by(0, 10, false) && !t.wearable_by(0, 9, false) && !t.wearable_by(0, 10, true));
        t.restrict[0] = 0;
        assert!(!t.wearable_by(0, 20, false));
        // the better ring for anyone has more resist
        let mut u = t.clone();
        u.modifiers = vec![("MAGICAL_RESIST".into(), 50.0)];
        assert!(u.score(true) > t.score(true));
        // wings: only the flight time counts
        u.group = "WING".into();
        assert_eq!((u.flight_time(), u.score(true)), (0, 0.0));
        u.modifiers = vec![("MAXHP".into(), 430.0), ("FLY_TIME".into(), 85.0)];
        assert_eq!((u.flight_time(), u.score(false)), (85, 85.0));
    }
}
