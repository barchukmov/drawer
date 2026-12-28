//! Collections: lists the user builds up over time, each in a folder of its
//! own: a `.jsonl` file with one entry a line, newest first, and beside it the
//! files of entries that need them, `<stem>.<what>`. The stem is the entry's id,
//! unless the feature says otherwise ([`Record::stem`]).
//!
//! A feature brings its entry type ([`Record`]) and its rules ([`Policy`]);
//! the rest is here:
//!
//! - `record`: what an entry is, and its id;
//! - `rows`: the list as text, and back;
//! - `files`: the entries' files, and how they go;
//! - `collection`: the list in memory, and changing it ([`Collection::edit`]);
//! - `change`: how a change went, and whether a window should read again;
//! - `worker`: a thread that owns a collection, so nobody waits for the disk;
//! - `owned`: the one worker of a feature's collection, and what it's asked;
//! - `request`: what a window, or any process, may ask of it.
//!
//! # The rules
//!
//! From `clipboard::store` and `dictation::store`, which are built on this. Kept
//! here for every collection:
//!
//! 1. **One damaged row stops everything.** Not JSON, not what the entry type
//!    writes, an id that isn't ours or is there twice, a blank line: the list
//!    isn't read, and isn't written either. (Both.)
//! 2. **Only a missing list is an empty one,** and only until one was seen. One
//!    that's gone since isn't written again from memory, which may be old.
//!    (Both. As in the clipboard, one that was there but damaged or in use
//!    counts as seen.) With [`Policy::BEGINS`] off, a missing one is never
//!    empty. (Saved items: what they were before may still be elsewhere.)
//! 3. **Every change starts from the list as it is on disk,** read with the list
//!    locked against other threads and processes, and is saved entirely or not
//!    at all. If not, memory is what's on disk again. (Both.)
//! 4. **Files go only after the list without their entry is saved,** and what
//!    the list on disk says then decides, not what we meant to save. (Both; the
//!    second half is dictation's.)
//! 5. **Only files of an entry that a change removed, or that a change wrote
//!    itself, are ever deleted.** Others in the folder are left alone, also if
//!    no entry has them: a list that's missing or cut short can't prove that
//!    they're abandoned. (Clipboard.)
//! 6. **`.gone`**: with [`Removal::SetAside`], files are renamed first. In use,
//!    their entry stays. After a crash or a failed save they come back if the
//!    list has them, or if there's no list to say; else they go. Without a list,
//!    one that can't come back stops the change. (Dictation.)
//! 7. **Committed files are never written over.** An entry's files change only
//!    by giving it a new id, or a new stem. (Clipboard; saved items.) Those with
//!    a stem that several entries have go with the last of them.
//! 8. **Without a known limit nothing is trimmed.** The first entry always
//!    stays, and so do kept ones, which don't count, and ones being worked on,
//!    which do. (Both; `keep` is an `Option` as in dictation.)
//! 9. **What a crash cut off is only looked for while no other store has the
//!    folder open** (`in-use.lock`, with [`Policy::RECOVERS`]), so another
//!    process's unfinished work isn't taken for it. (Dictation.)
//! 10. **Ids name files,** so only digits and hyphens. (Both. At most 40 of
//!     them, as in dictation; no build made longer ones.)
//!
//! New here: fields of a row that this build doesn't know are kept, as during
//! an update an older build may change the list of a newer one; and a list that
//! couldn't be read back is refused rather than saved.
//!
//! Left to a feature's policy: finding duplicates and the hash for it, the
//! images' share of the disk, importing, what's recovered after a crash
//! (adopting recordings, `Working` to `Failed`), and their wording.
//!
//! Nothing here logs what's in an entry, nor its id: only counts and outcomes.

#![allow(dead_code)] // some of it waits for the saved items to be moved over

mod change;
mod collection;
mod files;
mod owned;
mod record;
mod request;
mod rows;
mod worker;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use self::{
    change::{Change, Names, Outcome, Refusal},
    collection::{loose_id, read, to_text, Collection, Policy, Removal, Tx},
    owned::Owned,
    record::{is_id, Record},
    request::{About, Handles},
    worker::{Reply, Worker},
};
pub use crate::base::messages::Request;
