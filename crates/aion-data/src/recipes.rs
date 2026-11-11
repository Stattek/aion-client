//! Crafting: `recipe/recipe_templates.xml` (what a recipe makes from what, with which craft at
//! which skill level) and `quest_script_data/work_order.xml` (the repeatable orders a craft's
//! master hands out: accepting one gives its recipe and the special materials, the rest is
//! sold by the vendors next to the master; `WorkOrders` handler).
//!
//! Server (`CraftService`): a craft needs the recipe known, the skill at the recipe's
//! `skillpoint` or above, every component of one component set in the cube, and the craft's
//! tool (a static object: forge, loom, …) within 5 m. Below the skillpoint it can't start;
//! with 41 or more to spare it can't fail. The skill grows while it is at most 40 above the
//! recipe (`professions::gains`).

use std::collections::HashMap;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::motion::attr;
use crate::professions;
use crate::quests::QuestRace;
use crate::{read, DataError, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recipe {
    pub id: u32,
    /// The craft (`professions`), or 40009 morphing.
    pub skill: u16,
    /// The skill level it takes.
    pub skillpoint: u16,
    pub race: Option<QuestRace>,
    pub product: u32,
    /// How many of the product one craft gives.
    pub quantity: u32,
    /// Known as soon as the skill reaches `skillpoint` (`RecipeService.autoLearnRecipes`).
    pub autolearn: bool,
    /// Divine power one craft takes (morphing).
    pub dp: u32,
    /// Limited productions, or a reuse delay: recipes of rare things.
    pub limited: bool,
    /// The component sets `(item, count)`; one craft uses up one whole set (the first is the usual one).
    pub components: Vec<Vec<(u32, u32)>>,
}

impl Recipe {
    pub fn for_race(&self, race: QuestRace) -> bool {
        self.race.is_none_or(|r| r == race || r == QuestRace::All)
    }
}

/// A work order: the quest's master(s), the recipe and materials it hands out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkOrder {
    pub quest: u32,
    pub start_npcs: Vec<u32>,
    pub recipe: u32,
    pub given: Vec<(u32, u32)>,
}

#[derive(Debug, Default)]
pub struct RecipeData {
    pub recipes: HashMap<u32, Recipe>,
    /// Product item → recipes making it.
    pub by_product: HashMap<u32, Vec<u32>>,
    /// Quest id → work order.
    pub work_orders: HashMap<u32, WorkOrder>,
}

/// The static object a craft is done at (the same templates in both capitals and the housing
/// districts, `spawns/Statics`): oven, forges, workbench, alchemist's table, loom, construction bench.
pub fn tool(skill: u16) -> Option<u32> {
    Some(match skill {
        professions::COOKING => 150000009,
        professions::ARMORSMITHING => 150000010,
        professions::WEAPONSMITHING => 150000011,
        professions::HANDICRAFTING => 150000012,
        professions::ALCHEMY => 150000013,
        professions::TAILORING => 150000015,
        professions::CONSTRUCTION => 150000023,
        _ => return None,
    })
}

impl RecipeData {
    pub fn load(static_data: &Path) -> Result<Self> {
        let mut data = RecipeData::default();
        let path = static_data.join("recipe/recipe_templates.xml");
        let text = read(&path)?;
        let mut reader = Reader::from_str(&text);
        let err = |path: &Path, e: quick_xml::Error| DataError::Xml { path: path.into(), message: e.to_string() };
        let num = |e: &quick_xml::events::BytesStart, name: &[u8]| attr(e, name).and_then(|v| v.parse::<u32>().ok());
        let mut cur: Option<Recipe> = None;
        loop {
            match reader.read_event().map_err(|e| err(&path, e))? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                    b"recipe_template" => {
                        if let Some(r) = cur.take() {
                            data.add(r);
                        }
                        cur = Some(Recipe {
                            id: num(&e, b"id").unwrap_or(0),
                            skill: num(&e, b"skillid").unwrap_or(0) as u16,
                            skillpoint: num(&e, b"skillpoint").unwrap_or(0) as u16,
                            race: match attr(&e, b"race").as_deref() {
                                Some("ELYOS") => Some(QuestRace::Elyos),
                                Some("ASMODIANS") => Some(QuestRace::Asmodians),
                                _ => None,
                            },
                            product: num(&e, b"productid").unwrap_or(0),
                            quantity: num(&e, b"quantity").unwrap_or(1).max(1),
                            autolearn: num(&e, b"autolearn").is_some_and(|v| v != 0),
                            dp: num(&e, b"dp").unwrap_or(0),
                            limited: num(&e, b"max_production_count").is_some() || num(&e, b"craft_delay_id").is_some(),
                            components: Vec::new(),
                        });
                    }
                    b"components_data" => {
                        if let Some(r) = cur.as_mut() {
                            r.components.push(Vec::new());
                        }
                    }
                    b"component" => {
                        if let (Some(set), Some(item)) = (cur.as_mut().and_then(|r| r.components.last_mut()), num(&e, b"itemid")) {
                            set.push((item, num(&e, b"quantity").unwrap_or(1)));
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if let Some(r) = cur.take() {
            data.add(r);
        }

        let path = static_data.join("quest_script_data/work_order.xml");
        if path.is_file() {
            let text = read(&path)?;
            let mut reader = Reader::from_str(&text);
            let mut cur: Option<WorkOrder> = None;
            loop {
                match reader.read_event().map_err(|e| err(&path, e))? {
                    Event::Eof => break,
                    Event::Start(e) | Event::Empty(e) => match e.name().as_ref() {
                        b"work_order" => {
                            if let Some(w) = cur.take() {
                                data.work_orders.insert(w.quest, w);
                            }
                            cur = Some(WorkOrder {
                                quest: num(&e, b"id").unwrap_or(0),
                                start_npcs: attr(&e, b"start_npc_ids").map(|v| v.split_whitespace().filter_map(|s| s.parse().ok()).collect()).unwrap_or_default(),
                                recipe: num(&e, b"recipe_id").unwrap_or(0),
                                given: Vec::new(),
                            });
                        }
                        b"give_component" => {
                            if let (Some(w), Some(item)) = (cur.as_mut(), num(&e, b"item_id")) {
                                w.given.push((item, num(&e, b"count").unwrap_or(1)));
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            if let Some(w) = cur.take() {
                data.work_orders.insert(w.quest, w);
            }
        }
        Ok(data)
    }

    fn add(&mut self, r: Recipe) {
        self.by_product.entry(r.product).or_default().push(r.id);
        self.recipes.insert(r.id, r);
    }

    pub fn get(&self, id: u32) -> Option<&Recipe> {
        self.recipes.get(&id)
    }

    /// Recipes that make `item`.
    pub fn making(&self, item: u32) -> impl Iterator<Item = &Recipe> {
        self.by_product.get(&item).into_iter().flatten().filter_map(|id| self.recipes.get(id))
    }
}
