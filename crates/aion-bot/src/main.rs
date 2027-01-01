//! Runs many bots against a Beyond Aion server.
//!
//! `cargo run --release -p aion-bot -- --login 127.0.0.1:2106 --count 10 --duration 600`

mod api;
mod audit;
mod bot;
mod coord;
mod quests;
mod stats;
mod status;
mod xp;

use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use tokio::sync::watch;
use tracing::info;

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum Behavior {
    /// Stay in the world and keep the connection alive.
    Idle,
    /// Walk around the spawn point.
    Wander,
    /// Hunt nearby monsters, loot them, wander when there is nothing to fight.
    Hunt,
    /// Progress through the game: do quests (see `--quests`), hunt when none can be advanced.
    Quest,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum RaceChoice {
    Elyos,
    Asmodian,
    /// Alternate by bot index.
    Mixed,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub enum ClassChoice {
    Warrior,
    Scout,
    Mage,
    Priest,
    Engineer,
    Artist,
    /// Cycle through all six starting classes by bot index, within each race.
    Mixed,
}

/// How bots treat players of the other race (`--pvp`; the rules are in `bot::pvp`).
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum PvpFlag {
    /// Never fight players: run from one who attacks.
    #[default]
    Off,
    /// Fight back when the odds are good, run when not.
    Defend,
    /// Attack the ones in sight too, unless the odds are clearly bad.
    Pvp,
    /// Each bot `defend` or `pvp`, about half and half, by its name.
    Mixed,
}

/// What bots do with loot rolls in a party a player leads (`--player-loot`).
#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq, Default)]
pub enum PlayerLoot {
    /// Pass every roll: the players get the loot.
    #[default]
    Pass,
    /// Roll only on what the bot has a use for itself (a gear upgrade, a stigma of its class,
    /// an item of an active quest); pass the rest.
    Wanted,
    /// Roll on everything, as among bots.
    Roll,
}

#[derive(Debug, Clone, Parser)]
#[command(about = "Bots that play on a Beyond Aion 4.8 server")]
pub struct Args {
    /// Login server address.
    #[arg(long, default_value = "127.0.0.1:2106")]
    pub login: String,
    /// Number of bots.
    #[arg(long, default_value_t = 1)]
    pub count: u32,
    /// Index of the first bot (account `<prefix><index:04>`).
    #[arg(long, default_value_t = 100)]
    pub first: u32,
    /// Account name prefix (accounts are auto-created by the login server).
    #[arg(long, default_value = "bot")]
    pub prefix: String,
    #[arg(long, default_value = "botpass")]
    pub password: String,
    /// Game server id (default: the first online server).
    #[arg(long)]
    pub server: Option<u8>,
    #[arg(long, value_enum, default_value_t = Behavior::Hunt)]
    pub behavior: Behavior,
    /// Quests to do with `--behavior quest`.
    #[arg(long, value_enum, default_value_t = quests::QuestFocus::All)]
    pub quests: quests::QuestFocus,
    #[arg(long, value_enum, default_value_t = RaceChoice::Mixed)]
    pub race: RaceChoice,
    /// Class for newly created characters (existing characters keep theirs).
    #[arg(long, value_enum, default_value_t = ClassChoice::Mixed)]
    pub class: ClassChoice,
    /// Advanced class each bot picks at Ascension (level 10, quest 1006 / 2008), the same for an
    /// account every run: `mixed` (each starting class's two options alternate between bots),
    /// `first`, `second`, or class names (one per starting class), e.g.
    /// `templar,ranger,sorcerer,cleric,gunner,bard`.
    #[arg(long, default_value = "mixed")]
    pub advanced_class: String,
    /// The server's `game-server/data/static_data` directory; enables skills. Without it the
    /// bots only auto-attack.
    #[arg(long, env = "AION_STATIC_DATA")]
    pub data: Option<std::path::PathBuf>,
    /// Directory with `<mapId>.nav` navmeshes (from `aion-nav-build`); bots walk around
    /// obstacles and follow the ground. Without it they move in straight lines.
    #[arg(long, env = "AION_NAV_DIR")]
    pub nav: Option<std::path::PathBuf>,
    /// Override the hit delay sent in CM_ATTACK (ms); default: estimated from the attack speed.
    #[arg(long)]
    pub attack_hit_ms: Option<u16>,
    /// Delay between bot starts in ms.
    #[arg(long, default_value_t = 1500)]
    pub stagger_ms: u64,
    /// Run time in seconds (0 = until Ctrl-C).
    #[arg(long, default_value_t = 0)]
    pub duration: u64,
    /// Reconnect after a disconnect instead of stopping the bot.
    #[arg(long, default_value_t = true)]
    pub reconnect: bool,
    /// Print what each race's campaign and side quests need and which needs the bot handles, then exit.
    #[arg(long)]
    pub audit_quests: bool,
    /// Print what `--quests fastest` thinks quests and hunting spots give per hour at `--level`
    /// for each race, then exit.
    #[arg(long)]
    pub audit_xp: bool,
    /// The level for `--audit-xp`.
    #[arg(long, default_value_t = 10)]
    pub level: u8,
    /// Bot indices to run instead of `--first`/`--count`, e.g. `400-405,500,501`.
    #[arg(long, value_parser = parse_indices)]
    pub bots: Option<BotIndices>,
    /// Testing groups: the first bot of the run posts a group recruitment right away (normally
    /// a bot only does after dying 3 times in 20 minutes); the others answer it.
    #[arg(long)]
    pub recruit_first: bool,
    /// Testing obelisks: the first bot of the run binds at the nearest other obelisk right away.
    #[arg(long)]
    pub bind_first: bool,
    /// Testing bags: the first bot of the run sells at the nearest merchant right away.
    #[arg(long)]
    pub sell_first: bool,
    /// Testing the broker: the first bot of the run visits the nearest broker right away.
    #[arg(long)]
    pub broker_first: bool,
    /// Testing Return/Escape: the first bot of the run counts as trapped right away and casts
    /// Return (or Escape) to go to its bound obelisk.
    #[arg(long)]
    pub escape_first: bool,
    /// Testing sieges: the first bot of the run joins any fortress siege going on (upper ones
    /// too, any level; start one with `//siege start <id>`), its group members with it.
    #[arg(long)]
    pub siege_first: bool,
    /// Broker listings of items nobody else lists: the merchant price times this.
    #[arg(long, default_value_t = 3.0)]
    pub broker_price_factor: f32,
    /// Bots take a broker listing back after it has been up this many hours and list it again
    /// cheaper (`--broker-relist-percent`); 0: listings stay until they sell or expire (8 days).
    /// The server only tells whole days left, so for listings from earlier runs this counts in
    /// steps of 24 hours.
    #[arg(long, default_value_t = 0)]
    pub broker_relist_hours: u32,
    /// The price a listing taken back is listed at again, in percent of its old price (the
    /// merchant gets it once that is no more than he pays).
    #[arg(long, default_value_t = 75)]
    pub broker_relist_percent: u32,
    /// Essencetapping: bots gather ore and plants close to their way while that raises the
    /// skill, and buy its next grades from the master (so [Gather] quests above their skill open up).
    #[arg(long)]
    pub gather: bool,
    /// Aethertapping: Daevas learn it from the master and gather aether in the air.
    #[arg(long)]
    pub aethertap: bool,
    /// Crafting: each bot learns one craft, crafts what its quests ask for and levels the craft
    /// with work orders.
    #[arg(long)]
    pub craft: bool,
    /// Testing masters: the first bot of the run goes to a master for the next grade of a
    /// gathering skill or its craft right away, wherever the master is.
    #[arg(long)]
    pub train_first: bool,
    /// Testing crafting: the first bot of the run goes to its craft's master for work orders right away.
    #[arg(long)]
    pub craft_first: bool,
    /// Group instances and group quests (on unless `--no-instances`): bots get a party of three
    /// or more together for quests named `[Group]` and quests inside group instances, gather at
    /// the instance's door, go in together and come back to its start after deaths. Without it
    /// they leave instance quests alone and play `[Group]` quests like any other. Bots in a party
    /// a player leads follow the player into instances either way.
    #[arg(long, overrides_with = "no_instances")]
    pub instances: bool,
    /// Turns `--instances` off.
    #[arg(long, overrides_with = "instances")]
    pub no_instances: bool,
    /// Testing instances: the first bot of the run gets a party together for the nearest group
    /// instance of its level and leads it in, with or without a quest there.
    #[arg(long)]
    pub instance_first: bool,
    /// Testing elite pulls: the first bot of the run recruits a group at once and takes it to the
    /// nearest ELITE monster of its level on the map; the party's tank pulls it.
    #[arg(long)]
    pub elite_first: bool,
    /// Loot rolls in a party a player leads: `pass` (the default) leaves every rolled item to
    /// the players, `wanted` rolls on what the bot would use itself, `roll` on everything. Among
    /// bots they always roll (with room in the cube).
    #[arg(long, value_enum, default_value_t = PlayerLoot::Pass)]
    pub player_loot: PlayerLoot,
    /// Small talk: bots say early-2000s MMO things now and then, on level ups and deaths, and
    /// answer what bots and players of their race say nearby.
    #[arg(long)]
    pub chat: bool,
    /// PvP against players of the other race. `off` (the default): bots never fight players,
    /// they run from one who attacks them (to guards, the group, or away) and cast Return once
    /// clear. `defend` (also a bare `--pvp`): they fight players who attack them or their group
    /// when the odds are good and run when not. `pvp`: they also attack players they see, outside
    /// towns. `mixed`: each bot is one of the last two, by its name. In a party the leader's
    /// way goes for all; with a player leading, bots defend and help against whoever the player attacks.
    #[arg(long, value_enum, num_args = 0..=1, default_value_t = PvpFlag::Off, default_missing_value = "defend")]
    pub pvp: PvpFlag,
    /// How many bots search for a difficult way at the same time, each on a thread besides the workers
    /// (TOKIO_WORKER_THREADS). The others wait in a queue, without a thread. More: shorter waits, but more CPU use.
    /// Not given (or 0): half as many as there are workers, at least 1.
    #[arg(long)]
    pub search_threads: Option<usize>,
    /// Stop the whole run when the process uses more memory than this (MB), instead of letting a
    /// runaway allocation freeze the machine.
    #[arg(long, default_value_t = 4096)]
    pub max_rss_mb: u64,
    /// Where the time quests took is kept between runs (`--quests fastest` estimates with it).
    #[arg(long, default_value = "xp-ledger.txt")]
    pub xp_ledger: std::path::PathBuf,
    /// Where the bots' broker listings are kept between runs (the server tells them only at a broker).
    #[arg(long, default_value = "broker-listings.txt")]
    pub broker_listings: std::path::PathBuf,
    /// Seconds between status lines.
    #[arg(long, default_value_t = 30)]
    pub report_every: u64,
    /// Serve what every bot is doing as JSON at this address (e.g. `127.0.0.1:7878`), for
    /// `aion-botctl`. Plain HTTP, read-only: keep it on this machine (or the Tailscale address).
    #[arg(long)]
    pub api: Option<String>,
}

/// Resident memory of this process in MB (Linux `/proc/self/statm`; 0 elsewhere).
fn rss_mb() -> u64 {
    std::fs::read_to_string("/proc/self/statm").ok().and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok()).unwrap_or(0) * 4096 / (1024 * 1024)
}

/// Checks the process's memory every second on its own thread (the async runtime may be the
/// thing that is stuck) and exits once it passes `max_mb`.
fn spawn_memory_watchdog(max_mb: u64) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let mb = rss_mb();
        if mb > max_mb {
            tracing::error!(mb, max_mb, "memory use over --max-rss-mb: stopping the run");
            eprintln!("aion-bot: using {mb} MB (over --max-rss-mb {max_mb}), exiting");
            std::process::exit(3);
        }
    });
}

