//! Shared game types.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Race {
    Elyos = 0,
    Asmodian = 1,
}

impl Race {
    pub fn from_id(id: u32) -> Self {
        if id == 1 {
            Race::Asmodian
        } else {
            Race::Elyos
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gender {
    Male = 0,
    Female = 1,
}

/// Starting classes accepted by `CM_CREATE_CHARACTER` (`PlayerClass.isStartingClass`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartClass {
    Warrior = 0,
    Scout = 3,
    Mage = 6,
    Priest = 9,
    Engineer = 12,
    Artist = 15,
}

/// The moving object (a lift, a ship) someone stands on, in the move packets (`VEHICLE`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Platform {
    /// The client's id for it (16 bits; the server only passes it on).
    pub id: u32,
    pub part: u32,
    /// Where on it they stand, from its own origin.
    pub at: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Position {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// 0..120, `(h * 3 + 90) % 360` degrees in the client.
    pub heading: u8,
}

impl Position {
    pub fn distance_2d(&self, other: &Position) -> f32 {
        ((self.x - other.x).powi(2) + (self.y - other.y).powi(2)).sqrt()
    }

    pub fn distance(&self, other: &Position) -> f32 {
        ((self.x - other.x).powi(2) + (self.y - other.y).powi(2) + (self.z - other.z).powi(2)).sqrt()
    }

    /// Heading byte pointing from `self` towards `target`, in the server's convention
    /// (`PositionUtil.getHeadingTowards`: degrees / 3).
    pub fn heading_towards(&self, target: &Position) -> u8 {
        let mut deg = (target.y - self.y).atan2(target.x - self.x).to_degrees();
        if deg < 0.0 {
            deg += 360.0;
        }
        ((deg / 3.0) as u32 % 120) as u8
    }
}

/// Character entry from SM_CHARACTER_LIST / SM_CREATE_CHARACTER (`AbstractPlayerInfoPacket.writePlayerInfo`).
#[derive(Debug, Clone)]
pub struct CharacterInfo {
    pub object_id: u32,
    pub name: String,
    pub gender: u32,
    pub race: Race,
    pub class_id: u32,
    pub template_id: u32,
    pub map_id: u32,
    pub position: Position,
    pub level: u16,
    pub legion_id: u32,
    pub deletion_time: u32,
}
