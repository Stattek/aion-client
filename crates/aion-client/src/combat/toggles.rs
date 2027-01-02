//! Toggles (`Kind::Toggle`): which ones are on, and when.
//!
//! Server (`EffectController.addEffect`): of those that don't show as an effect (`SkillTemplate::takes_toggle_slot`) one
//! is on at a time, two for Rangers and Aethertechs, whose mech is one of them; one more ends the oldest. So the one on goes off
//! first, and the other goes on once there is room. The mantras are counted by themselves. Those that do show
//! (Kinetic Battery, the thrusters, Power Sprint) have no such limit, but the server ends them after a time of their
//! own (`toggle_timer`, 10 to 90 s), and their cooldown runs from the cast.
//!
//! Most cost nothing once they are on; the others take mana every few seconds (`SkillTemplate::upkeep`).

use std::time::{Duration, Instant};

use aion_data::SkillTemplate;

use super::{Choice, Kind, SkillBook, SkillTarget, BUFF_PAUSE};

/// `AbnormalState.HIDE`: a cast would show us.
const HIDE: u64 = 1 << 29;
/// Not walking for this long: the walk is over, not just between two stretches.
const WALK_OVER: Duration = Duration::from_secs(3);
/// A fight this long ago is over: what it was on for goes off.
const FIGHT_OVER: Duration = Duration::from_secs(5);
/// The same for Stable Stance: the next fight is often near, and it has a cooldown of 10 s.
const STANCE_OVER: Duration = Duration::from_secs(20);
/// Kinetic Bulwark (every 5 min) from this HP percent down, or against a tough one.
const BULWARK_BELOW: u32 = 75;
/// Below this HP percent the target of a plain fight won't last long enough for Stability Thrusters.
const NEARLY_DEAD: u32 = 30;

/// The situation as far as toggles go.
#[derive(Debug, Clone, Copy)]
pub struct Moment<'a> {
    /// Our toggles that are on, by skill (`World.toggles`), and the skills whose effects are on us.
    pub toggles: &'a [u16],
    pub on_me: &'a [u16],
    /// Our `AbnormalState` bits.
    pub abnormals: u64,
    pub mp: u32,
    pub mp_percent: u32,
    pub hp_percent: u32,
    pub fight: bool,
    /// Since the last sign of a fight.
    pub calm: Duration,
    pub hit_lately: bool,
    pub tough: bool,
    /// The target's HP percent.
    pub target_hp: u32,
    pub in_party: bool,
    /// In a party, and the one to hold the monsters.
    pub tanking: bool,
    /// What is left of our walk (m), 0 when we stand.
    pub walk: f32,
    /// Since we last walked.
    pub still: Duration,
    /// Sitting: nothing goes on.
    pub resting: bool,
}

/// When a toggle is on.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Rule {
    /// Costs nothing: always. `calm`: turned on between fights only, its animation takes a while.
    Always { calm: bool },
    Tanking,
    NotTanking,
    Party,
    Alone,
    /// In fights, from so much mana (percent) on, until there is less than the second.
    Fight { why: Why, from: u32, until: u32, over: Duration },
    /// On walks with so many metres left, by mana in the same way.
    Walk { metres: f32, from: u32, until: u32 },
}

/// What a fight must be like for a toggle to go on.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Why {
    Any,
    /// It won't be over in a moment.
    Lasting,
    /// Something hits us: it keeps damage off.
    Hit,
    /// … and that is serious.
    Pressed,
}