/// Bot indices from `--bots`.
#[derive(Debug, Clone)]
pub struct BotIndices(pub Vec<u32>);

/// `400-405,500,501` → [400, 401, …, 405, 500, 501].
fn parse_indices(s: &str) -> Result<BotIndices, String> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let num = |v: &str| v.trim().parse::<u32>().map_err(|e| format!("{part}: {e}"));
        match part.split_once('-') {
            Some((a, b)) => out.extend(num(a)?..=num(b)?),
            None => out.push(num(part)?),
        }
    }
    if out.is_empty() {
        return Err("no bot indices".into());
    }
    Ok(BotIndices(out))
}

/// Threads beyond the workers and the searches, for whatever else blocks (name lookups and the like).
const SPARE_THREADS: usize = 4;
/// Threads outside the bots' runtime: main, the memory watchdog and the status API.
const OTHER_THREADS: usize = 3;
/// The summary this much late: the bots don't get their turns in time either.
const LATE: Duration = Duration::from_secs(2);

/// The runtime's workers: what TOKIO_WORKER_THREADS says, else one per core. (As tokio counts them itself, but the
/// searches go by this number, so it has to be known before there is a runtime.)
fn worker_threads() -> anyhow::Result<usize> {
    match std::env::var("TOKIO_WORKER_THREADS") {
        Ok(s) => match s.parse::<usize>() {
            Ok(n) if n > 0 => Ok(n),
            _ => anyhow::bail!("TOKIO_WORKER_THREADS must be a positive number, not {s:?}"),
        },
        Err(std::env::VarError::NotPresent) => Ok(std::thread::available_parallelism().map_or(1, |n| n.get())),
        Err(e) => anyhow::bail!("TOKIO_WORKER_THREADS: {e}"),
    }
}

