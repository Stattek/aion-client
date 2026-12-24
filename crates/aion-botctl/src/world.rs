//! The World tab: a game map with the bots moving on it, where they died, and who leads.
//!
//! On the game's maps x grows to the south and y to the east, so y goes across the screen and x
//! down. A character cell is 2 by 4 braille dots, which are about square.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aion_botview::{BotSummary, Conn, DeathView, GroupRole, Motion, TerrainView};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::art::{faint, is_lava, is_water, letter, tint, toned, Art};
use crate::http::Snapshot;
use crate::model::{class_label, duration, short};
use crate::places::{self, Place};
use crate::theme::{bar, faint_rgb, mix, panel, pulse, rgb, selected, Side, ACCENT, ASMODIAN, BAD, DIM, ELYOS, GOOD, KEY, KINAH, MEMBER, WARN};
use crate::tracker::{name, What};
use crate::ui::{class_color, hp_color, map_color};
use crate::{App, Hit};

/// How long the ring, the blinking X and the burst last.
const FLASH: Duration = Duration::from_secs(3);
const BURST: Duration = Duration::from_millis(1500);
/// How long another map takes to appear.
const SWEEP: Duration = Duration::from_millis(500);
/// Fighting bots this near each other share a glow, from this many on.
const BRAWL: (f32, usize) = (60.0, 3);
/// A trail goes back this far, with a point per `TRAIL_STEP` meters.
const TRAIL: Duration = Duration::from_secs(25);
const TRAIL_STEP: f32 = 3.0;
/// Farther than this between two updates is a teleport.
const JUMP: f32 = 150.0;
/// Group members this near each other are together.
const TOGETHER: f32 = 100.0;
const ZOOMS: (f32, f32) = (1.0, 16.0);
const FOLLOW_ZOOM: f32 = 4.0;
/// Names stand beside the bots from this zoom on.
const NAMES_ZOOM: f32 = 3.0;
/// Places without a name on the game's own map get theirs from this zoom on.
const SMALL_PLACES_ZOOM: f32 = 2.2;
/// The tour stays this long: with something that happened, with a map, and at least.
const TOUR: (Duration, Duration, Duration) = (Duration::from_secs(8), Duration::from_secs(10), Duration::from_secs(4));
/// Reshanta changes the layer shown by itself only when the reason has held this long.
const LAYER_WAIT: Duration = Duration::from_secs(3);
/// The map list and the leaders have room from these widths on.
const LIST_FROM: u16 = 76;
const SIDE_FROM: u16 = 118;
const TRAILS_FROM: u16 = 40;
/// The overview shows from this zoom on, on maps at least this wide and high.
const OVERVIEW: (f32, u16, u16) = (1.2, 60, 20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Region {
    Elysea,
    Asmodae,
    Reshanta,
    Balaurea,
    Other,
}

impl Region {
    /// By the server's `world_type`.
    fn of(map_type: &str) -> Self {
        match map_type {
            "ELYSEA" => Region::Elysea,
            "ASMODAE" => Region::Asmodae,
            "ABYSS" => Region::Reshanta,
            "BALAUREA" => Region::Balaurea,
            _ => Region::Other,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Region::Elysea => "Elysea",
            Region::Asmodae => "Asmodae",
            Region::Reshanta => "Reshanta",
            Region::Balaurea => "Balaurea",
            Region::Other => "Other",
        }
    }

    fn color(self) -> Color {
        let map_type = match self {
            Region::Elysea => "ELYSEA",
            Region::Asmodae => "ASMODAE",
            Region::Reshanta => "ABYSS",
            Region::Balaurea => "BALAUREA",
            Region::Other => "",
        };
        map_color(map_type).unwrap_or(Color::Indexed(250))
    }
}

/// The open world, always in the list: id, name and size in meters (`world_maps.xml`).
const MAPS: [(Region, u32, &str, f32); 28] = [
    (Region::Elysea, 110010000, "Sanctum", 3072.0),
    (Region::Elysea, 110020000, "Cloister of Kaisinel", 3072.0),
    (Region::Elysea, 110070000, "Kaisinel Academy", 1024.0),
    (Region::Elysea, 210010000, "Poeta", 3072.0),
    (Region::Elysea, 210020000, "Eltnen", 3072.0),
    (Region::Elysea, 210030000, "Verteron", 3072.0),
    (Region::Elysea, 210040000, "Heiron", 3072.0),
    (Region::Elysea, 210060000, "Theobomos", 3072.0),
    (Region::Elysea, 700010000, "Oriel", 3072.0),
    (Region::Asmodae, 120010000, "Pandaemonium", 3072.0),
    (Region::Asmodae, 120020000, "Convent of Marchutan", 3072.0),
    (Region::Asmodae, 120080000, "Marchutan Priory", 1024.0),
    (Region::Asmodae, 220010000, "Ishalgen", 3072.0),
    (Region::Asmodae, 220020000, "Morheim", 3072.0),
    (Region::Asmodae, 220030000, "Altgard", 3072.0),
    (Region::Asmodae, 220040000, "Beluslan", 3072.0),
    (Region::Asmodae, 220050000, "Brusthonin", 3072.0),
    (Region::Asmodae, 710010000, "Pernon", 3072.0),
    (Region::Reshanta, 400010000, "Reshanta", 4096.0),
    (Region::Balaurea, 210050000, "Inggison", 3072.0),
    (Region::Balaurea, 210070000, "Cygnea", 3072.0),
    (Region::Balaurea, 210090000, "Idian Depths (Ely)", 1536.0),
    (Region::Balaurea, 220070000, "Gelkmaros", 3072.0),
    (Region::Balaurea, 220080000, "Enshar", 3072.0),
    (Region::Balaurea, 220100000, "Idian Depths (Asm)", 1536.0),
    (Region::Balaurea, 600010000, "Silentera Canyon", 1536.0),
    (Region::Balaurea, 600090000, "Kaldor", 1536.0),
    (Region::Balaurea, 600100000, "Levinshor", 2048.0),
];

/// The one map with places above each other.
const RESHANTA: u32 = 400010000;

/// A layer of Reshanta.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Layer {
    Lower,
    Core,
    Upper,
}

impl Layer {
    const ALL: [Layer; 3] = [Layer::Lower, Layer::Core, Layer::Upper];

    /// The layer of a place, the nearest one for a flight between two. By the server's spawns the
    /// lower one ends at 1800 m, the upper one starts at 2500 m (2800 m above the core), and the
    /// core lies at 2200 to 2550 m, up to 360 m around the middle.
    fn of(x: f32, y: f32, z: f32) -> Self {
        if distance([x, y], [2136.0, 1931.0]) < 620.0 {
            match z {
                z if z < 1950.0 => Layer::Lower,
                z if z < 2650.0 => Layer::Core,
                _ => Layer::Upper,
            }
        } else if z < 2150.0 {
            Layer::Lower
        } else {
            Layer::Upper
        }
    }

    fn title(self) -> &'static str {
        match self {
            Layer::Lower => "Lower",
            Layer::Core => "Core",
            Layer::Upper => "Upper",
        }
    }

    /// As `map-names.json` has it.
    fn key(self) -> &'static str {
        match self {
            Layer::Lower => "lower",
            Layer::Core => "core",
            Layer::Upper => "upper",
        }
    }

    /// The name of its picture.
    fn file(self) -> &'static str {
        match self {
            Layer::Lower => "400010000-lower",
            Layer::Core => "400010000-core",
            Layer::Upper => "400010000-upper",
        }
    }
}

/// Where a bot is, if on a map with layers.
fn layer_of(b: &BotSummary) -> Option<Layer> {
    (b.map_id == RESHANTA).then(|| Layer::of(b.x, b.y, b.z))
}

fn layer_of_death(d: &DeathView) -> Option<Layer> {
    (d.map_id == RESHANTA).then(|| Layer::of(d.x, d.y, d.z))
}

/// A map in the list.
#[derive(Debug, Clone, PartialEq)]
struct MapRow {
    region: Region,
    id: u32,
    name: String,
    bots: usize,
}

fn on_map(b: &BotSummary, map: u32) -> bool {
    b.conn == Conn::InWorld && b.map_id == map
}

/// The maps by region, then by name, with how many of `bots` are there. Maps outside `MAPS`
/// (instances, Panesterra) only while a bot is there, or while one is shown.
fn map_list(bots: &[BotSummary], shown: Option<u32>) -> Vec<MapRow> {
    let mut list: Vec<MapRow> = MAPS.iter().map(|&(region, id, name, _)| MapRow { region, id, name: name.into(), bots: 0 }).collect();
    for b in bots.iter().filter(|b| b.conn == Conn::InWorld && b.map_id != 0) {
        match list.iter_mut().find(|m| m.id == b.map_id) {
            Some(m) => m.bots += 1,
            None => list.push(MapRow { region: Region::of(&b.map_type), id: b.map_id, name: if b.map_name.is_empty() { b.map_id.to_string() } else { b.map_name.clone() }, bots: 1 }),
        }
    }
    if let Some(id) = shown.filter(|id| list.iter().all(|m| m.id != *id)) {
        list.push(MapRow { region: Region::Other, id, name: id.to_string(), bots: 0 });
    }
    list.sort_by(|a, b| a.region.cmp(&b.region).then_with(|| a.name.cmp(&b.name)).then(a.id.cmp(&b.id)));
    list
}

/// A `TerrainView` that holds together.
#[derive(Debug, Clone)]
pub struct Terrain(TerrainView);

impl Terrain {
    pub fn new(t: TerrainView) -> Option<Self> {
        let sound = t.cell > 0.0 && t.rows > 0 && t.cols > 0 && t.heights.is_ascii() && t.heights.len() as u64 == t.rows as u64 * t.cols as u64;
        sound.then_some(Self(t))
    }

    /// The ground's height at a place, 0 (lowest) to 1.
    fn height(&self, x: f32, y: f32) -> Option<f32> {
        let t = &self.0;
        let (r, c) = ((x - t.origin[0]) / t.cell, (y - t.origin[1]) / t.cell);
        if r < 0.0 || c < 0.0 || r >= t.rows as f32 || c >= t.cols as f32 {
            return None;
        }
        let h = t.heights.as_bytes()[r as usize * t.cols as usize + c as usize];
        (h != b' ').then(|| h.saturating_sub(b'a') as f32 / (TerrainView::TOP - b'a') as f32)
    }
}

/// A death, with when it was in this viewer's time.
#[derive(Debug, Clone)]
pub struct Fallen {
    pub d: DeathView,
    pub at: Instant,
    /// When it came in, if it had just happened: the flash counts from here.
    pub fresh: Option<Instant>,
}

impl Fallen {
    /// `ago` seconds before `now`.
    pub fn new(d: DeathView, ago: f64, now: Instant) -> Self {
        let ago = ago.max(0.0);
        let at = Duration::try_from_secs_f64(ago).ok().and_then(|a| now.checked_sub(a)).unwrap_or(now);
        Self { d, at, fresh: (ago < 5.0).then_some(now) }
    }

    /// Seconds since it came in, while the flash lasts.
    fn flash(&self, now: Instant) -> Option<f32> {
        self.fresh.map(|t| now.duration_since(t)).filter(|t| *t < FLASH).map(|t| t.as_secs_f32())
    }
}

/// Where a bot was and is, to move it smoothly from one update to the next.
#[derive(Debug)]
struct Spot {
    map: u32,
    from: [f32; 2],
    to: [f32; 2],
    at: Instant,
    /// Seconds between the last two updates.
    every: f32,
    trail: VecDeque<(Instant, [f32; 2])>,
}

impl Spot {
    fn shown(&self, now: Instant) -> [f32; 2] {
        let t = (now.duration_since(self.at).as_secs_f32() / self.every).clamp(0.0, 1.0);
        [0, 1].map(|i| self.from[i] + (self.to[i] - self.from[i]) * t)
    }
}

/// What part of a map is in sight: its middle, and meters per dot.
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    map: u32,
    middle: [f32; 2],
    scale: f32,
}

#[derive(Debug, Default)]
pub struct World {
    /// The map shown (`None`: the busiest, once there is one).
    pub map: Option<u32>,
    pub zoom: f32,
    /// What zooming in goes to (`None`: the land's middle).
    middle: Option<[f32; 2]>,
    pub follow: bool,
    pub tour: bool,
    tour_since: Option<Instant>,
    tour_until: Option<Instant>,
    tour_event: Option<Instant>,
    pub hide_deaths: bool,
    pub hide_places: bool,
    /// Where the view is going.
    target: Option<[f32; 2]>,
    /// The mouse holds the map: where, and what was in the middle then.
    held: Option<(u16, u16, [f32; 2])>,
    /// What is behind the bots, and since when if it just changed.
    behind: Option<(u32, Option<Layer>, bool)>,
    behind_since: Option<Instant>,
    /// The navmesh behind the bots instead of the game's map.
    pub navmesh: bool,
    /// Where the pictures of the maps are, and those looked for so far.
    pub art_dir: PathBuf,
    art: HashMap<(u32, Option<Layer>), Option<Arc<Art>>>,
    /// Reshanta's layer chosen with `z` (`None`: by itself), the one shown, and one it would rather
    /// show, since when.
    pinned: Option<Layer>,
    layer: Option<Layer>,
    layer_next: Option<(Layer, Instant)>,
    /// The bot and the X selected when the layer was last chosen.
    layer_for: (Option<u32>, Option<usize>),
    /// Where the tour has something to show.
    tour_layer: Option<Layer>,
    /// The death whose X is selected.
    pub marker: Option<usize>,
    view: Option<View>,
    drawn: Option<Instant>,
    /// Where the map was drawn.
    area: Rect,
    spots: HashMap<u32, Spot>,
    /// By board and bot: the place, and since when if it went up.
    ranks: HashMap<(usize, u32), (usize, Option<Instant>)>,
    ranked: usize,
}

impl World {
    /// Takes in where the bots are now.
    pub fn see(&mut self, bots: &[BotSummary], now: Instant) {
        let here: HashSet<u32> = bots.iter().filter(|b| b.conn == Conn::InWorld && b.map_id != 0).map(|b| b.index).collect();
        self.spots.retain(|i, _| here.contains(i));
        for b in bots.iter().filter(|b| here.contains(&b.index)) {
            let to = [b.x, b.y];
            let s = self.spots.entry(b.index).or_insert_with(|| Spot { map: b.map_id, from: to, to, at: now, every: 1.0, trail: VecDeque::new() });
            let shown = s.shown(now);
            if s.map != b.map_id || distance(s.to, to) > JUMP {
                (s.map, s.from) = (b.map_id, to);
                s.trail.clear();
            } else {
                s.from = shown;
            }
            s.every = now.duration_since(s.at).as_secs_f32().clamp(0.2, 2.0);
            (s.to, s.at) = (to, now);
            if s.trail.back().is_none_or(|(_, p)| distance(*p, to) >= TRAIL_STEP) {
                s.trail.push_back((now, to));
            }
            while s.trail.front().is_some_and(|(t, _)| now.duration_since(*t) > TRAIL) {
                s.trail.pop_front();
            }
        }
    }

