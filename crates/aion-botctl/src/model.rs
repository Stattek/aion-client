//! What the screens show, apart from drawing: the bot filter, sorting, and time totals by group.

use std::collections::{BTreeMap, HashSet};

use aion_botview::{Activity, BotSummary, BotTime, Motion};

/// A number test from the filter line: `25`, `20-30`, `<50`, `<=50`, `>20`, `>=20`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Num {
    Eq(f64),
    Between(f64, f64),
    Lt(f64),
    Le(f64),
    Gt(f64),
    Ge(f64),
}

impl Num {
    fn parse(s: &str) -> Option<Num> {
        let f = |v: &str| v.trim().parse::<f64>().ok();
        Some(if let Some(v) = s.strip_prefix("<=") {
            Num::Le(f(v)?)
        } else if let Some(v) = s.strip_prefix(">=") {
            Num::Ge(f(v)?)
        } else if let Some(v) = s.strip_prefix('<') {
            Num::Lt(f(v)?)
        } else if let Some(v) = s.strip_prefix('>') {
            Num::Gt(f(v)?)
        } else if let Some((a, b)) = s.split_once('-') {
            Num::Between(f(a)?, f(b)?)
        } else {
            Num::Eq(f(s)?)
        })
    }

    fn test(self, v: f64) -> bool {
        match self {
            Num::Eq(a) => v == a,
            Num::Between(a, b) => v >= a.min(b) && v <= a.max(b),
            Num::Lt(a) => v < a,
            Num::Le(a) => v <= a,
            Num::Gt(a) => v > a,
            Num::Ge(a) => v >= a,
        }
    }
}

