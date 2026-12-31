//! Drawing: the header, the tabs (the World tab is in `world`), and the windows and opening screen over them.

use std::collections::HashSet;
use std::time::Instant;

use aion_botview::{Activity, BotDetail, BotSummary, Conn, GroupRole, Motion};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Clear, HighlightSpacing, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use crate::http::Snapshot;
use crate::logo::{ASMODIAN_LARGE, ASMODIAN_MEDIUM, ASMODIAN_MINI, ELYOS_LARGE, ELYOS_MEDIUM, ELYOS_MINI};
use crate::model::{archetype, class_label, duration, grouped, group_times, short, GroupBy, SortKey, TimeGroup};
use crate::theme::{bar, panel, pulse, rgb, selected, spark, Side, ACCENT, ASMODIAN, BAD, DIM, ELYOS, GOOD, KEY, KINAH, LEADER, MANA, MEMBER, WARN};
use crate::tracker::{conn_text, name, Event, Trouble, What, METRICS};
use crate::{world, App, DetailTab, Hit, Overlay, Tab};

const SPINNER: [&str; 8] = ["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"];
/// The logos stand in the header, and the events get a panel, from this size on.
const BANNER: (u16, u16) = (120, 34);
/// The latest event gets a line from this height on.
const EVENT_LINE: u16 = 20;
/// "doing" keeps this much; columns make room for it (`columns`).
const DOING: u16 = 24;

pub fn draw(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], now: Instant) {
    app.hits.clear();
    let area = f.area();
    if app.splash(snap, now) {
        return draw_splash(f, app, snap, now);
    }
    let big = area.width >= BANNER.0 && area.height >= BANNER.1;
    let events = if big { 5 } else { u16::from(area.height >= EVENT_LINE) };
    let [top, tabs, body, feed, foot] =
        Layout::vertical([Constraint::Length(if big { 5 } else { 1 }), Constraint::Length(1), Constraint::Fill(1), Constraint::Length(events), Constraint::Length(1)]).areas(area);
    if big {
        draw_banner(f, app, snap, top);
    } else {
        f.render_widget(Paragraph::new(header_line(app, snap, top.width, now)), top);
    }
    draw_tabs(f, app, snap, big, tabs, now);
    match app.tab {
        Tab::Bots => draw_bots(f, app, snap, rows, body, now),
        Tab::Time => draw_time(f, app, snap, body),
        Tab::World => world::draw(f, app, snap, rows, body, now),
    }
    draw_events(f, app, feed, now);
    f.render_widget(Paragraph::new(footer(app, foot.width)), foot);
    match app.overlay {
        Some(Overlay::Help) => draw_help(f, app),
        Some(Overlay::Attention) => draw_attention(f, app, snap, now),
        None => {}
    }
}

/// `area`'s middle, at most `w` by `h`.
fn middle(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn width(spans: &[Span]) -> usize {
    spans.iter().map(Span::width).sum()
}

fn spinner(app: &App, now: Instant) -> &'static str {
    let ms = app.started.filter(|_| app.animate).map_or(0, |t| now.duration_since(t).as_millis() as usize);
    SPINNER[ms / 120 % SPINNER.len()]
}

/// Both sides' logos, as big as fits, with a band of light passing over them.
fn draw_splash(f: &mut Frame, app: &App, snap: &Snapshot, now: Instant) {
    let area = f.area();
    let t = app.started.filter(|_| app.animate).map(|t| now.duration_since(t).as_secs_f32());
    let sizes = [(&ELYOS_LARGE, &ASMODIAN_LARGE, 8), (&ELYOS_MEDIUM, &ASMODIAN_MEDIUM, 6)];
    let fit = sizes.into_iter().find(|(e, a, gap)| area.width >= e.width() + a.width() + gap && area.height >= e.height().max(a.height()) + 5);
    let mut text = Vec::new();
    let mut spread = "A I O N   B O T S";
    let mut top = area;
    if let Some((e, a, gap)) = fit {
        let tall = e.height().max(a.height());
        let all = middle(area, e.width() + a.width() + gap, tall + 5);
        for (logo, side, x, wait) in [(e, Side::Elyos, all.x, 0.0), (a, Side::Asmodian, all.right() - a.width(), 0.35)] {
            // across in about a second, every two and a half
            let light = t.map(|t| (t - wait).max(0.0) % 2.5 * 75.0 - 8.0);
            let at = Rect::new(x, all.y + (tall - logo.height()) / 2, logo.width(), logo.height());
            f.render_widget(Paragraph::new(logo.lines(side, light)), at);
        }
        top = Rect::new(area.x, all.y + tall + 1, area.width, 4.min(area.bottom() - all.y - tall - 1));
        text.push(Line::from(vec![Span::styled("ELYOS", Style::new().fg(ELYOS).bold()), Span::styled("   ⚔   ", Style::new().fg(KINAH)), Span::styled("ASMODIANS", Style::new().fg(ASMODIAN).bold())]));
    } else if area.width < 20 {
        spread = "AION BOTS";
    }
    text.push(Line::styled(spread, Style::new().fg(KINAH).bold()));
    let state = match (&snap.error, snap.fetched_at) {
        (Some(e), at) => {
            let shown = if at.is_some() { "any key: the last data" } else { "start them with: make run" };
            text.push(Line::from(vec![Span::styled(format!("{} waiting for the bots  ", spinner(app, now)), Style::new().fg(WARN)), Span::styled(shown, DIM)]));
            Line::styled(e.clone(), DIM)
        }
        (None, None) => Line::styled(format!("{} connecting to {}", spinner(app, now), app.addr), DIM),
        (None, Some(_)) => Line::styled(format!("{} bots", snap.bots.len()), DIM),
    };
    text.push(state);
    let at = if fit.is_some() { top } else { middle(top, top.width, text.len() as u16) };
    f.render_widget(Paragraph::new(text).alignment(Alignment::Center), at);
}

/// How a side is doing: its bots in the world and in all, their median and average level, how many are dead.
struct SideStats {
    online: usize,
    all: usize,
    /// `None` with no bot in the world.
    level: Option<(f64, f64)>,
    dead: usize,
}

fn side_stats(bots: &[BotSummary], side: Side) -> SideStats {
    let of: Vec<&BotSummary> = bots.iter().filter(|b| b.race == side.name()).collect();
    let on: Vec<&&BotSummary> = of.iter().filter(|b| b.conn == Conn::InWorld).collect();
    let levels: Vec<f64> = on.iter().map(|b| b.level as f64).collect();
    let average = levels.iter().sum::<f64>() / levels.len().max(1) as f64;
    SideStats { online: on.len(), all: of.len(), level: median(levels).map(|m| (m, average)), dead: on.iter().filter(|b| b.dead).count() }
}

/// The middle one, or halfway between the middle two.
fn median(mut of: Vec<f64>) -> Option<f64> {
    of.sort_by(f64::total_cmp);
    let half = of.len() / 2;
    let high = *of.get(half)?;
    Some(if of.len() % 2 == 0 { (of[half - 1] + high) / 2.0 } else { high })
}

/// The big header: a side's logo and numbers at either end, the run's rates in the middle.
fn draw_banner(f: &mut Frame, app: &App, snap: &Snapshot, area: Rect) {
    // "lvl med 31.5 avg 30.4", or without "med" where the graph needs the room
    let (wide, level) = if area.width >= 128 { (21, "lvl med ") } else { (17, "lvl ") };
    let [e_logo, e, _, mid, _, a, a_logo] = Layout::horizontal([
        Constraint::Length(ELYOS_MINI.width()),
        Constraint::Length(wide),
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Length(wide),
        Constraint::Length(ASMODIAN_MINI.width()),
    ])
    .areas(area);
    for (logo, side, logo_at, at, align) in [(&ELYOS_MINI, Side::Elyos, e_logo, e, Alignment::Left), (&ASMODIAN_MINI, Side::Asmodian, a_logo, a, Alignment::Right)] {
        f.render_widget(Paragraph::new(logo.lines(side, None)), logo_at);
        let s = side_stats(&snap.bots, side);
        let title = if side == Side::Elyos { "ELYOS" } else { "ASMODIANS" };
        let text = vec![
            Line::styled(title, Style::new().fg(side.color()).bold()),
            Line::from(vec![Span::raw(s.online.to_string()).bold(), Span::styled(format!(" of {} online", s.all), DIM)]),
            s.level.map_or(Line::styled("no levels", DIM), |(median, average)| {
                Line::from(vec![Span::styled(level, DIM), Span::raw(median.to_string()), Span::styled(" avg ", DIM), Span::raw(format!("{average:.1}"))])
            }),
            if s.dead > 0 { Line::styled(format!("{} dead", s.dead), Style::new().fg(BAD).bold()) } else { Line::styled("none dead", DIM) },
        ];
        f.render_widget(Paragraph::new(text).alignment(align), at);
    }
    let graph = (mid.width as usize).saturating_sub(34).min(60);
    let mut lines = vec![Line::from(Span::styled(format!("{:<9}{:>9}  {:<graph$} {:>13}", "", "per hour", "last 10 minutes", "this run"), DIM))];
    for (i, (key, label)) in METRICS.iter().enumerate() {
        let (per_hour, total, points) = app.tracker.metric(i);
        lines.push(Line::from(vec![
            Span::styled(format!("{label:<9}"), DIM),
            Span::styled(format!("{:>9}", short(per_hour)), Style::new().fg(metric_color(key)).bold()),
            Span::styled(format!("  {:<graph$}", spark(&points, graph)), Style::new().fg(metric_color(key))),
            Span::raw(format!(" {:>13}", short(total as f64))),
        ]));
    }
    f.render_widget(Paragraph::new(lines), mid);
}

