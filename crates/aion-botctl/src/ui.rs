//! Drawing the two tabs.

use std::collections::HashSet;

use aion_botview::{Activity, BotDetail, BotSummary, Conn, GroupRole, Motion};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, TableState, Tabs, Wrap};
use ratatui::Frame;

use crate::http::Snapshot;
use crate::model::{archetype, class_label, duration, group_times, GroupBy, TimeGroup};
use crate::{App, Tab};

const DIM: Style = Style::new().fg(Color::DarkGray);
const KEY: Style = Style::new().fg(Color::Cyan);
const ELYOS: Color = Color::Green;
const ASMODIAN: Color = Color::Blue;
const MANA: Color = Color::LightBlue;
/// Names of group leaders and of other group members.
const LEADER: Color = Color::Indexed(220);
const MEMBER: Color = Color::Indexed(87);
const KINAH: Color = Color::Indexed(220);

pub fn draw(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary]) {
    let [top, tabs, body, foot] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Fill(1), Constraint::Length(1)]).areas(f.area());
    f.render_widget(Paragraph::new(process_line(app, snap)), top);
    let titles = vec![Line::from(" 1 Bots "), Line::from(" 2 Time spent ")];
    let selected = if app.tab == Tab::Bots { 0 } else { 1 };
    f.render_widget(Tabs::new(titles).select(selected).highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan)).divider(" "), tabs);
    match app.tab {
        Tab::Bots => draw_bots(f, app, snap, rows, body),
        Tab::Time => draw_time(f, app, snap, body),
    }
    f.render_widget(Paragraph::new(footer(app)), foot);
}

fn process_line(app: &App, snap: &Snapshot) -> Line<'static> {
    let mut spans = vec![Span::styled(format!("aion-bot {} ", app.addr), Style::new().bold())];
    match &snap.process {
        Some(p) => {
            spans.push(Span::raw(format!(
                "│ up {} │ bots {} in world {} │ kills {} deaths {} quests {} xp {} │ {} MB",
                duration(p.uptime_s as f64),
                p.bots,
                p.in_world,
                p.counter("kills"),
                p.counter("deaths"),
                p.counter("quests_done"),
                p.counter("xp"),
                p.rss_mb
            )));
            if let Some(at) = snap.fetched_at {
                spans.push(Span::styled(format!(" │ {:.1}s ago", at.elapsed().as_secs_f32()), DIM));
            }
        }
        None if snap.error.is_none() => spans.push(Span::styled("connecting…", DIM)),
        None => {}
    }
    if let Some(e) = &snap.error {
        spans.push(Span::styled(format!(" │ not reachable: {e}"), Style::new().fg(Color::Red)));
    }
    Line::from(spans)
}

fn footer(app: &App) -> Line<'static> {
    if app.editing.is_some() {
        return Line::from(vec![
            Span::styled("filter: ", KEY),
            Span::raw(app.filter_line.clone()),
            Span::styled("▏", KEY),
            Span::styled("   race: class: lvl:20-30 hp:<50 mp: map: act: conn: or text │ Enter keep, Esc undo", DIM),
        ]);
    }
    let keys: &[(&str, &str)] = match app.tab {
        Tab::Bots => &[("q", "quit"), ("Tab l", "time"), ("j k", "select"), ("g G", "top/bottom"), ("^d ^u", "half page"), ("/", "filter"), ("r c", "race/class"), ("Esc", "clear"), ("s S", "sort/reverse"), ("d", "detail"), ("J K", "scroll")],
        Tab::Time => &[("q", "quit"), ("Tab h", "bots"), ("b", "group by"), ("j k g G", "group"), ("f", "use bot filter"), ("/", "filter"), ("r c", "race/class"), ("Esc", "clear")],
    };
    let mut spans = Vec::new();
    for (k, what) in keys {
        spans.push(Span::styled(format!(" {k} "), KEY));
        spans.push(Span::raw(format!("{what} ")));
    }
    Line::from(spans)
}

