//! Quests: templates from `quest_data/quest_data.xml`, plus the NPCs, monsters, items and zones
//! each quest involves, gathered from the server's quest logic: the XML-scripted quests
//! (`quest_script_data/*.xml`) and the Java handlers (`data/handlers/quest/**/*.java`).
//!
//! The retail client shows the same information from its own quest data (objective text and
//! navigation markers); the bot uses it to decide where to go and whom to talk to. Which dialog
//! button advances a quest is not in this data: the bot finds that out from the server's answers.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::LazyLock;

use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;

use crate::motion::attr;
use crate::{read, DataError, Result};

/// `quest_kill`: kill `count` of `npc_ids`; progress is quest var `var` (and the next ones when
/// `count` doesn't fit 6 bits). As the server registers it (`MonsterHuntData.register`): `seq`,
/// when above 0, replaces `var`; a data-driven quest counts the kills only while var 0 is `step`
/// (`MonsterHunt.onKillEvent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestKill {
    pub var: u8,
    pub count: u16,
    pub npc_ids: Vec<u32>,
    pub step: u8,
}

impl QuestKill {
    /// Whether kills count now: always for old-style quests, at var 0 == `step` for data-driven
    /// ones (`var0` read whole, as `getQuestVarById(0)`).
    pub fn counts_now(&self, data_driven: bool, var0: u8) -> bool {
        !data_driven || self.step == var0
    }

    /// Kills counted so far from the packed quest vars (`QuestEntry::vars`): var `var` and, for
    /// counts past 63, the following vars as higher 6-bit digits (`MonsterHunt.onKillEvent`).
    pub fn progress(&self, vars: u32) -> u16 {
        let var_at = |n: u32| if n > 4 { 0 } else { (vars >> (6 * n)) & 0x3f };
        let mut total = 0u32;
        let mut end = self.count as u32;
        let mut n = self.var as u32;
        loop {
            total += var_at(n) << ((n - self.var as u32) * 6);
            end >>= 6;
            n += 1;
            if end == 0 {
                break;
            }
        }
        total.min(u16::MAX as u32) as u16
    }

    /// Kills still to make (0 when done).
    pub fn left(&self, vars: u32) -> u16 {
        self.count.saturating_sub(self.progress(vars))
    }
}

/// One `<start_conditions>` block of a quest template (`XMLStartCondition`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartCondition {
    /// `<finished quest_id>`: these quests completed (a block with any is optional: one such
    /// block passing is enough).
    pub finished: Vec<u32>,
    /// `<unfinished>`: none of these completed.
    pub unfinished: Vec<u32>,
    /// `<noacquired>`: none of these active (START or REWARD).
    pub noacquired: Vec<u32>,
    /// `<acquired>`: all of these known to the server (any state but locked: active or done).
    pub acquired: Vec<u32>,
    /// `<required_title>`: the title shown (bots show none, so such a block never passes).
    pub required_title: u32,
    /// A `<finished reward=…>`: the earlier quest's reward choice counts too, which we can't see
    /// (the block is checked as if any reward did; TODO 34.35).
    pub reward_dependent: bool,
}

/// What a player has of a quest, as far as start conditions care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestProgress {
    /// No quest state at all.
    Unknown,
    Locked,
    /// A state without being started (NONE).
    Seen,
    /// START or REWARD.
    Active,
    Complete,
}

impl StartCondition {
    pub fn is_optional(&self) -> bool {
        !self.finished.is_empty()
    }

    /// `XMLStartCondition.check` (without the equipped item and title checks).
    pub fn check(&self, progress: &impl Fn(u32) -> QuestProgress) -> bool {
        self.finished.iter().all(|&q| progress(q) == QuestProgress::Complete)
            && self.unfinished.iter().all(|&q| progress(q) != QuestProgress::Complete)
            && self.noacquired.iter().all(|&q| progress(q) != QuestProgress::Active)
            && self.acquired.iter().all(|&q| !matches!(progress(q), QuestProgress::Unknown | QuestProgress::Locked))
            && self.required_title == 0
    }
}

/// `quest_drop`: `npc` drops `item` (only while quest var 0 equals `step`, if set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestDrop {
    pub npc: u32,
    pub item: u32,
    pub step: Option<u8>,
    /// Percent of kills that drop it (`chance`; without one the server always drops it).
    pub chance: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestRace {
    Elyos,
    Asmodians,
    All,
}

/// Where a monster has to be led (`QuestScript::lure`), and how near (m).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lure {
    pub to: LureTo,
    pub radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LureTo {
    /// To where this NPC stands.
    Npc(u32),
    At([f32; 3]),
}

/// What the quest logic (XML script or Java handler) registers for a quest.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuestScript {
    /// `report_to`, `monster_hunt`, `item_collecting`, … or `java`; empty when no logic was found.
    pub kind: String,
    pub start_npcs: Vec<u32>,
    pub end_npcs: Vec<u32>,
    /// Every NPC (or object) with a talk event for the quest.
    pub talk_npcs: Vec<u32>,
    /// NPCs whose death advances the quest.
    pub kill_npcs: Vec<u32>,
    /// Items with a use event (`registerQuestItem`).
    pub use_items: Vec<u32>,
    /// Zones with an enter event.
    pub zones: Vec<String>,
    /// Name prefixes of the zones quest items work in (`isInsideItemUseZone`; the server
    /// matches zone names that start with it, e.g. `LF1_ITEMUSEAREA_Q1006` → `…_210010000`).
    pub use_zones: Vec<String>,
    /// Talk NPC → quest var values the handler checks near that NPC (a hint of which NPC
    /// handles which step; Java handlers), or the steps of a `report_to_many` quest it answers at.
    pub npc_vars: Vec<(u32, Vec<u8>)>,
    /// `(npc, SETPROn action, quest var values)`: the var(s) at which the handler acts on that
    /// button of that NPC (`defaultCloseDialog(env, var, …)`, `var == n`; Java handlers only).
    pub button_vars: Vec<(u32, u16, Vec<u8>)>,
    /// `(npc, action)`: every `SETPROn`, `SET_SUCCEED`, `CHECK_USER_HAS_QUEST_ITEM` and `SELECTn_…`
    /// sub-page the handler acts on for that NPC, at any var (24015's `SELECT1_1_1` at Taora, 2493's
    /// `SET_SUCCEED`; Java handlers only).
    pub npc_actions: Vec<(u32, u16)>,
    /// `(npc, dialog action, item, quest var 0 values)`: the button of that NPC under which the handler
    /// hands over the item (`giveQuestItem`, or a `defaultCloseDialog` with an item; empty = any var).
    /// 14052's ghosts give theirs for SETPRO3, 24052's for SELECT1_2 ahead of the SETPRO1 that moves on
    /// without it. Buttons as in `npc_actions`; items given for accepting, on QUEST_SELECT, on using an
    /// object or in exchange (`checkQuestItems`) are left out (Java handlers only).
    pub item_buttons: Vec<(u32, u16, u32, Vec<u8>)>,
    /// The highest quest var step the handler compares a var with or sets anywhere in its file
    /// (`var <= n` counts as n + 1); `None` when it compares none or uses whole-var values past 63.
    /// A started quest further past it than one step has nothing left the handler acts on. One step
    /// past it (`setQuestVarById(0, var + 1)` at the last check) an NPC in no `npc_vars` may still
    /// take it: 2501's giver does at 3. For a `report_to_many` quest its last step, where the last NPC
    /// takes it: `ReportToMany` answers nobody past that (1971).
    pub max_step: Option<u8>,
    /// Buttons that pick the advanced class (the Ascension quests: `case SETPROn: … setPlayerClass(…,
    /// PlayerClass.X)`): (action, class name as in `PlayerClass`).
    pub class_buttons: Vec<(u16, String)>,
    /// NPCs the handler acts on once the quest is finished (its `QuestStatus.REWARD` branch):
    /// where to hand it in (Java handlers only).
    pub reward_npcs: Vec<u32>,
    /// Attacks on `kill_npcs` count only this near a place (`onAttackEvent` checks where the monster is: 24043,
    /// 1157, 1604, 3057, 4077): it has to be led there.
    pub lure: Option<Lure>,
    /// Quest var 0 ranges `[from, to)` at which the handler counts kills of `kill_npcs`
    /// (`defaultOnKillEvent(env, npcs, from, to)`, `(env, npcs, var, reward)` = `[var, var + 1)`);
    /// empty = unknown (any var).
    pub kill_vars: Vec<(u8, u8)>,
    /// Kill counts kept in another var: `(var index, value when done)` from
    /// `defaultOnKillEvent(env, npcs, from, to, var)` (2947: the arena's 10 kills in var 4, while
    /// var 0 stays 5 until Garm is told). All at their value: the kills are done.
    pub kill_counters: Vec<(u8, u8)>,
    /// `(var index, NPCs)`: whose kills each of the `kill_counters` counts (14013: 210126 in var 1,
    /// 210200 and 210201 in var 2). An NPC the handler doesn't name there is in none.
    pub counter_kills: Vec<(u8, Vec<u32>)>,
    /// With `kill_counters`: the kills that end the quest or its step once those are done, and the
    /// var 0 range they count at (`None`: any). 14013's last monster (`(env, npc, 0, true, 3)`) was
    /// never hunted, only killed by chance.
    pub last_kills: Vec<(Vec<u32>, Option<(u8, u8)>)>,
    /// `(npc, var, value)`: a talk NPC whose dialog checks `getQuestVarById(var) == value` for a
    /// var other than 0 (2947: Garm at var 4 == 10, the arena's kills): who to tell once a
    /// `kill_counters` count is full.
    pub counter_npcs: Vec<(u32, u8, u8)>,
    /// `(npc, step)`: the handler sets quest var 0 to that step on a button of the NPC whatever step the
    /// quest is at (24015: Taora's `SELECT1_1_1` sets 1, with the totems at 2-4). Past it another talk
    /// would only put the quest back.
    pub step_resets: Vec<(u32, u8)>,
    /// NPCs with an at-distance event (walking close to them advances the quest).
    pub approach_npcs: Vec<u32>,
    /// Escort targets (`defaultStartFollowEvent`): an NPC follows the player to one of these and
    /// is lost if the player gets too far ahead.
    pub escort_targets: Vec<u32>,
    /// `(step, where to)`: at this step an NPC follows the player and has to be led there
    /// (`defaultStartFollowEvent`, `newFollowingToTargetCheckTask`; the step is the one
    /// `onNpcReachTargetEvent` moves on). More than 50 m away from the player it is lost.
    pub escorts: Vec<(u8, EscortTo)>,
    /// Skills with a use event (`registerQuestSkill`).
    pub skills: Vec<u32>,
    /// Items with a get event (`registerOnGetItem`).
    pub get_items: Vec<u32>,
    /// Items with an equip event (`registerOnEquipItem`: the stigma quests' quest stigmas).
    pub equip_items: Vec<u32>,
    /// `(from, to)` quest var steps the equip event takes (`onEquipItemEvent` →
    /// `changeQuestStep(env, from, to)`).
    pub equip_vars: Vec<(u8, u8)>,
    /// Flying rings to pass (`registerOnPassFlyingRings`).
    pub rings: Vec<String>,
    /// Quest var 0 steps a ring pass takes us on from (`onPassFlyingRingEvent` →
    /// `changeQuestStep(env, from, …)`): the steps of a ring run (1044/2042: 2-7, 1354: 1-7, on a
    /// timer).
    pub ring_vars: Vec<u8>,
    /// Windstream ids (path × 1000 + n) whose entry the handler checks (`onEnterWindStreamEvent`).
    pub windstreams: Vec<u32>,
    /// Instances the handler sends the player into on their own
    /// (`InstanceService.getNextAvailableInstance(WorldMapType.X.getId(), player)`: owned by that
    /// player, so the group can't follow): the `WorldMapType` names.
    pub private_instances: Vec<String>,
    /// Quests that must all be done before the server starts this one by itself
    /// (`defaultOnLevelChangedEvent(player, 14020)`, `defaultOnQuestCompletedEvent`): most missions
    /// name theirs here and not in `<start_conditions>` (Java handlers only).
    pub pre_quests: Vec<u32>,
    /// The server starts it when the player enters the map of its NPC (`onEnterWorldEvent` with a
    /// `startQuest`: 24010, 14020, … the missions that open a map's campaign).
    pub starts_on_enter: bool,
    /// `(map id, quest var 0)`: entering the map at that step moves the quest on (`onEnterWorldEvent`:
    /// 24023 at 2, into 320050000), and no NPC does. Steps back for leaving an instance (14047) aren't
    /// in it, nor any map of a handler with `private_instances`: there an NPC's button takes us in.
    pub enter_vars: Vec<(u32, u8)>,
    /// The quest starts from an item in the bag (`item_order`, `start_item_id`, or a handler whose
    /// `onItemUseEvent` opens the start page and that has no start NPC): no NPC gives it
    /// (2026-12-26: 1355, 2670 and 2846 were fetched from NPCs that only talk later).
    pub item_start: bool,
    /// Every other event the handler registers (`OnEnterWindStream`, `OnKillRanked`, `OnQuestTimerEnd`, …).
    pub events: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuestTemplate {
    pub id: u32,
    pub name: String,
    /// `MISSION` (campaign), `QUEST`, `IMPORTANT`, `EVENT`, `TASK`, …
    pub category: String,
    pub race: QuestRace,
    pub min_level: u8,
    /// 0 = no limit.
    pub max_level: u8,
    /// Permitted classes (`WARRIOR`, `GLADIATOR`, …); empty = all.
    pub classes: Vec<String>,
    pub max_repeat: u32,
    /// Days until a repeatable quest can be taken again (`repeat_cycle`: 1 for `ALL`, 7 for named
    /// weekdays, both from 09:00 server time); 0: at once.
    pub repeat_days: u8,
    /// `npcfaction_id`: a daily of an NPC faction, for its members only.
    pub faction: bool,
    /// Can be handed in from the quest journal (`SELECTED_QUEST_AUTO_REWARD`).
    pub can_report: bool,
    /// Crafting quest.
    pub crafting: bool,
    /// `combineskill` / `combine_skillpoint`: the craft (or gathering skill; -1: any) and the
    /// level of it the quest wants (`QuestService.checkCombineSkill`).
    pub combine_skill: Option<i32>,
    pub combine_skillpoint: u16,
    /// `cannot_share`: group members can't be given it (CM_QUEST_SHARE).
    pub cannot_share: bool,
    /// `cannot_giveup`: CM_DELETE_QUEST is refused for it.
    pub cannot_giveup: bool,
    /// `data_driven`: the server's MonsterHunt counts each `quest_kill` only at its `step`.
    pub data_driven: bool,
    pub kills: Vec<QuestKill>,
    /// `(item id, count)` to bring.
    pub collect: Vec<(u32, u32)>,
    /// Items a Java handler checks for that only drop at one step (`collecting_step`) and aren't in
    /// `collect`: one of each is hunted at that step (24022: the meat for the Dead Fire).
    pub step_items: Vec<u32>,
    /// `(item, var 0)`: one of it that a Java handler takes at that step and the quest data doesn't name (the Oath Stone of
    /// 3933 and 3934, the Holy Water of 4937 and 4938). Only good to know where a merchant sells it.
    pub step_buys: Vec<(u32, u8)>,
    /// Who drops the collected items.
    pub drops: Vec<QuestDrop>,
    /// Items given at the start to be used somewhere.
    pub work_items: Vec<u32>,
    /// Selectable rewards for everyone, and per class group (`fighter`, `knight`, `wizard`, …).
    pub selectable_rewards: u8,
    pub class_rewards: Vec<(String, u8)>,
    /// Quests named in any `<start_conditions><finished>` (prerequisites, for planning; whether the
    /// quest can start is `start_conditions_met`).
    pub requires: Vec<u32>,
    pub start_conditions: Vec<StartCondition>,
    /// Selectable reward items per `<rewards>` block (the server picks the block, usually the
    /// first; the reward index is a position in its list).
    pub reward_items: Vec<Vec<u32>>,
    /// Items every player gets, per `<rewards>` block (`<reward_item>`).
    pub fixed_rewards: Vec<Vec<u32>>,
    /// Items to choose from per class group (`<fighter_selectable_reward>`, …).
    pub class_reward_items: Vec<(String, Vec<u32>)>,
    /// `use_class_reward="1"`: the choice is from the class group's list, not from the
    /// `<rewards>` block's (`QuestService.getRewardItems`; 2, for the last repeat only, is left out).
    pub use_class_reward: bool,
    /// Experience of the first `<rewards>` block, before the server's quest rate.
    pub reward_exp: u64,
    pub script: QuestScript,
}