/// The rule for a toggle, by its group. `have`: whether we have the one of that group too. `None`: never.
fn rule(group: &str, have: &dyn Fn(&str) -> bool) -> Option<Rule> {
    use Rule::*;
    let fight = |why, over| Fight { why, from: 40, until: 25, over };
    Some(match group {
        // Slaughter, Defense Preparation (+300 % hate)
        "FI_BLADEMODE" => if have("FI_DEFENSEMODE") { NotTanking } else { Always { calm: false } },
        "FI_DEFENSEMODE" => Tanking,
        // Breath of Nature (HP, mana, 1,000 more HP), Sharpen Arrows: a Ranger may have both on, and neither costs anything more
        "RA_BREATHOFNATURE" | "RA_TRACKERMIND" => Always { calm: true },
        // Sprinting: 3 % of our mana every 6 s (until 35 %: casters sit down below 30)
        "AS_GALEMOVE" => Walk { metres: 60.0, from: 60, until: 35 },
        // Mobility Thrusters: 10 s every 40, and 1,000 less defence; Power Sprint: 15 s every 90
        "RI_SPEEDOVERDRIVE" | "PR_SPRINT" => Walk { metres: 100.0, from: 80, until: 50 },
        // Kinetic Battery: 30 % of each hit, half of that from our mana
        "RI_EATHIUMSHIELD" => fight(Why::Hit, FIGHT_OVER),
        // Kinetic Bulwark: half of each hit, a tenth of that from our mana; it ends the Battery
        "RI_EATHIUMWALL" => fight(Why::Pressed, FIGHT_OVER),
        // Stability Thrusters: +500 magic boost for 4 % of our mana every 4 s
        "RI_POWEROVERDRIVE" => fight(Why::Lasting, FIGHT_OVER),
        // Stable Stance: 1 % of our mana every 5 s, all of it in 8 min
        "GU_RAPIDSTANCE" => fight(Why::Any, STANCE_OVER),
        // Benevolence, Sacrificial Power (less healing)
        "PR_HEALERSHAND" => if have("PR_OFFENSIVEMODE") { Party } else { Always { calm: false } },
        "PR_OFFENSIVEMODE" => Alone,
        // Exultation, Impassion
        "BA_PLAYINGSTYLESCHANGEA" => if have("BA_PLAYINGSTYLESCHANGEB") { Party } else { Always { calm: true } },
        "BA_PLAYINGSTYLESCHANGEB" => if have("BA_PLAYINGSTYLESCHANGEA") { Alone } else { Always { calm: true } },
        // (Stubborn Spirit, Barricade of Steel: any cast of ours ends them, `StanceObserver`; none that we don't know)
        _ => return None,
    })
}

impl Rule {
    /// Whether one that is on stays on.
    fn keeps(self, m: &Moment) -> bool {
        match self {
            Rule::Always { .. } => true,
            Rule::Tanking => m.tanking,
            Rule::NotTanking => !m.tanking,
            Rule::Party => m.in_party,
            Rule::Alone => !m.in_party,
            Rule::Fight { until, over, .. } => m.mp_percent >= until && (m.fight || m.calm < over),
            Rule::Walk { until, .. } => m.mp_percent >= until && !m.fight && !m.resting && m.still < WALK_OVER,
        }
    }

    /// Whether one that is off goes on.
    fn starts(self, m: &Moment) -> bool {
        // (on a walk only what is for it)
        if m.resting || !self.keeps(m) || (m.walk > 0.0 && !matches!(self, Rule::Walk { .. })) {
            return false;
        }
        match self {
            Rule::Always { calm } => !calm || !m.fight,
            Rule::Tanking | Rule::NotTanking | Rule::Party | Rule::Alone => true,
            Rule::Fight { why, from, .. } => {
                let why = match why {
                    Why::Any => true,
                    Why::Lasting => m.tough || m.target_hp >= NEARLY_DEAD,
                    Why::Hit => m.hit_lately,
                    Why::Pressed => m.hit_lately && (m.tough || m.hp_percent < BULWARK_BELOW),
                };
                m.fight && why && m.mp_percent >= from
            }
            Rule::Walk { metres, from, .. } => m.walk >= metres && m.mp_percent >= from,
        }
    }
}

/// How many that take a slot may be on at once, by the class the toggle is of (`EffectController.addEffect`).
fn slots(t: &SkillTemplate) -> usize {
    if t.group.starts_with("RA_") || t.group.starts_with("RI_") { 2 } else { 1 }
}

impl SkillBook {
    fn toggle_rule(&self, t: &SkillTemplate) -> Option<Rule> {
        rule(&t.group, &|group| self.of_kind(Kind::Toggle).any(|o| o.group == group))
    }