/// `████░░░░ 62` in `width` cells of bar.
fn bar(p: u32, width: usize, color: Color) -> Line<'static> {
    let filled = (p as usize * width).div_ceil(100).min(width);
    Line::from(vec![
        Span::styled("█".repeat(filled), Style::new().fg(color)),
        Span::styled("░".repeat(width - filled), DIM),
        Span::raw(format!(" {p:>3}")),
    ])
}

/// `HP ████░ 85%`: a labelled bar of `width` cells.
fn gauge(label: &'static str, p: u32, width: usize, color: Color) -> Vec<Span<'static>> {
    let filled = (p as usize * width).div_ceil(100).min(width);
    vec![
        Span::styled(format!("{label} "), DIM),
        Span::styled("█".repeat(filled), Style::new().fg(color)),
        Span::styled("░".repeat(width - filled), DIM),
        Span::styled(format!(" {p:>3}%"), Style::new().fg(color)),
    ]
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
        "BALAUREA" => Some(Color::Red),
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

fn hp_color(p: u32) -> Color {
    match p {
        0..=29 => Color::Red,
        30..=59 => Color::Yellow,
        _ => Color::Green,
    }
}

fn filter_line(app: &App, shown: usize, total: usize) -> Line<'static> {
    let mut spans = vec![Span::styled(format!(" {shown}/{total} shown "), Style::new().bold())];
    let quick = |label: &str, v: &Option<String>| format!("│ {label}: {} ", v.as_deref().unwrap_or("all"));
    spans.push(Span::raw(quick("race", &app.quick.race)));
    spans.push(Span::raw(quick("class", &app.quick.class.as_deref().map(class_label))));
    spans.push(Span::raw(format!("│ sort: {} {} ", app.sort.name(), if app.reverse { "↓" } else { "↑" })));
    if !app.filter_line.is_empty() {
        spans.push(Span::raw("│ filter: "));
        spans.push(Span::styled(app.filter_line.clone(), KEY));
        spans.push(Span::raw(" "));
    }
    if !app.filter.bad.is_empty() {
        spans.push(Span::styled(format!("│ not understood: {}", app.filter.bad.join(" ")), Style::new().fg(Color::Red)));
    }
    Line::from(spans)
}

fn draw_bots(f: &mut Frame, app: &mut App, snap: &Snapshot, rows: &[BotSummary], area: Rect) {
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
    draw_table(f, &mut app.table, app.sort.name(), app.reverse, rows, table_area);
    if let Some(area) = detail_area {
        let selected = app.selected.and_then(|i| rows.iter().find(|b| b.index == i));
        let detail = snap.detail.as_ref().filter(|d| Some(d.summary.index) == app.selected);
        let lines = match (detail, selected) {
            (Some(d), row) => detail_lines(d, row.unwrap_or(&d.summary)),
            (None, Some(b)) => {
                let mut l = summary_lines(b);
                l.push(Line::styled("loading details…", DIM));
                l
            }
            (None, None) => vec![Line::styled("no bot selected", DIM)],
        };
        let title = selected.map(|b| format!(" {} ({}) ", if b.name.is_empty() { &b.account } else { &b.name }, b.index)).unwrap_or_default();
        f.render_widget(Paragraph::new(lines).block(Block::bordered().title(title)).wrap(Wrap { trim: false }).scroll((app.detail_scroll, 0)), area);
    }
}

fn draw_table(f: &mut Frame, state: &mut TableState, sort: &str, reverse: bool, rows: &[BotSummary], area: Rect) {
    let cols = ["n", "name", "race", "class", "lvl", "map", "hp", "mp", "fp", "activity", "doing"];
    let header = Row::new(cols.iter().map(|c| {
        let sorted = *c == sort;
        let text = if sorted { format!("{c}{}", if reverse { "↓" } else { "↑" }) } else { c.to_string() };
        Cell::from(text).style(if sorted { Style::new().fg(Color::Cyan).bold() } else { Style::new().bold() })
    }));
    let body = rows.iter().map(|b| {
        let offline = !matches!(b.conn, Conn::InWorld);
        let hp = b.hp_pct();
        let fp = if b.max_fp == 0 {
            Line::raw("")
        } else {
            Line::from(vec![
                Span::raw(format!("{:>3}/{:<3}", b.fp, b.max_fp)),
                if b.flying { Span::styled(" ✈", Style::new().fg(Color::Cyan)) } else { Span::raw("") },
            ])
        };
        let race = match b.race.as_str() {
            "Elyos" => Span::styled("Ely", Style::new().fg(ELYOS)),
            "Asmodian" => Span::styled("Asm", Style::new().fg(ASMODIAN)),
            r => Span::raw(r.to_string()),
        };
        let doing = if offline { b.conn.label().to_string() } else { b.doing.clone() };
        let row = Row::new(vec![
            Cell::from(b.index.to_string()),
            Cell::from(Line::from(name_span(b))),
            Cell::from(Line::from(race)),
            Cell::from(Line::from(class_span(&b.class, 0))),
            Cell::from(format!("{:>3}", b.level)),
            Cell::from(Line::from(map_span(b, b.map_name.clone()))),
            Cell::from(if offline { Line::raw("") } else { bar(hp, 6, hp_color(hp)) }),
            Cell::from(if offline { Line::raw("") } else { bar(b.mp_pct(), 6, MANA) }),
            Cell::from(fp),
            Cell::from(Line::from(activity_span(b.activity))),
            Cell::from(doing),
        ]);
        if offline {
            row.style(DIM)
        } else if b.dead {
            row.style(Style::new().fg(Color::Red))
        } else {
            row
        }
    });
    let widths = [
        Constraint::Length(4),
        Constraint::Length(13),
        Constraint::Length(4),
        Constraint::Length(13),
        Constraint::Length(4),
        Constraint::Length(16),
        Constraint::Length(10),
        Constraint::Length(10),
        Constraint::Length(9),
        Constraint::Length(12),
        Constraint::Fill(1),
    ];
    let table = Table::new(body, widths)
        .header(header)
        .block(Block::bordered().title(" bots "))
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶");
    f.render_stateful_widget(table, area, state);
}

fn kv(k: &str, v: String) -> Line<'static> {
    Line::from(vec![Span::styled(format!("{k:<9}"), DIM), Span::raw(v)])
}