impl QuestScript {
    /// The handler sends the player into an instance of their own and puts the quest back to
    /// the step before it when they enter the world outside (`registerOnEnterWorld`; e.g. 1929:
    /// vars 93-98 back to 2): a relog makes such a quest doable again after the instance is lost.
    pub fn resets_on_relog(&self) -> bool {
        !self.private_instances.is_empty() && self.events.iter().any(|e| e == "OnEnterWorld")
    }

    /// The handler runs a quest timer (`registerOnQuestTimerEnd`): a step to finish in time,
    /// started over when the time is up (2947's and 1922's arenas: 240 s for 10 kills).
    pub fn timed(&self) -> bool {
        self.events.iter().any(|e| e == "OnQuestTimerEnd")
    }
}

impl QuestTemplate {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            name: String::new(),
            category: String::new(),
            race: QuestRace::All,
            min_level: 1,
            max_level: 0,
            classes: Vec::new(),
            max_repeat: 1,
            repeat_days: 0,
            faction: false,
            can_report: false,
            crafting: false,
            combine_skill: None,
            combine_skillpoint: 0,
            cannot_share: false,
            cannot_giveup: false,
            data_driven: false,
            kills: Vec::new(),
            collect: Vec::new(),
            step_items: Vec::new(),
            step_buys: Vec::new(),
            drops: Vec::new(),
            work_items: Vec::new(),
            selectable_rewards: 0,
            class_rewards: Vec::new(),
            reward_items: Vec::new(),
            fixed_rewards: Vec::new(),
            class_reward_items: Vec::new(),
            use_class_reward: false,
            reward_exp: 0,
            requires: Vec::new(),
            start_conditions: Vec::new(),
            script: QuestScript::default(),
        }
    }

    /// Whether the `<start_conditions>` let the quest start (`QuestService.checkStartConditions`:
    /// at least `getRequiredConditionCount` blocks pass, i.e. every block without `<finished>`
    /// plus one with, if there are any).
    pub fn start_conditions_met(&self, progress: impl Fn(u32) -> QuestProgress) -> bool {
        let optional = self.start_conditions.iter().filter(|c| c.is_optional()).count();
        let mandatory = self.start_conditions.len() - optional;
        let required = optional.min(1) + mandatory;
        self.start_conditions.iter().filter(|c| c.check(&progress)).count() >= required
    }

    /// Whether starting it may hang on which reward an earlier quest gave (`<finished reward>`).
    pub fn reward_dependent(&self) -> bool {
        self.start_conditions.iter().any(|c| c.reward_dependent)
    }

    pub fn is_campaign(&self) -> bool {
        self.category == "MISSION"
    }

    /// A quest the game marks dark blue: the server's own `//id` command draws that icon for
    /// `IMPORTANT` and `SIGNIFICANT` (`playercommands/Id.java` `getQuestIcon`), and the client has a
    /// marker of its own for "Important quest" (`g_hideQuestMarker 2`). The `SIGNIFICANT` ones with
    /// gear are nearly all craft master quests.
    pub fn is_dark_blue(&self) -> bool {
        matches!(self.category.as_str(), "IMPORTANT" | "SIGNIFICANT")
    }

    /// Story and side quests a player normally does while levelling (no events, crafting work
    /// orders, faction dailies, coin or challenge tasks).
    pub fn is_side(&self) -> bool {
        matches!(self.category.as_str(), "QUEST" | "IMPORTANT" | "SIGNIFICANT" | "PRIMARY" | "NON_COUNT" | "SEEN_MARKER") && !self.crafting
    }

    /// Counted against the quest log's limit (`QuestStateList.getNormalQuests`: category QUEST only,
    /// not complete or locked; `gameserver.basic.questsize.limit` 40). With the log full, no quest
    /// but NON_COUNT and EVENT ones starts at all, missions and work orders neither (1300622).
    pub fn counts_in_log(&self) -> bool {
        self.category == "QUEST"
    }

    pub fn is_repeatable(&self) -> bool {
        self.max_repeat != 1
    }

    /// Number of rewards to choose from for a class (`player_class_group`: the server's reward
    /// tag, e.g. `fighter` for gladiators).
    pub fn reward_choices(&self, class_group: &str) -> u8 {
        self.selectable_rewards + self.class_rewards.iter().find(|(c, _)| c == class_group).map(|(_, n)| *n).unwrap_or(0)
    }

    /// The items the reward index picks from for a class group: its own list when the quest uses
    /// class rewards (the weapons of 1043, 1922, 2947), else the first `<rewards>` block with a choice.
    pub fn reward_list(&self, class_group: &str) -> &[u32] {
        if self.use_class_reward {
            return self.class_reward_items.iter().find(|(c, _)| c == class_group).map(|(_, items)| items.as_slice()).unwrap_or_default();
        }
        self.reward_items.iter().find(|l| !l.is_empty()).map(|l| l.as_slice()).unwrap_or_default()
    }

    /// Every item the quest can give a class group: the choice (`reward_list`) and what everybody
    /// gets (of the first `<rewards>` block: which one it is, the handler decides).
    pub fn reward_item_ids(&self, class_group: &str) -> impl Iterator<Item = u32> + '_ {
        self.reward_list(class_group).iter().chain(self.fixed_rewards.first().into_iter().flatten()).copied()
    }
}

/// Where a quest's follower has to be led (within 20 m of a point, or into a zone).
#[derive(Debug, Clone, PartialEq)]
pub enum EscortTo {
    /// The spawn spot of this NPC.
    Npc(u32),
    /// A point on the map the escort is on.
    At([f32; 3]),
    Zone(String),
}

/// The escort destinations a handler names: the arguments after the follower, one NPC id or zone
/// name, or three coordinates (`defaultStartFollowEvent` has two steps after them).
fn escort_destinations(text: &str, npc: impl Fn(&str) -> Vec<u32>) -> Vec<EscortTo> {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(defaultStartFollowEvent|newFollowingToTargetCheckTask)\(\s*\w+\s*,\s*(?:\(Npc\)\s*)?[\w.]+(?:\(\))?\s*,\s*([^()]*)\)").unwrap()
    });
    let mut out = Vec::new();
    for c in RE.captures_iter(text) {
        let mut args: Vec<&str> = c[2].split(',').map(str::trim).collect();
        if &c[1] == "defaultStartFollowEvent" {
            args.truncate(args.len().saturating_sub(2));
        }
        let to: Vec<EscortTo> = match args[..] {
            [zone] if zone.starts_with('"') => vec![EscortTo::Zone(zone.trim_matches('"').to_string())],
            [id] => npc(id).into_iter().map(EscortTo::Npc).collect(),
            [x, y, z] => {
                let n = |a: &str| a.trim_end_matches(['f', 'F']).parse::<f32>().ok();
                n(x).zip(n(y)).zip(n(z)).map(|((x, y), z)| EscortTo::At([x, y, z])).into_iter().collect()
            }
            _ => Vec::new(),
        };
        for to in to {
            if !out.contains(&to) {
                out.push(to);
            }
        }
    }
    out
}

/// Where an NPC spawns.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spot {
    pub map_id: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NpcTemplate {
    pub name: String,
    /// AI name: `aggressive`, `general`, `quest_use_item` (objects used for quests), `useitem`, …
    pub ai: String,
    pub level: u8,
    /// `GENERAL`/`GUARD` (Elyos side), `GENERAL_DARK`/`GUARD_DARK` (Asmodian side), monsters, …
    pub tribe: String,
    /// `<talk_info func_dialogs>`: the dialog actions it offers (`DialogAction`: 2 BUY, 3 SELL, …).
    pub func_dialogs: Vec<u32>,
    /// Siege role (`abyss_type`): `BOSS`, `DOOR` (fortress gates), `GUARD`, … or empty.
    pub abyss_type: String,
    /// `rating`: NORMAL, ELITE, HERO, LEGENDARY.
    pub rating: String,
    /// `rank` as the server's `NpcRank` ordinal: NOVICE 0 … MASTER 5.
    pub rank: u8,
    /// `<stats maxHp>`; 0 when the template has none.
    pub max_hp: u32,
    /// `type="MONSTER"`.
    pub monster: bool,
    /// `srange`: how near a monster notices (and an aggressive one attacks) us, in metres (5-10
    /// mostly; 15, 20, 50 for some). `CreatureEventHandler.isInSeeRange`.
    pub aggro_range: u16,
    /// `sangle`: the cone in front it sees in, in degrees (240 mostly; 0 = blind; 360 where the template
    /// has none, as most guards).
    pub aggro_angle: u16,
    /// `arange`: how far it hits from, metres (spirits 2: melee).
    pub attack_range: u16,
    /// `<bound_radius>`: the larger of `front` and `side`, metres. Skill ranges and areas are counted
    /// from it, not from the centre.
    pub bound: f32,
    /// `<stats attack>`, `<stats matk>`: its physical and magical attack where the template has its own,
    /// else the server works them out from its level and rank.
    pub attack: Option<u32>,
    pub matk: Option<u32>,
}

impl NpcTemplate {
    /// A merchant that buys items: offers SELL (3). A shop with only BUY (2) won't: the server
    /// drops SELL there (`CM_DIALOG_SELECT`: unsupported dialog action, audit-logged).
    pub fn buys(&self) -> bool {
        self.func_dialogs.contains(&3)
    }

    /// A shop that sells: offers BUY (2).
    pub fn sells(&self) -> bool {
        self.func_dialogs.contains(&2)
    }

    /// A soul healer (RECOVERY, 35).
    pub fn heals_souls(&self) -> bool {
        self.func_dialogs.contains(&35)
    }

    /// A broker (OPEN_VENDOR, 33).
    pub fn brokers(&self) -> bool {
        self.func_dialogs.contains(&33)
    }

    /// Objects that are used (with a short cast) rather than talked to or fought.
    pub fn is_object(&self) -> bool {
        matches!(self.ai.as_str(), "quest_use_item" | "useitem" | "chest" | "action_item")
    }

    /// Whether players of `race` can use this NPC's services (the server wants FRIEND or SUPPORT):
    /// `*_DARK` tribes serve Asmodians, `GENERAL`/`GUARD`/`*_LIGHT` serve Elyos, anything else
    /// (`*_ALL`, monsters) both.
    pub fn serves(&self, race: QuestRace) -> bool {
        let dark = self.tribe.ends_with("_DARK");
        let light = matches!(self.tribe.as_str(), "GENERAL" | "GUARD") || self.tribe.ends_with("_LIGHT");
        match race {
            QuestRace::Elyos => !dark,
            QuestRace::Asmodians => !light,
            QuestRace::All => true,
        }
    }
}

/// A zone's center (`zones/*.xml`: polygon centroid, sphere or cylinder center; `z` is halfway
/// up) and its height range (the ground is somewhere in it, often near the bottom).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoneCenter {
    pub map_id: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub bottom: f32,
    pub top: f32,
}

/// What a gatherable wants besides the gathering skill (`GatherableController.startGathering`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GatherLimits {
    /// `lvlLimit`: the character level it takes (0: any).
    pub level: u8,
    /// `reqItem`: an item that changes what it yields, or that it uses up (0: none). Nodes with
    /// one are event and quest nodes, not ore and plants.
    pub req_item: u32,
}

/// See `QuestData::tribes`.
#[derive(Debug, Clone, Default)]
pub struct Tribe {
    pub base: String,
    pub support: Vec<String>,
}

#[derive(Debug, Default)]
pub struct QuestData {
    pub quests: HashMap<u32, QuestTemplate>,
    pub spawns: HashMap<u32, Vec<Spot>>,
    /// Gatherable templates (ore, plants: `spawns/Gather`), gathered with CM_GATHER instead of looted.
    pub gatherables: std::collections::HashSet<u32>,
    /// Item → gatherable templates it comes from (`gatherables/gatherable_templates.xml`).
    pub gather_sources: HashMap<u32, Vec<u32>>,
    /// Gatherable template → (`harvestSkill`, `skillLevel`): the gathering skill and the level of
    /// it the server wants (`GatherableController`: below it the gathering is refused).
    pub gather_skill: HashMap<u32, (u16, u16)>,
    /// Gatherable template → what else the server checks before a gathering starts.
    pub gather_limits: HashMap<u32, GatherLimits>,
    /// Gatherable template → (item, how many) it can't be gathered without: `reqItem` with
    /// `checkType` 2, used up by `eraseValue` a time (`GatherableController.getMaterials`). With
    /// `checkType` 1 the item, worn, only changes what the node yields: not in here.
    pub gather_items: HashMap<u32, (u32, u32)>,
    /// Item → NPCs that sell it for kinah (`npc_trade_list.xml` lists without an `npc_type`,
    /// contents in `goodslists/goodslists.xml`).
    pub sold_by: HashMap<u32, Vec<u32>>,
    /// Item → NPCs that sell it for coins (`npc_type="REWARD"` lists; the price is the item's
    /// `ItemTemplate::coin_price`).
    pub coin_sold_by: HashMap<u32, Vec<u32>>,
    /// Items made by crafting (`recipe/recipe_templates.xml` products).
    pub crafted: std::collections::HashSet<u32>,
    pub npcs: HashMap<u32, NpcTemplate>,
    /// Tribe → its base and the tribes it helps (`tribe_relations.xml`, `helps`).
    pub tribes: HashMap<String, Tribe>,
    pub zones: HashMap<String, ZoneCenter>,
}

impl QuestData {
    /// `static_data` is `game-server/data/static_data`; the handlers are read from the sibling
    /// `handlers/quest` directory.
    pub fn load(static_data: &Path) -> Result<Self> {
        let mut quests = load_templates(&static_data.join("quest_data/quest_data.xml"))?;
        load_scripts(&static_data.join("quest_script_data"), &mut quests)?;
        if let Some(handlers) = static_data.parent().map(|p| p.join("handlers/quest")) {
            if handlers.is_dir() {
                load_handlers(&handlers, &mut quests)?;
                close_dead_ends(&mut quests);
            }
        }
        // (`Statics`: the capitals' craft tools, which arrive like gatherables)
        let mut spawns = load_spawns(&[static_data.join("spawns/Npcs"), static_data.join("spawns/Instances"), static_data.join("spawns/Statics")])?;
        let gather = load_spawns(&[static_data.join("spawns/Gather")])?;
        let gatherables = gather.keys().copied().collect();
        for (id, spots) in gather {
            spawns.entry(id).or_default().extend(spots);
        }
        let (gather_sources, gather_skill, gather_limits, gather_items) = load_gather_sources(&static_data.join("gatherables/gatherable_templates.xml"))?;
        let npcs = load_npcs(&static_data.join("npcs/npc_templates.xml"))?;
        let (mut sold_by, mut coin_sold_by) = load_shops(static_data)?;
        // a trade list alone makes no shop: the NPC must offer BUY (2026-11-27: broker 798056 has
        // one, the server never sent its list, `purchase failed stage=List`); unknown NPCs and ones
        // without `func_dialogs` stay
        for shops in [&mut sold_by, &mut coin_sold_by] {
            for sellers in shops.values_mut() {
                sellers.retain(|n| npcs.get(n).is_none_or(|t| t.func_dialogs.is_empty() || t.sells()));
            }
            shops.retain(|_, sellers| !sellers.is_empty());
        }
        Ok(Self {
            quests,
            spawns,
            gatherables,
            gather_sources,
            gather_skill,
            gather_limits,
            gather_items,
            sold_by,
            coin_sold_by,
            crafted: load_crafted(&static_data.join("recipe/recipe_templates.xml"))?,
            npcs,
            tribes: load_tribes(&static_data.join("tribe/tribe_relations.xml"))?,
            zones: load_zones(&static_data.join("zones"))?,
        })
    }

