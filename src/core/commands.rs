//! The description shared by commands and their shortcuts.

use crate::bindings::Where;
use crate::settings::Hotkey;

#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub keywords: String,
    pub icon: String,
    pub default_key: Option<Hotkey>,
    pub place: Where,
}