/// One term of the filter line; terms are ANDed.
#[derive(Debug, Clone, PartialEq)]
pub enum Term {
    /// `race:asmo` (prefix of `Elyos`/`Asmodian`).
    Race(String),
    /// `class:cle` (prefix of the class name).
    Class(String),
    /// `lvl:20-30` (also `level:`).
    Level(Num),
    /// `hp:<50` (percent).
    Hp(Num),
    /// `mp:<30` (percent).
    Mp(Num),
    /// `map:altgard` (part of the map name, or its id).
    Map(String),
    /// `act:siege` (prefix of the activity name).
    Activity(String),
    /// `conn:recon` (prefix of the connection state).
    Conn(String),
    /// Plain text: part of the name, the account, what it is doing or its focus.
    Text(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub terms: Vec<Term>,
    /// Terms that didn't parse (shown so a typo isn't silently ignored).
    pub bad: Vec<String>,
}

impl Filter {
    pub fn parse(line: &str) -> Filter {
        let mut f = Filter::default();
        for word in line.split_whitespace() {
            let lower = word.to_lowercase();
            let term = match lower.split_once(':') {
                Some((key, value)) if !value.is_empty() => match key {
                    "race" | "r" => Some(Term::Race(value.into())),
                    "class" | "c" => Some(Term::Class(value.into())),
                    "lvl" | "level" | "l" => Num::parse(value).map(Term::Level),
                    "hp" => Num::parse(value).map(Term::Hp),
                    "mp" => Num::parse(value).map(Term::Mp),
                    "map" | "m" => Some(Term::Map(value.into())),
                    "act" | "activity" | "a" => Some(Term::Activity(value.into())),
                    "conn" => Some(Term::Conn(value.into())),
                    _ => None,
                },
                Some(_) => None,
                None => Some(Term::Text(lower.clone())),
            };
            match term {
                Some(t) => f.terms.push(t),
                None => f.bad.push(word.to_string()),
            }
        }
        f
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn matches(&self, b: &BotSummary) -> bool {
        self.terms.iter().all(|t| term_matches(t, b))
    }
}

/// A class as the game names it (the server's `PlayerClass` names: `SPIRIT_MASTER` is the
/// Spiritmaster, `RIDER` the Aethertech); empty while unknown.
pub fn class_label(class: &str) -> String {
    match class {
        "" => String::new(),
        "SPIRIT_MASTER" => "Spiritmaster".into(),
        "RIDER" => "Aethertech".into(),
        c => {
            let lower = c.to_lowercase();
            let mut chars = lower.chars();
            chars.next().map(|f| f.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

/// The starting class a class grew out of (itself for a starting class).
pub fn archetype(class: &str) -> &'static str {
    match class {
        "WARRIOR" | "GLADIATOR" | "TEMPLAR" => "WARRIOR",
        "SCOUT" | "ASSASSIN" | "RANGER" => "SCOUT",
        "MAGE" | "SORCERER" | "SPIRIT_MASTER" => "MAGE",
        "PRIEST" | "CLERIC" | "CHANTER" => "PRIEST",
        "ENGINEER" | "GUNNER" | "RIDER" => "ENGINEER",
        "ARTIST" | "BARD" => "ARTIST",
        _ => "",
    }
}

fn term_matches(t: &Term, b: &BotSummary) -> bool {
    let starts = |have: &str, want: &str| have.to_lowercase().starts_with(want);
    match t {
        Term::Race(r) => starts(&b.race, r),
        Term::Class(c) => starts(&b.class, c) || starts(&b.class.replace('_', " "), c) || starts(&class_label(&b.class), c),
        Term::Level(n) => n.test(b.level as f64),
        Term::Hp(n) => n.test(b.hp_pct() as f64),
        Term::Mp(n) => n.test(b.mp_pct() as f64),
        Term::Map(m) => b.map_name.to_lowercase().contains(m.as_str()) || b.map_id.to_string() == *m,
        Term::Activity(a) => b.activity.name().starts_with(a.as_str()),
        Term::Conn(c) => b.conn.label().starts_with(c.as_str()),
        Term::Text(s) => {
            [&b.name, &b.account, &b.doing, &b.focus].iter().any(|f| f.to_lowercase().contains(s.as_str())) || b.index.to_string() == *s
        }
    }
}

/// Quick filters cycled with keys (race `r`, class `c`), on top of the filter line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Quick {
    pub race: Option<String>,
    pub class: Option<String>,
}

impl Quick {
    pub fn matches(&self, b: &BotSummary) -> bool {
        self.race.as_ref().is_none_or(|r| &b.race == r) && self.class.as_ref().is_none_or(|c| &b.class == c)
    }
}

/// The next value of a cycle through `options` (none → first → … → last → none).
pub fn cycle(now: &Option<String>, options: &[String]) -> Option<String> {
    match now {
        None => options.first().cloned(),
        Some(v) => options.iter().position(|o| o == v).and_then(|i| options.get(i + 1)).cloned(),
    }
}

/// The distinct values of a field, sorted (for the quick filter cycles).
pub fn distinct(bots: &[BotSummary], field: impl Fn(&BotSummary) -> &str) -> Vec<String> {
    let mut v: Vec<String> = bots.iter().map(|b| field(b).to_string()).filter(|s| !s.is_empty()).collect();
    v.sort();
    v.dedup();
    v
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    #[default]
    Index,
    Name,
    Race,
    Class,
    Level,
    Hp,
    Map,
    Activity,
    Deaths,
    Xp,
}

impl SortKey {
    pub const ALL: [SortKey; 10] = [
        SortKey::Index,
        SortKey::Name,
        SortKey::Race,
        SortKey::Class,
        SortKey::Level,
        SortKey::Hp,
        SortKey::Map,
        SortKey::Activity,
        SortKey::Deaths,
        SortKey::Xp,
    ];

    pub fn next(self) -> SortKey {
        let i = SortKey::ALL.iter().position(|k| *k == self).unwrap_or(0);
        SortKey::ALL[(i + 1) % SortKey::ALL.len()]
    }

    pub fn name(self) -> &'static str {
        match self {
            SortKey::Index => "n",
            SortKey::Name => "name",
            SortKey::Race => "race",
            SortKey::Class => "class",
            SortKey::Level => "lvl",
            SortKey::Hp => "hp",
            SortKey::Map => "map",
            SortKey::Activity => "activity",
            SortKey::Deaths => "deaths",
            SortKey::Xp => "xp",
        }
    }

    /// Whether the biggest come first without `reverse`: that is what one looks for in these.
    pub fn biggest_first(self) -> bool {
        matches!(self, SortKey::Deaths | SortKey::Xp)
    }
}

/// Sorts by `key` (ties by index), the other way round with `reverse`.
pub fn sort(bots: &mut [BotSummary], key: SortKey, reverse: bool) {
    bots.sort_by(|a, b| {
        let o = match key {
            SortKey::Index => a.index.cmp(&b.index),
            SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortKey::Race => a.race.cmp(&b.race),
            SortKey::Class => a.class.cmp(&b.class),
            SortKey::Level => a.level.cmp(&b.level),
            SortKey::Hp => a.hp_pct().cmp(&b.hp_pct()),
            SortKey::Map => a.map_name.cmp(&b.map_name),
            SortKey::Activity => a.activity.cmp(&b.activity),
            SortKey::Deaths => b.deaths.cmp(&a.deaths),
            SortKey::Xp => b.xp_gained.cmp(&a.xp_gained),
        };
        let o = if reverse { o.reverse() } else { o };
        o.then(a.index.cmp(&b.index))
    });
}

/// How the time tab groups bots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupBy {
    #[default]
    All,
    Race,
    Class,
    Level,
}

impl GroupBy {
    pub fn next(self) -> GroupBy {
        match self {
            GroupBy::All => GroupBy::Race,
            GroupBy::Race => GroupBy::Class,
            GroupBy::Class => GroupBy::Level,
            GroupBy::Level => GroupBy::All,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            GroupBy::All => "all bots",
            GroupBy::Race => "race",
            GroupBy::Class => "class",
            GroupBy::Level => "level band",
        }
    }