    pub fn get(&self, id: u32) -> Option<&QuestTemplate> {
        self.quests.get(&id)
    }

    pub fn spots(&self, npc_id: u32, map_id: u32) -> impl Iterator<Item = &Spot> {
        self.spawns.get(&npc_id).into_iter().flatten().filter(move |s| s.map_id == map_id)
    }

    pub fn npc(&self, npc_id: u32) -> Option<&NpcTemplate> {
        self.npcs.get(&npc_id)
    }

    /// Whether a monster of tribe `friend` joins in when one of tribe `hurt` is attacked
    /// (`TribeRelationsData.canSupport`).
    pub fn helps(&self, friend: &str, hurt: &str) -> bool {
        let (Some(f), Some(h)) = (self.tribes.get(friend), self.tribes.get(hurt)) else { return false };
        f.support.iter().any(|t| t == hurt || *t == h.base)
    }
}

fn xml_error(path: &Path, e: impl std::fmt::Display) -> DataError {
    DataError::Xml { path: path.into(), message: e.to_string() }
}

fn ids(v: &str) -> Vec<u32> {
    v.split_whitespace().filter_map(|s| s.parse().ok()).collect()
}

fn load_templates(path: &Path) -> Result<HashMap<u32, QuestTemplate>> {
    let text = read(path)?;
    let mut reader = Reader::from_str(&text);
    let mut quests = HashMap::new();
    let mut cur: Option<QuestTemplate> = None;
    let mut in_class_permitted = false;
    let mut in_start_conditions = false;
    let mut in_extended = false;
    // `<unfinished>`/`<noacquired>`/`<acquired>`: an id list in the element text
    let mut id_list: Option<u8> = None;
    loop {
        match reader.read_event().map_err(|e| xml_error(path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"quest" => {
                let id = attr(&e, b"id").and_then(|v| v.parse().ok()).unwrap_or(0);
                let mut q = QuestTemplate::new(id);
                q.name = attr(&e, b"name").unwrap_or_default();
                q.category = attr(&e, b"category").unwrap_or_else(|| "QUEST".into());
                q.race = match attr(&e, b"race_permitted").as_deref() {
                    Some("ELYOS") => QuestRace::Elyos,
                    Some("ASMODIANS") => QuestRace::Asmodians,
                    _ => QuestRace::All,
                };
                q.min_level = attr(&e, b"minlevel_permitted").and_then(|v| v.parse().ok()).unwrap_or(1);
                q.max_level = attr(&e, b"maxlevel_permitted").and_then(|v| v.parse().ok()).unwrap_or(0);
                q.max_repeat = attr(&e, b"max_repeat_count").and_then(|v| v.parse().ok()).unwrap_or(1);
                q.repeat_days = attr(&e, b"repeat_cycle").map_or(0, |v| if v.trim() == "ALL" { 1 } else { 7 });
                q.faction = attr(&e, b"npcfaction_id").is_some_and(|v| v != "0");
                q.can_report = attr(&e, b"can_report").as_deref() == Some("true");
                q.combine_skill = attr(&e, b"combineskill").and_then(|v| v.parse().ok());
                q.combine_skillpoint = attr(&e, b"combine_skillpoint").and_then(|v| v.parse().ok()).unwrap_or(0);
                q.crafting = q.combine_skill.is_some();
                q.cannot_share = attr(&e, b"cannot_share").as_deref() == Some("true");
                q.cannot_giveup = attr(&e, b"cannot_giveup").as_deref() == Some("true");
                q.data_driven = attr(&e, b"data_driven").as_deref() == Some("true");
                q.use_class_reward = attr(&e, b"use_class_reward").as_deref() == Some("1");
                if let Some(old) = cur.replace(q) {
                    quests.insert(old.id, old);
                }
            }
            Event::End(e) if e.name().as_ref() == b"quest" => {
                if let Some(q) = cur.take() {
                    quests.insert(q.id, q);
                }
            }
            Event::Start(e) | Event::Empty(e) => {
                let Some(q) = cur.as_mut() else { continue };
                let tag = e.name().as_ref().to_vec();
                match tag.as_slice() {
                    b"class_permitted" => in_class_permitted = true,
                    b"start_conditions" => {
                        in_start_conditions = true;
                        q.start_conditions.push(StartCondition::default());
                    }
                    b"finished" if in_start_conditions => {
                        if let Some(id) = attr(&e, b"quest_id").and_then(|v| v.parse::<u32>().ok()) {
                            q.requires.push(id);
                            if let Some(c) = q.start_conditions.last_mut() {
                                c.finished.push(id);
                                c.reward_dependent |= attr(&e, b"reward").is_some();
                            }
                        }
                    }
                    b"unfinished" if in_start_conditions => id_list = Some(0),
                    b"noacquired" if in_start_conditions => id_list = Some(1),
                    b"acquired" if in_start_conditions => id_list = Some(2),
                    b"required_title" if in_start_conditions => id_list = Some(3),
                    b"quest_kill" => {
                        let num = |name: &[u8]| attr(&e, name).and_then(|v| v.parse::<u16>().ok());
                        let seq = num(b"seq").unwrap_or(0);
                        let var = if seq > 0 { seq } else { num(b"var").unwrap_or(0) };
                        q.kills.push(QuestKill {
                            var: var.min(5) as u8,
                            count: num(b"count").unwrap_or(1),
                            npc_ids: attr(&e, b"npc_ids").map(|v| ids(&v)).unwrap_or_default(),
                            step: num(b"step").unwrap_or(0).min(255) as u8,
                        });
                    }
                    b"collect_item" if !in_start_conditions => {
                        if let Some(item) = attr(&e, b"item_id").and_then(|v| v.parse().ok()) {
                            q.collect.push((item, attr(&e, b"count").and_then(|v| v.parse().ok()).unwrap_or(1)));
                        }
                    }
                    b"quest_drop" => {
                        if let (Some(npc), Some(item)) =
                            (attr(&e, b"npc_id").and_then(|v| v.parse().ok()), attr(&e, b"item_id").and_then(|v| v.parse().ok()))
                        {
                            let step = attr(&e, b"collecting_step").and_then(|v| v.parse().ok());
                            let chance = attr(&e, b"chance").and_then(|v| v.parse::<f32>().ok()).map_or(100, |c| c.clamp(1.0, 100.0) as u8);
                            q.drops.push(QuestDrop { npc, item, step, chance });
                        }
                    }
                    b"quest_work_item" => q.work_items.extend(attr(&e, b"item_id").and_then(|v| v.parse::<u32>().ok())),
                    b"rewards" => {
                        if q.reward_items.is_empty() {
                            q.reward_exp = attr(&e, b"exp").and_then(|v| v.parse().ok()).unwrap_or(0);
                        }
                        q.reward_items.push(Vec::new());
                        q.fixed_rewards.push(Vec::new());
                        in_extended = false;
                    }
                    // (its items come with the last repeat only: not kept)
                    b"extended_rewards" => in_extended = true,
                    b"reward_item" if !in_extended => {
                        if let (Some(list), Some(item)) = (q.fixed_rewards.last_mut(), attr(&e, b"item_id").and_then(|v| v.parse().ok())) {
                            list.push(item);
                        }
                    }
                    b"selectable_reward_item" => {
                        q.selectable_rewards += 1;
                        if let (Some(list), Some(item)) = (q.reward_items.last_mut(), attr(&e, b"item_id").and_then(|v| v.parse().ok())) {
                            list.push(item);
                        }
                    }
                    t if t.ends_with(b"_selectable_reward") => {
                        let group = String::from_utf8_lossy(&t[..t.len() - b"_selectable_reward".len()]).into_owned();
                        match q.class_rewards.iter_mut().find(|(g, _)| *g == group) {
                            Some((_, n)) => *n += 1,
                            None => q.class_rewards.push((group.clone(), 1)),
                        }
                        if let Some(item) = attr(&e, b"item_id").and_then(|v| v.parse().ok()) {
                            match q.class_reward_items.iter_mut().find(|(g, _)| *g == group) {
                                Some((_, items)) => items.push(item),
                                None => q.class_reward_items.push((group, vec![item])),
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(t) if id_list.is_some() => {
                if let Some(c) = cur.as_mut().and_then(|q| q.start_conditions.last_mut()) {
                    let text = t.unescape().map_err(|e| xml_error(path, e))?;
                    match id_list {
                        Some(0) => c.unfinished.extend(ids(&text)),
                        Some(1) => c.noacquired.extend(ids(&text)),
                        Some(2) => c.acquired.extend(ids(&text)),
                        _ => c.required_title = text.trim().parse().unwrap_or(0),
                    }
                }
            }
            Event::Text(t) if in_class_permitted => {
                if let Some(q) = cur.as_mut() {
                    let text = t.unescape().map_err(|e| xml_error(path, e))?;
                    q.classes = text.split_whitespace().map(String::from).collect();
                }
            }
            Event::End(e) => match e.name().as_ref() {
                b"class_permitted" => in_class_permitted = false,
                b"start_conditions" => in_start_conditions = false,
                b"extended_rewards" => in_extended = false,
                b"unfinished" | b"noacquired" | b"acquired" | b"required_title" => id_list = None,
                _ => {}
            },
            _ => {}
        }
    }
    Ok(quests)
}

fn push_unique(v: &mut Vec<u32>, ids: impl IntoIterator<Item = u32>) {
    for id in ids {
        if !v.contains(&id) {
            v.push(id);
        }
    }
}

/// `quest_script_data/*.xml`: one element per quest (`report_to`, `monster_hunt`, …) with start/end
/// NPC attributes; nested `npc_infos`/`on_talk_event`/`monster` elements add talk and kill NPCs.
fn load_scripts(dir: &Path, quests: &mut HashMap<u32, QuestTemplate>) -> Result<()> {
    let entries = std::fs::read_dir(dir).map_err(|source| DataError::Io { path: dir.into(), source })?;
    let mut files: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect();
    files.sort();
    for path in files {
        let text = read(&path)?;
        let mut reader = Reader::from_str(&text);
        let mut depth = 0;
        let mut cur: Option<u32> = None;
        loop {
            let ev = reader.read_event().map_err(|e| xml_error(&path, e))?;
            let (e, is_start) = match ev {
                Event::Eof => break,
                Event::Start(e) => (e, true),
                Event::Empty(e) => (e, false),
                Event::End(_) => {
                    depth -= 1;
                    if depth == 1 {
                        cur = None;
                    }
                    continue;
                }
                _ => continue,
            };
            if depth == 1 {
                // a quest script element
                let id = attr(&e, b"id").and_then(|v| v.parse().ok());
                if let Some(q) = id.and_then(|id| quests.get_mut(&id)) {
                    let s = &mut q.script;
                    s.kind = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    for key in [&b"start_npc_ids"[..], b"start_npc_id"] {
                        push_unique(&mut s.start_npcs, attr(&e, key).map(|v| ids(&v)).unwrap_or_default());
                    }
                    for key in [&b"end_npc_ids"[..], b"end_npc_id"] {
                        push_unique(&mut s.end_npcs, attr(&e, key).map(|v| ids(&v)).unwrap_or_default());
                    }
                    if s.end_npcs.is_empty() {
                        // item_collecting & co. end at the start NPC unless told otherwise
                        s.end_npcs = s.start_npcs.clone();
                    }
                    let talk: Vec<u32> = s.start_npcs.iter().chain(&s.end_npcs).copied().collect();
                    push_unique(&mut s.talk_npcs, talk);
                    push_unique(&mut s.talk_npcs, attr(&e, b"next_npc_id").map(|v| ids(&v)).unwrap_or_default());
                    s.item_start = s.kind == "item_order" || s.start_npcs.is_empty() && attr(&e, b"start_item_id").is_some();
                    cur = id;
                }
            } else if depth > 1 {
                if let Some(q) = cur.and_then(|id| quests.get_mut(&id)) {
                    let s = &mut q.script;
                    match e.name().as_ref() {
                        b"monster" => {
                            push_unique(&mut s.kill_npcs, attr(&e, b"npc_ids").map(|v| ids(&v)).unwrap_or_default());
                            // kill_spawned: using this object spawns the monster
                            push_unique(&mut s.talk_npcs, attr(&e, b"spawner_object_id").map(|v| ids(&v)).unwrap_or_default());
                        }
                        b"npc_infos" => {
                            let npcs = attr(&e, b"npc_ids").map(|v| ids(&v)).unwrap_or_default();
                            // one entry per step, from 0 (`ReportToMany.onDialogEvent`, `getMaxStep`)
                            if s.kind == "report_to_many" {
                                let step = s.max_step.map_or(0, |last| last.saturating_add(1));
                                s.max_step = Some(step);
                                for &npc in &npcs {
                                    match s.npc_vars.iter_mut().find(|(n, _)| *n == npc) {
                                        Some((_, steps)) => steps.push(step),
                                        None => s.npc_vars.push((npc, vec![step])),
                                    }
                                }
                            }
                            push_unique(&mut s.talk_npcs, npcs);
                        }
                        b"on_talk_event" => push_unique(&mut s.talk_npcs, attr(&e, b"ids").map(|v| ids(&v)).unwrap_or_default()),
                        _ => {}
                    }
                }
            }
            if is_start {
                depth += 1;
            }
        }
    }
    Ok(())
}

static RE_SUPER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"super\(\s*(\w+)\s*\)").unwrap());
static RE_CONST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bint\s+(\w+)\s*=\s*(\d+)\s*;").unwrap());
static RE_ARRAY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bint\s*(?:\[\])?\s*(\w+)\s*(?:\[\])?\s*=\s*(?:new\s+int\s*\[\]\s*)?\{([^}]*)\}").unwrap());
static RE_FOR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"for\s*\(\s*(?:final\s+)?(?:int|Integer|String)\s+(\w+)\s*:\s*(\w+)\s*\)").unwrap());
static RE_NPC_EVENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"registerQuestNpc\(\s*([\w.]+(?:\[\d+\])?)\s*\)\s*\.\s*addOn(\w+?)(?:Event)?\(").unwrap());
static RE_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"registerQuestItem\(\s*([\w.]+)\s*,").unwrap());
static RE_ITEM_CHECK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"getItemCountByItemId\(\s*(\w+)\s*\)").unwrap());
/// `if (..getItemCountByItemId(X) >= 1) { removeQuestItem(env, X, 1); return defaultCloseDialog(env, step, ..` or
/// `checkItemExistence(env, step, next, reward, X, 1, true, ..`.
static RE_ITEM_TAKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"getItemCountByItemId\(\s*(\w+)\s*\)\s*>=\s*1\s*\)\s*\{\s*removeQuestItem\([^;]*;\s*return defaultCloseDialog\(\s*env,\s*(\d+)|checkItemExistence\(\s*env,\s*(\d+),\s*\d+,\s*\w+,\s*(\w+),\s*1,\s*true",
    )
    .unwrap()
});
static RE_REGISTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"qe\.register(\w+)\(([^;]*)\)\s*;").unwrap());
static RE_STR_ARRAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"String\s*\[\]\s*(\w+)\s*=\s*\{([^}]*)\}").unwrap());
static RE_FOLLOW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"defaultStartFollowEvent\([^,]+,[^,]+,\s*(\w+)").unwrap());
static RE_ZONE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"registerOnEnterZone\(\s*(?:ZoneName\.get\(\s*)?"([^"]+)""#).unwrap());
/// In `onDialogEvent`: an NPC being checked, or a quest var being compared.
static RE_CLASS_BUTTON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"case\s+SETPRO(\d+)\s*:\s*return[^;]*setPlayerClass\([^;]*PlayerClass\.([A-Z_]+)").unwrap());