/// Everything the bot's table row shows, and more. `b` is the row itself when it is still listed,
/// so the pane and the row agree even when the detail was fetched a moment earlier.
fn summary_lines(b: &BotSummary) -> Vec<Line<'static>> {
    let race = match b.race.as_str() {
        "Elyos" => Style::new().fg(ELYOS),
        "Asmodian" => Style::new().fg(ASMODIAN),
        _ => Style::new(),
    };
    let role = match b.group_role {
        GroupRole::Leader => "  group leader",
        GroupRole::Member => "  in a group",
        GroupRole::Solo => "",
    };
    let mut l = vec![
        Line::from(vec![Span::styled(format!("{:<9}", "bot"), DIM), name_span(b), Span::raw(format!("  n {}", b.index)), Span::styled(role, DIM)]),
        Line::from(vec![
            Span::styled(format!("{:<9}", "who"), DIM),
            Span::raw(format!("{} ", b.account)),
            Span::styled(b.race.clone(), race),
            Span::raw(" "),
            class_span(&b.class, 0),
            Span::raw(format!(" lvl {}{}", b.level, b.exp_pct.map(|e| format!(" ({e:.1} %)")).unwrap_or_default())),
        ]),
        kv(
            "conn",
            match &b.conn {
                Conn::Reconnecting { in_s, last_error } => format!("reconnecting in {in_s} s: {last_error}"),
                Conn::Stopped { last_error: Some(e) } => format!("stopped: {e}"),
                c => c.label().to_string(),
            },
        ),
        Line::from(vec![
            Span::styled(format!("{:<9}", "where"), DIM),
            map_span(b, b.map_name.clone()),
            Span::raw(format!(" ({}) {:.0}, {:.0}, {:.0}", b.map_id, b.x, b.y, b.z)),
        ]),
    ];
    let points = |label: &str, cur: u32, max: u32, p: u32, color: Color| {
        let mut spans = vec![Span::styled(format!("{label:<9}"), DIM)];
        spans.extend(bar(p, 10, color).spans);
        spans.push(Span::styled(format!(" %  {cur}/{max}"), Style::new().fg(color)));
        Line::from(spans)
    };
    l.push(points("HP", b.hp, b.max_hp, b.hp_pct(), hp_color(b.hp_pct())));
    l.push(points("MP", b.mp, b.max_mp, b.mp_pct(), MANA));
    l.push(kv("DP", b.dp.to_string()));
    let mut flight = format!("{}/{} s", b.fp, b.max_fp);
    if b.flying {
        flight.push_str("  flying");
    }
    l.push(kv("flight", flight));
    let mut flags = Vec::new();
    if b.dead {
        flags.push("dead");
    }
    if b.resting {
        flags.push("resting");
    }
    if !flags.is_empty() {
        l.push(kv("", flags.join(", ")));
    }
    l.push(Line::from(vec![Span::styled(format!("{:<9}", "activity"), DIM), activity_span(b.activity), Span::raw(format!(" / {}", b.motion.name()))]));
    if !b.focus.is_empty() {
        l.push(kv("focus", b.focus.clone()));
    }
    l.push(kv("doing", b.doing.clone()));
    l
}

