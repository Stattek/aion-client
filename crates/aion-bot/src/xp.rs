//! Experience per hour: what the bot would earn from a quest or from hunting at a spot, so the
//! `fastest` quest focus can do whatever pays most.
//!
//! The experience side is exact (quest rewards and the server's kill formula, `aion_data::xp`).
//! The time side is an estimate: walking by distance, fights by the bot's own measured pace
//! (`PaceView`), fixed costs for talks and for steps the data doesn't describe. Once bots have
//! finished a quest a few times, the measured time replaces the estimate (`Ledger`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};

use aion_data::{xp, GameData, NpcTemplate};
use aion_proto::game::types::Position;

/// Paths are this much longer than the straight line, on average.
const DETOUR: f32 = 1.3;
/// Changing maps: the walk to the teleporter, the teleport, loading; a trip to another map counts as two
/// (2026-12-26, setting out to being there: 43 s at the median, 225 s at the third quartile; 180 before).
pub const HOP_SECS: f64 = 60.0;
/// One talk with an NPC.
pub const TALK_SECS: f64 = 8.0;
/// A quest step the data doesn't describe (an item to use, a zone, an object).
pub const STEP_SECS: f64 = 30.0;
/// A quest item the data gives no source for.
pub const UNKNOWN_ITEM_SECS: f64 = 600.0;
/// Hunting is judged over a stay this long: the walk to the spot is paid once per stay.
pub const GRIND_SESSION: f64 = 600.0;
/// Guess for a monster's respawn time: a spot with few spawns can't be hunted faster.
const RESPAWN_SECS: f64 = 90.0;
/// Spawns are grouped into squares of this size.
const CELL: f32 = 40.0;
/// A spot needs this many spawns.
const MIN_SPAWNS: usize = 4;
/// Aggressive spawns this close to each other come as a pack.
const PACK_RADIUS: f32 = 8.0;
/// Packs kill bots: a spot where most spawns are in packs counts this much.
const PACK_FACTOR: f64 = 0.5;

/// How fast this bot fights and walks, as measured (`bot/pace.rs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaceView {
    /// Monster hit points per second of fighting.
    pub dps: f32,
    /// Seconds per kill outside the fight: resting, looting, walking to the next one, deaths.
    pub overhead: f32,
    /// Ground speed, m/s.
    pub speed: f32,
}

impl PaceView {
    /// Before anything is measured: a monster of our level takes about 20 s.
    pub fn prior(level: u8) -> Self {
        Self { dps: (100.0 + 60.0 * level as f32) / 20.0, overhead: 15.0, speed: 6.0 }
    }

    pub fn kill_secs(&self, max_hp: f32) -> f64 {
        (max_hp / self.dps.max(1.0) + self.overhead) as f64
    }

    pub fn walk_secs(&self, meters: f32) -> f64 {
        (meters * DETOUR / self.speed.max(1.0)) as f64
    }
}

/// Experience for time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate {
    pub xp: f64,
    pub secs: f64,
}

impl Estimate {
    pub fn per_hour(&self) -> f64 {
        self.xp * 3600.0 / self.secs.max(1.0)
    }
}

/// A place to hunt: monsters of about our level standing close together.
#[derive(Debug, Clone, PartialEq)]
pub struct GrindSpot {
    pub npcs: Vec<u32>,
    pub at: Position,
    pub spawns: usize,
    /// Averages over the spawns: hit points, and experience per kill at the level asked for.
    pub hp: f32,
    pub xp: f64,
    /// Most of its spawns are aggressive and stand in packs.
    pub packed: bool,
}