static RE_REWARD_CHECK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"==\s*QuestStatus\.REWARD").unwrap());
static RE_STATUS_CHECK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"==\s*QuestStatus\.|getStatus\(\)\s*!=|public boolean on").unwrap());

/// `changeQuestStep(env, from, to…)` with a literal `from` (in `onKillEvent`: a kill at that var).
/// The text of a handler method, from its name to the closing brace at method indentation.
/// `text` (from `onDialogEvent` on) up to the next event method (`public … onXxxEvent(`).
fn dialog_scope(text: &str) -> &str {
    static RE_EVENT_METHOD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bpublic\s+\w+\s+on\w+Event\s*\(").unwrap());
    let skip = "onDialogEvent".len().min(text.len());
    RE_EVENT_METHOD.find(&text[skip..]).map_or(text, |m| &text[..skip + m.start()])
}

fn method_body<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let start = text.find(&format!(" {name}("))?;
    let rest = &text[start..];
    let end = rest.find("\n\t}").map_or(rest.len(), |e| e + 3);
    Some(&rest[..end])
}

/// See `QuestScript::lure`.
fn lure(text: &str) -> Option<Lure> {
    static RE_AT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"getDistance\((?:env\.getVisibleObject\(\),\s*)?([\d.]+)f?,\s*([\d.]+)f?,\s*([\d.]+)f?[^<>\n]*\)\s*(?:<=?|>)\s*(\d+)").unwrap()
    });
    static RE_NPC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"getFirstSpawnByNpcId\([^\n]*,\s*(\d+)\)").unwrap());
    static RE_RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"isInRange\([^\n]*,\s*(\d+)\)").unwrap());
    let body = method_body(text, "onAttackEvent")?;
    if let Some(c) = RE_AT.captures(body) {
        let n = |i: usize| c[i].parse::<f32>().ok();
        return Some(Lure { to: LureTo::At([n(1)?, n(2)?, n(3)?]), radius: n(4)? });
    }
    let npc = RE_NPC.captures(body)?[1].parse().ok()?;
    Some(Lure { to: LureTo::Npc(npc), radius: RE_RANGE.captures(body)?[1].parse().ok()? })
}

static RE_KILL_STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"changeQuestStep\(env,\s*(\d+),").unwrap());
static RE_KILL_VARS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"defaultOnKillEvent\(env,\s*(?:new\s+int\[\]\s*)?(\{[^}]*\}|\w+),\s*(\d+),\s*(\d+|true|false)(?:,\s*(\d+))?\s*\)").unwrap()
});

/// Tokens of `onDialogEvent` for the button scan: `case X:` (an action or an NPC), a dialog action
/// comparison, an NPC comparison, a var check.
static RE_BUTTON_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:case\s+(\w+(?:\[\d+\])?)\s*:|(?:dialogActionId|getDialogActionId\(\))\s*==\s*(\w+)|(?:targetId|npcId|getNpcId\(\))\s*==\s*(\w+(?:\[\d+\])?)|\bvar\w*\s*==\s*(\d+)|(?:defaultCloseDialog|checkQuestItems|changeQuestStep|checkItemExistence)\(env,\s*(\d+))",
    )
    .unwrap()
});

/// NPCs whose buttons lead a quest into a step nothing in its handler acts on, with the last step
/// it can still be done from. 14024: Hierni 204003 takes step 2 to 3 and 4 and there it ends; the way
/// on from 2 is the captured Gardugu 204004 (2026-12-14: five bots stuck at 4).
const DEAD_ENDS: &[(u32, u32, u8)] = &[(14024, 204003, 2)];

/// Leaves the `DEAD_ENDS` NPCs out of their quests.
fn close_dead_ends(quests: &mut HashMap<u32, QuestTemplate>) {
    for &(quest, npc, last) in DEAD_ENDS {
        let Some(q) = quests.get_mut(&quest) else { continue };
        q.script.talk_npcs.retain(|n| *n != npc);
        q.script.npc_vars.retain(|(n, _)| *n != npc);
        q.script.max_step = Some(last);
    }
}

/// See `QuestScript::max_step`.
fn max_step(text: &str) -> Option<u8> {
    // (`qs.getQuestVarById(0) == 4` inline too: 2288's hand-in, TODO 34.7)
    static RE_VAR_CMP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\bvar\w*|getQuestVarById\(\s*0\s*\))\s*(==|>=|<=|!=|>|<)\s*(\d+)").unwrap());
    static RE_VAR_SET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:setQuestVarById\(\s*0\s*,\s*|setQuestVar\(\s*|(?:changeQuestStep|defaultCloseDialog|checkQuestItems|useQuestObject|defaultOnKillEvent|checkItemExistence)\(env,\s*(?:new\s+int\[\]\s*)?(?:\{[^}]*\},\s*|\w+,\s*)?)(\d+)(?:\s*,\s*(\d+))?").unwrap()
    });
    let mut all: Vec<u32> = Vec::new();
    // no var checks at all (1131 just counts SETPRO1 presses up): no steps to be past
    RE_VAR_CMP.find(text)?;
    for c in RE_VAR_CMP.captures_iter(text) {
        let Ok(n) = c[2].parse::<u32>() else { continue };
        all.push(if &c[1] == "<=" { n + 1 } else { n });
    }
    for c in RE_VAR_SET.captures_iter(text) {
        all.extend([c.get(1), c.get(2)].into_iter().flatten().filter_map(|m| m.as_str().parse::<u32>().ok()));
    }
    let max = all.into_iter().max()?;
    (1..=0x3f).contains(&max).then_some(max as u8)
}

/// `SET_SUCCEED` (`DialogAction`, aka SET_REWARD).
const SET_SUCCEED: u16 = 10255;
const CHECK_USER_HAS_QUEST_ITEM: u16 = 39;

/// The value of a `DialogAction` constant a handler may act on, of the kinds the bot can't guess
/// without the client's dialog files: `SETPROn`, `SET_SUCCEED`, `CHECK_USER_HAS_QUEST_ITEM` and the
/// `SELECTn_…` sub-pages. Others (`QUEST_SELECT`, rewards, accepts) give `None`.
fn dialog_action(name: &str) -> Option<u16> {
    match name {
        "SET_SUCCEED" => return Some(SET_SUCCEED),
        "CHECK_USER_HAS_QUEST_ITEM" => return Some(CHECK_USER_HAS_QUEST_ITEM),
        _ => {}
    }
    if let Some(n) = name.strip_prefix("SETPRO").and_then(|n| n.parse::<u16>().ok()) {
        return (1..=255).contains(&n).then(|| 10000 + n - 1);
    }
    select_action(name).filter(|_| name.contains('_'))
}

/// `SELECTn` and its sub-pages `SELECTn_d…` (`DialogAction`): `SELECTn` = 1011 + 341 (n − 1); under
/// it each page has four children, and path digit d at depth k (1-based) adds 1 + (d − 1) × the
/// size of a depth-k subtree (85, 21, 5, 1).
pub fn select_action(name: &str) -> Option<u16> {
    const SIZES: [u16; 4] = [85, 21, 5, 1];
    let mut parts = name.strip_prefix("SELECT")?.split('_');
    let n: u16 = parts.next()?.parse().ok()?;
    if !(1..=10).contains(&n) {
        return None;
    }
    let mut v = 1011 + 341 * (n - 1);
    for (k, d) in parts.enumerate() {
        let d: u16 = d.parse().ok()?;
        if !(1..=4).contains(&d) || k >= SIZES.len() {
            return None;
        }
        v += 1 + (d - 1) * SIZES[k];
    }
    Some(v)
}

/// An NPC's case in a dialog, or a check of a var other than 0 (`getQuestVarById(4) == 10`).
static RE_COUNTER_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:case\s+(\w+(?:\[\d+\])?)\s*:|(?:targetId|npcId|getNpcId\(\))\s*==\s*(\w+(?:\[\d+\])?)|get(?:Quest)?VarById\(\s*([1-4])\s*\)\s*==\s*(\d+))").unwrap()
});
static RE_STEP_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:case\s+(\w+(?:\[\d+\])?)\s*:|(?:targetId|npcId|getNpcId\(\))\s*==\s*(\w+(?:\[\d+\])?)|(?:\bvar\w*|getQuestVarById\(\s*0\s*\))\s*(?:==|>=|>)\s*(\d+)|(?:defaultCloseDialog|checkQuestItems|changeQuestStep|checkItemExistence|useQuestObject)\(env,\s*(\d+))").unwrap()
});

/// Where the branch of an `if` ends, `text` starting inside its condition: at the brace that closes
/// its block, or the `;` of its only statement.
fn branch_end(text: &str) -> usize {
    let mut depth = 0i32;
    for (i, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth <= 1 => return i,
            '}' => depth -= 1,
            ';' if depth == 0 => return i,
            _ => {}
        }
    }
    text.len()
}