fn metric_color(key: &str) -> Color {
    match key {
        "xp" => KINAH,
        "quests_done" => GOOD,
        "deaths" => BAD,
        _ => ACCENT,
    }
}

/// Connected or not, for how long, how fresh, how big.
fn status_spans(app: &App, snap: &Snapshot, now: Instant) -> Vec<Span<'static>> {
    if let Some(e) = &snap.error {
        return vec![Span::styled("● ", Style::new().fg(BAD)), Span::styled(format!("not reachable: {e} "), Style::new().fg(BAD))];
    }
    let Some(p) = &snap.process else { return vec![Span::styled(format!("{} connecting… ", spinner(app, now)), DIM)] };
    let age = snap.fetched_at.map_or(0.0, |t| now.duration_since(t).as_secs_f32());
    let fresh = if age > 3.0 { WARN } else { GOOD };
    let mut spans = vec![Span::styled("● ", Style::new().fg(fresh)), Span::raw(format!("{}/{} in world", p.in_world, p.bots)), Span::styled(format!("  up {}", duration(p.uptime_s as f64)), DIM)];
    if age > 3.0 {
        spans.push(Span::styled(format!("  {age:.0}s old"), Style::new().fg(WARN)));
    }
    spans
}

/// The header of a small terminal: what fits, the most important first.
fn header_line(app: &App, snap: &Snapshot, max: u16, now: Instant) -> Line<'static> {
    let mut spans = status_spans(app, snap, now);
    let mut parts: Vec<Vec<Span>> = Vec::new();
    for (i, (key, label)) in METRICS.iter().enumerate() {
        let (per_hour, ..) = app.tracker.metric(i);
        parts.push(vec![Span::styled(format!("  {label} "), DIM), Span::styled(format!("{}/h", short(per_hour)), Style::new().fg(metric_color(key)).bold())]);
    }
    for side in [Side::Elyos, Side::Asmodian] {
        let s = side_stats(&snap.bots, side);
        parts.push(vec![Span::styled(format!("  {} ", side.name()), Style::new().fg(side.color())), Span::raw(format!("{}/{}", s.online, s.all))]);
    }
    for p in parts {
        if width(&spans) + width(&p) > max as usize {
            break;
        }
        spans.extend(p);
    }
    Line::from(spans)
}

fn draw_tabs(f: &mut Frame, app: &mut App, snap: &Snapshot, status: bool, area: Rect, now: Instant) {
    let trouble = app.tracker.attention(&snap.bots, now).len();
    let on = Style::new().fg(rgb([16, 20, 32])).bg(ACCENT).bold();
    let tab = |t: Tab| if app.tab == t { on } else { DIM };
    let need = if trouble > 0 { Style::new().fg(rgb([24, 16, 16])).bg(WARN).bold() } else { DIM };
    let look = match trouble {
        0 => " ! all well ".to_string(),
        1 => " ! 1 needs a look ".to_string(),
        n => format!(" ! {n} need a look "),
    };
    let mut spans = Vec::new();
    let mut x = area.x;
    let parts = [
        (" 1 Bots ".to_string(), tab(Tab::Bots), Hit::Tab(Tab::Bots)),
        (" 2 Time spent ".into(), tab(Tab::Time), Hit::Tab(Tab::Time)),
        (" 3 World ".into(), tab(Tab::World), Hit::Tab(Tab::World)),
        (look, need, Hit::Open(Overlay::Attention)),
    ];
    for (text, style, hit) in parts {
        let w = text.len() as u16;
        app.hits.push((Rect::new(x, area.y, w, 1).intersection(area), hit));
        x += w + 1;
        spans.push(Span::styled(text, style));
        spans.push(Span::raw(" "));
    }
    if status {
        let mut s = status_spans(app, snap, now);
        if let Some(p) = &snap.process {
            s.push(Span::styled(format!("  {} MB  {}", p.rss_mb, app.addr), DIM));
        }
        let room = (area.width as usize).saturating_sub(width(&spans));
        spans.push(Span::raw(" ".repeat(room.saturating_sub(width(&s) + 1))));
        spans.extend(s);
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn footer(app: &App, max: u16) -> Line<'static> {
    if app.editing.is_some() {
        return Line::from(vec![
            Span::styled("filter: ", KEY),
            Span::raw(app.filter_line.clone()),
            Span::styled("▏", KEY),
            Span::styled("   race: class: lvl:20-30 hp:<50 mp: map: act: conn: or text │ Enter keep, Esc undo", DIM),
        ]);
    }
    let keys: &[(&str, &str)] = match (app.overlay, app.tab) {
        (Some(Overlay::Help), _) => &[("Esc", "close"), ("j k", "scroll")],
        (Some(Overlay::Attention), _) => &[("Enter", "go to it"), ("j k", "select"), ("Esc", "close")],
        (None, Tab::Bots) => &[("?", "help"), ("!", "needs a look"), ("/", "filter"), ("s", "sort"), ("v", "detail view"), ("j k", "select"), ("Tab", "next tab"), ("q", "quit")],
        (None, Tab::Time) => &[("?", "help"), ("b", "group by"), ("f", "use bot filter"), ("j k", "group"), ("Tab", "next tab"), ("q", "quit")],
        (None, Tab::World) if app.world.map == Some(400010000) && !app.world.navmesh => &[("?", "help"), ("[ ]", "map"), ("z", "layer"), ("+ -", "zoom"), ("HJKL", "move"), ("b", "map/navmesh"), ("p", "names"), ("f", "follow"), ("a", "tour"), ("n", "next X"), ("x", "hide X"), ("j k", "bot"), ("Esc", "unselect"), ("Enter", "details"), ("q", "quit")],
        (None, Tab::World) => &[("?", "help"), ("[ ]", "map"), ("+ -", "zoom"), ("HJKL", "move"), ("b", "map/navmesh"), ("p", "names"), ("f", "follow"), ("a", "tour"), ("n", "next X"), ("x", "hide X"), ("j k", "bot"), ("Esc", "unselect"), ("Enter", "details"), ("q", "quit")],
    };
    let mut spans = Vec::new();
    for (k, what) in keys {
        let part = [Span::styled(format!(" {k} "), KEY), Span::styled(format!("{what} "), DIM)];
        if width(&spans) + width(&part) > max as usize {
            break;
        }
        spans.extend(part);
    }
    Line::from(spans)
}

fn event_line(e: &Event, now: Instant) -> Line<'static> {
    let (sign, color, text) = match &e.what {
        What::Died => ("✖", BAD, "died".to_string()),
        What::Level(l) => ("▲", KINAH, format!("reached level {l}")),
        What::Lost(why) => ("●", WARN, why.clone()),
        What::Back => ("●", GOOD, "back in the world".to_string()),
    };
    let ago = duration(now.duration_since(e.at).as_secs_f64());
    Line::from(vec![Span::styled(format!(" {ago:>6} "), DIM), Span::styled(format!("{sign} "), Style::new().fg(color)), Span::raw(e.name.clone()).bold(), Span::styled(format!(" {text}"), Style::new().fg(color))])
}

/// The latest events: one line, or a panel with as many columns as fit. A click goes to the bot.
fn draw_events(f: &mut Frame, app: &mut App, area: Rect, now: Instant) {
    if area.height == 0 {
        return;
    }
    let (inner, columns) = if area.height > 1 {
        let block = panel(" events ");
        let inner = block.inner(area);
        f.render_widget(block, area);
        (inner, (inner.width / 44).max(1))
    } else {
        (area, 1)
    };
    if app.tracker.events.is_empty() {
        f.render_widget(Paragraph::new(Line::styled(" no deaths, level-ups or lost connections since this view started", DIM)), inner);
        return;
    }
    let w = inner.width / columns;
    for (i, e) in app.tracker.events.iter().rev().take((columns * inner.height) as usize).enumerate() {
        let (column, row) = (i as u16 / inner.height, i as u16 % inner.height);
        let at = Rect::new(inner.x + column * w, inner.y + row, w.saturating_sub(1), 1);
        f.render_widget(Paragraph::new(event_line(e, now)), at);
        app.hits.push((at, Hit::Bot(e.index)));
    }
}

/// `████▎   62`: a bar with its percentage.
fn percent_bar(p: u32, width: usize, color: Color) -> Line<'static> {
    let mut spans = bar(p as f64, width, color);
    spans.push(Span::raw(format!(" {p:>3}")));
    Line::from(spans)
}

/// `HP ████▎ 85%`: a labelled bar of `width` cells.
fn gauge(label: &'static str, p: u32, width: usize, color: Color) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(format!("{label} "), DIM)];
    spans.extend(bar(p as f64, width, color));
    spans.push(Span::styled(format!(" {p:>3}%"), Style::new().fg(color)));
    spans
}

/// Each activity's own color (256-color palette: 16 colors aren't enough for 19). Errands to
/// NPCs are warm, fights red/pink, group work blue/purple, gathering and crafting earthy, and
/// idle, offline grey.
pub fn activity_color(a: Activity) -> Color {
    Color::Indexed(match a {
        Activity::Quest => 114,       // green
        Activity::Grind => 203,       // salmon
        Activity::Siege => 201,       // magenta
        Activity::Instance => 141,    // purple
        Activity::Sell => 220,        // gold
        Activity::Broker => 214,      // orange
        Activity::Warehouse => 173,   // copper
        Activity::CoinShop => 229,    // pale yellow
        Activity::Train => 51,        // cyan
        Activity::Gather => 106,      // olive
        Activity::WorkOrder => 180,   // tan
        Activity::Bind => 75,         // sky blue
        Activity::Escape => 208,      // dark orange
        Activity::Rest => 152,        // pale cyan
        Activity::FollowGroup => 33,  // blue
        Activity::Flee => 196,        // red
        Activity::Dead => 124,        // dark red
        Activity::Idle => 248,        // light grey
        Activity::Offline => 240,     // dark grey
    })
}