impl GrindSpot {
    /// What a stay of `GRIND_SESSION` gives, walking there from `from` first; `None` when the
    /// walk takes half of it.
    pub fn estimate(&self, pace: &PaceView, from: &Position) -> Option<Estimate> {
        let walk = pace.walk_secs(self.at.distance(from));
        if walk > GRIND_SESSION / 2.0 {
            return None;
        }
        let per_kill = pace.kill_secs(self.hp).max(RESPAWN_SECS / self.spawns as f64);
        let kills = (GRIND_SESSION - walk) / per_kill;
        let factor = if self.packed { PACK_FACTOR } else { 1.0 };
        Some(Estimate { xp: kills * self.xp * factor, secs: GRIND_SESSION })
    }
}

/// Whether hunting `npc` makes sense at `level`: a monster with hit points, NORMAL (ELITE too
/// with `elite`: in a group), from two levels below us to one above.
fn huntable(npc: &NpcTemplate, level: u8, elite: bool) -> bool {
    npc.monster
        && npc.max_hp > 0
        && (npc.rating == "NORMAL" || elite && npc.rating == "ELITE")
        && npc.level + 2 >= level
        && npc.level <= level.saturating_add(1)
}

/// The hunting spots of an open map for a player of `level`.
pub fn grind_spots(data: &GameData, map: u32, level: u8, elite: bool) -> Vec<GrindSpot> {
    if data.travel.is_instance(map) {
        return Vec::new();
    }
    // cell → (template, x, y, z, aggressive)
    let mut cells: HashMap<(i32, i32), Vec<(u32, f32, f32, f32, bool)>> = HashMap::new();
    for (&id, spots) in &data.quests.spawns {
        let Some(npc) = data.quests.npcs.get(&id).filter(|n| huntable(n, level, elite)) else { continue };
        for s in spots.iter().filter(|s| s.map_id == map) {
            cells.entry(((s.x / CELL).floor() as i32, (s.y / CELL).floor() as i32)).or_default().push((id, s.x, s.y, s.z, npc.ai == "aggressive"));
        }
    }
    let multi = xp::map_multiplier(None);
    let mut out: Vec<GrindSpot> = cells
        .into_values()
        .filter(|c| c.len() >= MIN_SPAWNS)
        .map(|c| {
            let n = c.len() as f32;
            // the spawn point nearest the middle: a place one can stand at (the middle itself may be
            // inside a rock or off the ground)
            let (mx, my) = (c.iter().map(|s| s.1).sum::<f32>() / n, c.iter().map(|s| s.2).sum::<f32>() / n);
            let mid = c.iter().min_by(|a, b| (a.1 - mx).hypot(a.2 - my).total_cmp(&(b.1 - mx).hypot(b.2 - my))).unwrap();
            let at = Position { x: mid.1, y: mid.2, z: mid.3, heading: 0 };
            let mut npcs: Vec<u32> = c.iter().map(|s| s.0).collect();
            npcs.sort_unstable();
            npcs.dedup();
            let of = |id: u32| &data.quests.npcs[&id];
            let hp = c.iter().map(|s| of(s.0).max_hp as f32).sum::<f32>() / n;
            let xp = c.iter().map(|s| xp::kill_xp(of(s.0), level, multi) as f64).sum::<f64>() / n as f64;
            let in_pack = |s: &(u32, f32, f32, f32, bool)| s.4 && c.iter().filter(|o| o.4 && (o.1 - s.1).hypot(o.2 - s.2) <= PACK_RADIUS).count() > 1;
            let packed = c.iter().filter(|s| in_pack(s)).count() * 2 > c.len();
            GrindSpot { npcs, at, spawns: c.len(), hp, xp, packed }
        })
        .collect();
    // a stable order: the same spot is chosen call after call
    out.sort_by(|a, b| a.at.x.total_cmp(&b.at.x).then(a.at.y.total_cmp(&b.at.y)));
    out
}

/// A quest's measured times are used from this many finished runs on.
const LEDGER_MIN: usize = 3;
/// A run this small a part of what bots usually take for the quest wasn't the whole quest.
const LEDGER_OUTLIER: f64 = 0.25;
/// How many finished runs a new quest is credited with, and how many it took to get them: of all quests bots set out
/// for, 46 % were finished (2026-12-26, levels 30-34).
const TRIES: f64 = 2.0;
const FINISHED: f64 = 0.46;
/// At most this much lost time is held against a quest: what stopped bots may be mended.
const LOST_MAX: u32 = 6 * 3600;
/// Runs kept per quest.
const LEDGER_KEEP: usize = 20;