/// Whether the block that opens after an NPC check is still open at the end of `between`, the text
/// from that check on. `case`: a `case X:`, whose block is the `switch`'s own.
fn encloses(between: &str, case: bool) -> bool {
    let mut depth = i32::from(case);
    let mut opened = case;
    for c in between.chars() {
        match c {
            '{' => {
                depth += 1;
                opened = true;
            }
            '}' => {
                depth -= 1;
                if depth <= 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    opened && depth > 0
}

/// A method call in a handler and the conditions of the `if`s around it, the outermost first. (An
/// `else` branch only adds its own `if`, not that the ones before it failed.)
struct GuardedCall<'a> {
    start: usize,
    name: &'a str,
    args: Vec<&'a str>,
    conds: Vec<&'a str>,
}

/// Where the parenthesis opened just before `from` closes.
fn closing_paren(code: &str, from: usize) -> usize {
    let (mut depth, mut quoted) = (1, false);
    for (i, b) in code.bytes().enumerate().skip(from) {
        match b {
            b'"' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    code.len()
}

/// A call's arguments, split at the commas outside of nested parentheses.
fn split_args(args: &str) -> Vec<&str> {
    let (mut depth, mut start) = (0, 0);
    let mut out = Vec::new();
    for (i, b) in args.bytes().enumerate() {
        match b {
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b',' if depth == 0 => {
                out.push(args[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(args[start..].trim());
    out
}

/// The calls `call` finds in `code` (its group 1 is the method's name, its match ends with the opening
/// parenthesis), comments left out.
fn guarded_calls<'a>(code: &'a str, call: &Regex) -> Vec<GuardedCall<'a>> {
    static RE_BLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)//[^\n]*|/\*.*?\*/|\bif\s*\(|\bfor\s*\(|[{};]").unwrap());
    let mut calls = call.captures_iter(code).filter_map(|c| Some((c.get(0)?, c.get(1)?.as_str()))).peekable();
    let mut out = Vec::new();
    // the conditions each open brace is under, and those of an `if` whose statement is still to come
    let mut blocks: Vec<Vec<&'a str>> = Vec::new();
    let mut pending: Vec<&'a str> = Vec::new();
    let mut pos = 0;
    loop {
        let block = RE_BLOCK.find_at(code, pos);
        let end = block.map_or(code.len(), |b| b.start());
        while let Some((m, name)) = calls.next_if(|(m, _)| m.start() < end) {
            if m.start() >= pos {
                let args = split_args(&code[m.end()..closing_paren(code, m.end())]);
                let conds = blocks.iter().flatten().chain(&pending).copied().collect();
                out.push(GuardedCall { start: m.start(), name, args, conds });
            }
        }
        let Some(block) = block else { return out };
        pos = block.end();
        match block.as_str().as_bytes()[0] {
            b'/' => {}
            b'i' => {
                let close = closing_paren(code, pos);
                // calls in the condition itself, under what stands before them in it (older handlers:
                // `if (!giveQuestItem(env, 182215340, 1)) return true;`, 2026-12-26: read past, and 14052 and
                // 24052 had no item buttons on a server with them)
                while let Some((m, name)) = calls.next_if(|(m, _)| m.start() < close) {
                    if m.start() < pos {
                        continue;
                    }
                    let args = split_args(&code[m.end()..closing_paren(code, m.end())]);
                    let conds = blocks.iter().flatten().chain(&pending).copied().chain([&code[pos..m.start()]]).collect();
                    out.push(GuardedCall { start: m.start(), name, args, conds });
                }
                pending.push(&code[pos..close]);
                pos = (close + 1).min(code.len());
            }
            b'f' => pos = (closing_paren(code, pos) + 1).min(code.len()),
            b'{' => blocks.push(std::mem::take(&mut pending)),
            b'}' => {
                blocks.pop();
                pending.clear();
            }
            _ => pending.clear(),
        }
    }
}

/// The quest var 0 values the innermost condition that looks at it wants (`var == 1 || var == 2`); empty
/// when none does or it isn't about single values.
fn var0_values(conds: &[&str]) -> Vec<u8> {
    static RE_VAR0: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\bvar0?|getQuestVarById\(\s*0\s*\))\s*([=!<>]=?)\s*(\d+)").unwrap());
    for cond in conds.iter().rev() {
        let checks: Vec<(bool, Option<u8>)> = RE_VAR0.captures_iter(cond).map(|c| (&c[1] == "==", c[2].parse().ok())).collect();
        if !checks.is_empty() {
            return if checks.iter().all(|(equal, _)| *equal) { checks.into_iter().filter_map(|(_, v)| v).collect() } else { Vec::new() };
        }
    }
    Vec::new()
}

/// See `QuestScript::enter_vars` (`text`: the handler; `number`: what a constant stands for).
fn enter_vars(text: &str, number: impl Fn(&str) -> Vec<u32>) -> Vec<(u32, u8)> {
    static RE_STEP_CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(setQuestVar|setQuestVarById|changeQuestStep)\(").unwrap());
    static RE_MAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"getWorldId\(\)\s*==\s*([\w.]+)").unwrap());
    let mut out = Vec::new();
    let Some(body) = method_body(text, "onEnterWorldEvent") else { return out };
    for call in guarded_calls(body, &RE_STEP_CALL) {
        // (with an "or" we can't tell which side holds)
        if call.conds.iter().any(|c| c.contains("||")) {
            continue;
        }
        let maps: Vec<u32> = call.conds.iter().flat_map(|c| RE_MAP.captures_iter(c)).flat_map(|c| number(&c[1])).collect();
        let (from, to) = match (call.name, &call.args[..]) {
            ("setQuestVar", [to]) | ("setQuestVarById", ["0", to]) => (var0_values(&call.conds), to),
            ("changeQuestStep", [_, from, to, ..]) => (from.parse::<u8>().map_or_else(|_| var0_values(&call.conds), |v| vec![v]), to),
            _ => continue,
        };
        // only a step ahead: the others put the quest back when the player leaves
        let (&[map], &[from], Ok(to)) = (&maps[..], &from[..], to.parse::<u8>()) else { continue };
        if to > from && !out.contains(&(map, from)) {
            out.push((map, from));
        }
    }
    out
}

/// See `QuestScript::step_resets` (`code`: the dialog's; `talk`: the quest's talk NPCs; `number`: what a
/// constant stands for).
fn step_resets(code: &str, talk: &BTreeSet<u32>, number: impl Fn(&str) -> Vec<u32>) -> Vec<(u32, u8)> {
    static RE_SET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(setQuestVarById|setQuestVar)\(").unwrap());
    static RE_ANY_VAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bvar\w*|getQuestVar").unwrap());
    let mut out = Vec::new();
    for call in guarded_calls(code, &RE_SET) {
        let to = match (call.name, &call.args[..]) {
            ("setQuestVar", [to]) | ("setQuestVarById", ["0", to]) => to.parse::<u8>(),
            _ => continue,
        };
        let Ok(to) = to else { continue };
        if call.conds.iter().any(|c| RE_ANY_VAR.is_match(c)) {
            continue;
        }
        // the NPC named last before it
        let npcs = RE_STEP_TOKEN
            .captures_iter(&code[..call.start])
            .filter_map(|c| c.get(1).or(c.get(2)))
            .map(|t| number(t.as_str()).into_iter().filter(|n| talk.contains(n)).collect::<Vec<u32>>())
            .filter(|npcs| !npcs.is_empty())
            .last()
            .unwrap_or_default();
        for npc in npcs {
            if !out.contains(&(npc, to)) {
                out.push((npc, to));
            }
        }
    }
    out
}

/// See `QuestScript::item_buttons` (`code`: the dialog's; `talk`: the quest's talk NPCs; `number`: what a
/// constant stands for).
fn item_buttons(code: &str, talk: &BTreeSet<u32>, number: impl Fn(&str) -> Vec<u32>) -> Vec<(u32, u16, u32, Vec<u8>)> {
    static RE_GIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(giveQuestItem|defaultCloseDialog)\(").unwrap());
    static RE_CASE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:case\s+(\w+(?:\[\d+\])?)\s*:|(?:dialogActionId|getDialogActionId\(\))\s*==\s*(\w+)|(?:targetId|npcId|getNpcId\(\)|getTargetId\(\))\s*==\s*(\w+(?:\[\d+\])?))").unwrap()
    });
    // between two cases that share their code: `case A: case B:`, `x == A || x == B`
    static RE_SHARED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\s|//[^\n]*|\|\||env\.)*$").unwrap());
    static RE_STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"setQuestVar|(?:defaultCloseDialog|changeQuestStep)\(env,\s*(\d+)").unwrap());
    // each case with the NPCs and buttons its code is for
    struct Case {
        start: usize,
        end: usize,
        npcs: Vec<u32>,
        buttons: Vec<u16>,
        is_npc: bool,
    }
    let mut cases: Vec<Case> = Vec::new();
    for c in RE_CASE.captures_iter(code) {
        let whole = c.get(0).unwrap();
        let named = |i: usize| c.get(i).map_or("", |m| m.as_str());
        let found: Vec<u32> = number(named(1)).into_iter().chain(number(named(3))).filter(|n| talk.contains(n)).collect();
        let is_npc = !found.is_empty();
        if !is_npc && c.get(3).is_some() {
            continue;
        }
        let last = cases.last();
        let shared = last.filter(|l| l.is_npc == is_npc && RE_SHARED.is_match(&code[l.end..whole.start()]));
        let (npcs, buttons) = if is_npc {
            (shared.map_or(Vec::new(), |l| l.npcs.clone()).into_iter().chain(found).collect(), Vec::new())
        } else {
            let button = dialog_action(named(1)).or_else(|| dialog_action(named(2)));
            (last.map_or(Vec::new(), |l| l.npcs.clone()), shared.map_or(Vec::new(), |l| l.buttons.clone()).into_iter().chain(button).collect())
        };
        cases.push(Case { start: whole.start(), end: whole.end(), npcs, buttons, is_npc });
    }
    let mut out = Vec::new();
    for call in guarded_calls(code, &RE_GIVE) {
        let after = cases.partition_point(|c| c.start < call.start);
        let Some(case) = after.checked_sub(1).map(|i| &cases[i]) else { continue };
        let own = call.name == "defaultCloseDialog";
        // `(env, item, count)`; `(env, step, next, [reward, sameNpc,] item, count, …)`
        let item = match (own, call.args.get(3)) {
            (false, _) => call.args.get(1),
            (true, Some(&"true" | &"false")) => call.args.get(5),
            (true, item) => item,
        };
        let items: Vec<u32> = item.map_or(Vec::new(), |i| number(i)).into_iter().filter(|&i| i != 0).collect();
        let mut vars = var0_values(&call.conds);
        if vars.is_empty() {
            // no check around it: the step the button goes on from, unless the handler sets the var
            // itself first (1918: `setQuestVar(1); return defaultCloseDialog(env, 1, 1, …)`)
            let end = if own { closing_paren(code, call.start + call.name.len() + 1) } else { cases.get(after).map_or(code.len(), |c| c.start) };
            vars.extend(RE_STEP.captures(&code[case.end..end]).and_then(|c| c.get(1)).and_then(|v| v.as_str().parse::<u8>().ok()));
        }
        for &npc in &case.npcs {
            for &button in &case.buttons {
                for &item in &items {
                    if !out.contains(&(npc, button, item, vars.clone())) {
                        out.push((npc, button, item, vars.clone()));
                    }
                }
            }
        }
    }
    out
}

/// Values an identifier or literal stands for in a handler: a number, an `int` constant, an
/// `int[]`, one element of it (`npc_ids[2]`) or the loop variable over one.
fn resolve(token: &str, consts: &HashMap<String, u32>, arrays: &HashMap<String, Vec<u32>>, loops: &HashMap<String, String>) -> Vec<u32> {
    let token = token.rsplit('.').next().unwrap_or(token);
    // (2026-12-25: read as the whole array, each NPC of 14047 got every step's vars and buttons)
    if let Some((name, index)) = token.strip_suffix(']').and_then(|t| t.split_once('[')) {
        let n = index.parse::<usize>().ok().and_then(|i| arrays.get(name)?.get(i));
        return n.copied().into_iter().collect();
    }
    if let Ok(n) = token.parse() {
        return vec![n];
    }
    if let Some(n) = consts.get(token) {
        return vec![*n];
    }
    if let Some(a) = arrays.get(token) {
        return a.clone();
    }
    if let Some(a) = loops.get(token).and_then(|arr| arrays.get(arr)) {
        return a.clone();
    }
    Vec::new()
}

fn java_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            java_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "java") {
            out.push(p);
        }
    }
}

