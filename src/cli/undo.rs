//! `kru undo`.

use anyhow::Result;
use kru::{Error, Store};

use super::json;

pub fn run(store: &mut Store, as_json: bool) -> Result<()> {
    let undone = store.undo(None).map_err(|err| match err {
        Error::UndoLocked => anyhow::anyhow!(
            "the last change was in a private bucket; undo it with `kru undo --unlock`"
        ),
        err => err.into(),
    })?;
    if as_json {
        json::print(serde_json::json!({ "undone": undone }));
    } else {
        println!("Undid: {undone}");
    }
    Ok(())
}