/// What quests really took: seconds a bot spent on each until it was done, how often bots gave one
/// up, and the seconds lost on it that way. Shared by the bots of a process and kept in a file between runs.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Ledger {
    quests: HashMap<u32, (Vec<u32>, u32)>,
    lost: HashMap<u32, u32>,
}

impl Ledger {
    /// A finished run also halves the give-ups: it shows the quest can be done, and give-ups that
    /// only ever grew kept a quest "hopeless" for good however often it was finished (TODO 34.17).
    pub fn done(&mut self, quest: u32, secs: u32) {
        let (runs, gave_up) = self.quests.entry(quest).or_default();
        runs.push(secs);
        if runs.len() > LEDGER_KEEP {
            runs.remove(0);
        }
        *gave_up /= 2;
        if let Some(lost) = self.lost.get_mut(&quest) {
            *lost /= 2;
        }
    }

    /// Time spent on a quest that was given up.
    pub fn lost(&mut self, quest: u32, secs: u32) {
        let l = self.lost.entry(quest).or_default();
        *l = l.saturating_add(secs).min(LOST_MAX);
    }

    /// (at most `LEDGER_KEEP`, like the runs)
    pub fn gave_up(&mut self, quest: u32) {
        let g = &mut self.quests.entry(quest).or_default().1;
        *g = (*g + 1).min(LEDGER_KEEP as u32);
    }

    /// The median time of the finished runs and how many there are, without those that can't be whole ones:
    /// shorter than `least` (what the talks and kills alone take), or far below what the other bots took.
    /// (Until 2026-12-26 quests begun before a restart, or done half while another was the task, went in with what was
    /// left of them: 3514 with 4, 6, 6 and 9 s next to 667 to 1699.)
    pub fn measured(&self, quest: u32, least: f64) -> Option<(f64, usize)> {
        let (runs, _) = self.quests.get(&quest)?;
        let mut sorted: Vec<f64> = runs.iter().map(|s| *s as f64).filter(|s| *s >= least).collect();
        sorted.sort_by(f64::total_cmp);
        let median = |v: &[f64]| v.get(v.len() / 2).copied();
        let usual = median(&sorted)?;
        sorted.retain(|s| *s >= LEDGER_OUTLIER * usual);
        median(&sorted).map(|m| (m, sorted.len()))
    }

    /// What finishing `quest` costs, the tries that come to nothing included: `estimate` seconds, or what bots
    /// measured (`least`: see `measured`).
    pub fn cost(&self, quest: u32, least: f64, estimate: f64) -> f64 {
        let (secs, runs) = match self.measured(quest, least) {
            Some((m, n)) if n >= LEDGER_MIN => (m, n as f64),
            // (one or two runs say little: never better than the estimate)
            Some((m, n)) => (m.max(estimate), n as f64),
            None => (estimate, 0.0),
        };
        let lost = self.lost.get(&quest).copied().unwrap_or(0) as f64;
        (secs * runs + lost + TRIES * secs) / (runs + TRIES * FINISHED)
    }

    /// Given up far more often than finished: not worth much of a try.
    pub fn hopeless(&self, quest: u32) -> bool {
        self.quests.get(&quest).is_some_and(|(runs, gave_up)| *gave_up >= 3 && *gave_up as usize > 2 * runs.len())
    }