fn activity_span(a: Activity) -> Span<'static> {
    Span::styled(a.name(), Style::new().fg(activity_color(a)))
}

/// The bot's name (the account before a character is chosen): gold for a group leader, aqua for
/// another member.
fn name_span(b: &BotSummary) -> Span<'static> {
    let name = if b.name.is_empty() { b.account.clone() } else { b.name.clone() };
    match b.group_role {
        GroupRole::Leader => Span::styled(name, Style::new().fg(LEADER)),
        GroupRole::Member => Span::styled(name, Style::new().fg(MEMBER)),
        GroupRole::Solo => Span::raw(name),
    }
}

/// Maps by region: Asmodae blue and Elysea green (as the races), the Abyss pink, Balaurea red;
/// others (Panesterra, most instances) in the default color.
pub fn map_color(map_type: &str) -> Option<Color> {
    match map_type {
        "ASMODAE" => Some(ASMODIAN),
        "ELYSEA" => Some(ELYOS),
        "ABYSS" => Some(Color::Indexed(211)),
        "BALAUREA" => Some(BAD),
        _ => None,
    }
}

fn map_span(b: &BotSummary, text: String) -> Span<'static> {
    match map_color(&b.map_type) {
        Some(c) => Span::styled(text, Style::new().fg(c)),
        None => Span::raw(text),
    }
}

/// Classes by their starting class: warriors blue, scouts green, mages purple, priests gold,
/// engineers orange, artists pink.
pub fn class_color(class: &str) -> Option<Color> {
    Some(Color::Indexed(match archetype(class) {
        "WARRIOR" => 69,
        "SCOUT" => 76,
        "MAGE" => 135,
        "PRIEST" => 220,
        "ENGINEER" => 208,
        "ARTIST" => 211,
        _ => return None,
    }))
}

/// The class's game name in its color.
fn class_span(class: &str, width: usize) -> Span<'static> {
    let text = format!("{:<width$}", class_label(class));
    match class_color(class) {
        Some(c) => Span::styled(text, Style::new().fg(c)),
        None => Span::raw(text),
    }
}

pub fn hp_color(p: u32) -> Color {
    match p {
        0..=29 => BAD,
        30..=59 => WARN,
        _ => GOOD,
    }
}

fn race_color(race: &str) -> Option<Color> {
    [Side::Elyos, Side::Asmodian].into_iter().find(|s| s.name() == race).map(Side::color)
}

fn filter_line(app: &App, shown: usize, total: usize) -> Line<'static> {
    let mut spans = vec![Span::raw(format!(" {shown}")).bold(), Span::styled(format!(" of {total} bots"), DIM)];
    let mut part = |label: &str, v: String, set: bool| {
        spans.push(Span::styled(format!("   {label} "), DIM));
        spans.push(Span::styled(v, if set { KEY } else { Style::new() }));
    };
    part("race", app.quick.race.clone().unwrap_or("all".into()), app.quick.race.is_some());
    part("class", app.quick.class.as_deref().map_or("all".into(), class_label), app.quick.class.is_some());
    part("sort", format!("{} {}", app.sort.name(), arrow(app)), false);
    if !app.filter_line.is_empty() {
        part("filter", app.filter_line.clone(), true);
    }
    if !app.filter.bad.is_empty() {
        spans.push(Span::styled(format!("   not understood: {}", app.filter.bad.join(" ")), Style::new().fg(BAD)));
    }
    Line::from(spans)
}

/// ↑ the smallest first, ↓ the biggest.
fn arrow(app: &App) -> &'static str {
    if app.reverse != app.sort.biggest_first() {
        "↓"
    } else {
        "↑"
    }
}

fn draw_bots(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], area: Rect, now: Instant) {
    let [info, rest] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    f.render_widget(Paragraph::new(filter_line(app, rows.len(), snap.bots.len())), info);
    let (table_area, detail_area) = if !app.show_detail {
        (rest, None)
    } else if rest.width >= 150 {
        let [a, b] = Layout::horizontal([Constraint::Fill(3), Constraint::Fill(2)]).areas(rest);
        (a, Some(b))
    } else {
        let [a, b] = Layout::vertical([Constraint::Fill(1), Constraint::Fill(1)]).areas(rest);
        (a, Some(b))
    };
    app.page = table_area.height.saturating_sub(3) as usize;
    draw_table(f, app, rows, table_area, now);
    if let Some(area) = detail_area {
        draw_detail(f, app, snap, rows, area, now);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Index,
    Name,
    Race,
    Class,
    Level,
    Map,
    Hp,
    Mp,
    Flight,
    Deaths,
    Xp,
    Activity,
    Doing,
}

impl Column {
    /// From left to right, with their widths (`Doing` takes the rest).
    const ALL: [(Column, u16); 13] = [
        (Column::Index, 4),
        (Column::Name, 13),
        (Column::Race, 5),
        (Column::Class, 12),
        (Column::Level, 4),
        (Column::Map, 14),
        (Column::Hp, 10),
        (Column::Mp, 10),
        (Column::Flight, 9),
        (Column::Deaths, 7),
        (Column::Xp, 6),
        (Column::Activity, 12),
        (Column::Doing, 0),
    ];
    /// Which go first when it gets narrow.
    const SPARE: [Column; 11] =
        [Column::Flight, Column::Mp, Column::Xp, Column::Race, Column::Map, Column::Class, Column::Deaths, Column::Level, Column::Activity, Column::Index, Column::Hp];

    fn title(self) -> &'static str {
        match self {
            Column::Mp => "mp",
            Column::Flight => "flight",
            Column::Doing => "doing",
            c => c.sort().map_or("", SortKey::name),
        }
    }

    fn sort(self) -> Option<SortKey> {
        Some(match self {
            Column::Index => SortKey::Index,
            Column::Name => SortKey::Name,
            Column::Race => SortKey::Race,
            Column::Class => SortKey::Class,
            Column::Level => SortKey::Level,
            Column::Map => SortKey::Map,
            Column::Hp => SortKey::Hp,
            Column::Deaths => SortKey::Deaths,
            Column::Xp => SortKey::Xp,
            Column::Activity => SortKey::Activity,
            Column::Mp | Column::Flight | Column::Doing => return None,
        })
    }
}

/// The columns that leave `DOING` cells for "doing" in `width`, and their widths. `counts`: whether
/// the bots tell their deaths and experience (an older aion-bot doesn't).
fn columns(width: u16, counts: bool) -> Vec<(Column, u16)> {
    let mut shown: Vec<(Column, u16)> = Column::ALL.into_iter().filter(|(c, _)| counts || !matches!(c, Column::Deaths | Column::Xp)).collect();
    let used = |shown: &[(Column, u16)]| shown.iter().map(|(_, w)| w + 1).sum::<u16>() - 1;
    for spare in Column::SPARE {
        if used(&shown) + DOING <= width {
            break;
        }
        shown.retain(|(c, _)| *c != spare);
    }
    let rest = width.saturating_sub(used(&shown));
    shown.iter().map(|&(c, w)| (c, if c == Column::Doing { rest } else { w })).collect()
}

fn cell(c: Column, b: &BotSummary) -> Line<'static> {
    let offline = b.conn != Conn::InWorld;
    match c {
        Column::Index => Line::styled(b.index.to_string(), DIM),
        Column::Name => Line::from(name_span(b)),
        Column::Race => Line::from(Span::styled(b.race.chars().take(3).collect::<String>(), race_color(&b.race).map_or(Style::new(), |c| Style::new().fg(c)))),
        Column::Class => Line::from(class_span(&b.class, 0)),
        Column::Level if b.level == 0 => Line::raw(""),
        Column::Level => Line::raw(format!("{:>3}", b.level)),
        Column::Map => Line::from(map_span(b, b.map_name.clone())),
        Column::Hp | Column::Mp | Column::Flight if offline => Line::raw(""),
        Column::Hp => percent_bar(b.hp_pct(), 6, hp_color(b.hp_pct())),
        Column::Mp => percent_bar(b.mp_pct(), 6, MANA),
        Column::Flight if b.max_fp == 0 => Line::raw(""),
        Column::Flight => Line::from(vec![Span::raw(format!("{:>3}/{:<3}", b.fp, b.max_fp)), if b.flying { Span::styled(" ✈", Style::new().fg(ACCENT)) } else { Span::raw("") }]),
        Column::Deaths => match b.deaths.unwrap_or(0) {
            0 => Line::styled(format!("{:>6}", "-"), DIM),
            n => Line::raw(format!("{n:>6}")),
        },
        Column::Xp => Line::raw(format!("{:>6}", b.xp_gained.map(|x| short(x as f64)).unwrap_or_default())),
        Column::Activity => Line::from(activity_span(b.activity)),
        Column::Doing => Line::raw(if offline { b.conn.label().to_string() } else { b.doing.clone() }),
    }
}