    fn go(&mut self, map: u32) {
        if self.map != Some(map) {
            (self.map, self.zoom, self.middle, self.marker) = (Some(map), ZOOMS.0, None, None);
        }
    }

    /// Something was chosen by hand: the tour and following end.
    fn by_hand(&mut self) {
        (self.tour, self.follow) = (false, false);
    }

    fn zoom_by(&mut self, factor: f32, around: Option<[f32; 2]>) {
        let to = (self.zoom.max(ZOOMS.0) * factor).clamp(ZOOMS.0, ZOOMS.1);
        if let (Some(p), Some(v)) = (around, self.view) {
            // (what is at `p` stays where it is on the screen)
            let by = self.zoom.max(ZOOMS.0) / to;
            let middle = self.middle.unwrap_or(v.middle);
            self.middle = Some([0, 1].map(|i| p[i] + (middle[i] - p[i]) * by));
        }
        self.zoom = to;
        if to == ZOOMS.0 {
            self.middle = None;
        }
    }

    /// Moves a zoomed map: to `middle`, by hand.
    fn move_to(&mut self, middle: [f32; 2]) {
        if self.zoom > ZOOMS.0 {
            self.by_hand();
            self.middle = Some(middle);
        }
    }

    /// The left button went down on the map.
    pub fn hold(&mut self, column: u16, row: u16) {
        self.held = self.target.map(|m| (column, row, m));
    }

    pub fn let_go(&mut self) {
        self.held = None;
    }

    /// The mouse moved with the button down: the map comes along.
    pub fn drag(&mut self, column: u16, row: u16) {
        if let (Some((c, r, from)), Some(v)) = (self.held, self.view) {
            self.move_to([from[0] - (row as f32 - r as f32) * 4.0 * v.scale, from[1] - (column as f32 - c as f32) * 2.0 * v.scale]);
        }
    }

    /// Whether one layer shows at a time. The navmesh only has the highest ground: there, all do.
    fn layered(&self) -> bool {
        self.map == Some(RESHANTA) && !self.navmesh
    }

    /// The place on the map under a character cell.
    fn place(&self, column: u16, row: u16) -> Option<[f32; 2]> {
        let v = self.view?;
        let a = self.area;
        let across = (column as f32 - a.x as f32 + 0.5) * 2.0 - a.width as f32;
        let down = (row as f32 - a.y as f32 + 0.5) * 4.0 - a.height as f32 * 2.0;
        Some([v.middle[0] + down * v.scale, v.middle[1] + across * v.scale])
    }
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

impl App {
    /// The deaths known: the run's from aion-bot, else (an older one) those seen since this view
    /// started.
    pub fn fallen<'a>(&'a self, snap: &'a Snapshot) -> &'a [Fallen] {
        snap.deaths.as_deref().unwrap_or(&self.tracker.fallen)
    }

    /// Selects a bot on the World tab and shows its map.
    pub fn show_on_map(&mut self, index: u32, snap: &Snapshot) {
        self.selected = Some(index);
        self.world.marker = None;
        if let Some(b) = snap.bots.iter().find(|b| b.index == index && b.conn == Conn::InWorld && b.map_id != 0) {
            self.world.go(b.map_id);
        }
    }

    pub fn show_map(&mut self, map: u32) {
        self.world.by_hand();
        self.world.go(map);
    }

    pub fn zoom_at(&mut self, by: isize, column: u16, row: u16) {
        self.world.tour = false;
        let around = self.world.place(column, row).filter(|_| !self.world.follow);
        self.world.zoom_by(if by < 0 { 1.3 } else { 1.0 / 1.3 }, around);
    }

    pub fn select_marker(&mut self, death: usize) {
        self.world.by_hand();
        self.world.marker = Some(death);
    }

    /// Lets go of the selected X, else of the selected bot; false when there is neither. The view
    /// stays where it is.
    pub fn unselect(&mut self) -> bool {
        if self.world.marker.take().is_some() {
            return true;
        }
        self.world.follow = false;
        self.selected.take().is_some()
    }

    /// Moves the selection among the bots on the map shown.
    pub fn move_on_map(&mut self, rows: &[BotSummary], by: isize) {
        let here: Vec<u32> = rows.iter().filter(|b| self.world.map.is_some_and(|m| on_map(b, m))).map(|b| b.index).collect();
        if here.is_empty() {
            return;
        }
        let to = match self.selected.and_then(|s| here.iter().position(|i| *i == s)) {
            Some(at) => (at as isize).saturating_add(by).clamp(0, here.len() as isize - 1) as usize,
            None => 0,
        };
        self.selected = Some(here[to]);
        self.world.marker = None;
    }

    /// Handles the World tab's own keys; false for any other.
    pub fn world_key(&mut self, key: char, rows: &[BotSummary], snap: &Snapshot) -> bool {
        match key {
            ']' | '[' | '}' | '{' => {
                let list: Vec<MapRow> = map_list(rows, self.world.map).into_iter().filter(|m| matches!(key, ']' | '[') || m.bots > 0 || Some(m.id) == self.world.map).collect();
                let at = list.iter().position(|m| Some(m.id) == self.world.map);
                let step = if matches!(key, ']' | '}') { 1 } else { list.len().max(1) - 1 };
                if let Some(m) = list.get(at.map_or(0, |i| (i + step) % list.len())) {
                    self.show_map(m.id);
                }
            }
            '+' | '=' | '-' => {
                self.world.tour = false;
                let w = &self.world;
                let marked = w.marker.and_then(|m| self.fallen(snap).get(m)).map(|f| [f.d.x, f.d.y]);
                let bot = self.selected.and_then(|i| w.spots.get(&i)).filter(|s| Some(s.map) == w.map).map(|s| s.to);
                if key != '-' && w.zoom <= ZOOMS.0 {
                    self.world.middle = marked.or(bot);
                }
                self.world.zoom_by(if key == '-' { 1.0 / 1.5 } else { 1.5 }, None);
            }
            '0' => {
                self.world.by_hand();
                (self.world.zoom, self.world.middle) = (ZOOMS.0, None);
            }
            'b' => self.world.navmesh = !self.world.navmesh,
            'H' | 'J' | 'K' | 'L' => {
                let w = &mut self.world;
                if let (Some([x, y]), Some(v)) = (w.target, w.view) {
                    // (a quarter of what is in sight)
                    let (down, across) = (w.area.height as f32 * v.scale, w.area.width as f32 * v.scale / 2.0);
                    w.move_to(match key {
                        'H' => [x, y - across],
                        'L' => [x, y + across],
                        'K' => [x - down, y],
                        _ => [x + down, y],
                    });
                }
            }
            'p' => self.world.hide_places = !self.world.hide_places,
            'z' if self.world.layered() => {
                self.world.by_hand();
                let at = self.world.pinned.map_or(0, |l| l as usize + 1);
                self.world.pinned = Layer::ALL.get(at).copied();
                (self.world.zoom, self.world.middle, self.world.layer_next) = (ZOOMS.0, None, None);
                if self.world.pinned.is_none() {
                    self.world.layer = None;
                }
            }
            'f' => {
                self.world.tour = false;
                self.world.pinned = None;
                self.world.follow = !self.world.follow && self.selected.is_some();
                self.world.marker = None;
                if self.world.follow && self.world.zoom < FOLLOW_ZOOM {
                    self.world.zoom = FOLLOW_ZOOM;
                }
            }
            'a' => {
                self.world.follow = false;
                self.world.pinned = None;
                self.world.tour = !self.world.tour;
                (self.world.tour_since, self.world.tour_until, self.world.tour_event) = (None, None, None);
            }
            'x' => {
                self.world.hide_deaths = !self.world.hide_deaths;
                self.world.marker = None;
            }
            'n' | 'N' => {
                self.world.hide_deaths = false;
                let shown: HashSet<u32> = rows.iter().map(|b| b.index).collect();
                let all = self.fallen(snap);
                // (one per X; the latest first)
                let mut heads: Vec<usize> = clusters(all, self.world.map, &shown, self.world.view.map_or(20.0, |v| v.scale), self.world.layered()).iter().filter_map(|c| c.last().copied()).collect();
                heads.sort_unstable_by(|a, b| b.cmp(a));
                if heads.is_empty() {
                    return true;
                }
                let at = self.world.marker.and_then(|m| heads.iter().position(|h| *h == m));
                let to = match (at, key) {
                    (None, _) => 0,
                    (Some(i), 'n') => (i + 1) % heads.len(),
                    (Some(i), _) => (i + heads.len() - 1) % heads.len(),
                };
                self.select_marker(heads[to]);
                if self.world.zoom > ZOOMS.0 {
                    self.world.middle = self.fallen(snap).get(heads[to]).map(|f| [f.d.x, f.d.y]);
                }
            }
            _ => return false,
        }
        true
    }

    /// The tour's next stop: where something just happened, else the next map with bots.
    fn tour_step(&mut self, rows: &[BotSummary], snap: &Snapshot, now: Instant) {
        let waited = self.world.tour_since.is_none_or(|t| now.duration_since(t) >= TOUR.2);
        let died = self.fallen(snap).iter().rev().take(20).filter(|f| rows.iter().any(|b| b.index == f.d.index)).find_map(|f| Some((f.fresh?, f.d.map_id, [f.d.x, f.d.y], layer_of_death(&f.d))));
        let rose = self.tracker.events.iter().rev().take(50).filter(|e| matches!(e.what, What::Level(_)) && rows.iter().any(|b| b.index == e.index)).find_map(|e| {
            let s = self.world.spots.get(&e.index)?;
            Some((e.at, s.map, s.to, rows.iter().find(|b| b.index == e.index).and_then(layer_of)))
        });
        let latest = [died, rose].into_iter().flatten().max_by_key(|(t, ..)| *t);
        let w = &mut self.world;
        if let Some((at, map, place, layer)) = latest.filter(|(t, ..)| waited && now.duration_since(*t) < TOUR.2 && w.tour_event.is_none_or(|e| *t > e)) {
            w.go(map);
            (w.zoom, w.middle) = (FOLLOW_ZOOM, Some(place));
            (w.tour_layer, w.layer, w.pinned) = (layer, layer, None);
            (w.tour_event, w.tour_since, w.tour_until) = (Some(at), Some(now), Some(now + TOUR.0));
        } else if w.tour_until.is_none_or(|t| now >= t) {
            let list: Vec<u32> = map_list(rows, None).into_iter().filter(|m| m.bots > 0).map(|m| m.id).collect();
            let at = list.iter().position(|m| Some(*m) == w.map).map_or(0, |i| i + 1);
            if !list.is_empty() {
                w.go(list[at % list.len()]);
            }
            (w.zoom, w.middle, w.tour_layer) = (ZOOMS.0, None, None);
            (w.tour_since, w.tour_until) = (Some(now), Some(now + TOUR.1));
        }
    }

    /// Which layer of Reshanta to show: the pinned one, else where the tour, the selected X or the
    /// selected bot is, else the one with the most bots.
    fn choose_layer(&mut self, rows: &[BotSummary], snap: &Snapshot, now: Instant) {
        let marked = self.world.marker.and_then(|m| self.fallen(snap).get(m)).and_then(|f| layer_of_death(&f.d));
        let bot = self.selected.and_then(|i| rows.iter().find(|b| b.index == i && on_map(b, RESHANTA))).and_then(layer_of);
        let chosen = marked.or(bot);
        let mut counts = [0; 3];
        rows.iter().filter(|b| on_map(b, RESHANTA)).filter_map(layer_of).for_each(|l| counts[l as usize] += 1);
        let w = &mut self.world;
        let selection = (self.selected, w.marker);
        if std::mem::replace(&mut w.layer_for, selection) != selection && chosen.is_some() && !w.tour {
            // newly selected: there at once
            (w.pinned, w.layer) = (None, chosen);
        }
        if w.pinned.is_some() {
            (w.layer, w.layer_next) = (w.pinned, None);
            return;
        }
        // (a tie changes nothing)
        let most = *counts.iter().max().unwrap_or(&0);
        let busiest = w.layer.filter(|l| counts[*l as usize] == most).or(Layer::ALL.into_iter().find(|l| counts[*l as usize] == most));
        let Some(to) = w.tour_layer.filter(|_| w.tour).or(chosen).or(busiest) else { return };
        if w.layer.is_none_or(|l| l == to) {
            (w.layer, w.layer_next) = (Some(to), None);
            return;
        }
        match w.layer_next {
            Some((l, since)) if l == to => {
                if now.duration_since(since) >= LAYER_WAIT {
                    (w.layer, w.layer_next) = (Some(to), None);
                }
            }
            _ => w.layer_next = Some((to, now)),
        }
    }
}

/// The deaths on `map` of the bots `shown`, put together where their X would touch at `scale`
/// meters per dot (those of one layer only, if `layered`). Each in the order they happened; the first one places the X.
fn clusters(all: &[Fallen], map: Option<u32>, shown: &HashSet<u32>, scale: f32, layered: bool) -> Vec<Vec<usize>> {
    let mut found: Vec<Vec<usize>> = Vec::new();
    for (i, f) in all.iter().enumerate().filter(|(_, f)| Some(f.d.map_id) == map && shown.contains(&f.d.index)) {
        let near = found.iter_mut().find(|c| {
            let first = &all[c[0]].d;
            // (three cells across, one down)
            (first.y - f.d.y).abs() < 6.0 * scale && (first.x - f.d.x).abs() < 5.0 * scale && (!layered || layer_of_death(first) == layer_of_death(&f.d))
        });
        match near {
            Some(c) => c.push(i),
            None => found.push(vec![i]),
        }
    }
    found
}

/// The dots of the map: a color per character cell, the topmost layer's.
struct Canvas {
    area: Rect,
    cells: Vec<(u8, u8, Color)>,
    /// Behind the dots.
    ground: Vec<Option<[u8; 3]>>,
    /// The game's map, where there are no dots.
    art: Vec<Option<(char, Color)>>,
    /// The names of places: over the lines and trails, under the bots.
    names: Vec<(Rect, String, Color)>,
    /// Which cells are water, for its shimmer.
    water: Vec<bool>,
    /// And lava, for its glow.
    lava: Vec<bool>,
    view: View,
}

/// The ring around the selected bot, in dots: wide enough to share no character with the bot in its
/// middle, wherever in its character that is.
const HALO: f32 = 6.6;

/// The game's map fades out over this part of its size.
const EDGE: f32 = 0.035;

const LAND: u8 = 1;
/// Bots on other layers.
const FAR: u8 = 2;
const PATH: u8 = 3;
const LINK: u8 = 4;
/// Around the bots: sparks, and the selected one's rings.
const SPARK: u8 = 5;
const BOT: u8 = 6;
/// The selected bot too.
const RING: u8 = 7;

impl Canvas {
    fn new(area: Rect, view: View) -> Self {
        let n = area.width as usize * area.height as usize;
        Self { area, cells: vec![(0, 0, Color::Reset); n], ground: vec![None; n], art: vec![None; n], names: Vec::new(), water: vec![false; n], lava: vec![false; n], view }
    }