fn detail_lines(d: &BotDetail, row: &BotSummary) -> Vec<Line<'static>> {
    let mut l = summary_lines(row);
    if let Some(s) = d.ground_speed {
        l.push(kv("speed", format!("{s:.1} m/s{}", d.fly_speed.map(|f| format!(", flying {f:.1}")).unwrap_or_default())));
    }
    l.push(Line::raw(""));
    l.push(kv("state", d.state.clone()));
    if let Some(t) = &d.task {
        l.push(kv("task", t.clone()));
    }
    if let Some(j) = &d.job {
        l.push(kv("job", j.clone()));
    }
    if !d.jobs_waiting.is_empty() {
        l.push(kv("waiting", d.jobs_waiting.clone()));
    }
    if !d.jobs_ran.is_empty() {
        l.push(kv("jobs ran", d.jobs_ran.clone()));
    }
    if let Some(t) = &d.target {
        l.push(kv("target", format!("{} lvl {} {} % {:.0} m{}", t.name, t.level, t.hp_pct, t.distance, if t.player { " (player)" } else { "" })));
    }
    if let Some((t, ago)) = &d.attacked_by {
        l.push(kv("hit by", format!("{} lvl {} {} % ({ago} s ago)", t.name, t.level, t.hp_pct)));
    }
    if d.targeted_by > 0 {
        l.push(kv("aggro", format!("{} monsters on us", d.targeted_by)));
    }
    if let Some(g) = &d.group {
        l.push(Line::raw(""));
        let kind = if g.alliance { "alliance" } else { "group" };
        l.push(Line::from(vec![
            Span::styled(format!("{:<9}", "group"), DIM),
            Span::raw(format!("{kind} {}, {} others", g.id, g.members.len())),
            Span::styled("   ★ leader  ▸ followed  (player) not a bot", DIM),
        ]));
        if g.members.iter().all(|m| m.object_id != g.leader) {
            l.push(Line::styled("  ★ the bot itself leads", DIM));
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
                Span::raw(format!("  {lead}{followed} ")),
                Span::styled(format!("{name:<14} "), name_style),
                if m.online { class_span(&m.class, 13) } else { Span::styled(format!("{:<13}", class_label(&m.class)), DIM) },
                Span::styled(format!(" {:>2} ", m.level), style),
            ];
            if m.online {
                spans.extend(gauge("HP", m.hp_pct, 5, hp_color(m.hp_pct)));
                spans.push(Span::raw("  "));
                spans.extend(gauge("MP", m.mp_pct, 5, MANA));
                if m.flying {
                    spans.push(Span::styled("  ✈ flying", Style::new().fg(Color::Cyan)));
                }
            } else {
                spans.push(Span::styled("offline", DIM));
            }
            if !m.bot {
                spans.push(Span::styled("  (player)", style));
            }
            l.push(Line::from(spans));
        }
    }
    l.push(Line::raw(""));
    if d.effects.is_empty() {
        l.push(kv("effects", "none".into()));
    } else {
        l.push(kv("effects", String::new()));
        for e in &d.effects {
            let color = if e.debuff { Color::Red } else { Color::Green };
            let left = e.secs_left.map(|s| duration(s as f64)).unwrap_or_else(|| "-".into());
            l.push(Line::from(vec![
                Span::styled(format!("  {} ", if e.debuff { "▼" } else { "▲" }), Style::new().fg(color)),
                Span::styled(format!("{} {}", e.name, e.level), Style::new().fg(color)),
                Span::styled(format!("  {left}{}", if e.own || e.debuff { "" } else { " (from another)" }), DIM),
            ]));
        }
    }
    if d.abnormals != 0 {
        l.push(kv("abnormal", format!("{:#x}", d.abnormals)));
    }
    l.push(Line::raw(""));
    l.push(Line::from(vec![
        Span::styled(format!("{:<9}", "kinah"), DIM),
        Span::styled(d.kinah.to_string(), Style::new().fg(KINAH)),
        Span::raw(format!("  free slots {}  quests {}", d.free_slots, d.quests_active)),
    ]));
    l.push(kv("run", format!("kills {} deaths {}  xp {} this session ({})", d.kills, d.deaths, d.xp_gained, duration(d.session_s as f64))));
    if let Some(b) = &d.bind_point {
        l.push(kv("bound at", b.clone()));
    }
    if let Some(sp) = &d.spirit {
        l.push(kv("spirit", sp.clone()));
    }
    let total: f64 = d.activity_s.values().sum();
    if total > 0.0 {
        let mut a: Vec<(&Activity, &f64)> = d.activity_s.iter().filter(|(_, s)| **s >= 1.0).collect();
        a.sort_by(|x, y| y.1.total_cmp(x.1));
        let parts: Vec<String> = a.iter().take(6).map(|(k, s)| format!("{} {:.0} %", k.name(), **s * 100.0 / total)).collect();
        l.push(kv("time", format!("{} of {}", parts.join(", "), duration(total))));
    }
    l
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
    let mut spans = vec![Span::styled(format!(" grouped by {} ", app.group_by.name()), Style::new().bold())];
    spans.push(Span::raw(format!("│ bot filter {} ", if app.time_filtered { "on" } else { "off" })));
    if app.time_filtered {
        spans.push(Span::raw(format!("({}) ", filter_summary(app))));
    }
    if let Some(t) = &snap.time {
        spans.push(Span::raw(format!("│ run {} ", duration(t.uptime_s as f64))));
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
        let by_class = app.group_by == GroupBy::Class;
        let rows = groups.iter().map(|g| {
            let name = if by_class { Line::from(class_span(&g.name, 0)) } else { Line::raw(g.name.clone()) };
            Row::new(vec![Cell::from(name), Cell::from(g.bots.to_string()), Cell::from(hours(g.total_s()))])
        });
        let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(5), Constraint::Length(8)])
            .header(Row::new(["group", "bots", "bot-h"]).style(Style::new().bold()))
            .block(Block::bordered().title(format!(" by {} ", app.group_by.name())))
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
            .highlight_symbol("▶");
        let mut state = TableState::default().with_selected(Some(app.group_sel));
        f.render_stateful_widget(table, left, &mut state);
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

