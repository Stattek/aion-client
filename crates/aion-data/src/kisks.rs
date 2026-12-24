//! Kisks (portable bind stones): the items that place them and what the placed ones can do.
//!
//! Server: `item_templates.xml` (`<toypetspawn npcid>`, 10 s cast, 30 min cooldown shared by all of them)
//! and `npc_templates.xml` (`<kisk_stats resurrects members usemask>`). A fixed table of six: the test
//! `kisks_as_the_server_has_them` compares it with both files. A kisk stands for 2 h
//! (`Kisk.KISK_LIFETIME_IN_SEC`). The Personal Kisk isn't sold in Reshanta; a Group Kisk costs the same
//! and its owner may bind to it without a group.

use crate::QuestRace;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KiskKind {
    Personal,
    Group,
    Alliance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KiskItem {
    pub item: u32,
    pub kind: KiskKind,
    pub asmodian: bool,
    /// The NPC it places.
    pub npc: u32,
    pub revives: u32,
    pub members: u32,
    /// Who may bind: 3 the owner, 4 the owner's group, 5 the owner's group or alliance.
    pub use_mask: u32,
}

const fn kisk(item: u32, kind: KiskKind, asmodian: bool, npc: u32) -> KiskItem {
    let (revives, members, use_mask) = match kind {
        KiskKind::Personal => (3, 1, 3),
        KiskKind::Group => (18, 6, 4),
        KiskKind::Alliance => (72, 24, 5),
    };
    KiskItem { item, kind, asmodian, npc, revives, members, use_mask }
}

pub const KISKS: [KiskItem; 6] = [
    kisk(184000017, KiskKind::Personal, false, 700403),
    kisk(184000018, KiskKind::Group, false, 700404),
    kisk(184000019, KiskKind::Alliance, false, 700405),
    kisk(184000021, KiskKind::Personal, true, 700407),
    kisk(184000022, KiskKind::Group, true, 700408),
    kisk(184000023, KiskKind::Alliance, true, 700409),
];

pub fn by_item(item: u32) -> Option<&'static KiskItem> {
    KISKS.iter().find(|k| k.item == item)
}

pub fn for_race(kind: KiskKind, race: QuestRace) -> &'static KiskItem {
    let asmodian = race == QuestRace::Asmodians;
    KISKS.iter().find(|k| k.kind == kind && k.asmodian == asmodian).expect("all kinds for both races")
}