fn draw_table(f: &mut Frame, app: &mut App, rows: &[BotSummary], area: Rect, now: Instant) {
    let block = panel(" bots ");
    let inner = block.inner(area);
    let cols = columns(inner.width.saturating_sub(1), rows.iter().any(|b| b.deaths.is_some()));
    let header = Row::new(cols.iter().map(|(c, _)| {
        if c.sort() == Some(app.sort) {
            Cell::from(format!("{}{}", c.title(), arrow(app))).style(KEY)
        } else {
            Cell::from(c.title()).style(DIM)
        }
    }));
    let body = rows.iter().map(|b| {
        let row = Row::new(cols.iter().map(|(c, _)| Cell::from(cell(*c, b))));
        let style = if b.conn != Conn::InWorld {
            DIM
        } else if b.dead {
            Style::new().fg(BAD)
        } else {
            Style::new()
        };
        match app.tracker.pulse(b.index, now).filter(|_| app.animate) {
            Some((What::Died, t)) => row.style(style.patch(pulse([150, 32, 40], t))),
            Some((_, t)) => row.style(style.patch(pulse([150, 118, 24], t))),
            None => row.style(style),
        }
    });
    let table = Table::new(body, cols.iter().map(|(_, w)| Constraint::Length(*w)))
        .header(header)
        .block(block)
        .row_highlight_style(selected())
        .highlight_symbol(Span::styled("▌", Style::new().fg(ACCENT)))
        .highlight_spacing(HighlightSpacing::Always);
    f.render_stateful_widget(table, area, &mut app.table);
    if inner.height == 0 {
        return;
    }
    let list = Rect { y: inner.y + 1, height: (inner.height - 1).min(rows.len().saturating_sub(app.table.offset()) as u16), ..inner };
    app.hits.push((list, Hit::Rows(app.table.offset())));
    let mut x = inner.x + 1;
    for (c, w) in &cols {
        if let Some(key) = c.sort() {
            app.hits.push((Rect::new(x, inner.y, *w, 1).intersection(inner), Hit::Sort(key)));
        }
        x += w + 1;
    }
}

fn draw_detail(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], area: Rect, now: Instant) {
    let row = app.selected.and_then(|i| rows.iter().find(|b| b.index == i));
    let detail = snap.detail.as_ref().filter(|d| Some(d.summary.index) == app.selected);
    let block = panel(row.map(|b| format!(" {} ({}) ", name(b), b.index)).unwrap_or_default());
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.hits.push((area, Hit::Panel));
    let Some(b) = row.or(detail.map(|d| &d.summary)) else {
        f.render_widget(Paragraph::new(Line::styled("no bot selected", DIM)), inner);
        return;
    };
    let [tabs, text] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
    let mut x = tabs.x;
    let mut spans = Vec::new();
    for t in DetailTab::ALL {
        let label = match (t, detail) {
            (DetailTab::Overview, _) => " Overview ".to_string(),
            (DetailTab::Group, Some(BotDetail { group: Some(g), .. })) => format!(" Group {} ", g.members.len() + 1),
            (DetailTab::Group, _) => " Group ".into(),
            (DetailTab::Effects, Some(d)) if !d.effects.is_empty() => format!(" Effects {} ", d.effects.len()),
            (DetailTab::Effects, _) => " Effects ".into(),
            (DetailTab::History, _) => " History ".into(),
        };
        app.hits.push((Rect::new(x, tabs.y, label.len() as u16, 1).intersection(tabs), Hit::Detail(t)));
        x += label.len() as u16;
        spans.push(Span::styled(label, if t == app.detail_tab { Style::new().fg(ACCENT).bold().underlined() } else { DIM }));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), tabs);
    let mut lines = match app.detail_tab {
        DetailTab::Overview => {
            let trouble = app.tracker.trouble(b, now);
            let mut l = Vec::new();
            if !trouble.is_empty() {
                l.push(trouble_line(&trouble));
            }
            l.extend(summary_lines(b));
            l.extend(detail.map(overview_lines).unwrap_or_default());
            l
        }
        DetailTab::Group => detail.map(group_lines).unwrap_or_default(),
        DetailTab::Effects => detail.map(effect_lines).unwrap_or_default(),
        DetailTab::History => {
            let mut l = detail.map(history_lines).unwrap_or_default();
            l.push(Line::raw(""));
            l.push(Line::styled("since this view started", DIM));
            let events: Vec<Line> = app.tracker.events.iter().rev().filter(|e| e.index == b.index).map(|e| event_line(e, now)).collect();
            l.extend(if events.is_empty() { vec![Line::styled("  no deaths, level-ups or lost connections", DIM)] } else { events });
            l
        }
    };
    if detail.is_none() {
        lines.push(Line::styled(format!("{} loading details…", spinner(app, now)), DIM));
    }
    // (about how many rows it takes when wrapped: the end stays in sight)
    let wide = text.width.max(1) as usize;
    let tall: usize = lines.iter().map(|l| l.width().div_ceil(wide).max(1)).sum();
    app.detail_scroll = app.detail_scroll.min(tall.saturating_sub(text.height as usize) as u16);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((app.detail_scroll, 0)), text);
}

fn trouble_line(t: &[Trouble]) -> Line<'static> {
    Line::from(vec![Span::styled(" ! ", Style::new().fg(rgb([24, 16, 16])).bg(WARN).bold()), Span::styled(format!(" {}", t.iter().map(Trouble::text).collect::<Vec<_>>().join(", ")), Style::new().fg(WARN))])
}

fn key(k: &str) -> Span<'static> {
    Span::styled(format!("{k:<9}"), DIM)
}

fn kv(k: &str, v: impl Into<String>) -> Line<'static> {
    Line::from(vec![key(k), Span::raw(v.into())])
}

/// Everything the bot's table row shows, and more. `b` is the row itself when it is still listed,
/// so the pane and the row agree even when the detail was fetched a moment earlier.
fn summary_lines(b: &BotSummary) -> Vec<Line<'static>> {
    let role = match b.group_role {
        GroupRole::Leader => "  group leader",
        GroupRole::Member => "  in a group",
        GroupRole::Solo => "",
    };
    let mut l = vec![
        Line::from(vec![key("bot"), name_span(b), Span::raw(format!("  n {}  {}", b.index, b.account)), Span::styled(role, DIM)]),
        Line::from(vec![
            key("who"),
            Span::styled(b.race.clone(), race_color(&b.race).map_or(Style::new(), |c| Style::new().fg(c))),
            Span::raw(" "),
            class_span(&b.class, 0),
            Span::raw(format!(" lvl {}", b.level)),
        ]),
    ];
    if b.conn != Conn::InWorld {
        l.push(Line::from(vec![key("conn"), Span::styled(conn_text(&b.conn), Style::new().fg(WARN))]));
    }
    l.push(Line::from(vec![key("where"), map_span(b, b.map_name.clone()), Span::styled(format!(" ({}) {:.0}, {:.0}, {:.0}", b.map_id, b.x, b.y, b.z), DIM)]));
    let points = |label: &str, p: f64, text: String, color: Color| {
        let mut spans = vec![key(label)];
        spans.extend(bar(p, 20, color));
        spans.push(Span::styled(format!(" {p:>3.0} %"), Style::new().fg(color)));
        spans.push(Span::raw(format!("  {text}")));
        Line::from(spans)
    };
    l.push(points("HP", b.hp_pct() as f64, format!("{}/{}", b.hp, b.max_hp), hp_color(b.hp_pct())));
    l.push(points("MP", b.mp_pct() as f64, format!("{}/{}", b.mp, b.max_mp), MANA));
    if let Some(e) = b.exp_pct {
        l.push(points("XP", e as f64, b.xp_gained.map(|x| format!("{} gained", short(x as f64))).unwrap_or_default(), KINAH));
    }
    let flying = if b.flying { "  flying" } else { "" };
    l.push(Line::from(vec![key("flight"), Span::raw(format!("{}/{} s{flying}", b.fp, b.max_fp)), Span::styled("   DP ", DIM), Span::raw(b.dp.to_string())]));
    let mut now = vec![key("activity"), activity_span(b.activity), Span::raw(format!(" / {}", b.motion.name()))];
    if b.dead {
        now.push(Span::styled("  dead", Style::new().fg(BAD).bold()));
    }
    if b.resting {
        now.push(Span::styled("  resting", DIM));
    }
    l.push(Line::from(now));
    if !b.focus.is_empty() {
        l.push(kv("focus", b.focus.clone()));
    }
    l.push(kv("doing", b.doing.clone()));
    l
}

/// What the AI is up to and what the bot has.
fn overview_lines(d: &BotDetail) -> Vec<Line<'static>> {
    let mut l = vec![Line::raw("")];
    if let Some(t) = &d.target {
        let mut spans = vec![key("target")];
        spans.extend(bar(t.hp_pct as f64, 10, BAD));
        spans.push(Span::raw(format!(" {:>3} %  {} lvl {}, {:.0} m{}", t.hp_pct, t.name, t.level, t.distance, if t.player { " (player)" } else { "" })));
        l.push(Line::from(spans));
    }
    if d.targeted_by > 0 {
        l.push(Line::from(vec![key("aggro"), Span::styled(format!("{} monsters on us", d.targeted_by), Style::new().fg(if d.targeted_by > 1 { BAD } else { WARN }))]));
    }
    if let Some((t, ago)) = &d.attacked_by {
        l.push(kv("hit by", format!("{} lvl {} {} % ({ago} s ago)", t.name, t.level, t.hp_pct)));
    }
    l.push(kv("state", d.state.clone()));
    if let Some(g) = &d.goal {
        l.push(kv("goal", g.clone()));
    }
    if let Some(t) = &d.task {
        l.push(kv("task", t.clone()));
    }
    if let Some(j) = &d.job {
        l.push(kv("job", j.clone()));
    }
    if !d.jobs_waiting.is_empty() {
        l.push(kv("waiting", d.jobs_waiting.clone()));
    }
    if let Some(sp) = &d.spirit {
        l.push(kv("spirit", sp.clone()));
    }
    l.push(Line::raw(""));
    l.push(Line::from(vec![key("kinah"), Span::styled(grouped(d.kinah), Style::new().fg(KINAH)), Span::raw(format!("  free slots {}  quests {}", d.free_slots, d.quests_active))]));
    if let Some(s) = d.ground_speed {
        l.push(kv("speed", format!("{s:.1} m/s{}", d.fly_speed.map(|f| format!(", flying {f:.1}")).unwrap_or_default())));
    }
    if let Some(b) = &d.bind_point {
        l.push(kv("bound at", b.clone()));
    }
    if !d.pvp.is_empty() {
        l.push(kv("pvp", d.pvp.clone()));
    }
    l
}