    fn key(self, b: &BotTime) -> String {
        match self {
            GroupBy::All => "all bots".into(),
            GroupBy::Race => if b.race.is_empty() { "?".into() } else { b.race.clone() },
            GroupBy::Class => if b.class.is_empty() { "?".into() } else { b.class.clone() },
            GroupBy::Level => level_band(b.level),
        }
    }
}

/// `1-9`, `10-19`, … (`?` before the level is known).
pub fn level_band(level: u16) -> String {
    match level {
        0 => "?".into(),
        1..=9 => "1-9".into(),
        l => format!("{}-{}", l / 10 * 10, l / 10 * 10 + 9),
    }
}

/// Time totals of a group of bots.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimeGroup {
    pub name: String,
    pub bots: usize,
    pub activity_s: BTreeMap<Activity, f64>,
    pub motion_s: BTreeMap<Motion, f64>,
    /// Bots on each activity right now.
    pub activity_now: BTreeMap<Activity, usize>,
    pub motion_now: BTreeMap<Motion, usize>,
}

impl TimeGroup {
    pub fn total_s(&self) -> f64 {
        self.activity_s.values().sum()
    }
}

/// Sums the bots (those in `only`, if given) into groups, in key order (level bands by level).
pub fn group_times(bots: &[BotTime], by: GroupBy, only: Option<&HashSet<u32>>) -> Vec<TimeGroup> {
    let mut groups: BTreeMap<(u16, String), TimeGroup> = BTreeMap::new();
    for b in bots.iter().filter(|b| only.is_none_or(|o| o.contains(&b.index))) {
        let name = by.key(b);
        let order = if by == GroupBy::Level { b.level / 10 } else { 0 };
        let g = groups.entry((order, name.clone())).or_insert_with(|| TimeGroup { name, ..Default::default() });
        g.bots += 1;
        for (a, s) in &b.activity_s {
            *g.activity_s.entry(*a).or_default() += s;
        }
        for (m, s) in &b.motion_s {
            *g.motion_s.entry(*m).or_default() += s;
        }
        *g.activity_now.entry(b.activity).or_default() += 1;
        *g.motion_now.entry(b.motion).or_default() += 1;
    }
    groups.into_values().collect()
}

/// `950`, `12.3k`, `121.4M`: at most six characters up to a trillion.
pub fn short(n: f64) -> String {
    match n.abs() {
        a if a < 999.5 => format!("{n:.0}"),
        a if a < 999_950.0 => format!("{:.1}k", n / 1e3),
        a if a < 999_950_000.0 => format!("{:.1}M", n / 1e6),
        _ => format!("{:.1}G", n / 1e9),
    }
}

/// Every digit, in groups of three: `10,000,000`.
pub fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `1h02m`, `4m05s`, `12s`.
pub fn duration(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(index: u32, name: &str, race: &str, class: &str, level: u16, hp: u32) -> BotSummary {
        BotSummary {
            index,
            name: name.into(),
            race: race.into(),
            class: class.into(),
            level,
            hp,
            max_hp: 100,
            map_name: "Altgard".into(),
            map_id: 220030000,
            ..Default::default()
        }
    }

    #[test]
    fn filter_terms() {
        let f = Filter::parse("race:asmo class:cle lvl:20-30 hp:<50");
        assert_eq!(f.terms.len(), 4);
        assert!(f.bad.is_empty());
        assert!(f.matches(&bot(1, "Bota", "Asmodian", "CLERIC", 25, 40)));
        assert!(!f.matches(&bot(2, "Botb", "Elyos", "CLERIC", 25, 40)), "race");
        assert!(!f.matches(&bot(3, "Botc", "Asmodian", "CHANTER", 25, 40)), "class");
        assert!(!f.matches(&bot(4, "Botd", "Asmodian", "CLERIC", 31, 40)), "level");
        assert!(!f.matches(&bot(5, "Bote", "Asmodian", "CLERIC", 25, 50)), "hp is < 50, not <=");
        let f = Filter::parse("map:altg lvl:>=10 bOtA");
        assert!(f.matches(&bot(1, "Bota", "Asmodian", "CLERIC", 10, 100)));
        assert!(!f.matches(&bot(1, "Botz", "Asmodian", "CLERIC", 10, 100)));
        assert!(Filter::parse("map:220030000").matches(&bot(1, "x", "", "", 1, 1)));
        assert!(Filter::parse("400").matches(&bot(400, "x", "", "", 1, 1)), "an index as text");
        let f = Filter::parse("lvl:abc zone:x hp:");
        assert_eq!(f.bad, vec!["lvl:abc", "zone:x", "hp:"]);
        assert!(f.is_empty());
    }

    #[test]
    fn class_names() {
        assert_eq!(class_label("SPIRIT_MASTER"), "Spiritmaster");
        assert_eq!(class_label("RIDER"), "Aethertech");
        assert_eq!(class_label("CLERIC"), "Cleric");
        assert_eq!(class_label(""), "");
        assert_eq!(archetype("GUNNER"), "ENGINEER");
        assert!(Filter::parse("class:aether").matches(&bot(1, "x", "", "RIDER", 1, 1)));
        assert!(Filter::parse("class:spiritm").matches(&bot(1, "x", "", "SPIRIT_MASTER", 1, 1)));
    }

    #[test]
    fn quick_filters_cycle() {
        let bots = vec![bot(1, "a", "Elyos", "CLERIC", 1, 1), bot(2, "b", "Asmodian", "BARD", 1, 1), bot(3, "c", "Elyos", "BARD", 1, 1)];
        let races = distinct(&bots, |b| &b.race);
        assert_eq!(races, vec!["Asmodian", "Elyos"]);
        let r = cycle(&None, &races);
        assert_eq!(r.as_deref(), Some("Asmodian"));
        let r2 = cycle(&r, &races);
        assert_eq!(r2.as_deref(), Some("Elyos"));
        assert_eq!(cycle(&r2, &races), None, "back to all");
        let q = Quick { race: Some("Elyos".into()), class: Some("BARD".into()) };
        assert_eq!(bots.iter().filter(|b| q.matches(b)).map(|b| b.index).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn sorting() {
        let mut bots = vec![bot(3, "c", "Elyos", "BARD", 20, 90), bot(1, "a", "Asmodian", "CLERIC", 20, 10), bot(2, "B", "Elyos", "ASSASSIN", 5, 50)];
        sort(&mut bots, SortKey::Level, true);
        assert_eq!(bots.iter().map(|b| b.index).collect::<Vec<_>>(), vec![1, 3, 2], "ties by index");
        sort(&mut bots, SortKey::Hp, false);
        assert_eq!(bots.iter().map(|b| b.index).collect::<Vec<_>>(), vec![1, 2, 3]);
        sort(&mut bots, SortKey::Name, false);
        assert_eq!(bots.iter().map(|b| b.index).collect::<Vec<_>>(), vec![1, 2, 3], "case-insensitive");
        (bots[0].deaths, bots[1].deaths, bots[2].deaths) = (Some(2), None, Some(7));
        sort(&mut bots, SortKey::Deaths, false);
        assert_eq!(bots.iter().map(|b| b.index).collect::<Vec<_>>(), vec![3, 1, 2], "the most first, unknown last");
        assert_eq!(SortKey::Xp.next(), SortKey::Index);
    }

    #[test]
    fn time_groups() {
        let t = |index, race: &str, level, a: &[(Activity, f64)], now| BotTime {
            index,
            race: race.into(),
            level,
            activity: now,
            activity_s: a.iter().copied().collect(),
            ..Default::default()
        };
        let bots = vec![
            t(1, "Elyos", 12, &[(Activity::Quest, 100.0), (Activity::Sell, 20.0)], Activity::Quest),
            t(2, "Asmodian", 25, &[(Activity::Quest, 50.0)], Activity::Siege),
            t(3, "Elyos", 8, &[(Activity::WorkOrder, 30.0)], Activity::Quest),
        ];
        let all = group_times(&bots, GroupBy::All, None);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].activity_s[&Activity::Quest], 150.0);
        assert_eq!(all[0].total_s(), 200.0);
        assert_eq!(all[0].activity_now[&Activity::Quest], 2);
        let races = group_times(&bots, GroupBy::Race, None);
        assert_eq!(races.iter().map(|g| (g.name.as_str(), g.bots)).collect::<Vec<_>>(), vec![("Asmodian", 1), ("Elyos", 2)]);
        let bands = group_times(&bots, GroupBy::Level, None);
        assert_eq!(bands.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), vec!["1-9", "10-19", "20-29"], "by level, not text");
        let only: HashSet<u32> = [1, 3].into();
        assert_eq!(group_times(&bots, GroupBy::All, Some(&only))[0].bots, 2);
    }

    #[test]
    fn short_numbers() {
        assert_eq!([0.0, 999.0, 999.9, 12_345.0, 999_999.0, 121_400_000.0].map(short), ["0", "999", "1.0k", "12.3k", "1.0M", "121.4M"]);
    }

    #[test]
    fn grouped_numbers() {
        assert_eq!([0, 999, 1_000, 123_456, 10_000_000].map(grouped), ["0", "999", "1,000", "123,456", "10,000,000"]);
    }

    #[test]
    fn durations() {
        assert_eq!(duration(12.4), "12s");
        assert_eq!(duration(245.0), "4m05s");
        assert_eq!(duration(3720.0), "1h02m");
        assert_eq!(level_band(10), "10-19");
        assert_eq!(level_band(9), "1-9");
    }
}