    /// A toggle to turn on now. Never one that is on already, in whatever rank. `held_back`: not that one for now.
    pub fn toggle_choice(&self, m: &Moment, held_back: &dyn Fn(u16) -> bool) -> Option<Choice> {
        let now = Instant::now();
        if self.busy() || now < self.unable_until || now < self.quiet_until || m.abnormals & HIDE != 0 {
            return None;
        }
        // (in a fight with an attack in between, like the buffs)
        if m.fight && self.buff_sent.is_some_and(|at| now.duration_since(at) < BUFF_PAUSE) {
            return None;
        }
        let on: Vec<&SkillTemplate> = m.toggles.iter().filter_map(|id| self.data.skills.get(*id)).collect();
        let taken = on.iter().filter(|o| o.takes_toggle_slot()).count();
        // (another shield on us that is stronger: the server refuses it without a word)
        let beaten = |t: &SkillTemplate| m.on_me.iter().filter_map(|id| self.data.skills.get(*id)).chain(on.iter().copied()).any(|o| t.beaten_by(o));
        let t = self
            .of_kind(Kind::Toggle)
            .filter(|t| !on.iter().any(|o| o.group == t.group) && (!t.takes_toggle_slot() || taken < slots(t)))
            .filter(|t| self.toggle_rule(t).is_some_and(|r| r.starts(m)) && !held_back(t.id) && !beaten(t))
            .filter(|t| self.ready(t, now) && self.mech_ok(t) && t.works_in(m.abnormals) && t.mp_cost <= m.mp)
            .max_by_key(|t| (t.cooldown, t.id))?;
        Some(self.choice_of(t, SkillTarget::Me, 0.0))
    }

    /// Those of our toggles that are to go off now: their time is over, or we have a better rank.
    pub fn toggles_over(&self, m: &Moment) -> Vec<&SkillTemplate> {
        let better = |t: &SkillTemplate| !m.fight && self.of_kind(Kind::Toggle).any(|k| k.group == t.group && k.id != t.id);
        let on = m.toggles.iter().filter_map(|id| self.data.skills.get(*id));
        on.filter(|t| self.toggle_rule(t).is_some_and(|r| !r.keeps(m)) || (self.toggle_rule(t).is_some() && better(t))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::book;
    use super::super::*;
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    /// Standing about, all well.
    fn idle() -> Moment<'static> {
        Moment {
            toggles: &[],
            on_me: &[],
            abnormals: 0,
            mp: 10_000,
            mp_percent: 100,
            hp_percent: 100,
            fight: false,
            calm: MIN,
            hit_lately: false,
            tough: false,
            target_hp: 100,
            in_party: false,
            tanking: false,
            walk: 0.0,
            still: MIN,
            resting: false,
        }
    }

    fn fighting() -> Moment<'static> {
        Moment { fight: true, calm: Duration::ZERO, ..idle() }
    }