fn group_lines(d: &BotDetail) -> Vec<Line<'static>> {
    let Some(g) = &d.group else { return vec![Line::styled("not in a group", DIM)] };
    let kind = if g.alliance { "alliance" } else { "group" };
    let mut l = vec![Line::from(vec![Span::raw(format!("{kind} {}, {} others", g.id, g.members.len())), Span::styled("   ★ leader  ▸ followed  (player) not a bot", DIM)])];
    if g.members.iter().all(|m| m.object_id != g.leader) {
        l.push(Line::styled("★ the bot itself leads", DIM));
    }
    for m in &g.members {
        let lead = if m.object_id == g.leader { "★" } else { " " };
        let followed = if g.following == Some(m.object_id) { "▸" } else { " " };
        let style = if m.online { Style::new() } else { DIM };
        let name = if m.name.is_empty() { format!("#{}", m.object_id) } else { m.name.clone() };
        let name_style = match (m.online, m.object_id == g.leader) {
            (false, _) => DIM,
            (true, true) => Style::new().fg(LEADER),
            (true, false) => Style::new().fg(MEMBER),
        };
        let mut spans = vec![
            Span::raw(format!("{lead}{followed} ")),
            Span::styled(format!("{name:<14} "), name_style),
            if m.online { class_span(&m.class, 13) } else { Span::styled(format!("{:<13}", class_label(&m.class)), DIM) },
            Span::styled(format!(" {:>2} ", m.level), style),
        ];
        if m.online {
            spans.extend(gauge("HP", m.hp_pct, 5, hp_color(m.hp_pct)));
            spans.push(Span::raw("  "));
            spans.extend(gauge("MP", m.mp_pct, 5, MANA));
            if m.map_id != d.summary.map_id {
                spans.push(Span::styled("  other map", Style::new().fg(WARN)));
            }
            if m.flying {
                spans.push(Span::styled("  ✈ flying", Style::new().fg(ACCENT)));
            }
        } else {
            spans.push(Span::styled("offline", DIM));
        }
        if !m.bot {
            spans.push(Span::styled("  (player)", style));
        }
        l.push(Line::from(spans));
    }
    l
}

fn effect_lines(d: &BotDetail) -> Vec<Line<'static>> {
    let mut l = Vec::new();
    for e in d.effects.iter().filter(|e| e.debuff).chain(d.effects.iter().filter(|e| !e.debuff)) {
        let style = Style::new().fg(if e.debuff { BAD } else { GOOD });
        let left = e.secs_left.map(|s| duration(s as f64)).unwrap_or_else(|| "-".into());
        l.push(Line::from(vec![
            Span::styled(format!("{left:>7}  "), DIM),
            Span::styled(format!("{} {} {}", if e.debuff { "▼" } else { "▲" }, e.name, e.level), style),
            Span::styled(if e.own || e.debuff { "" } else { "  (from another)" }, DIM),
        ]));
    }
    if l.is_empty() {
        l.push(Line::styled("no effects", DIM));
    }
    if d.abnormals != 0 {
        l.push(kv("abnormal", format!("{:#x}", d.abnormals)));
    }
    l
}

fn history_lines(d: &BotDetail) -> Vec<Line<'static>> {
    let hours = (d.session_s as f64 / 3600.0).max(1.0 / 3600.0);
    let mut l = vec![
        kv("run", format!("kills {}  deaths {}", d.kills, d.deaths)),
        kv("session", format!("{}  XP {} ({}/h)", duration(d.session_s as f64), short(d.xp_gained as f64), short(d.xp_gained as f64 / hours))),
    ];
    if !d.jobs_ran.is_empty() {
        l.push(kv("jobs ran", d.jobs_ran.clone()));
    }
    let total: f64 = d.activity_s.values().sum();
    if total > 0.0 {
        l.push(Line::raw(""));
        let mut a: Vec<(&Activity, &f64)> = d.activity_s.iter().filter(|(_, s)| **s >= 1.0).collect();
        a.sort_by(|x, y| y.1.total_cmp(x.1));
        for (k, s) in a {
            let p = s * 100.0 / total;
            let mut spans = vec![Span::styled(format!("{:<13}", k.name()), Style::new().fg(activity_color(*k)))];
            spans.extend(bar(p, 20, activity_color(*k)));
            spans.push(Span::raw(format!(" {p:>3.0} %")));
            spans.push(Span::styled(format!("  {}", duration(*s)), DIM));
            l.push(Line::from(spans));
        }
    }
    l
}

/// An empty window `w` by `h` in the middle of the screen, and its inside.
fn window(f: &mut Frame, app: &mut App, title: &str, w: u16, h: u16) -> Rect {
    let at = middle(f.area(), w, h);
    let block = panel(title).border_style(Style::new().fg(ACCENT));
    let inner = block.inner(at);
    f.render_widget(Clear, at);
    f.render_widget(block, at);
    // (nothing behind it can be clicked)
    app.hits = vec![(at, Hit::Window)];
    inner
}

fn draw_attention(f: &mut Frame, app: &mut App, snap: &Snapshot, now: Instant) {
    let list = app.tracker.attention(&snap.bots, now);
    let (w, h) = (f.area().width.saturating_sub(4).min(110), (list.len() as u16 + 2).clamp(5, f.area().height.saturating_sub(2).clamp(5, 32)));
    let at = app.attention.and_then(|i| list.iter().position(|(b, _)| b.index == i)).unwrap_or(0);
    let inner = window(f, app, &format!(" {} need a look ", list.len()), w, h);
    if list.is_empty() {
        let text = vec![Line::styled("✔ all well", Style::new().fg(GOOD).bold()), Line::styled("nobody dead, offline, low on HP, idle for 3 minutes or dying over and over", DIM)];
        f.render_widget(Paragraph::new(text).alignment(Alignment::Center).wrap(Wrap { trim: true }), inner);
        return;
    }
    let ids: Vec<u32> = list.iter().map(|(b, _)| b.index).collect();
    let rows = list.iter().map(|(b, t)| {
        let color = if t[0] >= Trouble::LowHp(0) { WARN } else { BAD };
        Row::new(vec![
            Cell::from(Line::styled(b.index.to_string(), DIM)),
            Cell::from(Line::from(name_span(b))),
            Cell::from(Line::styled(t.iter().map(Trouble::text).collect::<Vec<_>>().join(", "), Style::new().fg(color))),
            Cell::from(Line::styled(if b.conn == Conn::InWorld { b.doing.clone() } else { String::new() }, DIM)),
        ])
    });
    let table = Table::new(rows, [Constraint::Length(4), Constraint::Length(13), Constraint::Fill(1), Constraint::Fill(1)])
        .row_highlight_style(selected())
        .highlight_symbol(Span::styled("▌", Style::new().fg(ACCENT)))
        .highlight_spacing(HighlightSpacing::Always);
    let mut state = TableState::default().with_selected(Some(at));
    f.render_stateful_widget(table, inner, &mut state);
    for (row, index) in (0..inner.height).zip(ids.into_iter().skip(state.offset())) {
        app.hits.push((Rect { y: inner.y + row, height: 1, ..inner }, Hit::Bot(index)));
    }
}

const HELP: &[(&str, &[(&str, &str)])] = &[
    ("Everywhere", &[("?", "this help"), ("!", "bots that need a look; Enter goes there"), ("Tab, 1 2 3, h l", "switch tabs"), ("/", "filter line: Enter keeps, Esc undoes"), ("r  c", "next race / class"), ("Esc", "clear all filters"), ("q, Ctrl-c", "quit")]),
    ("Move", &[("j k, ↓ ↑", "next / previous"), ("g G", "top / bottom"), ("Ctrl-d Ctrl-u", "half a page"), ("Ctrl-f Ctrl-b", "a page")]),
    ("Bots", &[("s  S", "sort by the next column / turn round"), ("v  V", "next / previous detail view"), ("J K, ] [", "scroll the details by 3"), ("Ctrl-e Ctrl-y", "scroll the details by 1"), ("d", "hide or show the details")]),
    (
        "World",
        &[
            ("[ ]", "previous / next map"),
            ("{ }", "previous / next map with bots"),
            ("+ -  0", "zoom in / out, the whole map"),
            ("H J K L", "move the zoomed map, also Shift-arrows or the mouse"),
            ("b", "background: the game's map / the navmesh"),
            ("z", "Reshanta: by itself / lower / core / upper"),
            ("p", "hide or show the names of places"),
            ("f", "follow the selected bot"),
            ("a", "tour of where things happen"),
            ("n N", "next / previous X"),
            ("x", "hide or show where bots died"),
            ("Esc", "unselect the X or bot, then clear all filters"),
            ("Enter", "the bot's details"),
        ],
    ),
    ("Time spent", &[("b", "group by race, class, level"), ("f", "only the bots the filters show")]),
    ("Filter line", &[("class:cleric", "also race: map: act: conn:"), ("lvl:20-30", "or 25, <30, >=40"), ("hp:<50", "percent, also mp:"), ("any word", "name, account, number, doing")]),
    ("Mouse", &[("click", "bot, tab, column title, event"), ("wheel", "move, scroll the details, zoom the map"), ("Shift + drag", "select text (most terminals)")]),
];

