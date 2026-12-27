//! A captured or saved item, independent of its collection.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Content {
    pub body: Body,
    pub origin: Origin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Body {
    Text { text: String, html: Option<Vec<u8>>, rtf: Option<Vec<u8>> },
    Files(Vec<PathBuf>),
    Image(ImageRef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef(pub PathBuf);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    App(String),
    Screen,
    Dictation,
    Cleaned,
    Unknown,
}