    fn walking(metres: f32) -> Moment<'static> {
        Moment { walk: metres, still: Duration::ZERO, ..idle() }
    }

    fn on(b: &SkillBook, m: &Moment) -> Option<String> {
        b.toggle_choice(m, &|_| false).map(|c| c.name.trim().to_string())
    }

    fn id(b: &SkillBook, name: &str) -> u16 {
        b.of_kind(Kind::Toggle).find(|t| t.name.trim() == name).unwrap_or_else(|| panic!("no {name}")).id
    }

    fn off(b: &SkillBook, m: &Moment) -> Vec<String> {
        b.toggles_over(m).iter().map(|t| t.name.trim().to_string()).collect()
    }

    #[test]
    fn gladiators() {
        let Some(b) = book(1, "GREATSWORD", OffHand::Empty, &["Slaughter", "Defense Preparation"]) else { return };
        assert_eq!(on(&b, &idle()).as_deref(), Some("Slaughter"));
        let party = Moment { in_party: true, ..idle() };
        assert_eq!(on(&b, &party).as_deref(), Some("Slaughter"), "another one tanks");
        let tank = Moment { tanking: true, ..party };
        assert_eq!(on(&b, &tank).as_deref(), Some("Defense Preparation"));
        // one at a time: off first, then the other
        let slaughter = [id(&b, "Slaughter")];
        let both = Moment { toggles: &slaughter, ..tank };
        assert_eq!((on(&b, &both), off(&b, &both)), (None, vec!["Slaughter".to_string()]));
        let defence = [id(&b, "Defense Preparation")];
        assert_eq!(off(&b, &Moment { toggles: &defence, ..idle() }), ["Defense Preparation"], "never outside a party");
        assert!(off(&b, &Moment { toggles: &slaughter, ..idle() }).is_empty() && on(&b, &Moment { toggles: &slaughter, ..idle() }).is_none());
        // too young for the other one
        let b = book(1, "GREATSWORD", OffHand::Empty, &["Slaughter"]).unwrap();
        assert_eq!(on(&b, &tank).as_deref(), Some("Slaughter"));
    }

    #[test]
    fn rangers_have_two() {
        let Some(b) = book(5, "BOW", OffHand::Empty, &["Breath of Nature", "Sharpen Arrows"]) else { return };
        assert!(on(&b, &fighting()).is_none() && on(&b, &walking(200.0)).is_none() && on(&b, &Moment { resting: true, ..idle() }).is_none());
        let breath = [id(&b, "Breath of Nature")];
        let arrows = [id(&b, "Sharpen Arrows")];
        assert_eq!(on(&b, &Moment { toggles: &breath, ..idle() }).as_deref(), Some("Sharpen Arrows"));
        assert_eq!(on(&b, &Moment { toggles: &arrows, ..idle() }).as_deref(), Some("Breath of Nature"));
        let two = [breath[0], arrows[0]];
        assert!(on(&b, &Moment { toggles: &two, ..idle() }).is_none() && off(&b, &Moment { toggles: &two, ..fighting() }).is_empty());
        // an old rank: off, once the fight is over
        let old = [841];
        assert!(on(&b, &Moment { toggles: &old, ..idle() }).as_deref() != Some("Breath of Nature"));
        assert_eq!(off(&b, &Moment { toggles: &old, ..idle() }), ["Breath of Nature"]);
        assert!(off(&b, &Moment { toggles: &old, ..fighting() }).is_empty());
    }

    #[test]
    fn sprinting_on_long_walks() {
        let Some(b) = book(4, "DAGGER", OffHand::Weapon, &["Sprinting"]) else { return };
        assert_eq!(on(&b, &walking(100.0)).as_deref(), Some("Sprinting"));
        assert!(on(&b, &walking(30.0)).is_none() && on(&b, &idle()).is_none());
        assert!(on(&b, &Moment { mp_percent: 59, ..walking(100.0) }).is_none());
        assert!(on(&b, &Moment { abnormals: HIDE, ..walking(100.0) }).is_none());
        assert!(b.toggle_choice(&walking(100.0), &|_| true).is_none(), "held back");
        let it = [id(&b, "Sprinting")];
        let goes_off = |m: Moment| !off(&b, &Moment { toggles: &it, ..m }).is_empty();
        assert!(!goes_off(walking(10.0)) && !goes_off(Moment { mp_percent: 40, ..walking(10.0) }));
        assert!(!goes_off(Moment { still: Duration::from_secs(1), ..idle() }), "the next stretch may follow");
        assert!(goes_off(idle()) && goes_off(Moment { mp_percent: 29, ..walking(100.0) }));
        assert!(goes_off(Moment { fight: true, ..walking(100.0) }) && goes_off(Moment { resting: true, ..walking(0.0) }));
    }

    #[test]
    fn short_sprints() {
        let Some(b) = book(10, "MACE", OffHand::Shield, &["Power Sprint"]) else { return };
        assert_eq!(on(&b, &walking(150.0)).as_deref(), Some("Power Sprint"));
        assert!(on(&b, &walking(80.0)).is_none() && on(&b, &Moment { mp_percent: 70, ..walking(150.0) }).is_none());
        let b = book(13, "KEYBLADE", OffHand::Empty, &["Mobility Thrusters"]).unwrap();
        assert_eq!(on(&b, &walking(150.0)).as_deref(), Some("Mobility Thrusters"));
        assert!(on(&b, &fighting()).is_none());
    }

    #[test]
    fn aethertechs() {
        let Some(mut b) = book(13, "KEYBLADE", OffHand::Empty, &["Embark", "Kinetic Battery", "Kinetic Bulwark", "Stability Thrusters"]) else { return };
        // (the mech is no toggle of this kind, takes one of two slots, and never goes off here)
        let mech = [2778];
        let fight = Moment { toggles: &mech, ..fighting() };
        assert!(b.data.skills.get(2778).unwrap().takes_toggle_slot() && off(&b, &Moment { toggles: &mech, ..idle() }).is_empty());
        assert_eq!(on(&b, &fight).as_deref(), Some("Stability Thrusters"));
        assert!(on(&b, &Moment { target_hp: 20, ..fight }).is_none() && on(&b, &Moment { toggles: &mech, ..idle() }).is_none());
        let hurt = Moment { hit_lately: true, hp_percent: 60, ..fight };
        assert_eq!(on(&b, &hurt).as_deref(), Some("Kinetic Bulwark"));
        let thrusters = id(&b, "Stability Thrusters");
        let bulwark = [2778, thrusters, id(&b, "Kinetic Bulwark")];
        assert!(on(&b, &Moment { toggles: &bulwark, ..hurt }).is_none(), "no Battery under it");
        let two = [2778, thrusters];
        let hit = Moment { toggles: &two, hit_lately: true, ..fighting() };
        assert_eq!(on(&b, &hit).as_deref(), Some("Kinetic Battery"));
        assert!(on(&b, &Moment { mp_percent: 39, ..hit }).is_none() && on(&b, &Moment { hit_lately: false, ..hit }).is_none());
        // off: low on mana, or the fight is over
        let battery = [2778, id(&b, "Kinetic Battery")];
        let has = Moment { toggles: &battery, ..fighting() };
        assert!(off(&b, &Moment { mp_percent: 30, ..has }).is_empty() && off(&b, &Moment { fight: false, calm: Duration::from_secs(2), ..has }).is_empty());
        assert_eq!(off(&b, &Moment { mp_percent: 24, ..has }), ["Kinetic Battery"]);
        assert_eq!(off(&b, &Moment { fight: false, calm: MIN, ..has }), ["Kinetic Battery"]);
        // a stronger shield on us: Bullet Resistance
        let shield = [2710];
        assert!(on(&b, &Moment { on_me: &shield, ..hit }).is_none());
        b.set_riding(false);
        assert!(on(&b, &fight).is_none(), "out of the mech");
    }

    #[test]
    fn stable_stance_in_fights() {
        let Some(b) = book(14, "GUN", OffHand::Weapon, &["Stable Stance"]) else { return };
        assert_eq!(on(&b, &fighting()).as_deref(), Some("Stable Stance"));
        assert!(on(&b, &idle()).is_none() && on(&b, &Moment { mp_percent: 30, ..fighting() }).is_none());
        let it = [id(&b, "Stable Stance")];
        assert!(off(&b, &Moment { toggles: &it, calm: Duration::from_secs(10), ..idle() }).is_empty());
        assert_eq!(off(&b, &Moment { toggles: &it, ..idle() }), ["Stable Stance"]);
    }

    #[test]
    fn healers_in_a_party_and_alone() {
        for (class, weapon, hand, party, alone) in [(10, "MACE", OffHand::Shield, "Benevolence", "Sacrificial Power"), (16, "HARP", OffHand::Empty, "Exultation", "Impassion")] {
            let Some(b) = book(class, weapon, hand, &[party, alone]) else { return };
            let group = Moment { in_party: true, ..idle() };
            assert_eq!((on(&b, &group).as_deref(), on(&b, &idle()).as_deref()), (Some(party), Some(alone)));
            let it = [id(&b, alone)];
            let joined = Moment { toggles: &it, ..group };
            assert_eq!((on(&b, &joined), off(&b, &joined)), (None, vec![alone.to_string()]), "one at a time");
            let b = book(class, weapon, hand, &[party]).unwrap();
            assert_eq!(on(&b, &idle()).as_deref(), Some(party), "the only one");
        }
        // less healing: not in a party
        let b = book(10, "MACE", OffHand::Shield, &["Sacrificial Power"]).unwrap();
        assert!(on(&b, &Moment { in_party: true, ..idle() }).is_none());
    }

    #[test]
    fn stances_are_left_alone() {
        let Some(b) = book(2, "SWORD", OffHand::Shield, &["Stubborn Spirit", "Barricade of Steel"]) else { return };
        assert!(on(&b, &idle()).is_none() && on(&b, &Moment { hit_lately: true, tough: true, ..fighting() }).is_none());
    }
}