    /// The dot (across, down) of a place.
    fn dot(&self, p: [f32; 2]) -> (f32, f32) {
        ((p[1] - self.view.middle[1]) / self.view.scale + self.area.width as f32, (p[0] - self.view.middle[0]) / self.view.scale + self.area.height as f32 * 2.0)
    }

    /// The character cell of a place, if it is in sight.
    fn cell(&self, p: [f32; 2]) -> Option<(u16, u16)> {
        let (x, y) = self.dot(p);
        let inside = x >= 0.0 && y >= 0.0 && x < self.area.width as f32 * 2.0 && y < self.area.height as f32 * 4.0;
        inside.then(|| (self.area.x + x as u16 / 2, self.area.y + y as u16 / 4))
    }

    fn set(&mut self, x: f32, y: f32, layer: u8, color: Color) {
        const BITS: [[u8; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
        if !(x >= 0.0 && y >= 0.0 && x < self.area.width as f32 * 2.0 && y < self.area.height as f32 * 4.0) {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        let cell = &mut self.cells[y / 4 * self.area.width as usize + x / 2];
        if layer < cell.0 {
            return;
        }
        if layer > cell.0 {
            cell.1 = 0;
        }
        *cell = (layer, cell.1 | BITS[y % 4][x % 2], color);
    }

    /// A line, a dot every `gap`.
    fn line(&mut self, a: [f32; 2], b: [f32; 2], gap: f32, layer: u8, color: Color) {
        let ((ax, ay), (bx, by)) = (self.dot(a), self.dot(b));
        // (at most what a screen can show, wherever the ends are)
        let steps = ((bx - ax).hypot(by - ay) / gap).ceil().clamp(1.0, 2000.0);
        for i in 0..=steps as u32 {
            let t = i as f32 / steps;
            self.set(ax + (bx - ax) * t, ay + (by - ay) * t, layer, color);
        }
    }

    fn ring(&mut self, at: [f32; 2], radius: f32, layer: u8, color: Color) {
        let (x, y) = self.dot(at);
        let n = (radius * 7.0).ceil().max(6.0) as u32;
        for i in 0..n {
            let (s, c) = (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos();
            self.set(x + radius * c, y + radius * s, layer, color);
        }
    }

    /// The selected bot: the shape of the others, twice the size. A square, or a diamond when flying.
    fn big_bot(&mut self, at: [f32; 2], flying: bool, color: Color) {
        let (x, y) = self.dot(at);
        // (whole dots first: rounded one by one they can come out lopsided)
        let from = if flying { 2.0 } else { 1.5 };
        let (left, top) = ((x - from).floor() + 0.5, (y - from).floor() + 0.5);
        for (i, j) in (0..25i32).map(|i| (i % 5, i / 5)) {
            if if flying { (i - 2).abs() + (j - 2).abs() == 2 } else { i < 4 && j < 4 } {
                self.set(left + i as f32, top + j as f32, RING, color);
            }
        }
    }

    /// The land: shaded by height, lit from the north-west; its rims in dots.
    fn land(&mut self, t: &Terrain) {
        let (w, h) = (self.area.width as usize, self.area.height as usize);
        let v = self.view;
        let left = v.middle[1] - w as f32 * v.scale;
        let top = v.middle[0] - h as f32 * 2.0 * v.scale;
        let at = |dx: f32, dy: f32| t.height(top + (dy + 0.5) * v.scale, left + (dx + 0.5) * v.scale);
        for row in 0..h {
            for col in 0..w {
                let (x0, y0) = (col as f32 * 2.0, row as f32 * 4.0);
                let (mut n, mut sum) = (0, 0.0);
                for (dx, dy) in (0..8).map(|i| ((i % 2) as f32, (i / 2) as f32)) {
                    if let Some(h) = at(x0 + dx, y0 + dy) {
                        n += 1;
                        sum += h;
                    }
                }
                if n == 0 {
                    continue;
                }
                let height = sum / n as f32;
                let light = at(x0 - 2.0, y0 - 4.0).map_or(0.0, |before| ((height - before) * 2.2).clamp(-0.3, 0.3));
                let shade = mix([24, 28, 38], [78, 84, 100], height * 0.8 + 0.1 + light);
                if n >= 6 {
                    self.ground[row * w + col] = Some(shade);
                } else {
                    for (dx, dy) in (0..8).map(|i| ((i % 2) as f32, (i / 2) as f32)) {
                        if at(x0 + dx, y0 + dy).is_some() {
                            self.set(x0 + dx, y0 + dy, LAND, rgb(mix(shade, [96, 104, 124], 0.35)));
                        }
                    }
                }
            }
        }
    }

    /// The game's map in faint characters of its own colors, darker still behind them. It fades out
    /// towards its edges.
    fn picture(&mut self, a: &Art) {
        let (w, h) = (self.area.width as usize, self.area.height as usize);
        let s = self.view.scale;
        let (left, top) = (self.view.middle[1] - w as f32 * s, self.view.middle[0] - h as f32 * 2.0 * s);
        let size = a.size();
        for i in 0..w * h {
            let corner = [top + (i / w) as f32 * 4.0 * s, left + (i % w) as f32 * 2.0 * s];
            let Some((light, color)) = a.at(corner, [4.0 * s, 2.0 * s]) else { continue };
            let edge = [0, 1].map(|k| {
                let at = (corner[k] + [2.0, 1.0][k] * s - a.origin[k]) / size[k];
                (at.min(1.0 - at) / EDGE).clamp(0.0, 1.0)
            });
            let edge = edge[0].min(edge[1]);
            let light = light * edge;
            self.art[i] = Some((letter(light), faint_rgb(faint(light, color))));
            self.ground[i] = tint(light, color).filter(|_| edge > 0.1).map(|t| t.map(|v| (v as f32 * (edge * 2.0).min(1.0)) as u8));
            self.water[i] = is_water(color);
            self.lava[i] = is_lava(self.view.map, corner, color);
        }
    }

    /// The names of places, the biggest first; each only where it stays clear of the others. `a`:
    /// the picture they take their color from.
    fn places(&mut self, places: &[Place], layer: Option<Layer>, small: bool, a: Option<&Art>) {
        let (w, h) = (self.area.width as i32, self.area.height as i32);
        // (whether two collide must not depend on what is in sight, or names come and go on the way)
        let mut taken: Vec<(i32, i32, i32)> = Vec::new();
        for rank in 1..=if small { 2 } else { 1 } {
            for p in places.iter().filter(|p| p.rank == rank && p.layer.as_deref() == layer.map(Layer::key).or(p.layer.as_deref())) {
                let (x, y) = self.dot(p.at);
                let wide = p.name.chars().count() as i32;
                let (col, row) = ((x / 2.0).floor() as i32 - wide / 2, (y / 4.0).floor() as i32);
                let free = |r: i32| !taken.iter().any(|(c, t, n)| (t - r).abs() < 2 && col < c + n + 3 && *c < col + wide + 3);
                let Some(row) = [row, row + 1, row - 1].into_iter().find(|r| free(*r)) else { continue };
                taken.push((col, row, wide));
                if row < 0 || row >= h || col + wide / 2 < 0 || col + wide / 2 >= w || wide > w {
                    continue;
                }
                let col = col.clamp(0, w - wide);
                let at = Rect::new(self.area.x + col as u16, self.area.y + row as u16, wide as u16, 1);
                if self.names.iter().any(|(r, ..)| r.intersects(at)) {
                    continue; // (pushed in from the side)
                }
                let around = a.and_then(|a| a.at([p.at[0] - 40.0, p.at[1] - 80.0], [80.0, 160.0])).map_or([150, 156, 172], |(_, c)| c);
                self.names.push((at, p.name.clone(), rgb(toned(if rank == 1 { 158.0 } else { 134.0 }, around))));
            }
        }
    }

    /// Writes the names that stay clear of `taken`. The bots on them stay in sight.
    fn write_names(&self, buf: &mut Buffer, taken: &[Rect]) {
        for (at, name, ink) in &self.names {
            // (with a space on both sides, so that it doesn't run into the map's characters)
            let around = Rect { x: at.x.saturating_sub(1), width: at.width + 2, ..*at }.intersection(self.area);
            if taken.iter().any(|t| t.intersects(around)) {
                continue;
            }
            let from = at.x as i32 - around.x as i32;
            for (i, x) in (around.x..around.right()).enumerate() {
                let cell = (at.y - self.area.y) as usize * self.area.width as usize + (x - self.area.x) as usize;
                if self.cells[cell].0 < BOT {
                    let l = usize::try_from(i as i32 - from).ok().and_then(|i| name.chars().nth(i)).unwrap_or(' ');
                    buf[(x, at.y)].set_char(l).set_fg(*ink);
                }
            }
        }
    }

    /// Slow waves of light over the water, `t` seconds in. Reshanta has the same blue all over, but no
    /// sea: there it is aether, violet and twinkling.
    fn shimmer(&mut self, t: f32) {
        let (light, crest) = if self.view.map == RESHANTA { ([165, 135, 225], '*') } else { ([120, 170, 200], '~') };
        let w = self.area.width as usize;
        for i in (0..self.water.len()).filter(|i| self.water[*i]) {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let wave = (x * 0.45 + y * 0.9 - t * 1.1).sin() + (x * 0.21 - y * 0.7 + t * 0.7).sin();
            if wave > 1.0 {
                self.ground[i] = self.ground[i].map(|g| mix(g, light, (wave - 1.0) * 0.16));
                if wave > 1.55 {
                    if let Some((l, _)) = &mut self.art[i] {
                        *l = crest;
                    }
                }
            }
        }
    }

    /// Lava smoulders: patches of it swell and fade, slower than the water's waves.
    fn smoulder(&mut self, t: f32) {
        let w = self.area.width as usize;
        for i in (0..self.lava.len()).filter(|i| self.lava[*i]) {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let heat = (x * 0.31 + y * 0.5 + t * 0.5).sin() + (x * 0.17 - y * 0.83 - t * 0.37).sin() + (x * 0.53 + y * 0.29 - t * 0.8).sin();
            let heat = ((heat + 0.6) / 3.0).clamp(0.0, 1.0);
            self.ground[i] = self.ground[i].map(|g| mix(g, [235, 80, 15], heat * 0.3));
            if heat > 0.35 {
                if let Some((l, c)) = &mut self.art[i] {
                    *c = faint_rgb(mix([120, 50, 20], [215, 110, 35], heat));
                    if heat > 0.7 {
                        *l = '~';
                    }
                }
            }
        }
    }

    /// Uncovers the land from its north-west corner, `t` (0 to 1) of the way, behind a bright rim.
    fn sweep(&mut self, t: f32) {
        let (w, h) = (self.area.width as usize, self.area.height as usize);
        let ahead = |x: usize, y: usize| (x as f32 / w as f32 + y as f32 / h as f32) / 2.0 - t * 1.1;
        let area = self.area;
        self.names.retain(|(r, ..)| ahead((r.right() - area.x) as usize, (r.y - area.y) as usize) <= 0.0);
        for i in 0..w * h {
            let ahead = ahead(i % w, i / w);
            if ahead > 0.0 {
                (self.art[i], self.ground[i]) = (None, None);
                if self.cells[i].0 == LAND {
                    self.cells[i].1 = 0;
                }
            } else if ahead > -0.06 {
                self.ground[i] = self.ground[i].map(|g| mix(g, [130, 190, 230], (0.06 + ahead) * 6.0));
            }
        }
    }

    /// Sparks around a fight, others every moment.
    fn sparks(&mut self, at: [f32; 2], seed: u64) {
        let (x, y) = self.dot(at);
        for k in 0..3u64 {
            // (any mixing will do)
            let n = (seed.wrapping_mul(6364136223846793005) ^ (k + 1).wrapping_mul(0x9e3779b97f4a7c15)).wrapping_mul(0xbf58476d1ce4e5b9) >> 40;
            let (s, c) = ((n % 64) as f32 / 64.0 * std::f32::consts::TAU).sin_cos();
            let r = 2.5 + (n / 64 % 4) as f32;
            self.set(x + r * c, y + r * s, SPARK, rgb([[255, 214, 110], [255, 150, 60]][(n / 256 % 2) as usize]));
        }
    }

    /// Lines every 512 m, for a map without a picture of its land.
    fn grid(&mut self, size: f32) {
        let color = rgb([52, 58, 74]);
        let mut at = 0.0;
        while at <= size {
            self.line([at, 0.0], [at, size], 4.0, LAND, color);
            self.line([0.0, at], [size, at], 4.0, LAND, color);
            at += 512.0;
        }
    }

    /// Colors the ground around a place, `t` (1 to 0) in its middle.
    fn glow(&mut self, at: [f32; 2], radius: f32, color: [u8; 3], t: f32) {
        let (x, y) = self.dot(at);
        let (cx, cy) = (x / 2.0, y / 4.0);
        for row in 0..self.area.height {
            for col in 0..self.area.width {
                let d = ((col as f32 + 0.5 - cx) / 2.0).hypot(row as f32 + 0.5 - cy) / radius;
                if d < 1.0 {
                    let g = &mut self.ground[row as usize * self.area.width as usize + col as usize];
                    *g = Some(mix(g.unwrap_or([16, 17, 22]), color, t * (1.0 - d * d)));
                }
            }
        }
    }

    fn paint(&self, buf: &mut Buffer) {
        for (i, (((_, bits, color), ground), art)) in self.cells.iter().zip(&self.ground).zip(&self.art).enumerate() {
            let at = (self.area.x + (i % self.area.width as usize) as u16, self.area.y + (i / self.area.width as usize) as u16);
            let cell = &mut buf[at];
            if *bits != 0 {
                cell.set_char(char::from_u32(0x2800 + *bits as u32).unwrap_or(' ')).set_fg(*color);
            } else if let Some((letter, color)) = art {
                cell.set_char(*letter).set_fg(*color);
            }
            if let Some(g) = ground {
                cell.set_bg(rgb(*g));
            }
        }
    }
}

/// Text on the map, kept off other text.
struct Labels {
    area: Rect,
    taken: Vec<Rect>,
}

impl Labels {
    /// `text` right of the cell, `gap` further on, or left of it; not at all when neither is free (unless `must`).
    fn beside(&mut self, buf: &mut Buffer, (x, y): (u16, u16), gap: u16, text: &str, style: Style, must: bool) {
        let w = Line::raw(text).width() as u16;
        let right = Rect::new(x + gap, y, w, 1);
        let left = Rect::new(x.saturating_sub(w + gap - 1), y, w, 1);
        let fits = |r: &Rect| r.x >= self.area.x && r.right() <= self.area.right();
        let free = |r: &&Rect| fits(r) && !self.taken.iter().any(|t| t.intersects(**r));
        let Some(at) = [right, left].iter().find(free).or([right, left].iter().find(|r| must && fits(r))).copied() else { return };
        buf.set_string(at.x, at.y, text, style);
        self.taken.push(at);
    }
}

fn side_rgb(b: &BotSummary) -> [u8; 3] {
    match b.race.as_str() {
        r if r == Side::Elyos.name() => [96, 236, 140],
        r if r == Side::Asmodian.name() => [96, 172, 255],
        _ => [230, 230, 230],
    }
}

pub fn draw(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], area: Rect, now: Instant) {
    if app.world.tour {
        app.tour_step(rows, snap, now);
    }
    if app.world.follow {
        if let Some(b) = app.selected.and_then(|i| rows.iter().find(|b| b.index == i && b.conn == Conn::InWorld && b.map_id != 0)) {
            let (map, zoom) = (b.map_id, app.world.zoom);
            app.world.go(map);
            app.world.zoom = zoom;
        }
    }
    let list = map_list(rows, app.world.map);
    if app.world.map.is_none() {
        // (the first of the busiest)
        app.world.map = list.iter().rev().filter(|m| m.bots > 0).max_by_key(|m| m.bots).map(|m| m.id);
    }
    if app.world.marker.is_some_and(|m| m >= app.fallen(snap).len()) {
        app.world.marker = None;
    }
    if app.world.layered() {
        app.choose_layer(rows, snap, now);
    }
    let wide = |from: u16, w: u16| if area.width >= from { w } else { 0 };
    let [left, map, right] = Layout::horizontal([Constraint::Length(wide(LIST_FROM, 27)), Constraint::Fill(1), Constraint::Length(wide(SIDE_FROM, 36))]).areas(area);
    if !left.is_empty() {
        draw_list(f, app, snap, &list, left, now);
    }
    draw_map(f, app, snap, rows, &list, map, right.is_empty(), now);
    if !right.is_empty() {
        let card = if right.height >= 24 { 11 } else { 0 };
        let [top, bottom] = Layout::vertical([Constraint::Fill(1), Constraint::Length(card)]).areas(right);
        draw_leaders(f, app, snap, rows, top, now);
        draw_card(f, app, snap, rows, bottom, now);
    }
}

fn draw_list(f: &mut Frame, app: &mut App, snap: &Snapshot, list: &[MapRow], area: Rect, now: Instant) {
    let block = panel(" maps ").title_top(Line::styled(" bots ", DIM).right_aligned());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let most = list.iter().map(|m| m.bots).max().unwrap_or(0);
    let wounded: HashMap<u32, f32> = app.fallen(snap).iter().rev().take(50).filter_map(|f| Some((f.d.map_id, 1.0 - f.flash(now)? / FLASH.as_secs_f32()))).collect();
    let mut lines: Vec<(Option<u32>, Line)> = Vec::new();
    let mut region = None;
    for m in list {
        if region != Some(m.region) {
            region = Some(m.region);
            lines.push((None, Line::styled(m.region.title(), Style::new().fg(m.region.color()).bold())));
        }
        let shown = Some(m.id) == app.world.map;
        let style = match m.bots {
            0 => Style::new().fg(rgb([88, 92, 104])),
            n if n == most => Style::new().fg(KINAH).bold(),
            n => Style::new().fg(rgb(mix([140, 146, 160], [250, 250, 255], n as f32 / most as f32))),
        };
        let count = if m.bots > 0 { m.bots.to_string() } else { String::new() };
        let name: String = m.name.chars().take(inner.width.saturating_sub(5) as usize).collect();
        let room = (inner.width as usize).saturating_sub(count.len() + 2);
        let mut line = Line::from(vec![Span::styled(if shown { "▌" } else { " " }, Style::new().fg(ACCENT)), Span::styled(format!("{name:<room$}{count} "), style)]);
        if shown {
            line = line.style(selected());
        } else if let Some(t) = wounded.get(&m.id).filter(|_| app.animate) {
            line = line.style(pulse([170, 32, 40], *t));
        }
        lines.push((Some(m.id), line));
    }
    // (the map shown stays in sight)
    let at = lines.iter().position(|(id, _)| id.is_some() && *id == app.world.map).unwrap_or(0);
    let height = inner.height as usize;
    let first = (at + 1).saturating_sub(height * 2 / 3).min(lines.len().saturating_sub(height));
    for (row, (id, line)) in (0..inner.height).zip(lines.into_iter().skip(first)) {
        let at = Rect { y: inner.y + row, height: 1, ..inner };
        f.render_widget(Paragraph::new(line), at);
        if let Some(id) = id {
            app.hits.push((at, Hit::Map(id)));
        }
    }
}

/// Moves the view towards where it should be: `dt` seconds since the last drawing.
fn ease(from: View, to: View, dt: f32) -> View {
    let k = 1.0 - (-dt * 7.0).exp();
    let scale = from.scale * (to.scale / from.scale).powf(k);
    if distance(from.middle, to.middle) < to.scale * 0.5 && (scale / to.scale - 1.0).abs() < 0.005 {
        return to;
    }
    View { map: to.map, middle: [0, 1].map(|i| from.middle[i] + (to.middle[i] - from.middle[i]) * k), scale }
}

/// The picture's corner and size, wide enough for the bots beside it (a picture can show only the
/// part of a map people go to), in steps so that it doesn't move with them.
fn framed(art: Option<&Art>, size: f32, here: &[&BotSummary]) -> ([f32; 2], [f32; 2]) {
    const STEP: f32 = 128.0;
    let Some(a) = art else { return ([0.0; 2], [size; 2]) };
    let (mut low, mut high) = (a.origin, [a.origin[0] + a.size()[0], a.origin[1] + a.size()[1]]);
    for b in here {
        for (i, v) in [b.x, b.y].into_iter().enumerate().filter(|(_, v)| (0.0..=size).contains(v)) {
            if v < low[i] {
                low[i] = (v / STEP).floor() * STEP;
            }
            if v > high[i] {
                high[i] = (v / STEP).ceil() * STEP;
            }
        }
    }
    (low, [high[0] - low[0], high[1] - low[1]])
}

/// The view of `land` (corner and size) at `zoom` around `middle`, for `area` cells.
fn view_of(map: u32, land: ([f32; 2], [f32; 2]), area: Rect, zoom: f32, middle: Option<[f32; 2]>) -> View {
    let dots = [area.height as f32 * 4.0, area.width as f32 * 2.0];
    let whole = (land.1[0] / dots[0]).max(land.1[1] / dots[1]).max(0.01);
    let scale = whole / zoom.max(ZOOMS.0);
    let middle = [0, 1].map(|i| {
        let (low, high, half) = (land.0[i], land.0[i] + land.1[i], dots[i] * scale / 2.0);
        match middle {
            Some(m) if high - low > half * 2.0 => m[i].clamp(low + half, high - half),
            _ => (low + high) / 2.0,
        }
    });
    View { map, middle, scale }
}

#[allow(clippy::too_many_arguments)]
fn draw_map(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], list: &[MapRow], area: Rect, alone: bool, now: Instant) {
    let Some(map) = app.world.map else {
        let block = panel(" world ");
        f.render_widget(Paragraph::new(Line::styled(" no bots in the world", DIM)).block(block), area);
        return;
    };
    let shown: HashSet<u32> = rows.iter().map(|b| b.index).collect();
    let row = list.iter().find(|m| m.id == map);
    let layered = app.world.layered();
    let layer = app.world.layer.filter(|_| layered);
    let (here, elsewhere): (Vec<&BotSummary>, Vec<&BotSummary>) = rows.iter().filter(|b| on_map(b, map)).partition(|b| layer.is_none() || layer_of(b) == layer);
    let died_here = |d: &Fallen| d.d.map_id == map && shown.contains(&d.d.index) && (layer.is_none() || layer_of_death(&d.d) == layer);
    let dead_here = app.fallen(snap).iter().filter(|d| died_here(d)).count();
    let name_of = row.map_or("", |m| &m.name);
    let title = layer.map_or(name_of.to_string(), |l| format!("{name_of} · {}", l.title()));
    let mut title = vec![Span::styled(format!(" {title} "), Style::new().fg(row.map_or(ACCENT, |m| m.region.color())).bold())];
    for side in [Side::Elyos, Side::Asmodian] {
        let n = here.iter().filter(|b| b.race == side.name()).count();
        if n > 0 {
            title.push(Span::styled(format!("■ {n} "), Style::new().fg(side.color())));
        }
    }
    if dead_here > 0 {
        title.push(Span::styled(format!("X {dead_here} "), Style::new().fg(BAD).bold()));
    }
    if !elsewhere.is_empty() {
        title.push(Span::styled(format!("+{} on other layers ", elsewhere.len()), DIM));
    }
    let w = &mut app.world;
    let art = w.art.entry((map, layer)).or_insert_with(|| Art::load(&w.art_dir, &layer.map_or(map.to_string(), |l| l.file().into())).map(Arc::new)).clone();
    let mut state = Vec::new();
    if layered {
        state.push(Span::styled(if w.pinned.is_some() { " z layer " } else { " z layer: auto " }, DIM));
    }
    state.extend([Span::styled(if w.navmesh { " navmesh " } else if art.is_some() { " map " } else { " no map image " }, DIM)]);
    let art = art.filter(|_| !w.navmesh);
    if app.world.tour {
        state.push(Span::styled(" tour ", KEY));
    }
    if app.world.follow {
        state.push(Span::styled(" following ", KEY));
    }
    if app.world.zoom > ZOOMS.0 {
        state.push(Span::styled(format!(" x{:.1} ", app.world.zoom), DIM));
    }
    let mut block = panel("").title_top(Line::from(title));
    if area.width >= 50 {
        block = block.title_top(Line::from(state).right_aligned());
    }
    // (with no room for the card: one line of it)
    block = match (alone, app.world.marker.and_then(|m| app.fallen(snap).get(m)), app.selected.and_then(|i| here.iter().find(|b| b.index == i))) {
        (true, Some(d), _) => block.title_bottom(Line::from(vec![Span::styled(" X ", Style::new().fg(BAD).bold()), Span::raw(format!("{} ", death_text(d, now)))])),
        (true, None, Some(b)) => block.title_bottom(Line::from(vec![Span::styled(format!(" {} ", name(b)), Style::new().fg(rgb(side_rgb(b))).bold()), Span::styled(format!("{}% ", b.hp_pct()), Style::new().fg(hp_color(b.hp_pct()))), Span::styled(format!("{} ", b.doing), DIM)])),
        _ if area.width >= 50 => block.title_bottom(
            Line::from(vec![Span::styled(" ■ Elyos", Style::new().fg(ELYOS)), Span::styled("  ■ Asmodian", Style::new().fg(ASMODIAN)), Span::styled("  ◇ flying", DIM), Span::styled("  X died ", Style::new().fg(BAD))]).right_aligned(),
        ),
        _ => block,
    };
    let latest = app.fallen(snap).iter().rev().take(50).filter(|d| died_here(d)).find_map(|d| d.flash(now));
    if let Some(t) = latest.filter(|t| app.animate && *t < 1.5) {
        block = block.border_style(Style::new().fg(rgb(mix([255, 64, 64], [78, 90, 120], t / 1.5))));
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.is_empty() {
        return;
    }

    let picture = snap.terrain.get(&map);
    let size = MAPS.iter().find(|m| m.1 == map).map(|m| m.3).unwrap_or_else(|| {
        // (an instance nobody told us the size of: what its bots need)
        here.iter().map(|b| b.x.max(b.y)).fold(500.0, f32::max) + 50.0
    });
    let land = match picture {
        _ if art.is_some() => framed(art.as_deref(), size, &here),
        Some(Some(t)) => (t.0.origin, [t.0.rows as f32 * t.0.cell, t.0.cols as f32 * t.0.cell]),
        _ => ([0.0; 2], [size; 2]),
    };
    let followed = app.selected.filter(|_| app.world.follow).and_then(|i| app.world.spots.get(&i)).filter(|s| s.map == map).map(|s| if app.animate { s.shown(now) } else { s.to });
    let w = &mut app.world;
    if followed.is_some() {
        w.middle = followed;
    }
    let to = view_of(map, land, inner, w.zoom, w.middle);
    let dt = w.drawn.map_or(0.0, |t| now.duration_since(t).as_secs_f32());
    let behind = Some((map, layer, w.navmesh));
    if w.behind != behind {
        w.behind_since = w.behind.map(|_| now);
        // (another layer is another place: no gliding there)
        if w.behind.is_some_and(|b| b.1 != layer) {
            w.view = None;
        }
        w.behind = behind;
    }
    w.target = Some(to.middle);
    let view = match w.view {
        Some(v) if app.animate && v.map == map && w.area == inner && w.held.is_none() => ease(v, to, dt),
        _ => to,
    };
    (w.view, w.drawn, w.area) = (Some(view), Some(now), inner);
    app.hits.push((inner, Hit::World));

    let mut c = Canvas::new(inner, view);
    match (&art, picture) {
        (Some(a), _) => c.picture(a),
        (None, Some(Some(t))) => c.land(t),
        (None, _) => c.grid(size),
    }
    if !app.world.hide_places {
        c.places(places::on(map), layer, app.world.zoom >= SMALL_PLACES_ZOOM, art.as_deref());
    }
    if app.animate {
        if let Some(t) = app.started {
            let t = now.duration_since(t).as_secs_f32();
            c.shimmer(t);
            c.smoulder(t);
        }
        if let Some(t) = app.world.behind_since.map(|t| now.duration_since(t).as_secs_f32() / SWEEP.as_secs_f32()).filter(|t| *t < 1.0) {
            c.sweep(t);
        }
    }
    let place = |b: &BotSummary| app.world.spots.get(&b.index).filter(|s| s.map == map).map_or([b.x, b.y], |s| if app.animate { s.shown(now) } else { s.to });
    for b in &elsewhere {
        let (x, y) = c.dot(place(b));
        c.set(x, y, FAR, rgb([128, 134, 148]));
        c.set(x + 1.0, y, FAR, rgb([128, 134, 148]));
    }
    let base = [40, 46, 60];
    if inner.width >= TRAILS_FROM {
        for b in &here {
            let Some(s) = app.world.spots.get(&b.index).filter(|s| s.map == map) else { continue };
            let points: Vec<(Instant, [f32; 2])> = s.trail.iter().copied().collect();
            for p in points.windows(2) {
                let age = now.duration_since(p[1].0).as_secs_f32() / TRAIL.as_secs_f32();
                // (the newest piece is still being walked)
                let end = if p[1].1 == s.to { place(b) } else { p[1].1 };
                c.line(p[0].1, end, 1.0, PATH, rgb(mix(side_rgb(b), base, 0.35 + age * 0.6)));
            }
        }
    }
    let mut groups: HashMap<u32, Vec<&BotSummary>> = HashMap::new();
    for b in &here {
        if let Some(g) = b.group {
            groups.entry(g).or_default().push(b);
        }
    }
    for members in groups.values() {
        let head = members.iter().find(|b| b.group_role == GroupRole::Leader).unwrap_or(&members[0]);
        for m in members.iter().filter(|m| m.index != head.index) {
            let (a, b) = (place(head), place(m));
            if distance(a, b) <= TOGETHER {
                c.line(a, b, 1.0, LINK, MEMBER);
            } else {
                // apart: loose dots
                c.line(a, b, 5.0, LINK, WARN);
            }
        }
    }
    let ms = app.started.map_or(0, |t| now.duration_since(t).as_millis() as u64);
    let chosen = app.selected.filter(|_| app.world.marker.is_none()).and_then(|i| here.iter().find(|b| b.index == i));
    if let Some(b) = chosen {
        // (made of dots, not of whole characters: a bot mostly stands across two or four of them)
        c.glow(place(b), 2.6, side_rgb(b), 0.5);
        // (in a fight it flickers like the others, and has no sparks on it)
        let flicker = !b.dead && b.motion == Motion::Fighting && app.animate && ms / 160 % 2 == 0;
        c.ring(place(b), HALO, SPARK, rgb(if flicker { [255, 176, 72] } else { mix(side_rgb(b), [255, 255, 255], 0.6) }));
    }
    for b in here.iter().filter(|b| !b.dead || Some(b.index) == chosen.map(|b| b.index)) {
        if Some(b.index) == chosen.map(|b| b.index) {
            // bigger and nearly white
            let color = rgb(if b.dead { [255, 120, 120] } else { mix(side_rgb(b), [255, 255, 255], 0.75) });
            c.big_bot(place(b), b.flying, color);
            continue;
        }
        let (x, y) = c.dot(place(b));
        let mut color = side_rgb(b);
        if b.motion == Motion::Fighting && app.animate && (ms / 160 + b.index as u64) % 2 == 0 {
            color = [255, 176, 72];
        }
        if b.flying {
            let color = rgb(mix(color, [255, 255, 255], 0.35));
            for (dx, dy) in [(0.0, -1.0), (-1.0, 0.0), (1.0, 0.0), (0.0, 1.0)] {
                c.set(x + dx, y + dy, BOT, color);
            }
        } else {
            for (dx, dy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                c.set(x + dx - 0.5, y + dy - 0.5, BOT, rgb(color));
            }
        }
    }
    if app.animate {
        let fighting: Vec<&BotSummary> = here.iter().copied().filter(|b| !b.dead && b.motion == Motion::Fighting).collect();
        let mut brawls: Vec<Vec<[f32; 2]>> = Vec::new();
        for b in &fighting {
            let at = place(b);
            if Some(b.index) != chosen.map(|b| b.index) {
                c.sparks(at, ms / 140 * 1009 + b.index as u64);
            }
            match brawls.iter_mut().find(|g| distance(g[0], at) < BRAWL.0) {
                Some(g) => g.push(at),
                None => brawls.push(vec![at]),
            }
        }
        for g in brawls.iter().filter(|g| g.len() >= BRAWL.1) {
            let n = g.len() as f32;
            let middle = g.iter().fold([0.0; 2], |m, p| [m[0] + p[0] / n, m[1] + p[1] / n]);
            c.glow(middle, 4.0 + n.min(8.0) * 0.4, [255, 120, 40], 0.32 + 0.08 * (ms as f32 / 400.0).sin());
        }
        if let Some(b) = chosen {
            let t = (ms % 2400) as f32 / 1600.0;
            if t < 1.0 {
                c.ring(place(b), HALO + t * 8.0, SPARK, rgb(mix(side_rgb(b), [36, 42, 56], 0.25 + t * 0.75)));
            }
        }
    }
    let fallen = app.fallen(snap);
    let fresh: Vec<(&Fallen, f32)> = fallen.iter().rev().take(50).filter(|d| died_here(d)).filter_map(|d| Some((d, d.flash(now)?))).collect();
    let mut rose: Vec<(&BotSummary, u16, f32)> = Vec::new();
    for e in app.tracker.events.iter().rev().take_while(|e| now.duration_since(e.at) < BURST) {
        if let (What::Level(l), Some(b)) = (&e.what, here.iter().find(|b| b.index == e.index)) {
            rose.push((b, *l, now.duration_since(e.at).as_secs_f32() / BURST.as_secs_f32()));
        }
    }
    if app.animate {
        for (b, _, t) in &rose {
            let at = place(b);
            let (x, y) = c.dot(at);
            c.glow(at, 3.0, [255, 208, 64], (1.0 - t) * 0.6);
            // rays flying outwards
            for ray in 0..12 {
                let (s, co) = (ray as f32 / 12.0 * std::f32::consts::TAU).sin_cos();
                for step in 0..3 {
                    let r = 3.0 + t * 13.0 - step as f32 * 1.5;
                    c.set(x + r * co, y + r * s, RING, rgb(mix([255, 236, 150], [120, 92, 20], *t)));
                }
            }
        }
        for (d, t) in &fresh {
            let at = [d.d.x, d.d.y];
            if *t < 1.3 {
                let color = mix([255, 255, 255], [255, 36, 36], t / 0.35);
                c.glow(at, 3.5, color, 1.0 - t / 1.3);
            }
            for start in [0.1, 0.5] {
                let t = (t - start) / 1.3;
                if (0.0..1.0).contains(&t) {
                    c.ring(at, 2.0 + t * 16.0, RING, rgb(mix([255, 92, 92], [96, 24, 30], t)));
                }
            }
        }
    }
    let buf = f.buffer_mut();
    c.paint(buf);

    // what can be clicked: the bots, then on top of them the Xs
    let mut hits = Vec::new();
    for b in elsewhere.iter().chain(&here) {
        if let Some((x, y)) = c.cell(place(b)) {
            hits.push((Rect::new(x.saturating_sub(1), y, 3, 1).intersection(inner), Hit::Spot(b.index)));
        }
    }
    let mut labels = Labels { area: inner, taken: Vec::new() };
    let mut marks = Vec::new();
    if !app.world.hide_deaths {
        for group in clusters(fallen, Some(map), &shown, view.scale, layered) {
            let first = &fallen[group[0]].d;
            if layer.is_some() && layer_of_death(first) != layer {
                continue;
            }
            let Some((x, y)) = c.cell([first.x, first.y]) else { continue };
            let text = if group.len() > 1 { format!("X{}", group.len()) } else { "X".to_string() };
            let at = Rect::new(x, y, text.len() as u16, 1).intersection(inner);
            labels.taken.push(at);
            // more deaths, brighter; the newest blinks
            let color = mix([255, 72, 72], [255, 150, 130], (group.len() - 1) as f32 / 8.0);
            let mut style = Style::new().fg(rgb(color)).bg(rgb(mix([72, 12, 18], [150, 18, 26], (group.len() - 1) as f32 / 8.0))).bold();
            let chosen = app.world.marker.is_some_and(|m| group.contains(&m));
            let blink = group.iter().rev().filter_map(|i| fallen[*i].flash(now)).any(|t| (t * 1000.0) as u32 / 250 % 2 == 0);
            if chosen || (blink && app.animate) {
                style = Style::new().fg(rgb([255, 255, 255])).bg(rgb([214, 32, 40])).bold();
            }
            marks.push((at, text, style));
            hits.push((at, Hit::Marker(*group.last().unwrap_or(&0))));
        }
    }
    if let Some((b, at)) = chosen.and_then(|b| Some((b, c.cell(place(b))?))) {
        // (its name outside the ring, other names and those of places too)
        labels.beside(buf, at, 5, &format!(" {} ", name(b)), Style::new().fg(rgb([16, 20, 32])).bg(rgb(side_rgb(b))).bold(), true);
        labels.taken.push(Rect::new(at.0.saturating_sub(4), at.1.saturating_sub(2), 9, 5).intersection(inner));
    }
    for (d, _) in &fresh {
        if let Some(at) = c.cell([d.d.x, d.d.y]) {
            labels.beside(buf, at, 2, &d.d.name, Style::new().fg(rgb([255, 120, 120])).bold(), false);
        }
    }
    for (b, level, _) in &rose {
        if let Some(at) = c.cell(place(b)) {
            labels.beside(buf, at, 2, &format!("{} level {level}", name(b)), Style::new().fg(KINAH).bold(), false);
        }
    }
    if app.world.zoom >= NAMES_ZOOM {
        for b in here.iter().filter(|b| Some(b.index) != chosen.map(|b| b.index)) {
            if let Some(at) = c.cell(place(b)) {
                labels.beside(buf, at, 2, name(b), Style::new().fg(rgb(mix(side_rgb(b), [255, 255, 255], 0.3))), false);
            }
        }
    }
    c.write_names(buf, &labels.taken);
    for (at, text, style) in marks {
        buf.set_stringn(at.x, at.y, text, at.width as usize, style);
    }
    app.hits.extend(hits);
    if app.world.zoom > OVERVIEW.0 && inner.width >= OVERVIEW.1 && inner.height >= OVERVIEW.2 {
        // in the corner: the whole land, the bots, and what part of it is in sight
        let rows = (inner.height / 4).min(10);
        let cols = ((rows as f32 * 2.0 * land.1[1] / land.1[0]).round() as u16).clamp(6, inner.width / 4);
        let frame = Rect::new(inner.right() - cols - 2, inner.bottom() - rows - 2, cols + 2, rows + 2);
        f.render_widget(Clear, frame);
        f.render_widget(panel(""), frame);
        let small = Rect::new(frame.x + 1, frame.y + 1, cols, rows);
        let mut o = Canvas::new(small, view_of(map, land, small, ZOOMS.0, None));
        match (&art, picture) {
            (Some(a), _) => o.picture(a),
            (None, Some(Some(t))) => o.land(t),
            _ => {}
        }
        o.art.fill(None);
        o.ground.iter_mut().flatten().for_each(|g| *g = mix(*g, [150, 156, 170], 0.18));
        for b in here.iter().filter(|b| !b.dead) {
            let (x, y) = o.dot(place(b));
            o.set(x, y, BOT, rgb(side_rgb(b)));
        }
        let half = [inner.height as f32 * 2.0 * view.scale, inner.width as f32 * view.scale];
        let side = |i: usize, s: f32| (view.middle[i] + s * half[i]).clamp(land.0[i], land.0[i] + land.1[i] - o.view.scale);
        let (n, s, w, e) = (side(0, -1.0), side(0, 1.0), side(1, -1.0), side(1, 1.0));
        for (a, b) in [([n, w], [n, e]), ([s, w], [s, e]), ([n, w], [s, w]), ([n, e], [s, e])] {
            o.line(a, b, 1.0, RING, rgb([230, 234, 245]));
        }
        o.paint(f.buffer_mut());
        app.hits.push((frame, Hit::Window));
    }
}

fn death_text(d: &Fallen, now: Instant) -> String {
    let by = if d.d.killer.is_empty() { String::new() } else { format!(" to {}", d.d.killer) };
    let at = places::around(d.d.map_id, [d.d.x, d.d.y, d.d.z]).map_or(String::new(), |p| format!(" at {p}"));
    format!("{} (level {}){by}{at}, {} ago", d.d.name, d.d.level, duration(now.duration_since(d.at).as_secs_f64()))
}

const BOARDS: [&str; 3] = ["XP per hour", "longest alive", "most deaths"];

/// The leaders of each board: bot and what to show, the best first.
fn boards(app: &App, snap: &Snapshot, rows: &[BotSummary], now: Instant) -> [Vec<(u32, String)>; 3] {
    let top = |mut v: Vec<(u32, f64)>, text: &dyn Fn(f64) -> String| -> Vec<(u32, String)> {
        v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        v.into_iter().map(|(i, n)| (i, text(n))).collect()
    };
    let xp = rows.iter().filter_map(|b| Some((b.index, app.tracker.xp_per_hour(b.index, now)?))).filter(|(_, x)| *x > 0.0).collect();
    let uptime = snap.process.as_ref().map_or(0, |p| p.uptime_s) as f64;
    let mut last: HashMap<u32, f64> = HashMap::new();
    for f in app.fallen(snap) {
        last.insert(f.d.index, now.duration_since(f.at).as_secs_f64());
    }
    // (one that died before an older aion-bot's viewer looked: nobody knows when)
    let alive = rows.iter().filter(|b| b.conn == Conn::InWorld && !b.dead).filter_map(|b| Some((b.index, last.get(&b.index).copied().or((snap.deaths.is_some() || b.deaths == Some(0)).then_some(uptime))?))).collect();
    let deaths = rows.iter().filter_map(|b| Some((b.index, b.deaths.filter(|d| *d > 0)? as f64))).collect();
    [top(xp, &|n| short(n)), top(alive, &duration), top(deaths, &|n| format!("{n:.0}"))]
}

fn draw_leaders(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], area: Rect, now: Instant) {
    let block = panel(" leaders ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let all = boards(app, snap, rows, now);
    // (with other filters everybody's place changes: no news)
    let quiet = app.world.ranked != rows.len();
    app.world.ranked = rows.len();
    let old = std::mem::take(&mut app.world.ranks);
    for (b, board) in all.iter().enumerate() {
        for (place, (index, _)) in board.iter().enumerate() {
            let up = match old.get(&(b, *index)) {
                Some((before, _)) if place < *before && !quiet => Some(now),
                Some((_, since)) => *since,
                None => None,
            };
            app.world.ranks.insert((b, *index), (place, up));
        }
    }
    let each = (inner.height / 3).max(2);
    for (b, board) in all.iter().enumerate() {
        let top = inner.y + b as u16 * each;
        if top + 1 >= inner.bottom() {
            break;
        }
        let color = [KINAH, GOOD, BAD][b];
        f.render_widget(Paragraph::new(Line::styled(BOARDS[b], Style::new().fg(color).bold())), Rect::new(inner.x, top, inner.width, 1));
        // (a line between the boards where there is room)
        let shown = if each > 3 { each - 2 } else { each - 1 };
        if board.is_empty() {
            let text = if b == 0 { "after a minute of watching" } else { "nobody" };
            f.render_widget(Paragraph::new(Line::styled(format!("  {text}"), DIM)), Rect::new(inner.x, top + 1, inner.width, 1));
        }
        for (i, (index, value)) in board.iter().take(shown as usize).enumerate() {
            let Some(bot) = rows.iter().find(|r| r.index == *index) else { continue };
            let at = Rect::new(inner.x, top + 1 + i as u16, inner.width, 1).intersection(inner);
            let up = app.world.ranks.get(&(b, *index)).and_then(|r| r.1).map(|t| now.duration_since(t).as_secs_f32() / 2.5).filter(|t| *t < 1.0);
            let place = if up.is_some() { "▲".to_string() } else { (i + 1).to_string() };
            let room = (inner.width as usize).saturating_sub(value.chars().count() + 6);
            let who: String = name(bot).chars().take(room).collect();
            let mut line = Line::from(vec![
                Span::styled(format!(" {place:>2} "), if up.is_some() { Style::new().fg(KINAH).bold() } else { DIM }),
                Span::styled(format!("{who:<room$}"), Style::new().fg(rgb(side_rgb(bot)))),
                Span::styled(format!(" {value}"), Style::new().fg(color)),
            ]);
            if let Some(t) = up.filter(|_| app.animate) {
                line = line.style(pulse([150, 118, 24], 1.0 - t));
            }
            f.render_widget(Paragraph::new(line), at);
            app.hits.push((at, Hit::Spot(*index)));
        }
    }
}

/// The selected X, or the selected bot.
fn draw_card(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], area: Rect, now: Instant) {
    if area.height < 3 {
        return;
    }
    let fallen = app.fallen(snap);
    if let Some(m) = app.world.marker {
        let shown: HashSet<u32> = rows.iter().map(|b| b.index).collect();
        let all = clusters(fallen, app.world.map, &shown, app.world.view.map_or(20.0, |v| v.scale), app.world.layered());
        let here = all.into_iter().find(|c| c.contains(&m)).unwrap_or_else(|| vec![m]);
        let title = if here.len() == 1 { " X died here ".to_string() } else { format!(" X {} deaths here ", here.len()) };
        let block = panel("").title(Span::styled(title, Style::new().fg(BAD).bold()));
        let wide = area.width.saturating_sub(2) as usize;
        let mut lines = Vec::new();
        if let Some(p) = fallen.get(m).and_then(|d| places::around(d.d.map_id, [d.d.x, d.d.y, d.d.z])) {
            lines.push(Line::styled(p, Style::new().fg(ACCENT)));
        }
        for d in here.iter().rev().filter_map(|i| fallen.get(*i)) {
            lines.push(Line::from(vec![Span::raw(d.d.name.clone()).bold(), Span::styled(format!(" level {}  {} ago", d.d.level, duration(now.duration_since(d.at).as_secs_f64())), DIM)]));
            let by: String = format!("  to {}", if d.d.killer.is_empty() { "something unknown" } else { &d.d.killer }).chars().take(wide).collect();
            lines.push(Line::styled(by, Style::new().fg(BAD)));
        }
        f.render_widget(Paragraph::new(lines).block(block), area);
        return;
    }
    let Some(b) = app.selected.and_then(|i| rows.iter().find(|b| b.index == i)) else {
        f.render_widget(panel(" selected "), area);
        return;
    };
    let mut hp = bar(b.hp_pct() as f64, 16, hp_color(b.hp_pct()));
    hp.push(Span::raw(format!(" {}/{}", b.hp, b.max_hp)));
    let class = Style::new().fg(class_color(&b.class).unwrap_or(Color::Reset));
    let mut lines = vec![
        Line::from(vec![Span::styled(class_label(&b.class), class), Span::raw(format!("  level {}", b.level)), Span::styled(if b.flying { "  flying" } else { "" }, Style::new().fg(ACCENT))]),
        Line::from(hp),
        Line::from(vec![Span::styled(b.map_name.clone(), Style::new().fg(map_color(&b.map_type).unwrap_or(Color::Reset))), Span::raw(places::around(b.map_id, [b.x, b.y, b.z]).map_or(String::new(), |p| format!(", {p}"))), Span::styled(format!("  {:.0}, {:.0}", b.x, b.y), DIM)]),
    ];
    if b.dead {
        lines.push(Line::styled("dead", Style::new().fg(BAD).bold()));
    }
    lines.push(Line::raw(if b.conn == Conn::InWorld { b.doing.clone() } else { b.conn.label().to_string() }));
    if !b.focus.is_empty() {
        lines.push(Line::styled(b.focus.clone(), DIM));
    }
    let block = panel(format!(" {} ({}) ", name(b), b.index)).title_bottom(Line::from(vec![Span::styled(" Enter ", KEY), Span::styled("details ", DIM)]).right_aligned());
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tab;
    use aion_botview::ProcessView;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;

    const ELTNEN: u32 = 210020000;
    const BELUSLAN: u32 = 220040000;

    fn bot(index: u32, map_id: u32, x: f32, y: f32) -> BotSummary {
        BotSummary { index, name: format!("Bot{index}"), race: "Elyos".into(), level: 30, hp: 90, max_hp: 100, conn: Conn::InWorld, map_id, x, y, ..Default::default() }
    }

    fn death(index: u32, map_id: u32, x: f32, y: f32, ago: f64, now: Instant) -> Fallen {
        Fallen::new(DeathView { index, name: format!("Bot{index}"), level: 30, map_id, x, y, killer: "Mosbear".into(), ..Default::default() }, ago, now)
    }

    fn app(snap: &Snapshot, now: Instant) -> App {
        let mut app = App { tab: Tab::World, animate: true, ..App::new(String::new()) };
        app.world.see(&snap.bots, now);
        app
    }

    fn screen(app: &mut App, snap: &Snapshot, w: u16, h: u16, now: Instant) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let rows = app.visible(&snap.bots);
        app.hits.clear();
        term.draw(|f| draw(f, app, snap, &rows, f.area(), now)).unwrap();
        for (r, hit) in &app.hits {
            assert!(r.is_empty() || (r.right() <= w && r.bottom() <= h), "{hit:?} off the screen: {r:?}");
        }
        let buf = term.backend().buffer();
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect()).collect()
    }