/// Rows of (name, seconds, bots on it now), biggest first, with each row's share of `total`.
/// A row of a share table: name, seconds, bots on it now, the name's color.
type Share = (String, f64, usize, Option<Color>);

fn draw_share_table(f: &mut Frame, title: &str, what: &str, mut items: Vec<Share>, total: f64, area: Rect) {
    items.retain(|(_, s, now, _)| *s >= 0.5 || *now > 0);
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    let bar_w = area.width.saturating_sub(12 + 10 + 7 + 6 + 8).clamp(5, 40) as usize;
    let rows = items.iter().map(|(name, s, now, color)| {
        let p = if total > 0.0 { *s * 100.0 / total } else { 0.0 };
        let filled = ((p / 100.0) * bar_w as f64).round() as usize;
        Row::new(vec![
            Cell::from(name.clone()).style(color.map_or(Style::new(), |c| Style::new().fg(c))),
            Cell::from(duration(*s)),
            Cell::from(format!("{p:>5.1}")),
            Cell::from(Line::from(vec![Span::styled("█".repeat(filled.min(bar_w)), Style::new().fg(color.unwrap_or(Color::Cyan))), Span::styled("░".repeat(bar_w - filled.min(bar_w)), DIM)])),
            Cell::from(if *now > 0 { now.to_string() } else { String::new() }),
        ])
    });
    let table = Table::new(rows, [Constraint::Length(12), Constraint::Length(10), Constraint::Length(7), Constraint::Length(bar_w as u16 + 1), Constraint::Length(6)])
        .header(Row::new(vec![what.to_string(), "time".into(), "%".into(), "share".into(), "now".into()]).style(Style::new().bold()))
        .block(Block::bordered().title(title.to_string()));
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
        Snapshot { bots, process: Some(ProcessView { bots: 3, ..Default::default() }), time: Some(time), detail: Some(detail), error: None, fetched_at: None }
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
        assert_eq!(map_color("BALAUREA"), Some(Color::Red));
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
        let lines = detail_lines(&d, &b);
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
        assert!(text.contains("HP       ███░░░░░░░  30 %  30/100"), "{text}");
        let name = lines.iter().flat_map(|l| &l.spans).find(|s| s.content == "Bot400").unwrap();
        assert_eq!(name.style.fg, Some(LEADER), "the name in its group color");
        let kinah = lines.iter().flat_map(|l| &l.spans).find(|s| s.content == "123456").unwrap();
        assert_eq!(kinah.style.fg, Some(KINAH));
    }

    /// Both tabs, every grouping, wide and narrow screens: nothing panics, the data shows.
    #[test]
    fn draws_both_tabs() {
        let snap = snapshot();
        for (w, h) in [(200, 50), (80, 24), (30, 8)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut app = App::new("127.0.0.1:7878".into());
            app.selected = Some(400);
            for tab in [Tab::Bots, Tab::Time] {
                app.tab = tab;
                for _ in 0..4 {
                    let rows = app.visible(&snap.bots);
                    app.sync_selection(&rows);
                    term.draw(|f| draw(f, &mut app, &snap, &rows)).unwrap();
                    app.group_by = app.group_by.next();
                }
            }
            if w == 200 {
                app.tab = Tab::Bots;
                let rows = app.visible(&snap.bots);
                term.draw(|f| draw(f, &mut app, &snap, &rows)).unwrap();
                let text: String = term.backend().buffer().content().iter().map(|c| c.symbol()).collect();
                assert!(text.contains("Bot401") && text.contains("Blessing") && text.contains("reconnecting"), "{text}");
                assert!(text.contains("HP █████  85%") && text.contains("MP ██░░░  40%") && text.contains("(player)") && text.contains("offline"), "{text}");
                if std::env::var("SHOW_SCREEN").is_ok() {
                    let buf = term.backend().buffer();
                    for y in 0..buf.area.height {
                        let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect();
                        println!("{}", line.trim_end());
                    }
                }
            }
        }
    }
}