fn draw_help(f: &mut Frame, app: &mut App) {
    let section = |(title, keys): &(&'static str, &'static [(&'static str, &'static str)])| {
        let mut l = vec![Line::styled(*title, Style::new().fg(KINAH).bold())];
        l.extend(keys.iter().map(|(k, what)| Line::from(vec![Span::styled(format!(" {k:<14}"), KEY), Span::raw(*what)])));
        l.push(Line::raw(""));
        l
    };
    let columns = if f.area().width >= 116 { 2 } else { 1 };
    let parts: Vec<Vec<Line>> = if columns == 2 { vec![HELP[..3].iter().flat_map(section).collect(), HELP[3..].iter().flat_map(section).collect()] } else { vec![HELP.iter().flat_map(section).collect()] };
    let tall = parts.iter().map(Vec::len).max().unwrap_or(0) as u16;
    let inner = window(f, app, " keys ", 56 * columns + 2, tall + 1);
    app.help_scroll = app.help_scroll.min(tall.saturating_sub(inner.height + 1));
    for (i, lines) in parts.into_iter().enumerate() {
        let at = Rect::new(inner.x + 1 + 56 * i as u16, inner.y, 55, inner.height).intersection(inner);
        f.render_widget(Paragraph::new(lines).scroll((app.help_scroll, 0)), at);
    }
}

/// The time groups the time tab shows now (shared with the key handler for the selection).
pub fn time_groups(app: &App, snap: &Snapshot) -> Vec<TimeGroup> {
    let Some(t) = &snap.time else { return Vec::new() };
    let only: Option<HashSet<u32>> = app.time_filtered.then(|| app.visible(&snap.bots).iter().map(|b| b.index).collect());
    group_times(&t.bots, app.group_by, only.as_ref())
}

fn draw_time(f: &mut Frame, app: &mut App, snap: &Snapshot, area: Rect) {
    let [info, rest] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    let groups = time_groups(app, snap);
    app.group_sel = app.group_sel.min(groups.len().saturating_sub(1));
    let mut spans = vec![Span::styled(" grouped by ", DIM), Span::raw(app.group_by.name()).bold(), Span::styled("   bot filter ", DIM)];
    spans.push(if app.time_filtered { Span::styled(filter_summary(app), KEY) } else { Span::raw("off") });
    if let Some(t) = &snap.time {
        spans.push(Span::styled("   run ", DIM));
        spans.push(Span::raw(duration(t.uptime_s as f64)));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), info);
    let Some(group) = groups.get(app.group_sel) else {
        f.render_widget(Paragraph::new(Line::styled(if snap.time.is_none() { "loading…" } else { "no bots" }, DIM)), rest);
        return;
    };
    let right = if app.group_by == GroupBy::All {
        rest
    } else {
        let [left, right] = Layout::horizontal([Constraint::Length(34), Constraint::Fill(1)]).areas(rest);
        let rows = groups.iter().map(|g| {
            let name = match app.group_by {
                GroupBy::Class => Line::from(class_span(&g.name, 0)),
                _ => Line::styled(g.name.clone(), race_color(&g.name).map_or(Style::new(), |c| Style::new().fg(c))),
            };
            Row::new(vec![Cell::from(name), Cell::from(g.bots.to_string()), Cell::from(hours(g.total_s()))])
        });
        let block = panel(format!(" by {} ", app.group_by.name()));
        let inner = block.inner(left);
        let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(5), Constraint::Length(8)])
            .header(Row::new(["group", "bots", "bot-h"]).style(DIM))
            .block(block)
            .row_highlight_style(selected())
            .highlight_symbol(Span::styled("▌", Style::new().fg(ACCENT)));
        let mut state = TableState::default().with_selected(Some(app.group_sel));
        f.render_stateful_widget(table, left, &mut state);
        let shown = inner.height.saturating_sub(1).min((groups.len() - state.offset()) as u16);
        app.hits.push((Rect { y: inner.y + 1, height: shown, ..inner }, Hit::Groups(state.offset())));
        right
    };
    let total = group.total_s();
    let activities: Vec<Share> = Activity::ALL
        .iter()
        .map(|a| (a.name().to_string(), group.activity_s.get(a).copied().unwrap_or(0.0), group.activity_now.get(a).copied().unwrap_or(0), Some(activity_color(*a))))
        .collect();
    let motions: Vec<Share> = Motion::ALL.iter().map(|m| (m.name().to_string(), group.motion_s.get(m).copied().unwrap_or(0.0), group.motion_now.get(m).copied().unwrap_or(0), None)).collect();
    let n_act = activities.iter().filter(|(_, s, now, _)| *s >= 0.5 || *now > 0).count() as u16;
    let [top, bottom] = Layout::vertical([Constraint::Length(n_act.max(1) + 3), Constraint::Fill(1)]).areas(right);
    let shown = if app.group_by == GroupBy::Class { class_label(&group.name) } else { group.name.clone() };
    let title = format!(" {shown}: {} bots, {} of bot time ", group.bots, duration(total));
    draw_share_table(f, &title, "activity", activities, total, top);
    draw_share_table(f, " what the bots' bodies did ", "motion", motions, total, bottom);
}

fn filter_summary(app: &App) -> String {
    let mut parts = Vec::new();
    if let Some(r) = &app.quick.race {
        parts.push(r.clone());
    }
    if let Some(c) = &app.quick.class {
        parts.push(class_label(c));
    }
    if !app.filter_line.is_empty() {
        parts.push(app.filter_line.clone());
    }
    if parts.is_empty() {
        "nothing set".into()
    } else {
        parts.join(", ")
    }
}

fn hours(s: f64) -> String {
    format!("{:.1}", s / 3600.0)
}

/// A row of a share table: name, seconds, bots on it now, the name's color.
type Share = (String, f64, usize, Option<Color>);