    fn press(app: &mut App, snap: &Snapshot, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE), snap);
    }

    /// Four headings, by name under each and always the same; other maps only with bots on them.
    #[test]
    fn maps_in_order() {
        let names = |l: &[MapRow]| l.iter().map(|m| (m.region, m.name.clone())).collect::<Vec<_>>();
        let none = map_list(&[], None);
        assert_eq!(none.len(), MAPS.len());
        assert!(names(&none).windows(2).all(|w| w[0] < w[1]));
        let abbey = BotSummary { map_name: "Steel Rake".into(), ..bot(3, 300100000, 1.0, 1.0) };
        let gone = BotSummary { conn: Conn::Connecting, ..bot(4, ELTNEN, 1.0, 1.0) };
        let list = map_list(&[bot(1, ELTNEN, 1.0, 1.0), bot(2, ELTNEN, 1.0, 1.0), abbey, gone], None);
        assert_eq!(names(&list)[..MAPS.len()], names(&none)[..], "nobody moves");
        assert_eq!((list.last().unwrap().region, list.last().unwrap().name.as_str()), (Region::Other, "Steel Rake"));
        assert_eq!(list.iter().find(|m| m.id == ELTNEN).unwrap().bots, 2);
    }

    /// x grows to the south and y to the east; a click finds the place that was drawn there.
    #[test]
    fn north_is_up() {
        let area = Rect::new(10, 5, 60, 30);
        let view = view_of(1, ([0.0; 2], [3000.0; 2]), area, 1.0, None);
        let c = Canvas::new(area, view);
        let (mid, north, east) = (c.cell([1500.0, 1500.0]).unwrap(), c.cell([500.0, 1500.0]).unwrap(), c.cell([1500.0, 2500.0]).unwrap());
        assert!(north.1 < mid.1 && north.0 == mid.0 && east.0 > mid.0 && east.1 == mid.1);
        let w = World { view: Some(view), area, ..Default::default() };
        let p = w.place(east.0, east.1).unwrap();
        assert!(distance(p, [1500.0, 2500.0]) < view.scale * 4.0, "{p:?}");
        // zoomed in at a corner: nothing beyond the land shows
        let v = view_of(1, ([0.0; 2], [3000.0; 2]), area, 4.0, Some([0.0, 0.0]));
        assert_eq!(v.middle, [area.height as f32 * 2.0 * v.scale, area.width as f32 * v.scale]);
    }

    #[test]
    fn bots_glide() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut w = World::default();
        w.see(&[bot(1, ELTNEN, 100.0, 100.0)], at(0));
        w.see(&[bot(1, ELTNEN, 110.0, 100.0)], at(1000));
        assert_eq!(w.spots[&1].shown(at(1000)), [100.0, 100.0]);
        assert_eq!(w.spots[&1].shown(at(1500)), [105.0, 100.0]);
        assert_eq!(w.spots[&1].shown(at(9000)), [110.0, 100.0]);
        assert_eq!(w.spots[&1].trail.len(), 2);
        w.see(&[bot(1, ELTNEN, 2000.0, 100.0)], at(2000));
        assert_eq!((w.spots[&1].shown(at(2000)), w.spots[&1].trail.len()), ([2000.0, 100.0], 1), "a teleport");
        w.see(&[], at(3000));
        assert!(w.spots.is_empty());
    }

    /// Deaths near each other share an X with their number; it stays, and `x` hides them all.
    #[test]
    fn where_they_died() {
        let now = Instant::now();
        let deaths = (0..5).map(|i| death(1, ELTNEN, 1000.0 + i as f32, 1000.0, 900.0, now)).chain([death(2, ELTNEN, 2500.0, 2500.0, 5000.0, now), death(1, BELUSLAN, 5.0, 5.0, 60.0, now)]).collect();
        let snap = Snapshot { bots: vec![bot(1, ELTNEN, 200.0, 200.0), bot(2, ELTNEN, 200.0, 900.0)], deaths: Some(deaths), ..Default::default() };
        let mut a = app(&snap, now);
        let text = screen(&mut a, &snap, 160, 40, now).join("\n");
        assert!(text.contains("X5") && text.contains("X 6 "), "{text}");
        let marker = a.hits.iter().find_map(|(r, h)| if let Hit::Marker(4) = h { Some(*r) } else { None }).expect("the five");
        assert_eq!(marker.width, 2);
        press(&mut a, &snap, KeyCode::Char('n'));
        assert_eq!(a.world.marker, Some(5));
        press(&mut a, &snap, KeyCode::Char('n'));
        assert_eq!(a.world.marker, Some(4));
        let text = screen(&mut a, &snap, 160, 40, now).join("\n");
        assert!(text.contains("5 deaths here") && text.contains("to Mosbear"), "{text}");
        a.quick.race = Some("Asmodian".into());
        assert!(!screen(&mut a, &snap, 160, 40, now).join("\n").contains("X5"), "filtered out");
        a.quick.race = None;
        press(&mut a, &snap, KeyCode::Char('x'));
        assert!(!screen(&mut a, &snap, 160, 40, now).join("\n").contains("X5"));
        // an older aion-bot: what the tracker saw
        let old = Snapshot { bots: snap.bots.clone(), ..Default::default() };
        a.tracker.fallen.push(death(1, ELTNEN, 1000.0, 1000.0, 5.0, now));
        press(&mut a, &old, KeyCode::Char('x'));
        assert!(screen(&mut a, &old, 160, 40, now).join("\n").contains("X 1 "));
    }

    #[test]
    fn keys_of_the_map() {
        let now = Instant::now();
        let snap = Snapshot { bots: vec![bot(1, ELTNEN, 200.0, 200.0), bot(2, ELTNEN, 300.0, 900.0), bot(3, BELUSLAN, 1500.0, 1500.0)], ..Default::default() };
        let mut a = app(&snap, now);
        screen(&mut a, &snap, 160, 40, now);
        assert_eq!(a.world.map, Some(ELTNEN), "the busiest");
        press(&mut a, &snap, KeyCode::Char('}'));
        assert_eq!(a.world.map, Some(BELUSLAN));
        press(&mut a, &snap, KeyCode::Char('['));
        assert_eq!(a.world.map, Some(220030000), "Altgard, though nobody is there");
        press(&mut a, &snap, KeyCode::Char('{'));
        assert_eq!(a.world.map, Some(ELTNEN));
        a.selected = Some(1);
        press(&mut a, &snap, KeyCode::Char('j'));
        assert_eq!(a.selected, Some(2));
        press(&mut a, &snap, KeyCode::Char('j'));
        assert_eq!(a.selected, Some(2), "the last one here");
        // following goes along to another map
        press(&mut a, &snap, KeyCode::Char('f'));
        let moved = Snapshot { bots: vec![bot(1, ELTNEN, 200.0, 200.0), bot(2, BELUSLAN, 900.0, 900.0)], ..Default::default() };
        a.world.see(&moved.bots, now);
        screen(&mut a, &moved, 160, 40, now);
        assert_eq!((a.world.map, a.world.zoom), (Some(BELUSLAN), FOLLOW_ZOOM));
        a.show_map(ELTNEN);
        assert!(!a.world.follow, "chosen by hand");
        press(&mut a, &moved, KeyCode::Char('+'));
        assert!(a.world.zoom > 1.0);
        press(&mut a, &moved, KeyCode::Char('-'));
        assert_eq!(a.world.zoom, 1.0);
        press(&mut a, &moved, KeyCode::Enter);
        assert_eq!((a.tab, a.selected), (Tab::Bots, Some(2)));
        press(&mut a, &moved, KeyCode::Tab);
        press(&mut a, &moved, KeyCode::Tab);
        assert_eq!(a.tab, Tab::World);
        press(&mut a, &moved, KeyCode::Tab);
        assert_eq!(a.tab, Tab::Bots, "round");
    }

    /// The tour shows maps in turn, and goes to a death when there is one.
    #[test]
    fn tour() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut snap = Snapshot { bots: vec![bot(1, ELTNEN, 200.0, 200.0), bot(3, BELUSLAN, 1500.0, 1500.0)], deaths: Some(vec![]), ..Default::default() };
        let mut a = app(&snap, t0);
        press(&mut a, &snap, KeyCode::Char('a'));
        screen(&mut a, &snap, 100, 30, at(0));
        let first = a.world.map;
        screen(&mut a, &snap, 100, 30, at(5));
        assert_eq!(a.world.map, first);
        screen(&mut a, &snap, 100, 30, at(11));
        assert_ne!(a.world.map, first);
        snap.deaths = Some(vec![death(1, ELTNEN, 200.0, 200.0, 0.0, at(16)), death(3, BELUSLAN, 5.0, 5.0, 0.0, at(16))]);
        a.world.go(400010000);
        screen(&mut a, &snap, 100, 30, at(16));
        assert_eq!((a.world.map, a.world.zoom), (Some(BELUSLAN), FOLLOW_ZOOM));
        screen(&mut a, &snap, 100, 30, at(18));
        assert_eq!(a.world.map, Some(BELUSLAN), "it stays a while");
        a.show_map(ELTNEN);
        assert!(!a.world.tour);
    }

    #[test]
    fn leaders() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let with = |index, xp, deaths| BotSummary { xp_gained: Some(xp), deaths: Some(deaths), ..bot(index, ELTNEN, 200.0, 200.0) };
        let process = |s| Some(ProcessView { uptime_s: s, ..Default::default() });
        let first = Snapshot { bots: vec![with(1, 0, 0), with(2, 0, 2)], process: process(1000), deaths: Some(vec![death(2, ELTNEN, 1.0, 1.0, 300.0, t0)]), ..Default::default() };
        let mut a = app(&first, t0);
        a.tracker.update(&first, t0);
        let snap = Snapshot { bots: vec![with(1, 100, 0), with(2, 900, 2)], process: process(1100), deaths: first.deaths.clone(), ..Default::default() };
        a.tracker.update(&snap, at(100));
        let [xp, alive, deaths] = boards(&a, &snap, &snap.bots, at(100));
        assert_eq!(xp.iter().map(|b| b.0).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(alive.iter().map(|b| b.0).collect::<Vec<_>>(), [1, 2], "one never died");
        assert_eq!(deaths, [(2, "2".to_string())]);
        // a place gained shows for a moment
        screen(&mut a, &snap, 160, 40, at(100));
        let later = Snapshot { bots: vec![with(1, 90_000, 0), with(2, 900, 2)], process: process(1101), deaths: first.deaths.clone(), ..Default::default() };
        a.tracker.update(&later, at(101));
        assert!(screen(&mut a, &later, 160, 40, at(101)).join("\n").contains("▲ Bot1"));
        assert!(!screen(&mut a, &later, 160, 40, at(105)).join("\n").contains("▲ Bot1"));
    }

    /// The game's map behind the bots, no navmesh; `b` for the navmesh, as without a picture.
    #[test]
    fn map_or_navmesh() {
        let now = Instant::now();
        let land = Terrain::new(TerrainView { map_id: ELTNEN, origin: [0.0, 0.0], cell: 100.0, rows: 31, cols: 31, heights: "t".repeat(31 * 31) });
        let bots = vec![BotSummary { dead: true, ..bot(1, ELTNEN, 1000.0, 1000.0) }, bot(2, ELTNEN, 1500.0, 1500.0), bot(3, ELTNEN, 2000.0, 2000.0)];
        let snap = Snapshot { bots, terrain: HashMap::from([(ELTNEN, land)]), deaths: Some(vec![death(2, ELTNEN, 700.0, 700.0, 100.0, now)]), ..Default::default() };
        let mut data = b"0 0 31 100 100\n".to_vec();
        data.extend([255, 60, 120, 40].repeat(10000));
        let art = Art::read(&data).map(Arc::new);
        let cells = |a: &mut App| {
            let mut term = Terminal::new(TestBackend::new(160, 60)).unwrap();
            let rows = a.visible(&snap.bots);
            term.draw(|f| draw(f, a, &snap, &rows, f.area(), now)).unwrap();
            // (without the title)
            term.backend().buffer().content()[160..].to_vec()
        };
        let new = |art: &Option<Arc<Art>>| {
            let mut a = App { animate: false, selected: Some(1), ..app(&snap, now) };
            a.world.hide_deaths = true;
            a.world.zoom = 4.0;
            a.world.middle = Some([1500.0, 1500.0]);
            a.world.art.insert((ELTNEN, None), art.clone());
            a
        };
        let (mut with, mut without) = (new(&art), new(&None));
        let (map, plain) = (cells(&mut with), cells(&mut without));
        let ground = rgb(mix([24, 28, 38], [78, 84, 100], 0.9));
        assert!(plain.iter().any(|c| c.bg == ground) && !map.iter().any(|c| c.bg == ground), "no navmesh on the map");
        let faint = faint_rgb(faint(1.0, [60, 120, 40]));
        assert!(map.iter().filter(|c| c.symbol() == "@" && c.fg == faint).count() > 1000);
        assert!(screen(&mut with, &snap, 160, 60, now)[0].contains(" map "));
        assert!(screen(&mut without, &snap, 160, 60, now)[0].contains(" no map image "));
        let all = screen(&mut with, &snap, 160, 60, now).join("\n");
        assert!(all.contains(" Bot1 ") && all.contains("Bot2") && all.contains("Bot3"), "names stay whole: {all}");
        assert!(map.iter().filter(|c| c.bg == rgb([235, 240, 255])).all(|c| c.symbol() == " "), "nothing on the dead bot's cell");
        // the bots' dots win over the characters
        assert!(map.iter().any(|c| c.fg == rgb(side_rgb(&snap.bots[1])) && !c.symbol().is_ascii()));
        with.world.hide_deaths = false;
        assert!(screen(&mut with, &snap, 160, 60, now).join("\n").contains('X'));
        with.world.hide_deaths = true;

        press(&mut with, &snap, KeyCode::Char('b'));
        assert_eq!(cells(&mut with), plain, "the navmesh mode is what it was");
        assert!(screen(&mut with, &snap, 160, 60, now)[0].contains(" navmesh "));
        press(&mut with, &snap, KeyCode::Char('b'));
        assert_eq!(cells(&mut with), map);
    }

    /// A picture of part of a map still shows the bots beside it.
    #[test]
    fn bots_beside_the_picture() {
        let art = Art::read(&[&b"1000 1000 100 10 10\n"[..], &[b'@'; 400]].concat()).unwrap();
        let (inside, north, lost) = (bot(1, ELTNEN, 1500.0, 1500.0), bot(2, ELTNEN, 700.0, 1500.0), bot(3, ELTNEN, 1500.0, 99999.0));
        assert_eq!(framed(Some(&art), 3072.0, &[&inside, &lost]), ([1000.0; 2], [1000.0; 2]));
        assert_eq!(framed(Some(&art), 3072.0, &[&inside, &north]), ([640.0, 1000.0], [1360.0, 1000.0]));
    }

    /// Spawns of the server, and flights in between.
    #[test]
    fn layers_by_height() {
        for (x, y, z, layer) in [
            (869.0, 2743.0, 1550.0, Layer::Lower), // Primum Landing
            (2130.0, 1940.0, 1600.0, Layer::Lower), // under the core
            (2136.0, 1931.0, 2323.0, Layer::Core), // Divine Fortress
            (1873.0, 1833.0, 2268.0, Layer::Core),
            (2498.0, 2116.0, 2850.0, Layer::Upper), // Kysis Fortress, beside the core
            (2145.0, 1947.0, 2900.0, Layer::Upper),
            (710.0, 2964.0, 2560.0, Layer::Upper), // Asteria Fortress
            (710.0, 2964.0, 2000.0, Layer::Lower),
            (2136.0, 1931.0, 2000.0, Layer::Core),
        ] {
            assert_eq!(Layer::of(x, y, z), layer, "{x} {y} {z}");
        }
    }

    /// Reshanta shows a layer at a time: by itself the selected bot's or the busiest, or `z`.
    #[test]
    fn a_layer_at_a_time() {
        let t0 = Instant::now();
        let at = |s: f32| t0 + Duration::from_secs_f32(s);
        let there = |i, x, y, z| BotSummary { z, map_type: "ABYSS".into(), ..bot(i, RESHANTA, x, y) };
        let (low, high) = (|i: u32| there(i, 900.0 + i as f32 * 90.0, 2700.0, 1550.0), |i: u32| there(i, 700.0 + i as f32 * 90.0, 2900.0, 2900.0));
        let died = |i, z| Fallen::new(DeathView { index: i, map_id: RESHANTA, x: 2136.0, y: 1931.0, z, ..Default::default() }, 100.0, t0);
        let mut snap = Snapshot { bots: vec![low(1), low(2), high(3), there(4, 2136.0, 1931.0, 2323.0)], deaths: Some(vec![died(1, 1550.0), died(2, 2300.0)]), ..Default::default() };
        let mut a = App { animate: false, ..app(&snap, t0) };
        a.world.map = Some(RESHANTA);
        let title = |a: &mut App, snap: &Snapshot, t: f32| screen(a, snap, 200, 50, at(t))[0].clone();
        let first = title(&mut a, &snap, 0.0);
        assert!(first.contains(" Reshanta · Lower ■ 2 X 1 +2 on other layers ") && first.contains(" z layer: auto "), "{first}");

        // most of them fly up: it waits, and a moment there doesn't count
        let before = snap.bots.clone();
        snap.bots[1] = high(2);
        assert!(title(&mut a, &snap, 1.0).contains("Lower"));
        snap.bots = before;
        assert!(title(&mut a, &snap, 2.0).contains("Lower"));
        snap.bots[1] = high(2);
        assert!(title(&mut a, &snap, 5.0).contains("Lower"));
        assert!(title(&mut a, &snap, 7.9).contains("Lower"));
        assert!(title(&mut a, &snap, 8.1).contains(" Upper ■ 2 +2 on other layers "));

        // z: each layer, however many are there, then by itself again
        for expected in ["Lower", "Core", "Upper"] {
            press(&mut a, &snap, KeyCode::Char('z'));
            for t in [9.0, 20.0] {
                assert!(title(&mut a, &snap, t).contains(&format!("Reshanta · {expected} ")));
            }
        }
        press(&mut a, &snap, KeyCode::Char('z'));
        assert!(title(&mut a, &snap, 21.0).contains(" z layer: auto "));

        // selecting goes there at once, pinned or not
        press(&mut a, &snap, KeyCode::Char('z'));
        title(&mut a, &snap, 22.0);
        a.selected = Some(4);
        let all = screen(&mut a, &snap, 200, 50, at(22.1));
        assert!(all[0].contains("Reshanta · Core ■ 1 X 1 +3"), "{}", all[0]);
        a.world.zoom = 4.0;
        let all = screen(&mut a, &snap, 200, 50, at(22.2))[1..].iter().map(|l| l.chars().skip(27).take(135).collect::<String>()).collect::<String>();
        assert!(all.contains("Bot4") && !all.contains("Bot3") && !all.contains("Bot1"), "names of this layer only");
        a.world.marker = Some(0);
        assert!(title(&mut a, &snap, 22.3).contains("Lower"), "a death's layer");
        press(&mut a, &snap, KeyCode::Char('n'));
        assert!(title(&mut a, &snap, 22.4).contains("Core"), "the Xs of two layers are never one");

        // the navmesh has no layers, and other maps don't either
        press(&mut a, &snap, KeyCode::Char('b'));
        assert!(title(&mut a, &snap, 23.0).contains(" Reshanta ■ 4 X 2 "));
        let was = a.world.pinned;
        press(&mut a, &snap, KeyCode::Char('z'));
        assert_eq!(a.world.pinned, was);
    }

    /// Bots on other layers are small dots of no side.
    #[test]
    fn dots_of_other_layers() {
        let now = Instant::now();
        let there = |i, x, z| BotSummary { z, ..bot(i, RESHANTA, x, 1000.0) };
        let snap = Snapshot { bots: vec![there(1, 1000.0, 1500.0), there(2, 1000.0, 1500.0), there(3, 3000.0, 2900.0)], ..Default::default() };
        let mut a = App { animate: false, ..app(&snap, now) };
        a.world.map = Some(RESHANTA);
        let mut term = Terminal::new(TestBackend::new(200, 60)).unwrap();
        term.draw(|f| draw(f, &mut a, &snap, &snap.bots, f.area(), now)).unwrap();
        let count = |c: Color| term.backend().buffer().content().iter().filter(|x| x.fg == c && ('\u{2801}'..='\u{28ff}').contains(&x.symbol().chars().next().unwrap())).count();
        assert!((1..=2).contains(&count(rgb([128, 134, 148]))));
        assert!((1..=4).contains(&count(rgb(side_rgb(&snap.bots[0])))));
    }

    /// Names of places: `p` hides them, none runs into another, and bots, Xs and their names come first.
    #[test]
    fn names_of_places() {
        let now = Instant::now();
        // (Beluslan's Malek Mine, where the bot, the X and the names compete)
        let mine = places::on(BELUSLAN).iter().find(|p| p.name == "Malek Mine").unwrap().at;
        let snap = |bots: Vec<BotSummary>, deaths| Snapshot { bots, deaths: Some(deaths), ..Default::default() };
        let empty = snap(vec![bot(1, BELUSLAN, 100.0, 100.0)], vec![]);
        let new = |s: &Snapshot| {
            let mut a = App { animate: false, ..app(s, now) };
            a.world.map = Some(BELUSLAN);
            a
        };
        for (w, h) in [(200, 56), (120, 40), (80, 24)] {
            let all = screen(&mut new(&empty), &empty, w, h, now).join("\n");
            let there = places::on(BELUSLAN).iter().filter(|p| p.rank == 1 && all.contains(&format!(" {} ", p.name))).count();
            assert!(there >= if w > 150 { 20 } else { 8 }, "{there} at {w}x{h}: {all}");
        }
        let mut a = new(&empty);
        assert!(screen(&mut a, &empty, 200, 56, now).join("\n").contains(" Malek Mine "));
        press(&mut a, &empty, KeyCode::Char('p'));
        assert!(!screen(&mut a, &empty, 200, 56, now).join("\n").contains("Malek"));
        // small ones only when zoomed in, away from the big ones
        press(&mut a, &empty, KeyCode::Char('p'));
        assert!(!screen(&mut a, &empty, 200, 56, now).join("\n").contains("Malek Mine Workshop"));
        (a.world.zoom, a.world.middle) = (8.0, Some(places::on(BELUSLAN).iter().find(|p| p.name == "Malek Mine Workshop").unwrap().at));
        assert!(screen(&mut a, &empty, 200, 56, now).join("\n").contains(" Malek Mine Workshop "));

        // a bot on the name shows through it, the selected one's name and an X replace it
        let on_it = snap(vec![bot(1, BELUSLAN, mine[0], mine[1])], vec![]);
        let mut a = new(&on_it);
        let all = screen(&mut a, &on_it, 200, 56, now).join("\n");
        assert!(!all.contains(" Malek Mine ") && all.contains("Malek"), "{all}");
        a.selected = Some(1);
        let all = screen(&mut a, &on_it, 200, 56, now)[1..].iter().map(|l| l.chars().skip(27).take(135).collect::<String>()).collect::<String>();
        assert!(all.contains(" Bot1 ") && !all.contains("Malek Min"), "no half names: {all}");
        let dead = snap(vec![bot(1, BELUSLAN, 100.0, 100.0)], vec![death(1, BELUSLAN, mine[0], mine[1], 100.0, now)]);
        let all = screen(&mut new(&dead), &dead, 200, 56, now).join("\n");
        assert!(all.contains('X') && !all.contains("Malek Min"), "{all}");
    }

    /// The selected bot is marked whole wherever in its character it stands: one shape in the
    /// middle of a ring, no block of one character.
    #[test]
    fn the_selected_bot_is_marked_whole() {
        let empty = |c: &Canvas| c.cells.iter().filter(|(_, bits, _)| *bits != 0).count();
        let area = Rect::new(0, 0, 20, 10);
        for i in 0..64 {
            let (flying, dots, i) = if i < 32 { (false, 16, i) } else { (true, 8, i - 32) };
            let (dx, dy) = ((i % 4) as f32 * 0.5, (i / 4) as f32 * 0.5);
            let mut c = Canvas::new(area, View { middle: [0.0, 0.0], scale: 1.0, map: 0 });
            c.ring([dy, dx], HALO, SPARK, Color::White);
            let ring = empty(&c);
            let before: Vec<_> = c.cells.iter().map(|c| c.1).collect();
            c.big_bot([dy, dx], flying, Color::Red);
            let bot: Vec<_> = c.cells.iter().zip(&before).filter(|(c, _)| c.0 == RING).collect();
            assert!(ring > 0 && bot.iter().all(|(_, was)| **was == 0), "the ring stays whole at {dx} {dy}");
            assert_eq!(bot.iter().map(|(c, _)| c.1.count_ones()).sum::<u32>(), dots, "all of it at {dx} {dy}");
        }
    }

    /// The card of a bot and the text of an X say where.
    #[test]
    fn where_it_is() {
        let now = Instant::now();
        let there = |i| BotSummary { z: 2323.0, map_name: "Reshanta".into(), ..bot(i, RESHANTA, 2136.0, 1931.0) };
        let mut d = death(1, RESHANTA, 2136.0, 1931.0, 100.0, now);
        d.d.z = 2323.0;
        let snap = Snapshot { bots: vec![there(1)], deaths: Some(vec![d]), ..Default::default() };
        let mut a = App { animate: false, selected: Some(1), ..app(&snap, now) };
        a.world.map = Some(RESHANTA);
        assert!(screen(&mut a, &snap, 200, 56, now).join("\n").contains("Reshanta, Divine Fortress"));
        a.world.marker = Some(0);
        assert!(screen(&mut a, &snap, 100, 40, now).join("\n").contains("Bot1 (level 30) to Mosbear at Divine Fortress, "));
        let wide = screen(&mut a, &snap, 200, 56, now);
        assert!(wide.iter().any(|l| l.chars().skip(164).collect::<String>().contains("Divine Fortress")));
    }

    /// Escape lets go of an X, then of the bot, then clears the filters; the next drawing doesn't
    /// select a bot again, the Bots tab does.
    #[test]
    fn escape() {
        let now = Instant::now();
        let snap = Snapshot { bots: vec![bot(1, ELTNEN, 900.0, 900.0), bot(2, ELTNEN, 1500.0, 1500.0)], deaths: Some(vec![death(1, ELTNEN, 700.0, 700.0, 100.0, now)]), ..Default::default() };
        let mut a = App { animate: false, ..app(&snap, now) };
        (a.world.map, a.selected) = (Some(ELTNEN), Some(2));
        let go = |a: &mut App| {
            a.sync_selection(&a.visible(&snap.bots));
            screen(a, &snap, 160, 50, now);
        };
        go(&mut a);
        press(&mut a, &snap, KeyCode::Char('f'));
        go(&mut a);
        let view = a.world.view;
        a.world.marker = Some(0);
        a.filter_line = "lvl:>1".into();
        press(&mut a, &snap, KeyCode::Esc);
        assert_eq!((a.world.marker, a.selected), (None, Some(2)));
        press(&mut a, &snap, KeyCode::Esc);
        go(&mut a);
        assert_eq!((a.selected, a.world.follow, a.filter_line.as_str()), (None, false, "lvl:>1"));
        assert_eq!(a.world.view, view, "it stays there");
        press(&mut a, &snap, KeyCode::Char('f'));
        assert!(!a.world.follow, "nobody to follow");
        press(&mut a, &snap, KeyCode::Esc);
        assert!(a.filter_line.is_empty());
        press(&mut a, &snap, KeyCode::Char('j'));
        assert!(a.selected.is_some());
        press(&mut a, &snap, KeyCode::Esc);
        a.tab = Tab::Bots;
        go(&mut a);
        assert_eq!(a.selected, Some(2), "the list needs one");
    }

    /// Dragging and H J K L move a zoomed map, and end following; the place under the mouse stays there.
    #[test]
    fn moving_the_map() {
        let now = Instant::now();
        let snap = Snapshot { bots: vec![bot(1, ELTNEN, 1500.0, 1500.0)], ..Default::default() };
        let mut a = App { animate: false, ..app(&snap, now) };
        a.world.map = Some(ELTNEN);
        let go = |a: &mut App| {
            screen(a, &snap, 160, 50, now);
            a.world.view.unwrap()
        };
        let whole = go(&mut a);
        press(&mut a, &snap, KeyCode::Char('L'));
        assert_eq!(go(&mut a), whole, "all of it is in sight");
        (a.world.zoom, a.world.middle, a.world.follow) = (4.0, Some([1500.0, 1500.0]), false);
        let v = go(&mut a);
        for (key, i, sign) in [('H', 1, -1.0), ('L', 1, 1.0), ('K', 0, -1.0), ('J', 0, 1.0)] {
            let before = go(&mut a);
            press(&mut a, &snap, KeyCode::Char(key));
            let after = go(&mut a);
            assert!((after.middle[i] - before.middle[i]) * sign > 50.0 && after.middle[1 - i] == before.middle[1 - i], "{key}");
        }
        assert!(distance(go(&mut a).middle, v.middle) < 0.1, "there and back");
        a.key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT), &snap);
        assert!(go(&mut a).middle[1] > v.middle[1] && a.tab == Tab::World);
        a.world.follow = true;
        go(&mut a);
        let grabbed = a.world.place(80, 25).unwrap();
        a.world.hold(80, 25);
        a.world.drag(70, 20);
        go(&mut a);
        assert!(distance(a.world.place(70, 20).unwrap(), grabbed) < 0.1 && !a.world.follow);
        a.world.let_go();
        a.world.drag(10, 10);
        assert!(distance(a.world.place(70, 20).unwrap(), grabbed) < 0.1);
        for _ in 0..50 {
            press(&mut a, &snap, KeyCode::Char('H'));
            go(&mut a);
        }
        let edge = go(&mut a);
        press(&mut a, &snap, KeyCode::Char('L'));
        assert!(go(&mut a).middle[1] > edge.middle[1], "it doesn't run on beyond the edge");
    }

    /// The overview, zoomed in only: every bot at its place, and a frame around what is in sight.
    #[test]
    fn overview() {
        let now = Instant::now();
        let snap = Snapshot { bots: vec![bot(1, ELTNEN, 100.0, 100.0), bot(2, ELTNEN, 2900.0, 2900.0)], ..Default::default() };
        let mut a = App { animate: false, ..app(&snap, now) };
        (a.world.map, a.world.hide_places) = (Some(ELTNEN), true);
        let corner = |a: &mut App| {
            let mut term = Terminal::new(TestBackend::new(100, 60)).unwrap();
            term.draw(|f| draw(f, a, &snap, &snap.bots, f.area(), now)).unwrap();
            let buf = term.backend().buffer().clone();
            let count = |c: Color, x: std::ops::Range<u16>, y: std::ops::Range<u16>| y.flat_map(|y| x.clone().map(move |x| (x, y))).filter(|p| buf[*p].fg == c).count();
            // (10 rows and 20 columns inside its frame, at the bottom right)
            (count(rgb(side_rgb(&snap.bots[0])), 78..98, 48..58), count(rgb([230, 234, 245]), 78..98, 48..58))
        };
        assert_eq!(corner(&mut a).1, 0);
        (a.world.zoom, a.world.middle) = (4.0, Some([1500.0, 1500.0]));
        let (bots, frame) = corner(&mut a);
        assert_eq!(bots, 2);
        assert!((8..=24).contains(&frame), "{frame}");
    }

    /// Lava glows where there is some, and only when animated.
    #[test]
    fn lava_glows() {
        let t0 = Instant::now();
        let snap = Snapshot { bots: vec![bot(1, ELTNEN, 100.0, 100.0)], ..Default::default() };
        let mut data = b"0 0 31 100 100\n".to_vec();
        data.extend([120, 200, 80, 20].repeat(10000));
        let art = Art::read(&data).map(Arc::new);
        for (map, animate, moves) in [(ELTNEN, true, true), (ELTNEN, false, false), (BELUSLAN, true, false)] {
            let mut a = App { animate, started: Some(t0), ..app(&snap, t0) };
            (a.world.map, a.world.hide_places) = (Some(map), true);
            a.world.art.insert((map, None), art.clone());
            let mut at = |ms| {
                let mut term = Terminal::new(TestBackend::new(70, 40)).unwrap();
                // (no bots: only the land can move)
                let none = Snapshot::default();
                term.draw(|f| draw(f, &mut a, &none, &[], f.area(), t0 + Duration::from_millis(ms))).unwrap();
                term.backend().buffer().clone()
            };
            at(0);
            assert_eq!(at(5000) != at(6000), moves, "{map} {animate}");
        }
    }

    /// Blue is water with waves, but in Reshanta aether that twinkles.
    #[test]
    fn aether_is_no_water() {
        let mut data = b"0 0 41 100 100\n".to_vec();
        data.extend([5, 20, 90, 160].repeat(10000));
        let art = Art::read(&data).unwrap();
        for (map, crest, not) in [(ELTNEN, '~', '*'), (RESHANTA, '*', '~')] {
            let area = Rect::new(0, 0, 70, 40);
            let mut c = Canvas::new(area, view_of(map, ([0.0; 2], [4100.0; 2]), area, ZOOMS.0, None));
            c.picture(&art);
            c.shimmer(5.0);
            let has = |l| c.art.iter().flatten().any(|a| a.0 == l);
            assert!(has(crest) && !has(not), "{map}");
        }
    }

    /// Without animation nothing moves; with it the water, the ring and the sparks do, and another
    /// map sweeps in.
    #[test]
    fn motion() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let snap = Snapshot { bots: (1..5).map(|i| BotSummary { motion: Motion::Fighting, ..bot(i, ELTNEN, 1500.0 + i as f32, 1500.0) }).collect(), ..Default::default() };
        let mut data = b"0 0 31 100 100\n".to_vec();
        data.extend([200, 20, 90, 160].repeat(10000));
        let art = Art::read(&data).map(Arc::new);
        for animate in [false, true] {
            let mut a = App { animate, started: Some(t0), selected: Some(1), ..app(&snap, t0) };
            (a.world.map, a.world.hide_places) = (Some(ELTNEN), true);
            a.world.art.insert((ELTNEN, None), art.clone());
            a.world.art.insert((BELUSLAN, None), art.clone());
            let cells = |a: &mut App, ms| {
                let mut term = Terminal::new(TestBackend::new(70, 40)).unwrap();
                term.draw(|f| draw(f, a, &snap, &snap.bots, f.area(), at(ms))).unwrap();
                term.backend().buffer().clone()
            };
            cells(&mut a, 0);
            let (one, two) = (cells(&mut a, 5000), cells(&mut a, 6000));
            assert_eq!(one != two, animate);
            let tinted = |b: &Buffer| b.content().iter().filter(|c| c.bg != Color::Reset).count();
            a.world.map = Some(BELUSLAN);
            let (start, end) = (tinted(&cells(&mut a, 7000)), tinted(&cells(&mut a, 7600)));
            assert_eq!(start < end / 4, animate, "{start} of {end}");
        }
    }

    /// Every size, with and without land, moving or not, in the middle of a flash.
    #[test]
    fn draws_at_any_size() {
        let now = Instant::now();
        let land = Terrain::new(TerrainView { map_id: ELTNEN, origin: [0.0, 0.0], cell: 100.0, rows: 30, cols: 30, heights: "abcdefghijklmnopqrst  tttttttt".repeat(30) }).unwrap();
        let mut bots = vec![bot(1, ELTNEN, 200.0, 200.0), BotSummary { flying: true, ..bot(2, ELTNEN, 2900.0, 2900.0) }, BotSummary { motion: Motion::Fighting, ..bot(3, ELTNEN, -500.0, 99999.0) }];
        for b in &mut bots {
            b.group = Some(7);
        }
        for terrain in [HashMap::new(), HashMap::from([(ELTNEN, Some(land.clone()))]), HashMap::from([(ELTNEN, None)])] {
            let snap = Snapshot { bots: bots.clone(), deaths: Some(vec![death(1, ELTNEN, 0.0, 0.0, 0.0, now), death(2, ELTNEN, 2990.0, 2990.0, 0.0, now)]), terrain, ..Default::default() };
            for (w, h) in [(200, 50), (118, 24), (76, 20), (30, 8), (5, 3), (1, 1)] {
                for animate in [true, false] {
                    let mut a = App { animate, started: Some(now), ..app(&snap, now) };
                    a.selected = Some(2);
                    a.tracker.update(&snap, now);
                    a.world.art.insert((ELTNEN, None), Art::read(b"500 0 900 2 2\n azbycxdwevf@@@@").filter(|_| w % 4 != 0).map(Arc::new));
                    for ms in [0, 200, 700, 2000] {
                        a.world.zoom = 1.0 + ms as f32 / 150.0;
                        screen(&mut a, &snap, w, h, now + Duration::from_millis(ms));
                        a.world.marker = (ms > 500).then_some(0);
                    }
                }
            }
        }
        assert!(Terrain::new(TerrainView { rows: 5, cols: 5, cell: 1.0, heights: "abc".into(), ..Default::default() }).is_none());
        assert_eq!(land.height(150.0, 50.0), Some(0.0));
        assert_eq!((land.height(0.0, 2050.0), land.height(-1.0, 0.0)), (None, None));
    }
}