/// How many bots search for a way at the same time: as `--search-threads` says, else half of the workers.
fn most_searches(told: Option<usize>, workers: usize) -> usize {
    told.filter(|&n| n > 0).unwrap_or((workers / 2).max(1))
}

fn main() -> anyhow::Result<()> {
    let args = Arc::new(Args::parse());
    let workers = worker_threads()?;
    let searches = most_searches(args.search_threads, workers);
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(searches + SPARE_THREADS)
        .enable_all()
        .build()?
        .block_on(run(args, workers, searches))
}

async fn run(args: Arc<Args>, workers: usize, searches: usize) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .init();
    // (before any bot starts)
    bot::set_most_searches(searches);
    let most_threads = workers + searches + SPARE_THREADS + OTHER_THREADS + api::BLOCKING_THREADS;
    info!(workers, searches, most_threads, "threads, however many bots there are");
    let stats = Arc::new(stats::Stats::default());
    let data = match &args.data {
        Some(dir) => {
            let started = std::time::Instant::now();
            let data = aion_data::GameData::load(dir)?;
            info!(skills = data.skills.len(), motions = data.motions.len(), ms = started.elapsed().as_millis() as u64, "loaded server static data");
            Some(Arc::new(data))
        }
        None => {
            tracing::warn!("no --data / AION_STATIC_DATA: skills disabled, bots only auto-attack");
            None
        }
    };
    let nav = match &args.nav {
        Some(dir) => Some(Arc::new(aion_nav::NavRegistry::new(dir.clone()))),
        None => {
            tracing::warn!("no --nav / AION_NAV_DIR: bots move in straight lines (through walls)");
            None
        }
    };
    if args.audit_quests {
        let data = data.as_ref().ok_or_else(|| anyhow::anyhow!("--audit-quests needs --data / AION_STATIC_DATA"))?;
        print!("{}", audit::report(data, nav.as_deref()));
        return Ok(());
    }
    if args.audit_xp {
        let data = data.as_ref().ok_or_else(|| anyhow::anyhow!("--audit-xp needs --data / AION_STATIC_DATA"))?;
        xp::load_ledger(&args.xp_ledger);
        print!("{}", audit::xp_report(data, args.level));
        return Ok(());
    }
    if args.behavior == Behavior::Quest && data.is_none() {
        anyhow::bail!("--behavior quest needs the server data (--data / AION_STATIC_DATA)");
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    let known = xp::load_ledger(&args.xp_ledger);
    if known > 0 {
        info!(quests = known, file = %args.xp_ledger.display(), "loaded measured quest times");
    }

    let known = bot::load_listings(&args.broker_listings);
    if known > 0 {
        info!(characters = known, file = %args.broker_listings.display(), "loaded broker listings");
    }

    spawn_memory_watchdog(args.max_rss_mb);
    if let Some(addr) = &args.api {
        api::spawn(addr.clone(), &status::STATUS, stats.clone(), nav.clone())?;
    }
    let indices: Vec<u32> = args.bots.clone().map(|b| b.0).unwrap_or_else(|| (args.first..args.first + args.count).collect());
    info!(count = indices.len(), login = %args.login, behavior = ?args.behavior, "starting bots");
    let mut handles = Vec::new();
    for &index in &indices {
        let (bot_args, bot_stats, stop, bot_data, bot_nav) = (args.clone(), stats.clone(), stop_rx.clone(), data.clone(), nav.clone());
        // every line of a bot carries its index and, once a character is chosen, its name
        // (`bot{n=400 name=Botpk}`): the index for us, the name as players and GMs see it
        let span = tracing::info_span!("bot", n = index, name = tracing::field::Empty);
        handles.push(tokio::spawn(tracing::Instrument::instrument(
            async move { bot::run(bot_args, index, bot_data, bot_nav, bot_stats, stop).await },
            span,
        )));
        tokio::time::sleep(Duration::from_millis(args.stagger_ms)).await;
    }

    let reporter = {
        let (stats, every, ledger, listings) = (stats.clone(), args.report_every, args.xp_ledger.clone(), args.broker_listings.clone());
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(every.max(1)));
            t.tick().await;
            loop {
                let late = t.tick().await.elapsed();
                if late >= LATE {
                    tracing::warn!(late_ms = late.as_millis() as u64, "the threads are too busy: bots wait for their turns");
                }
                info!("{}", stats.summary());
                if let Err(e) = xp::save_ledger(&ledger) {
                    tracing::warn!(file = %ledger.display(), "saving quest times: {e}");
                }
                if let Err(e) = bot::save_listings(&listings) {
                    tracing::warn!(file = %listings.display(), "saving broker listings: {e}");
                }
            }
        })
    };

    let run_for = async {
        if args.duration == 0 {
            std::future::pending::<()>().await
        } else {
            tokio::time::sleep(Duration::from_secs(args.duration)).await
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => info!("Ctrl-C: stopping bots"),
        _ = run_for => info!("run time over: stopping bots"),
    }
    let _ = stop_tx.send(true);
    for h in handles {
        if let Ok(Err(e)) = tokio::time::timeout(Duration::from_secs(20), h).await {
            tracing::error!("bot task failed: {e}");
        }
    }
    reporter.abort();
    if let Err(e) = xp::save_ledger(&args.xp_ledger) {
        tracing::warn!(file = %args.xp_ledger.display(), "saving quest times: {e}");
    }
    if let Err(e) = bot::save_listings(&args.broker_listings) {
        tracing::warn!(file = %args.broker_listings.display(), "saving broker listings: {e}");
    }
    info!("final: {}", stats.summary());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bot's lines show its index and, once recorded, its character name (`bot{n=400 name=Botpk}`).
    #[test]
    fn bot_lines_carry_index_and_name() {
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Buf(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Buf {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let buf = Buf::default();
        let out = buf.clone();
        let subscriber = tracing_subscriber::fmt().with_ansi(false).with_target(false).with_writer(move || out.clone()).finish();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("bot", n = 400u32, name = tracing::field::Empty);
            let _in = span.enter();
            tracing::info!("logged in");
            tracing::Span::current().record("name", tracing::field::display(&String::from("Botpk")));
            tracing::info!("entered world");
        });
        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(text.contains("bot{n=400}: logged in"), "{text}");
        assert!(text.contains("bot{n=400 name=Botpk}: entered world"), "{text}");
    }

    #[test]
    fn bot_index_lists() {
        assert_eq!(parse_indices("400-402, 500,501").unwrap().0, vec![400, 401, 402, 500, 501]);
        assert!(parse_indices("").is_err() && parse_indices("4x").is_err());
        let args = Args::try_parse_from(["aion-bot", "--bots", "1-2,7"]).unwrap();
        assert_eq!(args.bots.unwrap().0, vec![1, 2, 7]);
    }

    #[test]
    fn searches_by_workers_unless_told() {
        let most = |args: &[&str], workers| most_searches(Args::try_parse_from(["aion-bot"].iter().chain(args)).unwrap().search_threads, workers);
        assert_eq!(most(&[], 8), 4);
        assert_eq!(most(&["--search-threads", "0"], 8), 4);
        assert_eq!(most(&["--search-threads", "12"], 8), 12);
        // (never none, or no bot would find a difficult way)
        assert_eq!(most(&[], 1), 1);
        // (however many bots)
        assert_eq!(most(&["--bots", "1-200"], 8), 4);
    }

    #[test]
    fn pvp_flag_values() {
        let pvp = |args: &[&str]| Args::try_parse_from(["aion-bot"].iter().chain(args)).map(|a| a.pvp);
        assert_eq!(pvp(&[]).unwrap(), PvpFlag::Off);
        // (as before there were values)
        assert_eq!(pvp(&["--pvp"]).unwrap(), PvpFlag::Defend);
        assert_eq!(pvp(&["--pvp", "--chat"]).unwrap(), PvpFlag::Defend);
        for (name, want) in [("off", PvpFlag::Off), ("defend", PvpFlag::Defend), ("pvp", PvpFlag::Pvp), ("mixed", PvpFlag::Mixed)] {
            assert_eq!(pvp(&["--pvp", name]).unwrap(), want);
        }
        assert!(pvp(&["--pvp", "maybe"]).is_err());
    }
}