/// Rows of `Share`, biggest first, with each row's share of `total`.
fn draw_share_table(f: &mut Frame, title: &str, what: &str, mut items: Vec<Share>, total: f64, area: Rect) {
    items.retain(|(_, s, now, _)| *s >= 0.5 || *now > 0);
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    let bar_w = area.width.saturating_sub(12 + 10 + 7 + 6 + 8).clamp(5, 60);
    let rows = items.iter().map(|(name, s, now, color)| {
        let p = if total > 0.0 { *s * 100.0 / total } else { 0.0 };
        Row::new(vec![
            Cell::from(name.clone()).style(color.map_or(Style::new(), |c| Style::new().fg(c))),
            Cell::from(duration(*s)),
            Cell::from(format!("{p:>5.1}")),
            Cell::from(Line::from(bar(p, bar_w as usize, color.unwrap_or(ACCENT)))),
            Cell::from(if *now > 0 { now.to_string() } else { String::new() }),
        ])
    });
    let table = Table::new(rows, [Constraint::Length(12), Constraint::Length(10), Constraint::Length(7), Constraint::Length(bar_w + 1), Constraint::Length(6)])
        .header(Row::new(vec![what.to_string(), "time".into(), "%".into(), "share".into(), "now".into()]).style(DIM))
        .block(panel(title));
    f.render_widget(table, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use aion_botview::{BotTime, EffectView, GroupView, MemberView, ProcessView, TimeView};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn snapshot() -> Snapshot {
        let bot = |index: u32, race: &str, class: &str, level, activity| BotSummary {
            index,
            name: format!("Bot{index}"),
            race: race.into(),
            class: class.into(),
            level,
            conn: Conn::InWorld,
            map_name: "Altgard".into(),
            hp: 30,
            max_hp: 100,
            fp: 40,
            max_fp: 60,
            flying: index % 2 == 0,
            activity,
            doing: "walking to talk to Someone for 2001 A Quest".into(),
            ..Default::default()
        };
        let bots = vec![
            bot(400, "Elyos", "CLERIC", 25, Activity::Quest),
            bot(401, "Asmodian", "SPIRIT_MASTER", 12, Activity::Sell),
            BotSummary { index: 402, conn: Conn::Reconnecting { in_s: 60, last_error: "timeout".into() }, ..Default::default() },
        ];
        let mut detail = BotDetail { summary: bots[0].clone(), state: "Moving".into(), ..Default::default() };
        detail.effects.push(EffectView { skill: 1, name: "Blessing".into(), level: 1, secs_left: Some(90), debuff: false, own: true });
        detail.effects.push(EffectView { skill: 2, name: "Poison".into(), level: 1, secs_left: None, debuff: true, own: false });
        detail.activity_s.insert(Activity::Quest, 600.0);
        let member = |object_id, name: &str, bot, online| MemberView {
            object_id,
            name: name.into(),
            class: "SPIRIT_MASTER".into(),
            level: 24,
            hp_pct: 85,
            mp_pct: 40,
            map_id: 0,
            online,
            flying: object_id == 7,
            bot,
        };
        detail.group = Some(GroupView { id: 9, leader: 7, alliance: false, members: vec![member(7, "Botlead", true, true), member(8, "Stattek", false, true), member(10, "Botgone", true, false)], following: Some(7) });
        let time = TimeView {
            uptime_s: 700,
            bots: bots
                .iter()
                .map(|b| BotTime {
                    index: b.index,
                    race: b.race.clone(),
                    class: b.class.clone(),
                    level: b.level,
                    activity: b.activity,
                    activity_s: [(b.activity, 300.0), (Activity::Offline, 20.0)].into_iter().collect(),
                    motion_s: [(Motion::Walking, 320.0)].into_iter().collect(),
                    ..Default::default()
                })
                .collect(),
        };
        Snapshot { bots, process: Some(ProcessView { bots: 3, ..Default::default() }), time: Some(time), detail: Some(detail), fetched_at: Some(Instant::now()), ..Default::default() }
    }

    #[test]
    fn group_names_are_colored_by_role() {
        let bot = |name: &str, group_role| BotSummary { name: name.into(), account: "bot0400".into(), group_role, ..Default::default() };
        assert_eq!(name_span(&bot("Botlead", GroupRole::Leader)).style.fg, Some(LEADER));
        assert_eq!(name_span(&bot("Botmem", GroupRole::Member)).style.fg, Some(MEMBER));
        assert_eq!(name_span(&bot("Botsolo", GroupRole::Solo)).style.fg, None);
        assert_eq!(name_span(&bot("", GroupRole::Solo)).content, "bot0400", "the account before a name");
    }

    #[test]
    fn classes_are_colored_by_starting_class() {
        assert_eq!(class_color("SORCERER"), class_color("SPIRIT_MASTER"));
        assert_eq!(class_color("ASSASSIN"), class_color("RANGER"));
        assert_eq!(class_color("CLERIC"), class_color("CHANTER"));
        assert_eq!(class_color("GLADIATOR"), class_color("TEMPLAR"));
        let starts: HashSet<String> = ["WARRIOR", "SCOUT", "MAGE", "PRIEST", "ENGINEER", "ARTIST"].iter().map(|c| format!("{:?}", class_color(c))).collect();
        assert_eq!(starts.len(), 6, "a color per starting class");
        assert_eq!(class_color(""), None);
        assert_eq!(class_span("SPIRIT_MASTER", 0).content, "Spiritmaster");
    }

    #[test]
    fn maps_are_colored_by_region() {
        assert_eq!(map_color("ASMODAE"), Some(ASMODIAN));
        assert_eq!(map_color("ELYSEA"), Some(ELYOS));
        assert_eq!(map_color("BALAUREA"), Some(BAD));
        assert!(map_color("ABYSS").is_some());
        assert_eq!(map_color("PANESTERRA"), None);
        assert_eq!(map_color(""), None);
    }

    #[test]
    fn every_activity_has_its_own_color() {
        let colors: HashSet<String> = Activity::ALL.iter().map(|a| format!("{:?}", activity_color(*a))).collect();
        assert_eq!(colors.len(), Activity::ALL.len());
    }

    /// What each table column shows for a bot is in its detail pane too, and kinah is gold.
    #[test]
    fn detail_pane_shows_every_row_column() {
        let snap = snapshot();
        let mut d = snap.detail.clone().unwrap();
        d.kinah = 123456;
        let b = BotSummary { mp: 70, max_mp: 90, group_role: GroupRole::Leader, ..snap.bots[0].clone() };
        let lines: Vec<Line> = summary_lines(&b).into_iter().chain(overview_lines(&d)).collect();
        let text: String = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>() + "\n").collect();
        for (col, want) in [
            ("n", b.index.to_string()),
            ("name", b.name.clone()),
            ("race", b.race.clone()),
            ("class", class_label(&b.class)),
            ("lvl", format!("lvl {}", b.level)),
            ("map", b.map_name.clone()),
            ("hp", format!("{}/{}", b.hp, b.max_hp)),
            ("mp", format!("{}/{}", b.mp, b.max_mp)),
            ("fp", format!("{}/{}", b.fp, b.max_fp)),
            ("activity", b.activity.name().to_string()),
            ("doing", b.doing.clone()),
        ] {
            assert!(text.contains(&want), "column {col}: {want:?} not in\n{text}");
        }
        assert!(text.contains(&format!("HP       ██████{}  30 %  30/100", " ".repeat(14))), "{text}");
        let name = lines.iter().flat_map(|l| &l.spans).find(|s| s.content == "Bot400").unwrap();
        assert_eq!(name.style.fg, Some(LEADER), "the name in its group color");
        let kinah = lines.iter().flat_map(|l| &l.spans).find(|s| s.content == "123,456").unwrap();
        assert_eq!(kinah.style.fg, Some(KINAH));
    }

    /// The PvP mode is a plain line of the details pane, and only there.
    #[test]
    fn pvp_mode_is_a_line_in_the_details() {
        let mut snap = snapshot();
        let mut d = snap.detail.take().unwrap();
        let text = |d: &BotDetail| overview_lines(d).iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect::<Vec<_>>();
        assert!(!text(&d).iter().any(|l| l.starts_with("pvp")), "nothing from an older aion-bot");
        d.pvp = "defend".into();
        assert!(text(&d).contains(&"pvp      defend".to_string()));
        assert!(!summary_lines(&d.summary).iter().any(|l| l.spans.iter().any(|s| s.content.contains("pvp"))));
        // a status without the field still reads
        let mut json = serde_json::to_value(&d).unwrap();
        json.as_object_mut().unwrap().remove("pvp");
        assert_eq!(serde_json::from_value::<BotDetail>(json).unwrap().pvp, "");
    }

    fn screen(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_string() + "\n").collect()
    }

    fn shot(w: u16, h: u16, app: &mut App, snap: &Snapshot) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let rows = app.visible(&snap.bots);
        app.sync_selection(&rows);
        term.draw(|f| draw(f, app, snap, &rows, Instant::now())).unwrap();
        for (r, hit) in &app.hits {
            assert!(r.is_empty() || (r.right() <= w && r.bottom() <= h), "{hit:?} off the screen: {r:?}");
        }
        screen(&term)
    }

    /// Both tabs, every grouping, detail view and window, wide and narrow screens: nothing panics,
    /// the data shows.
    #[test]
    fn draws_everything() {
        let snap = snapshot();
        for (w, h) in [(200, 50), (120, 40), (80, 24), (30, 8), (5, 3)] {
            let mut app = App::new("127.0.0.1:7878".into());
            app.selected = Some(400);
            app.tracker.update(&snap, Instant::now());
            for tab in Tab::ALL {
                app.tab = tab;
                for overlay in [None, Some(Overlay::Help), Some(Overlay::Attention)] {
                    app.overlay = overlay;
                    for d in DetailTab::ALL {
                        app.detail_tab = d;
                        shot(w, h, &mut app, &snap);
                        app.group_by = app.group_by.next();
                    }
                }
            }
            (app.tab, app.overlay, app.detail_tab) = (Tab::Bots, None, DetailTab::Overview);
            let text = shot(w, h, &mut app, &snap);
            if w >= 80 {
                assert!(text.contains("Bot401") && text.contains("reconnecting") && text.contains("walking to talk to"), "{w}x{h}\n{text}");
                assert!(text.contains("1 needs a look"), "402 is offline\n{text}");
            }
            if w == 200 {
                assert!(text.contains("ASMODIANS") && text.contains("1 of 1 online"), "{text}");
                app.detail_tab = DetailTab::Group;
                let text = shot(w, h, &mut app, &snap);
                assert!(text.contains("HP ████▎  85%") && text.contains("MP ██     40%") && text.contains("(player)") && text.contains("offline"), "{text}");
                app.detail_tab = DetailTab::Effects;
                assert!(shot(w, h, &mut app, &snap).contains("Blessing"));
            }
        }
    }

    #[test]
    fn opening_screen() {
        let mut app = App::new("127.0.0.1:7878".into());
        for (w, h, logos) in [(120, 40, true), (80, 24, true), (40, 12, false), (10, 2, false)] {
            let text = shot(w, h, &mut app, &Snapshot::default());
            assert_eq!(text.contains("ELYOS   ⚔   ASMODIANS"), logos, "{text}");
        }
        let lost = Snapshot { error: Some("127.0.0.1:7878: refused".into()), ..Default::default() };
        let text = shot(80, 24, &mut app, &lost);
        assert!(text.contains("waiting for the bots") && text.contains("refused"), "{text}");
    }

    /// "doing" keeps its room; the least important columns go first.
    #[test]
    fn columns_make_room() {
        for w in [60, 78, 100, 140, 200] {
            let c = columns(w, true);
            assert!(c.iter().map(|(_, w)| w + 1).sum::<u16>() - 1 <= w && c.last().is_some_and(|c| c.0 == Column::Doing && c.1 >= DOING), "{w}: {c:?}");
        }
        assert_eq!(columns(200, true).len(), 13);
        assert_eq!(columns(200, false).len(), 11, "an older aion-bot");
        assert!(columns(78, true).iter().any(|c| c.0 == Column::Hp) && columns(78, true).iter().all(|c| c.0 != Column::Flight));
        assert!(!columns(3, true).is_empty());
    }

    #[test]
    fn the_middle_level() {
        assert_eq!(median(vec![]), None);
        assert_eq!(median(vec![50.0, 10.0, 11.0]), Some(11.0));
        assert_eq!(median(vec![50.0, 10.0, 12.0, 11.0]), Some(11.5));
    }

    /// Made-up bots at many sizes, to look at: `SHOW_SCREEN=1 cargo test -p aion-botctl screens -- --nocapture`.
    #[test]
    fn screens() {
        if std::env::var("SHOW_SCREEN").is_err() {
            return;
        }
        let t0 = Instant::now();
        let ago = |s| t0.checked_sub(std::time::Duration::from_secs(s)).unwrap_or(t0);
        let mut snap = snapshot();
        let doing = ["attacking Mosbear (62 %)", "walking to talk to Suthran for 24021 The Missing Prisoner", "following Botlead, 12 m", "selling to Morn"];
        let classes = ["CLERIC", "RANGER", "GLADIATOR", "SORCERER", "TEMPLAR", "BARD", "GUNNER"];
        let acts = [Activity::Grind, Activity::Quest, Activity::FollowGroup, Activity::Sell];
        let maps = [("Beluslan", "ASMODAE"), ("Eltnen", "ELYSEA"), ("Reshanta", "ABYSS")];
        snap.bots.extend((403..430).map(|i| {
            let k = i as usize;
            BotSummary {
                index: i,
                name: format!("Bot{}", ["ra", "ulf", "mina", "tor", "vex", "ila"][k % 6]),
                race: if k % 2 == 0 { "Elyos" } else { "Asmodian" }.into(),
                class: classes[k % 7].into(),
                level: 20 + (k % 23) as u16,
                exp_pct: Some((k * 7 % 100) as f32),
                conn: Conn::InWorld,
                map_name: maps[k % 3].0.into(),
                map_type: maps[k % 3].1.into(),
                hp: (k * 37 % 80 + 21) as u32,
                max_hp: 100,
                mp: (k * 53 % 100) as u32,
                max_mp: 100,
                dead: i == 411,
                group_role: [GroupRole::Leader, GroupRole::Member, GroupRole::Solo][k % 3],
                activity: if i == 411 { Activity::Dead } else { acts[k % 4] },
                doing: doing[k % 4].into(),
                deaths: Some((k % 5) as u64),
                xp_gained: Some(k as u64 * 9173),
                ..Default::default()
            }
        }));
        // (`SHOW_COLORS=256` for a terminal without 24-bit color)
        crate::theme::init(Some(&std::env::var("SHOW_COLORS").unwrap_or("truecolor".into())));
        let mut app = App::new("127.0.0.1:7878".into());
        for i in 0..60u64 {
            let mut s = Snapshot { bots: snap.bots.clone(), ..Default::default() };
            if i > 57 {
                s.bots[5].deaths = Some(5 + i - 57);
                s.bots[7].level += 1;
            }
            let n = i as i64;
            let counters = vec![("xp".into(), n * 330_000 + n % 7 * 90_000), ("quests_done".into(), n * 2 / 3), ("kills".into(), n * 21 + n % 5 * 9), ("deaths".into(), n / 4)];
            s.process = Some(ProcessView { uptime_s: 3000 + i * 10, rss_mb: 512, bots: 30, in_world: 29, counters });
            app.tracker.update(&s, ago(600 - i * 10));
            snap.process = s.process;
            snap.bots = s.bots;
        }
        app.selected = Some(408);
        let show = |what: &str, w, h, app: &mut App, snap: &Snapshot| {
            println!("=== {what} {w}x{h}\n{}", shot(w, h, app, snap));
            // (and with colors, for a picture)
            if let Ok(dir) = std::env::var("SHOW_SCREEN_DIR") {
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                let rows = app.visible(&snap.bots);
                term.draw(|f| draw(f, app, snap, &rows, Instant::now())).unwrap();
                let buf = term.backend().buffer();
                let cells: String = (0..h).map(|y| (0..w).map(|x| format!("{:?}\t{:?}\t{}\u{1f}", buf[(x, y)].fg, buf[(x, y)].bg, buf[(x, y)].symbol())).collect::<String>() + "\n").collect();
                std::fs::write(format!("{dir}/{what}.cells"), cells).unwrap();
            }
        };
        show("opening", 120, 36, &mut App::new("127.0.0.1:7878".into()), &Snapshot::default());
        show("opening-small", 80, 24, &mut App::new("127.0.0.1:7878".into()), &Snapshot::default());
        show("bots", 200, 48, &mut app, &snap);
        show("bots-120", 120, 40, &mut app, &snap);
        show("bots-80", 80, 24, &mut app, &snap);
        show("bots-30", 30, 12, &mut app, &snap);
        app.overlay = Some(Overlay::Attention);
        show("attention", 120, 40, &mut app, &snap);
        app.overlay = Some(Overlay::Help);
        show("help", 120, 40, &mut app, &snap);
        (app.overlay, app.tab, app.group_by) = (None, Tab::Time, GroupBy::Race);
        show("time", 120, 40, &mut app, &snap);
        // the World tab, on the land of `SHOW_TERRAIN/<map id>.json` (what `/api/terrain` sends)
        let now = Instant::now();
        app.tab = Tab::World;
        (app.animate, app.started) = (true, Some(t0));
        // (and the pictures of `SHOW_MAPS`)
        app.world.art_dir = std::env::var("SHOW_MAPS").unwrap_or_default().into();
        let places = [(210020000, "Eltnen", "ELYSEA", 1300.0, 1500.0), (220040000, "Beluslan", "ASMODAE", 700.0, 800.0), (400010000, "Reshanta", "ABYSS", 1000.0, 2800.0)];
        for (id, ..) in places {
            let land = std::env::var("SHOW_TERRAIN").ok().and_then(|d| std::fs::read(format!("{d}/{id}.json")).ok()).and_then(|j| serde_json::from_slice(&j).ok()).and_then(world::Terrain::new);
            snap.terrain.insert(id, land);
        }
        for (k, b) in snap.bots.iter_mut().enumerate().filter(|(_, b)| b.conn == Conn::InWorld) {
            let (id, map, kind, x, y) = places[k * k % 7 % 3];
            (b.map_id, b.map_name, b.map_type) = (id, map.into(), kind.into());
            (b.x, b.y) = (x + (k * 397 % 1700) as f32 - 500.0, y + (k * 811 % 1900) as f32 - 700.0);
            if id == 400010000 {
                b.z = [1550.0, 2900.0, 1600.0][k % 3];
                if k % 4 == 0 {
                    (b.x, b.y, b.z) = (2000.0 + k as f32 * 9.0, 1800.0 + k as f32 * 11.0, 2300.0);
                }
            }
            b.motion = if k % 4 == 0 { Motion::Fighting } else { Motion::Walking };
            b.group = Some(k as u32 / 4);
        }
        let died = |i: u32, x: f32, y: f32, ago: f64| world::Fallen::new(aion_botview::DeathView { index: 400 + i, name: format!("Bot{}", 400 + i), level: 28, map_id: 210020000, x, y, killer: "Mosbear".into(), ..Default::default() }, ago, now);
        let mut deaths: Vec<_> = (0..7).map(|i| died(i + 3, 1900.0 + i as f32 * 9.0, 900.0, 4000.0 - i as f64 * 400.0)).collect();
        deaths.extend([died(5, 600.0, 2300.0, 900.0), died(6, 1500.0, 2100.0, 700.0), died(9, 1530.0, 2100.0, 600.0), died(12, 2300.0, 1900.0, 0.0)]);
        snap.deaths = Some(deaths);
        for back in (0..6u64).rev() {
            let mut bots = snap.bots.clone();
            for b in &mut bots {
                (b.x, b.y) = (b.x - back as f32 * 14.0, b.y + back as f32 * (b.index % 5) as f32 * 9.0);
            }
            app.world.see(&bots, ago(back * 4));
        }
        app.world.map = Some(210020000);
        app.selected = snap.bots.iter().find(|b| b.map_id == 210020000).map(|b| b.index);
        std::thread::sleep(std::time::Duration::from_millis(650));
        show("world", 200, 56, &mut app, &snap);
        show("world-120", 120, 40, &mut app, &snap);
        // (the selected one on foot; it flies in the others)
        let on_foot = |snap: &mut Snapshot, foot: bool| snap.bots.iter_mut().filter(|b| b.index == 400).for_each(|b| b.flying = !foot);
        on_foot(&mut snap, true);
        show("world-on-foot", 200, 56, &mut app, &snap);
        on_foot(&mut snap, false);
        show("world-80", 80, 24, &mut app, &snap);
        show("world-30", 30, 12, &mut app, &snap);
        app.world.navmesh = true;
        show("world-navmesh", 200, 56, &mut app, &snap);
        std::thread::sleep(std::time::Duration::from_millis(550)); // (it sweeps in)
        show("world-navmesh", 200, 56, &mut app, &snap);
        app.world.navmesh = false;
        app.animate = false; // (no sweeping in, no gliding from one to the next)
        for (id, what) in [(220040000, "beluslan"), (110010000, "sanctum"), (210010000, "poeta"), (120010000, "pandaemonium"), (600090000, "kaldor"), (110020000, "cloister"), (220020000, "morheim"), (210030000, "verteron"), (300030000, "nochsana"), (300230000, "kromede"), (300100000, "steel-rake"), (310110000, "theobomos-lab"), (300110000, "dredgion")] {
            app.world.map = Some(id);
            show(&format!("world-{what}"), 200, 56, &mut app, &snap);
        }
        app.world.map = Some(400010000);
        for layer in ["auto", "lower", "core", "upper"] {
            show(&format!("world-abyss-{layer}"), 200, 56, &mut app, &snap);
            app.world_key('z', &snap.bots.clone(), &snap);
        }
        app.animate = true;
        app.world.map = Some(220040000);
        show("world-fights", 200, 56, &mut app, &snap);
        std::thread::sleep(std::time::Duration::from_millis(550));
        show("world-fights", 200, 56, &mut app, &snap);
        app.world.map = Some(210070000);
        show("world-cygnea", 200, 56, &mut app, &snap);
        std::thread::sleep(std::time::Duration::from_millis(230));
        show("world-sweep", 200, 56, &mut app, &snap);
        let mut term = Terminal::new(TestBackend::new(250, 70)).unwrap();
        let t = Instant::now();
        for _ in 0..100 {
            let rows = app.visible(&snap.bots);
            term.draw(|f| draw(f, &mut app, &snap, &rows, Instant::now())).unwrap();
        }
        println!("{:.2} ms a frame at 250x70", t.elapsed().as_secs_f32() * 10.0);
        (app.world.map, app.world.follow, app.world.zoom) = (Some(210020000), true, 5.0);
        show("world-zoom", 160, 48, &mut app, &snap);
        std::thread::sleep(std::time::Duration::from_millis(550));
        show("world-zoom", 160, 48, &mut app, &snap);
    }
}