/// Java quest handlers: the NPC/item/zone events `register()` sets up, and (as a hint) which
/// quest var values `onDialogEvent` checks near each talk NPC.
fn load_handlers(dir: &Path, quests: &mut HashMap<u32, QuestTemplate>) -> Result<()> {
    let mut files = Vec::new();
    java_files(dir, &mut files);
    files.sort();
    for path in files {
        let text = read(&path)?;
        let consts: HashMap<String, u32> = RE_CONST.captures_iter(&text).map(|c| (c[1].to_string(), c[2].parse().unwrap_or(0))).collect();
        let arrays: HashMap<String, Vec<u32>> = RE_ARRAY
            .captures_iter(&text)
            .map(|c| (c[1].to_string(), c[2].split(',').filter_map(|v| v.trim().parse().ok()).collect()))
            .collect();
        let loops: HashMap<String, String> = RE_FOR.captures_iter(&text).map(|c| (c[1].to_string(), c[2].to_string())).collect();
        let str_arrays: HashMap<String, Vec<String>> = RE_STR_ARRAY
            .captures_iter(&text)
            .map(|c| (c[1].to_string(), c[2].split(',').map(|v| v.trim().trim_matches('"').to_string()).filter(|v| !v.is_empty()).collect()))
            .collect();
        let Some(quest_id) = RE_SUPER.captures(&text).and_then(|c| resolve(&c[1], &consts, &arrays, &loops).first().copied()) else {
            continue;
        };
        let Some(q) = quests.get_mut(&quest_id) else { continue };
        let checked: Vec<u32> = RE_ITEM_CHECK.captures_iter(&text).flat_map(|c| resolve(&c[1], &consts, &arrays, &loops)).collect();
        for d in q.drops.iter().filter(|d| d.step.is_some() && checked.contains(&d.item)) {
            if !q.step_items.contains(&d.item) && q.collect.iter().all(|(item, _)| *item != d.item) {
                q.step_items.push(d.item);
            }
        }
        for c in RE_ITEM_TAKEN.captures_iter(&text) {
            let (item, step) = if let Some(i) = c.get(1) { (i.as_str(), &c[2]) } else { (&c[4], &c[3]) };
            let Ok(step) = step.parse() else { continue };
            for item in resolve(item, &consts, &arrays, &loops) {
                let named = q.collect.iter().any(|(i, _)| *i == item) || q.drops.iter().any(|d| d.item == item) || q.work_items.contains(&item);
                if !named && !q.step_buys.contains(&(item, step)) {
                    q.step_buys.push((item, step));
                }
            }
        }
        let s = &mut q.script;
        if s.kind.is_empty() {
            s.kind = "java".into();
        }
        s.max_step = max_step(&text);
        s.lure = lure(&text);
        for c in RE_NPC_EVENT.captures_iter(&text) {
            let npcs = resolve(&c[1], &consts, &arrays, &loops);
            match &c[2] {
                "Talk" => push_unique(&mut s.talk_npcs, npcs),
                "Kill" | "KillRanked" => push_unique(&mut s.kill_npcs, npcs),
                "QuestStart" => push_unique(&mut s.start_npcs, npcs),
                "AtDistance" => push_unique(&mut s.approach_npcs, npcs),
                "Attack" => push_unique(&mut s.kill_npcs, npcs),
                _ => {}
            }
        }
        for c in RE_REGISTER.captures_iter(&text) {
            let first = c[2].split(',').next().unwrap_or("").trim().to_string();
            match &c[1] {
                "QuestNpc" | "QuestItem" | "OnEnterZone" => {}
                "AddOnReachTargetEvent" | "AddOnLostTargetEvent" => {
                    if !s.events.iter().any(|e| e == "Escort") {
                        s.events.push("Escort".into());
                    }
                }
                "QuestSkill" => push_unique(&mut s.skills, resolve(&first, &consts, &arrays, &loops)),
                "OnGetItem" => push_unique(&mut s.get_items, resolve(&first, &consts, &arrays, &loops)),
                "OnEquipItem" => push_unique(&mut s.equip_items, resolve(&first, &consts, &arrays, &loops)),
                "OnPassFlyingRings" => {
                    let names: Vec<String> = if first.starts_with('"') {
                        vec![first.trim_matches('"').to_string()]
                    } else {
                        // `for (String ring : rings)`
                        let arr = loops.get(&first).cloned().unwrap_or(first.clone());
                        str_arrays.get(&arr).cloned().unwrap_or_default()
                    };
                    for ring in names {
                        if !s.rings.contains(&ring) {
                            s.rings.push(ring);
                        }
                    }
                }
                other => {
                    let ev = other.to_string();
                    if !s.events.contains(&ev) {
                        s.events.push(ev);
                    }
                }
            }
        }
        for c in RE_CLASS_BUTTON.captures_iter(&text) {
            if let Ok(n) = c[1].parse::<u16>() {
                s.class_buttons.push((10000 + n - 1, c[2].to_string()));
            }
        }
        for c in RE_KILL_VARS.captures_iter(&text) {
            let npcs: Vec<u32> = c[1].split(|ch: char| !ch.is_alphanumeric() && ch != '_').filter(|t| !t.is_empty()).flat_map(|t| resolve(t, &consts, &arrays, &loops)).collect();
            let other_var = c.get(4).filter(|n| n.as_str() != "0");
            match (other_var, c[2].parse::<u8>()) {
                (Some(_), _) if &c[3] == "true" => s.last_kills.push((npcs.clone(), None)),
                (None, Ok(from)) => s.last_kills.push((npcs.clone(), Some((from, c[3].parse().unwrap_or(from.saturating_add(1)))))),
                _ => {}
            }
            if let Some(n) = other_var {
                // counts another var: up to the highest `to`. (Its range still goes into
                // `kill_vars` below as before: that read `c.get(4)`, never there, and some
                // handlers' kills may count at a var 0 only these ranges cover.)
                if let (Ok(var), Ok(to)) = (n.as_str().parse::<u8>(), c[3].parse::<u8>()) {
                    match s.kill_counters.iter_mut().find(|(v, _)| *v == var) {
                        Some(e) => e.1 = e.1.max(to),
                        None => s.kill_counters.push((var, to)),
                    }
                    match s.counter_kills.iter_mut().find(|(v, _)| *v == var) {
                        Some(e) => push_unique(&mut e.1, npcs.iter().copied()),
                        None => s.counter_kills.push((var, npcs.clone())),
                    }
                }
            }
            let Ok(from) = c[2].parse::<u8>() else { continue };
            let to = c[3].parse::<u8>().unwrap_or(from.saturating_add(1)); // `true`/`false`: one step
            if !s.kill_vars.contains(&(from, to)) {
                s.kill_vars.push((from, to));
            }
        }
        static RE_ITEM_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"sendQuestDialog\(\s*env,\s*4\s*\)|\bstartQuest\(").unwrap());
        if s.kill_counters.is_empty() {
            s.last_kills.clear();
        }
        s.item_start = s.start_npcs.is_empty() && method_body(&text, "onItemUseEvent").is_some_and(|b| RE_ITEM_START.is_match(b));
        // steps the kill handler takes itself (Ascension: the last raider at 54, the boss after),
        // and var ranges it counts kills in (24011: `if (var > 0 && var < 6)` adds one)
        if let Some(body) = method_body(&text, "onKillEvent") {
            for c in RE_KILL_STEP.captures_iter(body) {
                let Ok(from) = c[1].parse::<u8>() else { continue };
                if !s.kill_vars.contains(&(from, from.saturating_add(1))) {
                    s.kill_vars.push((from, from.saturating_add(1)));
                }
            }
            static RE_KILL_RANGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bvar\w*\s*(>=?)\s*(\d+)\s*&&\s*var\w*\s*(<=?)\s*(\d+)").unwrap());
            for c in RE_KILL_RANGE.captures_iter(body) {
                let (Ok(lo), Ok(hi)) = (c[2].parse::<u8>(), c[4].parse::<u8>()) else { continue };
                let from = if &c[1] == ">" { lo.saturating_add(1) } else { lo };
                let to = if &c[3] == "<=" { hi.saturating_add(1) } else { hi };
                if from < to && !s.kill_vars.contains(&(from, to)) {
                    s.kill_vars.push((from, to));
                }
            }
            // the last kill, where it has a branch of its own right after such a range (24015: `if (var >= 2
            // && var < 4) … else if (var == 4)` ends the quest; at 4 the bots had nothing left to hunt)
            static RE_KILL_SET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(setStatus|setQuestVarById|setQuestVar)\(").unwrap());
            for from in guarded_calls(body, &RE_KILL_SET).iter().flat_map(|call| var0_values(&call.conds)) {
                let next = (from, from.saturating_add(1));
                if s.kill_vars.iter().any(|&(_, to)| to == from) && !s.kill_vars.iter().any(|&(lo, to)| (lo..to).contains(&from)) {
                    s.kill_vars.push(next);
                }
            }
        }
        if let Some(body) = method_body(&text, "onPassFlyingRingEvent") {
            for c in RE_KILL_STEP.captures_iter(body) {
                let Ok(from) = c[1].parse::<u8>() else { continue };
                if !s.ring_vars.contains(&from) {
                    s.ring_vars.push(from);
                }
            }
            // computed (1354: `rings[questVar - 1].equals(flyingRing)`, one step per ring of the
            // array, in its order)
            static RE_RING_INDEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\w+)\[\s*\w+\s*-\s*(\d+)\s*\]\s*\.equals\(").unwrap());
            static RE_STEP_ON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"changeQuestStep\(env,\s*(\w+),\s*(\w+)\s*\+\s*1\b").unwrap());
            if RE_STEP_ON.captures_iter(body).any(|c| c[1] == c[2]) {
                for c in RE_RING_INDEX.captures_iter(body) {
                    let (Some(rings), Ok(first)) = (str_arrays.get(&c[1]), c[2].parse::<u8>()) else { continue };
                    for from in (first..).take(rings.len()) {
                        if !s.ring_vars.contains(&from) {
                            s.ring_vars.push(from);
                        }
                    }
                }
            }
        }
        if let Some(body) = method_body(&text, "onEquipItemEvent") {
            static RE_STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"changeQuestStep\(env,\s*(\d+),\s*(\d+)").unwrap());
            for c in RE_STEP.captures_iter(body) {
                let (Ok(from), Ok(to)) = (c[1].parse::<u8>(), c[2].parse::<u8>()) else { continue };
                if !s.equip_vars.contains(&(from, to)) {
                    s.equip_vars.push((from, to));
                }
            }
        }
        // (both events name the same quests; an array of them is a local of each method)
        static RE_PRE_QUESTS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"defaultOn(?:LevelChanged|QuestCompleted)Event\(\s*\w+\s*,\s*([^)]+)\)").unwrap());
        for c in RE_PRE_QUESTS.captures_iter(&text) {
            push_unique(&mut s.pre_quests, c[1].split(',').flat_map(|t| resolve(t.trim(), &consts, &arrays, &loops)));
        }
        s.starts_on_enter = method_body(&text, "onEnterWorldEvent").is_some_and(|b| b.contains("startQuest(") && b.contains("hasQuest(questId)"));
        static RE_PRIVATE_INSTANCE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"getNextAvailableInstance\(\s*WorldMapType\.(\w+)\.getId\(\),\s*player\s*\)").unwrap());
        for c in RE_PRIVATE_INSTANCE.captures_iter(&text) {
            if !s.private_instances.iter().any(|m| *m == c[1]) {
                s.private_instances.push(c[1].to_string());
            }
        }
        if s.private_instances.is_empty() {
            s.enter_vars = enter_vars(&text, |t| resolve(t, &consts, &arrays, &loops));
        }
        if let Some(start) = text.find("onEnterWindStreamEvent") {
            static RE_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"teleportId\s*==\s*(\d+)").unwrap());
            push_unique(&mut s.windstreams, RE_WS.captures_iter(&text[start..]).filter_map(|c| c[1].parse().ok()));
        }
        for c in RE_FOLLOW.captures_iter(&text) {
            push_unique(&mut s.escort_targets, resolve(&c[1], &consts, &arrays, &loops));
        }
        static RE_ESCORT_STEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:changeQuestStep|defaultFollowEndEvent)\(env,\s*(\d+)").unwrap());
        // (the first one: 1364 goes 1 → 3 and ends at 3 in the same call)
        let step = method_body(&text, "onNpcReachTargetEvent").and_then(|b| RE_ESCORT_STEP.captures(b)).and_then(|c| c[1].parse().ok());
        if let Some(step) = step {
            s.escorts = escort_destinations(&text, |id| resolve(id, &consts, &arrays, &loops)).into_iter().map(|to| (step, to)).collect();
            let targets = s.escorts.iter().filter_map(|(_, to)| if let EscortTo::Npc(n) = to { Some(*n) } else { None });
            push_unique(&mut s.escort_targets, targets.collect::<Vec<_>>());
        }
        for c in RE_ITEM.captures_iter(&text) {
            push_unique(&mut s.use_items, resolve(&c[1], &consts, &arrays, &loops));
        }
        static RE_USE_ZONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"isInsideItemUseZone\(\s*"([^"]+)""#).unwrap());
        for c in RE_USE_ZONE.captures_iter(&text) {
            if !s.use_zones.contains(&c[1].to_string()) {
                s.use_zones.push(c[1].to_string());
            }
        }
        for c in RE_ZONE.captures_iter(&text) {
            if !s.zones.contains(&c[1].to_string()) {
                s.zones.push(c[1].to_string());
            }
        }
        if let Some(start) = text.find("onDialogEvent") {
            // the dialog and the helpers after it, up to the next event method: the var checks of
            // `onKillEvent` & co. are no NPC's (2947's `var == 5` went to Aegir, named last)
            let dialog_code = dialog_scope(&text[start..]);
            let talk: BTreeSet<u32> = s.talk_npcs.iter().copied().collect();
            let mut current: Vec<u32> = Vec::new();
            let mut hints: HashMap<u32, BTreeSet<u8>> = HashMap::new();
            for c in RE_STEP_TOKEN.captures_iter(dialog_code) {
                if let Some(t) = c.get(1).or(c.get(2)) {
                    let npcs: Vec<u32> = resolve(t.as_str(), &consts, &arrays, &loops).into_iter().filter(|n| talk.contains(n)).collect();
                    if !npcs.is_empty() {
                        current = npcs;
                    }
                } else if let Some(v) = c.get(3).or(c.get(4)).and_then(|v| v.as_str().parse::<u8>().ok()) {
                    for npc in &current {
                        hints.entry(*npc).or_default().insert(v);
                    }
                }
            }
            let mut hints: Vec<(u32, Vec<u8>)> = hints.into_iter().map(|(n, v)| (n, v.into_iter().collect())).collect();
            hints.sort();
            s.npc_vars = hints;
            let mut current: Vec<u32> = Vec::new();
            for c in RE_COUNTER_TOKEN.captures_iter(dialog_code) {
                if let Some(t) = c.get(1).or(c.get(2)) {
                    let npcs: Vec<u32> = resolve(t.as_str(), &consts, &arrays, &loops).into_iter().filter(|n| talk.contains(n)).collect();
                    if !npcs.is_empty() {
                        current = npcs;
                    }
                } else if let (Ok(var), Ok(value)) = (c[3].parse::<u8>(), c[4].parse::<u8>()) {
                    for &npc in &current {
                        if !s.counter_npcs.contains(&(npc, var, value)) {
                            s.counter_npcs.push((npc, var, value));
                        }
                    }
                }
            }

            // which var each button of each NPC is for, and every button each NPC takes
            let mut buttons: std::collections::BTreeMap<(u32, u16), BTreeSet<u8>> = Default::default();
            let mut actions: BTreeSet<(u32, u16)> = BTreeSet::new();
            let mut npcs: Vec<u32> = Vec::new();
            let mut button: Option<u16> = None;
            for c in RE_BUTTON_TOKEN.captures_iter(dialog_code) {
                let action = c.get(1).or(c.get(2)).map(|n| n.as_str());
                if let Some(a) = action.and_then(dialog_action) {
                    button = Some(a);
                    actions.extend(npcs.iter().map(|n| (*n, a)));
                } else if c.get(2).is_some() {
                    button = None; // another action (QUEST_SELECT, …)
                } else if let Some(t) = c.get(1).or(c.get(3)) {
                    let found: Vec<u32> = resolve(t.as_str(), &consts, &arrays, &loops).into_iter().filter(|n| talk.contains(n)).collect();
                    if !found.is_empty() {
                        npcs = found;
                    }
                    button = None;
                } else if let Some(v) = c.get(4).or(c.get(5)).and_then(|v| v.as_str().parse::<u8>().ok()) {
                    if let Some(b) = button {
                        for npc in &npcs {
                            buttons.entry((*npc, b)).or_default().insert(v);
                        }
                    }
                }
            }
            s.button_vars = buttons.into_iter().map(|((n, b), v)| (n, b, v.into_iter().collect())).collect();
            s.npc_actions = actions.into_iter().collect();
            s.item_buttons = item_buttons(dialog_code, &talk, |t| resolve(t, &consts, &arrays, &loops));
            s.step_resets = step_resets(dialog_code, &talk, |t| resolve(t, &consts, &arrays, &loops));

            // hand-in NPCs: the ones the REWARD branch names (from `== QuestStatus.REWARD` up to
            // the next status check; `setStatus(QuestStatus.REWARD)` in other branches isn't one)
            let dialog = &text[start..];
            for m in RE_REWARD_CHECK.find_iter(dialog) {
                let branch = &dialog[m.end()..];
                let end = RE_STATUS_CHECK.find(branch).map_or(branch.len(), |e| e.start()).min(1500).min(branch_end(branch));
                let npcs_of = |c: &regex::Captures| -> Vec<u32> {
                    let t = c.get(1).or(c.get(2)).map_or("", |t| t.as_str());
                    resolve(t, &consts, &arrays, &loops).into_iter().filter(|n| talk.contains(n)).collect()
                };
                let mut named: Vec<u32> = RE_STEP_TOKEN.captures_iter(&branch[..end]).flat_map(|c| npcs_of(&c)).collect();
                if named.is_empty() {
                    // (the branch is inside the NPC's own: 3076)
                    let around = RE_STEP_TOKEN.captures_iter(&dialog[..m.start()]).filter(|c| !npcs_of(c).is_empty() && encloses(&dialog[c.get(0).unwrap().end()..m.start()], c.get(1).is_some()));
                    named = around.last().map(|c| npcs_of(&c)).unwrap_or_default();
                }
                push_unique(&mut s.reward_npcs, named);
            }
        }
    }
    Ok(())
}

/// `spawns/{Npcs,Instances,Gather}/<mapId>_<Name>.xml`: `<spawn_map map_id><spawn npc_id><spot x y z/>`.
fn load_spawns(dirs: &[std::path::PathBuf]) -> Result<HashMap<u32, Vec<Spot>>> {
    let mut spawns: HashMap<u32, Vec<Spot>> = HashMap::new();
    let mut files: Vec<_> = dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "xml"))
        .collect();
    files.sort();
    for path in files {
        let text = read(&path)?;
        let mut reader = Reader::from_str(&text);
        let (mut map_id, mut npc_id) = (0u32, 0u32);
        loop {
            match reader.read_event().map_err(|e| xml_error(&path, e))? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                    b"spawn_map" => map_id = attr(&e, b"map_id").and_then(|v| v.parse().ok()).unwrap_or(0),
                    b"spawn" => npc_id = attr(&e, b"npc_id").and_then(|v| v.parse().ok()).unwrap_or(0),
                    b"spot" => {
                        let f = |k: &[u8]| attr(&e, k).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                        spawns.entry(npc_id).or_default().push(Spot { map_id, x: f(b"x"), y: f(b"y"), z: f(b"z") });
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
    Ok(spawns)
}

fn load_crafted(path: &Path) -> Result<std::collections::HashSet<u32>> {
    let text = read(path)?;
    let mut reader = Reader::from_str(&text);
    let mut crafted = std::collections::HashSet::new();
    loop {
        match reader.read_event().map_err(|e| xml_error(path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"recipe_template" => {
                crafted.extend(attr(&e, b"productid").and_then(|v| v.parse::<u32>().ok()));
            }
            _ => {}
        }
    }
    Ok(crafted)
}

/// `(kinah shops, coin shops)`: item → the NPCs whose trade lists have it.
fn load_shops(static_data: &Path) -> Result<(HashMap<u32, Vec<u32>>, HashMap<u32, Vec<u32>>)> {
    let path = static_data.join("goodslists/goodslists.xml");
    let text = read(&path)?;
    let mut reader = Reader::from_str(&text);
    let mut lists: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut current = None;
    loop {
        match reader.read_event().map_err(|e| xml_error(&path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                b"list" => current = attr(&e, b"id").and_then(|v| v.parse::<u32>().ok()),
                b"item" => {
                    if let (Some(l), Some(item)) = (current, attr(&e, b"id").and_then(|v| v.parse().ok())) {
                        lists.entry(l).or_default().push(item);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    let path = static_data.join("npc_trade_list.xml");
    let text = read(&path)?;
    let mut reader = Reader::from_str(&text);
    let mut sold_by: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut coin_sold_by: HashMap<u32, Vec<u32>> = HashMap::new();
    // kinah shops (no npc_type) and coin shops (REWARD); ABYSS lists cost abyss points
    let mut npc = None;
    let mut coins = false;
    loop {
        match reader.read_event().map_err(|e| xml_error(&path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                b"tradelist_template" => {
                    let kind = attr(&e, b"npc_type");
                    coins = kind.as_deref() == Some("REWARD");
                    npc = attr(&e, b"npc_id").and_then(|v| v.parse::<u32>().ok()).filter(|_| kind.is_none() || coins);
                }
                b"purchase_template" => npc = None,
                b"tradelist" => {
                    if let Some(items) = npc.and_then(|_| attr(&e, b"id")).and_then(|v| v.parse().ok()).and_then(|l: u32| lists.get(&l)) {
                        let shops = if coins { &mut coin_sold_by } else { &mut sold_by };
                        for &item in items {
                            push_unique(shops.entry(item).or_default(), npc);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok((sold_by, coin_sold_by))
}

/// Item → gatherables it comes from, each gatherable's (skill, skill level), its other limits, and the
/// item it can't be gathered without (`QuestData::gather_items`).
#[allow(clippy::type_complexity)]
fn load_gather_sources(path: &Path) -> Result<(HashMap<u32, Vec<u32>>, HashMap<u32, (u16, u16)>, HashMap<u32, GatherLimits>, HashMap<u32, (u32, u32)>)> {
    let text = read(path)?;
    let mut reader = Reader::from_str(&text);
    let mut sources: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut skills: HashMap<u32, (u16, u16)> = HashMap::new();
    let mut limits: HashMap<u32, GatherLimits> = HashMap::new();
    let mut needs: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut current = None;
    loop {
        match reader.read_event().map_err(|e| xml_error(path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                b"gatherable_template" => {
                    current = attr(&e, b"id").and_then(|v| v.parse::<u32>().ok());
                    let skill = attr(&e, b"harvestSkill").and_then(|v| v.parse::<u16>().ok());
                    if let (Some(g), Some(skill)) = (current, skill) {
                        skills.insert(g, (skill, attr(&e, b"skillLevel").and_then(|v| v.parse().ok()).unwrap_or(0)));
                    }
                    if let Some(g) = current {
                        let num = |name: &[u8]| attr(&e, name).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                        limits.insert(g, GatherLimits { level: num(b"lvlLimit") as u8, req_item: num(b"reqItem") });
                        if num(b"reqItem") != 0 && num(b"checkType") == 2 {
                            needs.insert(g, (num(b"reqItem"), num(b"eraseValue")));
                        }
                    }
                }
                b"material" => {
                    if let (Some(g), Some(item)) = (current, attr(&e, b"itemid").and_then(|v| v.parse().ok())) {
                        push_unique(sources.entry(item).or_default(), [g]);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok((sources, skills, limits, needs))
}

/// The server's `NpcRank`, in ordinal order.
const RANKS: [&str; 6] = ["NOVICE", "DISCIPLINED", "SEASONED", "EXPERT", "VETERAN", "MASTER"];

/// `BoundRadius.DEFAULT`.
const DEFAULT_BOUND: f32 = 0.25;

/// `<tribe name base><support>TRIBE …</support></tribe>`; without a base a tribe is its own.
fn load_tribes(path: &Path) -> Result<HashMap<String, Tribe>> {
    let text = read(path)?;
    let mut reader = Reader::from_str(&text);
    let mut tribes: HashMap<String, Tribe> = HashMap::new();
    let (mut current, mut support) = (String::new(), false);
    loop {
        match reader.read_event().map_err(|e| xml_error(path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"tribe" => {
                current = attr(&e, b"name").unwrap_or_default();
                let base = attr(&e, b"base").filter(|b| b != "NONE").unwrap_or_else(|| current.clone());
                tribes.insert(current.clone(), Tribe { base, support: Vec::new() });
            }
            Event::Start(e) if e.name().as_ref() == b"support" => support = true,
            Event::End(e) if e.name().as_ref() == b"support" => support = false,
            Event::Text(t) if support => {
                let t = t.unescape().map_err(|e| xml_error(path, e))?;
                if let Some(tribe) = tribes.get_mut(&current) {
                    tribe.support.extend(t.split_whitespace().map(String::from));
                }
            }
            _ => {}
        }
    }
    Ok(tribes)
}

fn load_npcs(path: &Path) -> Result<HashMap<u32, NpcTemplate>> {
    let text = read(path)?;
    let mut reader = Reader::from_str(&text);
    let mut npcs = HashMap::new();
    let mut current = None;
    loop {
        match reader.read_event().map_err(|e| xml_error(path, e))? {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"npc_template" => {
                current = attr(&e, b"npc_id").and_then(|v| v.parse::<u32>().ok());
                if let Some(id) = current {
                    npcs.insert(
                        id,
                        NpcTemplate {
                            name: attr(&e, b"name").unwrap_or_default(),
                            ai: attr(&e, b"ai").unwrap_or_default(),
                            level: attr(&e, b"level").and_then(|v| v.parse().ok()).unwrap_or(1),
                            tribe: attr(&e, b"tribe").unwrap_or_default(),
                            func_dialogs: Vec::new(),
                            abyss_type: attr(&e, b"abyss_type").unwrap_or_default(),
                            rating: attr(&e, b"rating").unwrap_or_default(),
                            rank: attr(&e, b"rank").map_or(0, |r| RANKS.iter().position(|n| *n == r).unwrap_or(0) as u8),
                            max_hp: 0,
                            monster: attr(&e, b"type").as_deref() == Some("MONSTER"),
                            aggro_range: attr(&e, b"srange").and_then(|v| v.parse().ok()).unwrap_or(0),
                            // (`NpcTemplate.aggroAngle` is 360 where the template has none)
                            aggro_angle: attr(&e, b"sangle").and_then(|v| v.parse().ok()).unwrap_or(360),
                            attack_range: attr(&e, b"arange").and_then(|v| v.parse().ok()).unwrap_or(0),
                            bound: DEFAULT_BOUND,
                            attack: None,
                            matk: None,
                        },
                    );
                }
            }
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"stats" => {
                if let Some(t) = current.and_then(|id| npcs.get_mut(&id)) {
                    let stat = |key: &[u8]| attr(&e, key).and_then(|v| v.parse::<u32>().ok()).filter(|v| *v > 0);
                    t.max_hp = stat(b"maxHp").unwrap_or(0);
                    (t.attack, t.matk) = (stat(b"attack"), stat(b"matk"));
                }
            }
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"bound_radius" => {
                if let Some(t) = current.and_then(|id| npcs.get_mut(&id)) {
                    let radius = |key: &[u8]| attr(&e, key).and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_BOUND);
                    t.bound = radius(b"front").max(radius(b"side"));
                }
            }
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"talk_info" => {
                if let (Some(t), Some(v)) = (current.and_then(|id| npcs.get_mut(&id)), attr(&e, b"func_dialogs")) {
                    t.func_dialogs = ids(&v);
                }
            }
            _ => {}
        }
    }
    Ok(npcs)
}

/// `zones/*.xml`: name → center of its polygon (vertex average), sphere or cylinder.
fn load_zones(dir: &Path) -> Result<HashMap<String, ZoneCenter>> {
    let mut zones = HashMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return Ok(zones) };
    let mut files: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")).collect();
    files.sort();
    for path in files {
        let text = read(&path)?;
        let mut reader = Reader::from_str(&text);
        let mut cur: Option<(String, u32)> = None;
        let (mut sx, mut sy, mut n, mut z) = (0.0f32, 0.0f32, 0u32, 0.0f32);
        let (mut bottom, mut top) = (0.0f32, 0.0f32);
        loop {
            let f = |e: &quick_xml::events::BytesStart, k: &[u8]| attr(e, k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
            match reader.read_event().map_err(|e| xml_error(&path, e))? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                    b"zone" => {
                        cur = Some((attr(&e, b"name").unwrap_or_default(), attr(&e, b"mapid").and_then(|v| v.parse().ok()).unwrap_or(0)));
                        (sx, sy, n, z) = (0.0, 0.0, 0, 0.0);
                    }
                    b"points" => {
                        (bottom, top) = (f(&e, b"bottom"), f(&e, b"top"));
                        z = (bottom + top) / 2.0;
                    }
                    b"point" => {
                        sx += f(&e, b"x");
                        sy += f(&e, b"y");
                        n += 1;
                    }
                    b"sphere" => {
                        (sx, sy, z, n) = (f(&e, b"x"), f(&e, b"y"), f(&e, b"z"), 1);
                        let r = f(&e, b"r");
                        (bottom, top) = (z - r, z + r);
                    }
                    b"cylinder" => {
                        (bottom, top) = (f(&e, b"bottom"), f(&e, b"top"));
                        (sx, sy, z, n) = (f(&e, b"x"), f(&e, b"y"), (bottom + top) / 2.0, 1);
                    }
                    _ => {}
                },
                Event::End(e) if e.name().as_ref() == b"zone" => {
                    if let Some((name, map_id)) = cur.take() {
                        if n > 0 {
                            zones.insert(name, ZoneCenter { map_id, x: sx / n as f32, y: sy / n as f32, z, bottom, top });
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(zones)
}

#[cfg(test)]
mod tests {
    /// `MonsterHunt.onKillEvent`: data-driven kills count at their step only; counts past 63 go on
    /// in the next var; var 4 sits in the top byte (TODO 34.5).
    #[test]
    fn kill_counters_like_the_server() {
        let at_8 = QuestKill { var: 1, count: 10, npc_ids: vec![1], step: 8 };
        assert!(at_8.counts_now(true, 8) && !at_8.counts_now(true, 7) && at_8.counts_now(false, 0));
        // var0 8, var1 4
        let vars = 8 | 4 << 6;
        assert_eq!((at_8.progress(vars), at_8.left(vars)), (4, 6));
        // 80 kills in var 2 + var 3: 17 + 1 * 64 = 81 counted
        let big = QuestKill { var: 2, count: 80, npc_ids: vec![1], step: 0 };
        assert_eq!(big.progress(17 << 12 | 1 << 18), 81);
        assert_eq!(big.left(17 << 12 | 1 << 18), 0);
        // var 4 above bit 24
        let v4 = QuestKill { var: 4, count: 10, npc_ids: vec![1], step: 0 };
        assert_eq!(v4.progress(9 << 24), 9);
    }

    #[test]
    fn start_conditions_count_like_the_server() {
        use QuestProgress::*;
        let mut t = QuestTemplate::new(1);
        assert!(t.start_conditions_met(|_| Unknown));
        // two optional blocks (either prerequisite) and one mandatory block
        t.start_conditions.push(StartCondition { finished: vec![10], ..Default::default() });
        t.start_conditions.push(StartCondition { finished: vec![11], ..Default::default() });
        t.start_conditions.push(StartCondition { unfinished: vec![12], noacquired: vec![12], ..Default::default() });
        let p = |done: &'static [u32], active: &'static [u32]| {
            move |id: u32| if done.contains(&id) { Complete } else if active.contains(&id) { Active } else { Unknown }
        };
        assert!(t.start_conditions_met(p(&[10], &[])));
        assert!(t.start_conditions_met(p(&[11], &[])));
        assert!(!t.start_conditions_met(p(&[], &[])));
        assert!(!t.start_conditions_met(p(&[10, 12], &[])));
        assert!(!t.start_conditions_met(p(&[10], &[12])));
        // the server only counts passing blocks: both optional ones make up for the mandatory one
        assert!(t.start_conditions_met(p(&[10, 11, 12], &[])));
        let acquired = StartCondition { acquired: vec![5], ..Default::default() };
        assert!(!acquired.check(&|_| Locked));
        assert!(acquired.check(&|_| Seen));
        assert!(!StartCondition { required_title: 7, ..Default::default() }.check(&|_| Unknown));
    }

    use super::*;

    #[test]
    fn dialog_action_numbers() {
        // DialogAction.java
        for (name, v) in [
            ("SELECT1_1", 1012),
            ("SELECT1_1_1", 1013),
            ("SELECT1_1_1_1", 1014),
            ("SELECT1_1_1_2", 1019),
            ("SELECT1_1_2", 1034),
            ("SELECT1_2", 1097),
            ("SELECT2_1", 1353),
            ("SELECT2_1_1", 1354),
            ("SELECT10", 4080),
        ] {
            assert_eq!(select_action(name), Some(v), "{name}");
        }
        assert_eq!(dialog_action("SETPRO3"), Some(10002));
        assert_eq!(dialog_action("SET_SUCCEED"), Some(10255));
        assert_eq!(dialog_action("CHECK_USER_HAS_QUEST_ITEM"), Some(39));
        assert_eq!(dialog_action("SELECT1_1_1"), Some(1013));
        // pages themselves and the buttons the bot knows anyway
        assert_eq!(dialog_action("SELECT2"), None);
        assert_eq!(dialog_action("QUEST_SELECT"), None);
        assert_eq!(dialog_action("SELECT_QUEST_REWARD"), None);
    }

    /// Class rewards replace the block's choice only with `use_class_reward="1"`; what everybody
    /// gets comes on top, an extended reward doesn't.
    #[test]
    fn reward_lists() {
        let xml = r#"<quests>
	<quest id="1" use_class_reward="1" category="IMPORTANT">
		<rewards exp="5"><reward_item item_id="7" count="1"/><selectable_reward_item item_id="8"/></rewards>
		<fighter_selectable_reward item_id="10"/>
		<fighter_selectable_reward item_id="11"/>
		<extended_rewards><reward_item item_id="9"/></extended_rewards>
	</quest>
	<quest id="2" category="QUEST">
		<rewards exp="5"/>
		<rewards><selectable_reward_item item_id="8"/></rewards>
		<fighter_selectable_reward item_id="10"/>
	</quest>
</quests>"#;
        let path = std::env::temp_dir().join(format!("aion-data-rewards-{}.xml", std::process::id()));
        std::fs::write(&path, xml).unwrap();
        let quests = load_templates(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let (a, b) = (&quests[&1], &quests[&2]);
        assert_eq!(a.reward_list("fighter"), [10, 11]);
        assert!(a.reward_list("priest").is_empty());
        assert_eq!(a.reward_item_ids("fighter").collect::<Vec<_>>(), vec![10, 11, 7]);
        assert_eq!(b.reward_item_ids("fighter").collect::<Vec<_>>(), vec![8]);
        assert!(a.is_dark_blue() && !b.is_dark_blue());
    }

    /// The REWARD branch ends with its block: the next NPC's check is no part of it (3076's hand-in
    /// went to 278503, 109 quests were like that, 2027-01-01).
    #[test]
    fn reward_branches() {
        let branch = ") { return sendQuestEndDialog(env); } } else if (targetId == 278503) {";
        assert_eq!(&branch[branch_end(branch)..][..1], "}");
        assert!(!branch[..branch_end(branch)].contains("278503"));
        let single = ") return end(env); if (targetId == 5) {}";
        assert!(!single[..branch_end(single)].contains("targetId"));
        let nested = ") { if (targetId == 7) { a(); } else { b(); } c(); } d();";
        assert!(nested[..branch_end(nested)].ends_with("c(); "));
        assert!(encloses(") { if (a) { b(); } else if (", false) && !encloses(") { a(); } else if (", false));
        assert!(encloses(": if (a) { b(); } if (", true) && !encloses(": a(); } } else if (", true));
        // against the server's handlers: inside the giver's block, and named in the branch itself
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = crate::GameData::load(std::path::Path::new(&dir)).unwrap();
        let reward = |q| data.quests.get(q).unwrap().script.reward_npcs.clone();
        assert_eq!((reward(3076), reward(1422), reward(14045), reward(14023)), (vec![798155], vec![203912], vec![279023], vec![203965]));
        // (its branch asks for nobody)
        assert!(reward(1319).is_empty());
    }

    /// Against the server data: Adma's undead call each other, Theobomos' lone hunters don't.
    #[test]
    fn who_helps_whom() {
        let Some(dir) = std::env::var_os("AION_STATIC_DATA") else { return };
        let data = crate::GameData::load(std::path::Path::new(&dir)).unwrap();
        let tribe = |npc| data.quests.npc(npc).unwrap().tribe.as_str();
        let helps = |a, b| data.quests.helps(tribe(a), tribe(b));
        assert!(helps(214671, 214689) && helps(214718, 214690));
        assert!(!helps(214546, 214548) && !helps(214546, 214671));
        assert!(!data.quests.helps("", "AGGRESSIVESUPPORTMONSTER"));
    }

    #[test]
    fn max_steps() {
        assert_eq!(max_step("if (var == 5) x; if (var >= 2 && var < 5) qs.setQuestVarById(0, var + 1);"), Some(5));
        assert_eq!(max_step("if (var <= 4) defaultCloseDialog(env, 4, 5);"), Some(5));
        assert_eq!(max_step("if (var <= 6) y;"), Some(7));
        // no var checks: counts up without steps
        assert_eq!(max_step("qs.setQuestVarById(0, qs.getQuestVarById(0) + 1); qs.setQuestVar(2);"), None);
        // whole-var values (Ascension)
        assert_eq!(max_step("if (var == 54) changeQuestStep(env, 54, 55, false, -1)"), Some(55));
        assert_eq!(max_step("if (var == 1) qs.setQuestVar(160)"), None);
        // an inline check of var 0 (2288: the hand-in at 4, the kills move 3 -> 4); other vars don't count
        assert_eq!(max_step("if (qs.getQuestVarById(0) == 4) x; if (var == 3) qs.setQuestVarById(0, qs.getQuestVarById(0) + 1);"), Some(4));
        assert_eq!(max_step("if (var == 2) x; if (qs.getQuestVarById(1) == 9) y;"), Some(2));
    }

    #[test]
    fn handler_extraction() {
        let java = r#"
public class _1002RequestoftheElim extends AbstractQuestHandler {
	private final static int questId = 1002;
	private static final int MOB = 210677;
	public _1002RequestoftheElim() { super(questId); }
	public void register() {
		int[] npcs = { 203076, 730007 };
		qe.registerQuestNpc(MOB).addOnKillEvent(questId);
		qe.registerQuestItem(182200003, questId);
		qe.registerOnEnterZone(ZoneName.get("QUEST_1002_210010000"), questId);
		for (int npc : npcs) {
			qe.registerQuestNpc(npc).addOnTalkEvent(questId);
		}
	}
	public boolean onDialogEvent(final QuestEnv env) {
		if (targetId == 203076) {
			if (var == 0) return true;
		} else if (targetId == 730007) {
			if (var == 1 || var == 2) return true;
		}
	}
	public void onQuestCompletedEvent(QuestEnv env) {
		int[] quests = { 1100, 1001 };
		defaultOnQuestCompletedEvent(env, quests);
	}
	public void onLevelChangedEvent(Player player) {
		defaultOnLevelChangedEvent(player, 1001, 1005);
	}
	public boolean onEnterWorldEvent(QuestEnv env) {
		if (!player.getQuestStateList().hasQuest(questId))
			return QuestService.startQuest(env);
		return false;
	}
}"#;
        let dir = std::env::temp_dir().join(format!("aion-data-handlers-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("poeta")).unwrap();
        std::fs::write(dir.join("poeta/_1002.java"), java).unwrap();
        let mut quests = HashMap::from([(1002, QuestTemplate::new(1002))]);
        load_handlers(&dir, &mut quests).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let s = &quests[&1002].script;
        assert_eq!(s.kind, "java");
        assert_eq!(s.talk_npcs, vec![203076, 730007]);
        assert_eq!(s.kill_npcs, vec![210677]);
        assert_eq!(s.use_items, vec![182200003]);
        assert_eq!(s.zones, vec!["QUEST_1002_210010000".to_string()]);
        assert_eq!(s.npc_vars, vec![(203076, vec![0]), (730007, vec![1, 2])]);
        assert_eq!(s.pre_quests, vec![1100, 1001, 1005]);
        assert!(s.starts_on_enter);
    }

    /// The script of a handler with this body.
    fn handler(id: u32, body: &str) -> QuestScript {
        let dir = std::env::temp_dir().join(format!("aion-data-handler-{id}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("_{id}.java")), format!("public class _{id} {{\n\tpublic _{id}() {{ super({id}); }}\n{body}\n}}")).unwrap();
        let mut quests = HashMap::from([(id, QuestTemplate::new(id))]);
        load_handlers(&dir, &mut quests).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        quests.remove(&id).unwrap().script
    }

    /// `npc_ids[N]` is that one NPC (14047), not all of them.
    #[test]
    fn indexed_npcs() {
        let s = handler(
            91,
            r#"
	private final static int[] npc_ids = { 101, 102, 103 };
	public void register() {
		qe.registerQuestNpc(npc_ids[0]).addOnQuestStart(questId);
		for (int npc_id : npc_ids)
			qe.registerQuestNpc(npc_id).addOnTalkEvent(questId);
	}
	public boolean onDialogEvent(QuestEnv env) {
		if (qs.getStatus() == QuestStatus.START) {
			if (targetId == npc_ids[0]) {
				if (dialogActionId == SETPRO1)
					return defaultCloseDialog(env, 0, 1);
			} else if (targetId == npc_ids[1]) {
				switch (dialogActionId) {
					case SETPRO2:
						if (var == 1 && qs.getQuestVarById(4) == 10)
							return defaultCloseDialog(env, 1, 2);
				}
			}
		} else if (qs.getStatus() == QuestStatus.REWARD) {
			if (targetId == npc_ids[2])
				return sendQuestEndDialog(env);
		}
		return false;
	}"#,
        );
        assert_eq!(s.start_npcs, vec![101]);
        assert_eq!(s.talk_npcs, vec![101, 102, 103]);
        assert_eq!(s.npc_vars, vec![(101, vec![0]), (102, vec![1])]);
        assert_eq!(s.button_vars, vec![(101, 10000, vec![0]), (102, 10001, vec![1])]);
        assert_eq!(s.npc_actions, vec![(101, 10000), (102, 10001)]);
        assert_eq!(s.counter_npcs, vec![(102, 4, 10)]);
        assert_eq!(s.reward_npcs, vec![103]);
        let arrays = HashMap::from([("npcs".to_string(), vec![7, 8])]);
        let named = |t: &str| resolve(t, &HashMap::new(), &arrays, &HashMap::new());
        assert_eq!((named("npcs"), named("npcs[1]"), named("npcs[2]"), named("other[0]")), (vec![7, 8], vec![8], vec![], vec![]));
    }

    /// Whose kills each counter counts (14013).
    #[test]
    fn kills_by_counter() {
        let s = handler(
            94,
            r#"
	private final static int[] mob_ids = { 11, 12, 13, 14 };
	public void register() {
		for (int mob_id : mob_ids)
			qe.registerQuestNpc(mob_id).addOnKillEvent(questId);
	}
	public boolean onKillEvent(QuestEnv env) {
		int[] mobs = { 13, 14 };
		if (targetId == 11)
			return defaultOnKillEvent(env, 11, 0, 5, 1);
		else if (targetId == 13 || targetId == 14)
			return defaultOnKillEvent(env, mobs, 0, 7, 2);
		else if (var1 == 5 && var2 == 7)
			return defaultOnKillEvent(env, 12, 0, true, 3);
		return false;
	}"#,
        );
        assert_eq!(s.kill_npcs, vec![11, 12, 13, 14]);
        assert_eq!(s.kill_counters, vec![(1, 5), (2, 7)]);
        assert_eq!(s.counter_kills, vec![(1, vec![11]), (2, vec![13, 14])]);
        assert_eq!(s.last_kills, vec![(vec![12], None)]);
    }

    /// 24015: a button that sets the step whatever it was, and the last kill in a branch of its own.
    #[test]
    fn steps_set_back_by_a_talk() {
        let s = handler(
            95,
            r#"
	public void register() {
		qe.registerQuestNpc(101).addOnTalkEvent(questId);
		qe.registerQuestNpc(102).addOnTalkEvent(questId);
		qe.registerQuestNpc(700).addOnKillEvent(questId);
	}
	public boolean onKillEvent(QuestEnv env) {
		int var = qs.getQuestVarById(0);
		if (var >= 2 && var < 4) {
			qs.setQuestVarById(0, var + 1);
			return true;
		} else if (var == 4) {
			qs.setStatus(QuestStatus.REWARD);
			return true;
		} else if (var == 8) {
			qs.setStatus(QuestStatus.REWARD);
		}
		return false;
	}
	public boolean onDialogEvent(QuestEnv env) {
		switch (targetId) {
			case 101:
				switch (dialogActionId) {
					case SELECT1_1_1:
						qs.setQuestVarById(0, 1);
						return true;
				}
			case 102:
				switch (dialogActionId) {
					case SETPRO2:
						if (var == 1)
							qs.setQuestVar(2);
						qs.setQuestVarById(1, 3);
						qs.setQuestVarById(0, var + 1);
				}
		}
		return false;
	}"#,
        );
        assert_eq!(s.step_resets, vec![(101, 1)]);
        // (8 follows no known range: left as it was)
        assert_eq!(s.kill_vars, vec![(2, 4), (4, 5)]);
        assert_eq!(s.max_step, Some(8));
    }

    /// Only `checkType` 2 stops a gathering without the item.
    #[test]
    fn items_nodes_need() {
        let path = std::env::temp_dir().join(format!("aion-gather-{}.xml", std::process::id()));
        std::fs::write(
            &path,
            r#"<gatherable_templates><gatherable_template id="1" harvestSkill="30002" skillLevel="1" reqItem="50" checkType="2" eraseValue="3"/>
            <gatherable_template id="2" harvestSkill="30002" skillLevel="1" reqItem="51" checkType="1"/>
            <gatherable_template id="3" harvestSkill="30002" skillLevel="1"/></gatherable_templates>"#,
        )
        .unwrap();
        let loaded = load_gather_sources(&path);
        let _ = std::fs::remove_file(&path);
        let (_, _, limits, needs) = loaded.unwrap();
        assert_eq!(needs, HashMap::from([(1, (50, 3))]));
        assert_eq!((limits[&1].req_item, limits[&2].req_item, limits[&3].req_item), (50, 51, 0));
    }

    #[test]
    fn steps_by_entering_a_map() {
        let vars = |body: &str| enter_vars(&format!("\tpublic boolean onEnterWorldEvent(QuestEnv env) {{\n{body}\n\t}}\n"), |t| if t == "ENTER" { vec![5] } else { t.parse::<u32>().into_iter().collect() });
        // 24023, 24016, 30700
        assert_eq!(vars("if (player.getWorldId() == 320050000 && qs.getQuestVarById(0) == 2) { qs.setQuestVar(3); }"), vec![(320050000, 2)]);
        assert_eq!(
            vars("if (var >= 2 && player.getWorldId() != 32) { changeQuestStep(env, var, 1); } else if (var == 1 && player.getWorldId() == 32) { changeQuestStep(env, 1, 2); // 2\n }"),
            vec![(32, 1)]
        );
        assert_eq!(vars("if (qs.getQuestVarById(0) == 0 && player.getWorldId() == ENTER) changeQuestStep(env, 0, 1);"), vec![(5, 0)]);
        // the map checked inside, and the way back (20034)
        assert_eq!(vars("if (var == 2) { if (player.getWorldId() == 30) { x(); qs.setQuestVar(3); } } else if (var > 2) { if (player.getWorldId() != 30) qs.setQuestVar(2); }"), vec![(30, 2)]);
        // steps back (14047), no known step (20032), a check that is over (an earlier `if`), an "or"
        assert!(vars("if (player.getWorldId() != 31) { if (var >= 3 && var <= 6) { changeQuestStep(env, var, 2); } }").is_empty());
        assert!(vars("if (player.getWorldId() == 31) { if (var == 3) changeQuestStep(env, 3, 2); }").is_empty());
        assert!(vars("if (player.getWorldId() == 31) { qs.setQuestVar(4); }").is_empty());
        assert!(vars("if (player.getWorldId() == 31) x(); if (var == 2) qs.setQuestVar(3);").is_empty());
        assert!(vars("if (player.getWorldId() == 31 || var == 2) qs.setQuestVar(3);").is_empty());
        assert!(enter_vars("nothing here", |_| Vec::new()).is_empty());
    }

    /// With a private instance an NPC's button takes us in: there is no map to travel to.
    #[test]
    fn no_step_by_entering_a_private_instance() {
        let enter = "\tpublic boolean onEnterWorldEvent(QuestEnv env) {\n\t\tif (var == 2 && player.getWorldId() == 30)\n\t\t\tqs.setQuestVar(3);\n\t}\n";
        assert_eq!(handler(92, enter).enter_vars, vec![(30, 2)]);
        let private = format!("{enter}\tvoid go() {{\n\t\tInstanceService.getNextAvailableInstance(WorldMapType.UDAS_TEMPLE.getId(), player);\n\t}}\n");
        assert!(handler(93, &private).enter_vars.is_empty());
    }

    #[test]
    fn buttons_that_give_items() {
        let talk = BTreeSet::from([101, 102, 103]);
        let given = |code: &str| item_buttons(code, &talk, |t| t.parse::<u32>().into_iter().collect());
        // the older form of 14052 and 24052, the call inside the condition (servers before 2026-12-12)
        let old = "switch (targetId) { case 101: switch (env.getDialogActionId()) { case SETPRO3: if (var == 2) { \
                   if (player.getInventory().getItemCountByItemId(9) == 0) { if (!giveQuestItem(env, 9, 1)) return true; } return true; } \
                   case SELECT1_2: if (var == 0 && giveQuestItem(env, 8, 1)) return sendQuestDialog(env, 1097); } }";
        assert_eq!(given(old), vec![(101, 10002, 9, vec![2]), (101, 1097, 8, vec![0])]);
        // 24052: a check around it; the SETPRO1 gives nothing
        assert_eq!(
            given("if (targetId == 101) { switch (dialogActionId) { case QUEST_SELECT: if (var == 1) x(); case SELECT1_2: if (var == 0) { giveQuestItem(env, 9, 1); } return false; case SETPRO1: return defaultCloseDialog(env, 0, 1); } }"),
            vec![(101, 1097, 9, vec![0])]
        );
        // no check: the step it goes on from, not when the handler sets the var itself (1918)
        assert_eq!(given("case 102: if (env.getDialogActionId() == SETPRO3) { giveQuestItem(env, 9, 1); return defaultCloseDialog(env, 2, 3); }"), vec![(102, 10002, 9, vec![2])]);
        assert_eq!(given("case 102: case SETPRO1: giveQuestItem(env, 9, 1); qs.setQuestVar(1); return defaultCloseDialog(env, 1, 1, true, false);"), vec![(102, 10000, 9, vec![])]);
        // the next button's step isn't this one's (2004)
        assert_eq!(given("case 102: case SETPRO2: giveQuestItem(env, 9, 1); return x(); case SETPRO3: return defaultCloseDialog(env, 4, 5);"), vec![(102, 10001, 9, vec![])]);
        // `defaultCloseDialog` with an item to give: both forms; one that only takes an item
        assert_eq!(given("case 101: case SETPRO1: return defaultCloseDialog(env, 0, 1, 9, 1, 8, 1);"), vec![(101, 10000, 9, vec![0])]);
        assert_eq!(given("case 101: case SET_SUCCEED: return defaultCloseDialog(env, 3, 3, true, false, 9, 1, 8, 1);"), vec![(101, 10255, 9, vec![3])]);
        assert!(given("case 101: case SETPRO1: return defaultCloseDialog(env, 0, 1, 0, 0, 8, 1);").is_empty());
        assert!(given("case 101: case SETPRO1: return defaultCloseDialog(env, 0, 1, true, false);").is_empty());
        // shared cases: every NPC and button of them
        assert_eq!(
            given("case 101: // a\n case 102: switch (x) { case SETPRO1: case SETPRO2: if (var == 1 || var == 2) giveQuestItem(env, 9, 1); }"),
            vec![(101, 10000, 9, vec![1, 2]), (101, 10001, 9, vec![1, 2]), (102, 10000, 9, vec![1, 2]), (102, 10001, 9, vec![1, 2])]
        );
        // `getTargetId()`, and accepting is no button of ours
        assert_eq!(given("if (env.getTargetId() == 103) { if (dialogActionId == SETPRO1) giveQuestItem(env, 9, 1); }"), vec![(103, 10000, 9, vec![])]);
        assert!(given("case 101: case QUEST_ACCEPT_1: giveQuestItem(env, 9, 1);").is_empty());
        // commented out
        assert!(given("case 101: case SETPRO1: // giveQuestItem(env, 9, 1);\n return x();").is_empty());
    }

    /// One `npc_infos` per step; the last is `ReportToMany.getMaxStep()`.
    #[test]
    fn report_to_many_steps() {
        let xml = r#"<quest_scripts>
	<report_to_many id="1" start_npc_ids="11"><npc_infos npc_ids="12 13"/><npc_infos npc_ids="14"/><npc_infos npc_ids="12"/></report_to_many>
	<report_to id="2" start_npc_ids="11" end_npc_ids="12"/>
	<report_to_many id="3" start_npc_ids="11"><npc_infos npc_ids="11"/></report_to_many>
</quest_scripts>"#;
        let dir = std::env::temp_dir().join(format!("aion-data-scripts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.xml"), xml).unwrap();
        let mut quests: HashMap<u32, QuestTemplate> = (1..=3).map(|id| (id, QuestTemplate::new(id))).collect();
        load_scripts(&dir, &mut quests).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let s = |id| &quests[&id].script;
        assert_eq!(s(1).max_step, Some(2));
        assert_eq!(s(1).npc_vars, vec![(12, vec![0, 2]), (13, vec![0]), (14, vec![1])]);
        assert_eq!(s(1).talk_npcs, vec![11, 12, 13, 14]);
        assert_eq!((s(2).max_step, s(2).npc_vars.len()), (None, 0));
        assert_eq!((s(3).max_step, s(3).npc_vars.clone()), (Some(0), vec![(11, vec![0])]));
    }

    #[test]
    fn npc_size_and_attack() {
        let path = std::env::temp_dir().join(format!("aion-npcs-{}.xml", std::process::id()));
        std::fs::write(
            &path,
            r#"<npc_templates><npc_template npc_id="1"><stats maxHp="100" attack="250" matk="0"/><bound_radius front="0.6" side="1.728" upper="3"/></npc_template>
            <npc_template npc_id="2"><stats maxHp="100"/></npc_template></npc_templates>"#,
        )
        .unwrap();
        let npcs = load_npcs(&path);
        let _ = std::fs::remove_file(&path);
        let npcs = npcs.unwrap();
        assert_eq!((npcs[&1].bound, npcs[&1].attack, npcs[&1].matk, npcs[&1].max_hp), (1.728, Some(250), None, 100));
        assert_eq!((npcs[&2].bound, npcs[&2].attack), (0.25, None));
    }
}