    /// One line per quest: `quest give-ups secs,secs,…`, and `lost=secs` when there is any.
    pub fn to_text(&self) -> String {
        let mut ids: Vec<_> = self.quests.keys().chain(self.lost.keys()).copied().collect();
        ids.sort_unstable();
        ids.dedup();
        ids.iter()
            .map(|id| {
                let (runs, gave_up) = self.quests.get(id).map_or((&[][..], 0), |(r, g)| (&r[..], *g));
                let lost = self.lost.get(id).filter(|l| **l > 0).map_or(String::new(), |l| format!(" lost={l}"));
                format!("{id} {gave_up} {}{lost}\n", runs.iter().map(u32::to_string).collect::<Vec<_>>().join(","))
            })
            .collect()
    }

    pub fn from_text(text: &str) -> Self {
        let mut quests = HashMap::new();
        let mut all_lost = HashMap::new();
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(id), Some(gave_up)) = (parts.next().and_then(|v| v.parse().ok()), parts.next().and_then(|v| v.parse().ok())) else { continue };
            let mut runs = Vec::new();
            for part in parts {
                match part.strip_prefix("lost=") {
                    Some(lost) => drop(lost.parse().map(|l| all_lost.insert(id, l))),
                    None => runs = part.split(',').filter_map(|v| v.parse().ok()).collect(),
                }
            }
            quests.insert(id, (runs, gave_up));
        }
        Self { quests, lost: all_lost }
    }

    pub fn len(&self) -> usize {
        self.quests.len()
    }
}

pub type SharedLedger = Arc<Mutex<Ledger>>;

/// The ledger all bots of this process write to.
pub static LEDGER: LazyLock<SharedLedger> = LazyLock::new(SharedLedger::default);

pub fn load_ledger(path: &Path) -> usize {
    let Ok(text) = std::fs::read_to_string(path) else { return 0 };
    let ledger = Ledger::from_text(&text);
    let n = ledger.len();
    *LEDGER.lock().unwrap() = ledger;
    n
}

