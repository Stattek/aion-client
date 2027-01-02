//! `skills/motion_times.xml`: per animation, per race/gender and weapon, the time of the first
//! (`min`) and last (`max`) hit and the animation length, in seconds at speed 100.

use std::collections::HashMap;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::{read, DataError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BodyType {
    ElyosMale,
    ElyosFemale,
    AsmodianMale,
    AsmodianFemale,
}

impl BodyType {
    pub fn new(asmodian: bool, female: bool) -> Self {
        match (asmodian, female) {
            (false, false) => BodyType::ElyosMale,
            (false, true) => BodyType::ElyosFemale,
            (true, false) => BodyType::AsmodianMale,
            (true, true) => BodyType::AsmodianFemale,
        }
    }

    fn from_tag(tag: &[u8]) -> Option<Self> {
        Some(match tag {
            b"elyos_male" => BodyType::ElyosMale,
            b"elyos_female" => BodyType::ElyosFemale,
            b"asmodian_male" => BodyType::AsmodianMale,
            b"asmodian_female" => BodyType::AsmodianFemale,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Times {
    pub min: f32,
    pub max: f32,
    pub length: f32,
}

#[derive(Debug, Default)]
pub struct MotionData {
    /// (motion, body, weapon, hit id) → times
    times: HashMap<(String, BodyType, String, u8), Times>,
}

impl MotionData {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let mut reader = Reader::from_str(&text);
        let mut data = MotionData::default();
        let mut current = String::new();
        loop {
            let ev = reader.read_event().map_err(|e| DataError::Xml { path: path.into(), message: e.to_string() })?;
            match ev {
                Event::Start(e) | Event::Empty(e) => {
                    let name = e.name();
                    if name.as_ref() == b"motion_time" {
                        current = attr(&e, b"name").unwrap_or_default();
                    } else if let Some(body) = BodyType::from_tag(name.as_ref()) {
                        let weapon = attr(&e, b"weapon").unwrap_or_default();
                        let id = attr(&e, b"id").and_then(|v| v.parse().ok()).unwrap_or(1);
                        let num = |k: &[u8]| attr(&e, k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
                        let times = Times { min: num(b"min"), max: num(b"max"), length: num(b"animation_length") };
                        data.times.insert((current.clone(), body, weapon, id), times);
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(data)
    }

    /// Times for `motion` with `weapon` (`1hand`, `2hand`, `dagger`, `mace`, `book`, `1gun`, `harp`, …),
    /// falling back to lower hit ids like `MotionTime.getTimesFor`.
    pub fn times(&self, motion: &str, body: BodyType, weapon: &str, id: u8) -> Option<Times> {
        (1..=id.max(1)).rev().find_map(|i| self.times.get(&(motion.to_string(), body, weapon.to_string(), i)).copied())
    }

    pub fn len(&self) -> usize {
        self.times.len()
    }

    pub fn is_empty(&self) -> bool {
        self.times.is_empty()
    }
}

pub(crate) fn attr(e: &quick_xml::events::BytesStart, key: &[u8]) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == key)
        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
}

/// Motion-time weapon key for a weapon item group (`MotionTime.parseTimesFrom`).
///
/// `dual`: a second weapon in the off-hand: those animations have times of their own (`WeaponTypeWrapper`).
/// (Until 2027-01-02 two pistols went by the times for one, and the next skill was sent too early.)
pub fn weapon_key(item_group: &str, dual: bool) -> &'static str {
    match item_group {
        "GUN" if dual => "2gun",
        "SWORD" | "DAGGER" | "MACE" if dual => "2weapon",
        "SWORD" => "1hand",
        "GREATSWORD" => "2hand",
        "KEYBLADE" => "keyblade",
        "POLEARM" => "polearm",
        "DAGGER" => "dagger",
        "MACE" => "mace",
        "STAFF" => "staff",
        "SPELLBOOK" => "book",
        "ORB" => "orb",
        "GUN" => "1gun",
        "CANNON" => "cannon",
        "BOW" => "bow",
        "HARP" => "harp",
        _ => "noweapon",
    }
}
