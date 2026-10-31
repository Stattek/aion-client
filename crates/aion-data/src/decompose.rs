//! `decomposable_items/decomposable_items.xml`: items that open into others (bundles, sacks).
//! Using one (CM_USE_ITEM) gives random contents, or for a `selectable` one shows the choices
//! (SM_SHOW_DECOMPOSABLE, the rows the server filtered for the player) to pick from with
//! CM_SELECT_DECOMPOSABLE.

use std::collections::HashMap;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use crate::motion::attr;
use crate::{read, DataError, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decomposable {
    /// The player picks one item instead of a random roll.
    pub selectable: bool,
    /// Every item it can give (for any class or race).
    pub items: Vec<u32>,
}

#[derive(Debug, Default)]
pub struct DecomposableData {
    pub items: HashMap<u32, Decomposable>,
}

impl DecomposableData {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read(path)?;
        let mut reader = Reader::from_str(&text);
        let mut data = DecomposableData::default();
        let mut cur: Option<(u32, Decomposable)> = None;
        loop {
            match reader.read_event().map_err(|e| DataError::Xml { path: path.into(), message: e.to_string() })? {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"decomposable" => {
                    if let Some((id, d)) = cur.take() {
                        data.items.insert(id, d);
                    }
                    cur = attr(&e, b"item_id")
                        .and_then(|v| v.parse().ok())
                        .map(|id| (id, Decomposable { selectable: attr(&e, b"selectable").as_deref() == Some("true"), items: Vec::new() }));
                }
                Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"item" => {
                    if let (Some((_, d)), Some(id)) = (cur.as_mut(), attr(&e, b"id").and_then(|v| v.parse().ok())) {
                        if !d.items.contains(&id) {
                            d.items.push(id);
                        }
                    }
                }
                Event::End(e) if e.name().as_ref() == b"decomposable" => {
                    if let Some((id, d)) = cur.take() {
                        data.items.insert(id, d);
                    }
                }
                _ => {}
            }
        }
        Ok(data)
    }

    pub fn get(&self, item_id: u32) -> Option<&Decomposable> {
        self.items.get(&item_id)
    }
}