pub fn save_ledger(path: &Path) -> std::io::Result<()> {
    let text = LEDGER.lock().unwrap().to_text();
    if text.is_empty() {
        return Ok(());
    }
    // written whole, then renamed: a save cut short never leaves half a ledger (TODO 34.17)
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_data::Spot;

    fn monster(level: u8, max_hp: u32, ai: &str) -> NpcTemplate {
        NpcTemplate {
            bound: 0.25,
            attack: None,
            matk: None,
            name: String::new(),
            ai: ai.into(),
            level,
            tribe: String::new(),
            func_dialogs: Vec::new(),
            abyss_type: String::new(),
            rating: "NORMAL".into(),
            rank: 1,
            max_hp,
            monster: true, aggro_range: 10, aggro_angle: 240, attack_range: 2,
        }
    }

    fn spots(map_id: u32, at: &[(f32, f32)]) -> Vec<Spot> {
        at.iter().map(|&(x, y)| Spot { map_id, x, y, z: 0.0 }).collect()
    }

    #[test]
    fn spots_to_hunt_at() {
        let mut data = GameData::default();
        // five level-10 monsters close together, a lone one far off, and a pack of aggressive ones
        data.quests.npcs.insert(1, monster(10, 1000, "general"));
        data.quests.npcs.insert(2, monster(10, 1000, "aggressive"));
        data.quests.npcs.insert(3, monster(20, 5000, "general"));
        data.quests.spawns.insert(1, spots(7, &[(10.0, 10.0), (15.0, 10.0), (20.0, 20.0), (30.0, 30.0), (35.0, 5.0), (500.0, 500.0)]));
        data.quests.spawns.insert(2, spots(7, &[(210.0, 210.0), (212.0, 210.0), (214.0, 212.0), (216.0, 214.0)]));
        data.quests.spawns.insert(3, spots(7, &[(10.0, 12.0), (15.0, 12.0), (20.0, 22.0), (30.0, 32.0)]));
        let found = grind_spots(&data, 7, 10, false);
        assert_eq!(found.len(), 2, "{found:?}");
        let (open, pack) = (&found[0], &found[1]);
        assert_eq!((open.npcs.clone(), open.spawns, open.packed), (vec![1], 5, false));
        // 1000 HP × 2.4 × 1.25 on an open map
        assert_eq!(open.xp, 3000.0);
        assert_eq!((pack.npcs.clone(), pack.packed), (vec![2], true));
        // too far above level 10 for the level-20 ones, and nothing on other maps
        assert!(grind_spots(&data, 7, 20, false).iter().all(|s| s.npcs == [3]));
        assert!(grind_spots(&data, 8, 10, false).is_empty());

        let pace = PaceView { dps: 50.0, overhead: 10.0, speed: 6.0 };
        let here = Position { x: 20.0, y: 15.0, z: 0.0, heading: 0 };
        // 1000 / 50 + 10 = 30 s a kill, 600 s: about 20 kills
        let e = open.estimate(&pace, &here).unwrap();
        assert!((e.xp / 3000.0 - 20.0).abs() < 1.0, "{e:?}");
        // the pack counts half, and a spot too far to walk to nothing
        assert!(pack.estimate(&pace, &here).unwrap().per_hour() < e.per_hour() * 0.6);
        assert!(open.estimate(&pace, &Position { x: 5000.0, y: 0.0, z: 0.0, heading: 0 }).is_none());
    }

    /// Times that can't be of whole runs are left out, and unfinished tries cost.
    #[test]
    fn ledger_without_part_runs() {
        // 3514 as recorded by 2026-12-26
        let l = Ledger::from_text("3514 0 53,4,1699,6,6,9,667,975\n7 1 40,50,60,5 lost=600\n8 3  lost=90\n");
        // its kills alone take 50 s and more
        assert_eq!(l.measured(3514, 56.0), Some((975.0, 3)));
        // most are short and the talks say nothing: only what is far below the rest goes
        assert_eq!(l.measured(7, 0.0), Some((50.0, 3)));
        assert_eq!(l.measured(8, 0.0), None);
        assert_eq!(Ledger::from_text(&l.to_text()), l);
        assert_eq!((l.lost[&7], l.lost[&8]), (600, 90));
        // measured many times: about what it takes; never tried: the tries that come to nothing on top
        let mut l = Ledger::default();
        (0..20).for_each(|_| l.done(1, 100));
        assert!((100.0..110.0).contains(&l.cost(1, 0.0, 9.0)));
        assert!((200.0..230.0).contains(&l.cost(2, 0.0, 100.0)));
        // an hour lost on it
        l.lost(1, 3600);
        assert!(l.cost(1, 0.0, 9.0) > 250.0);
        l.done(1, 100);
        assert_eq!(l.lost[&1], 1800);
    }

    #[test]
    fn ledger_medians_and_file() {
        let mut l = Ledger::default();
        l.done(10, 300);
        l.done(10, 100);
        assert_eq!(l.measured(10, 0.0), Some((300.0, 2)));
        l.done(10, 200);
        assert_eq!(l.measured(10, 0.0), Some((200.0, 3)));
        for _ in 0..3 {
            l.gave_up(11);
        }
        assert!(l.hopeless(11) && !l.hopeless(10));
        l.done(11, 50);
        l.done(11, 60);
        assert!(!l.hopeless(11));
        assert_eq!(Ledger::from_text(&l.to_text()), l);
        assert_eq!(Ledger::from_text("junk\n12 x\n"), Ledger::default());
        // given up a hundred times over many runs: capped, and a few finishes clear it
        for _ in 0..100 {
            l.gave_up(13);
        }
        assert!(l.hopeless(13));
        l.done(13, 70);
        l.done(13, 80);
        assert!(l.hopeless(13), "5 give-ups left, 2 runs");
        l.done(13, 90);
        assert!(!l.hopeless(13));
    }

    #[test]
    fn pace() {
        let p = PaceView::prior(10);
        assert_eq!(p.kill_secs(700.0), 35.0);
        assert_eq!(Estimate { xp: 100.0, secs: 60.0 }.per_hour(), 6000.0);
    }
}
