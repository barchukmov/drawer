# Drawer systems review

*Written before the rewrite (`REWRITE-PLAN.md`): files and windows named below may be gone. There is one History now.*

Static review of the working tree over `46f794b`, including untracked modules. The examples below describe code paths, with proposed APIs and behavior called out separately. No runtime measurements or live Windows tests were performed.

**Drawer shares the machinery more consistently than it shares the decisions.** Search already fans out to sources. Both history windows use the same frame. Cleanup already has one routing rule. Yet callers still decide which results count, what editing a nickname means, how to keep a selection, and how to run the model. Those decisions are the best places to put small APIs.

## What belongs together

| Question a caller has | Existing foundation | Proposed owner and result |
| --- | --- | --- |
| What can I find or pick? | [Source](src/spotlight/source.rs), [engine](src/spotlight/engine.rs) | A search session returns eligible rows, source errors and whether Enter can commit now. |
| Can I refer to this again? | [Saved](src/spotlight/bias.rs), [bindings](src/bindings.rs) | A catalog resolves a reference through its source or reports why it cannot. |
| Which row stays selected? | [Shared window layout](src/spotlight/chrome.rs) and two history windows | A list cursor returns the selected key and visible index, or no selection. |
| What does this name point to? | [Bias](src/spotlight/bias.rs) | Nickname edits return the updated mapping or a conflict naming its current owner. |
| Can I clean this text? | [Cleanup](src/cleanup.rs) | A worker returns changed text, unchanged, or a safe failure. The caller retains the original. |
| Where should the result go? | [Jobs](src/jobs.rs), [clipboard](src/clipboard/mod.rs), [dictation](src/dictation/session.rs) | The invoking workflow owns copy, replace, persistence and fallback. |

Use a shared operation when two callers need the same guarantee. Use a feature adapter when one system must translate another system's data. A clipboard entry has a storage lifetime, a search hit has a query lifetime, and text can pass between operations without either lifetime.

## 1. Nickname edits already mean different things

[Settings](src/settings_ui/search.rs#L119) normalizes spaces, checks conflicts and renames in place. [Saved items](src/settings_ui/texts.rs#L373) imports that validation from another screen. [Search](src/spotlight/bar.rs#L627) preloads the first nickname, then [commits](src/spotlight/bar.rs#L712) through [set_nick](src/spotlight/bias.rs#L230), which replaces the owner of the submitted spelling.

Suppose an app has nicknames `edit` and `write`. Changing `edit` to `draft` in the bar leaves `edit` in place. If another app owned `draft`, it loses that nickname. Clearing the field removes both original names. Settings rejects the conflict and preserves the icon on a rename. This is the first fix I would ship.

**Proposed contract.** Move normalization and validation into the bias mutation itself. Expose add, rename one, and remove one. Rename takes the original nickname and expected target, preserves icon and order, and reports a stale edit if the mapping changed. Reject a taken name consistently, with an explicit move action if reassignment is desired. Keep query restoration, chips and focus in their screens. An empty edit should never silently clear every nickname.

Test the same edits through all three entry points, including different casing, repeated spaces, two aliases on one target, and a competing edit while the field is open.

## 2. Search needs a simpler consumer API

[Sources](src/spotlight/sources/mod.rs) already own discovery and activation. [Pinned](src/spotlight/sources/pinned.rs) brings back cached answers through their original sources. [Ranking](src/spotlight/rank.rs#L52) prefers fresh copies. Preserve this. The repetitive part is above the engine.

- [Bar](src/spotlight/bar.rs#L329) and [picker](src/settings_ui/picker.rs#L135) both assemble answers, reason about provisional rows and decide when a pending Enter is safe. The bar opens an item. The picker returns a reference.
- [Picker best](src/settings_ui/picker.rs#L93) calls [merge](src/spotlight/engine.rs#L205), which truncates before the picker removes disallowed or unresolvable hits. With a display limit of two, two disallowed hits can hide a valid third hit already returned by another source.
- [Recording a shortcut](src/spotlight/bar.rs#L653) rebuilds the source list and resolves on the UI path. [Everything resolve](src/spotlight/sources/everything.rs#L686) reads filesystem metadata. The picker already does this off the UI thread.

**Proposed contract.** Build a catalog from a settings snapshot. Give it source lookup, reference construction and worker-side resolution. Let a session accept a query, display limit and eligibility rule. Emit updates with query generation, visible rows, partial errors and readiness. Cancel superseded work and discard late updates. The UI still decides what Enter does and whether to retain the previous display while waiting.

Apply cheap exclusions before the final cut. Walk ranked candidates on a worker until enough eligible results are found or the returned candidates run out. Cache resolution within the query. Sources also receive a limit, so a complete filtered search may need a larger candidate budget or source-side filtering. Test the hidden third hit, a slow missing file, one failing source, and Enter during a query change.

### Keep source knowledge near the source

[Bar commands](src/spotlight/bar.rs#L583) mix ranking edits, file conversion, URL copying and shortcut recording. [URL extraction](src/spotlight/links.rs#L14) recognizes four source representations. [Early Enter](src/spotlight/engine.rs#L189) and [ranking](src/spotlight/rank.rs#L46) each enumerate launchable sources. Adding a source can require editing all of them.

Start with one vertical change. Have the source adapter offer a Copy URL operation when applicable. Use the same offer for the menu and keyboard dispatch. Resolve expensive content on demand. A saved URL must still go through `CopySaved` to avoid recording secrets in history. Returning a bare URL to a generic clipboard writer would lose that guarantee. Keep URL parsing shared and delivery policy with the adapter. Separately, give ranking and early Enter a shared classification for named targets while preserving special pattern matches.

Avoid a growing set of optional fields on [Item](src/spotlight/item.rs). Keep source-specific payloads behind their adapters. A new source that only supports opening should need registration, a result representation and activation. It should have no obligation to implement nicknames, conversion or clipboard behavior.

## 3. Clean up is an operation on text

[Selection and OCR](src/jobs.rs#L178) share one cleanup wrapper. [Dictation](src/dictation/session.rs#L548) implements another. Both choose a backend using the same rule, check local readiness, start the server if necessary, run inference and validate output. [Clipboard image reading](src/clipboard/mod.rs#L155) already releases the store worker before invoking OCR, but always requests raw text.

**Proposed contract.** Run `cleanup::run(&str, &Settings, progress) -> Result<Change, CleanError>` on a worker. Let `Change` be `Unchanged` or `Changed(String)`. Centralize routing, local startup, empty-output rejection, redaction and timing. Keep the tray message pump and the dictation worker outside this function. Progress reports stages so each surface can render its own wording.

| Input | Acquire text | Success | Cleanup failure |
| --- | --- | --- | --- |
| Selection today | Copy from captured target | Recheck target before paste, skip unchanged, then copy changed text | Leave selection alone |
| Screen OCR today | Recognize PNG | Copy recognized or cleaned text | Try copying raw text and report whether that worked |
| Dictation today | Transcribe audio | Preserve raw before cleanup, retain cleaned version | Keep raw and record failure |
| Clipboard text proposed | Read full text by entry ID on store worker | Copy cleaned plain text, preserve original entry | Leave clipboard alone and show error |
| Clipboard image proposed | Read PNG, reuse OCR | Offer Read text and Read and clean up | Follow OCR fallback |

The first extension should be an explicit **Copy cleaned text** command. Read the full payload, never a preview. Release storage before inference. Respect existing local/cloud settings and make remote processing visible before use. Never automatically process clipboard history or saved secrets. Test unavailable entries, empty model output, unchanged text, lost paste target, and successful cleanup followed by a failed copy.

## 4. Share selection behavior across lists

Compare [Clipboard](src/clipboard/window.rs#L170) with [Dictation](src/dictation/window.rs#L208). Both remember an ID, rebuild visible indices, keep the ID if present, otherwise clamp the previous position, then scroll. Extract a pure cursor over visible keys with `reconcile` and `select`. Return an optional index for the window to reveal. Test insert above, reorder, delete last, filter to empty and restore.

Clipboard still chooses the newest entry on open even when pins appear above it. Dictation still stops playback when an entry disappears. Search and the picker follow the best result until the user moves. Reuse that second policy only where needed. Keep filtering, playback, drag, previews and GPUI state out of the cursor.

## 5. Separate saved content from search identity

[SavedText](src/saved_texts.rs#L27) can hold formatted text, files and images. [Its source](src/spotlight/sources/texts.rs) imports a clipboard window title helper and knows attachment paths. [Settings](src/settings_ui/texts.rs#L33) coordinates updates to separate bias data because [the name is the ID](src/saved_texts.rs#L134). Renaming can succeed in one store and fail in the other.

Keep **Save** as the explicit bridge. The saved collection owns a durable copy and can provide a summary, icon and copy operation. Search indexes the name and keeps a reference. Move summary construction out of the window. A history entry never needs a search field or a reverse link. Deleting history must leave the saved copy usable.

First put rename and removal behind one collection API that reports partial failure and supports repair. Later, consider stable saved IDs. Bindings carry source and ID while ranking, pick history and the pinned cache use ID alone. Decide which cross-source matches should intentionally collapse before changing keys. Preserve legacy `text:<name>` references during migration, test restart and retries, and invalidate cached summaries on edits. Avoid coupling that migration to the nickname fix.

## What users should learn

| Intent | Consistent meaning |
| --- | --- |
| Find | Search finds launchable targets. A history filter narrows that history. |
| Keep | Save creates a reusable named copy. Label history retention “Keep in history” and search priority “Pin in search.” |
| Name | Rename changes the saved label. Add nickname creates another way to find the same target. A shortcut invokes it directly. |
| Process | Read text and Transcribe produce text. Clean up can follow either or act on existing text. |
| Deliver | Copy, Replace selection and Save say where the result goes. Show the actual outcome, including fallback to raw text. |

Keep one-step shortcuts such as OCR plus cleanup. They are useful presets over the same operations. Users should be able to predict what happens to the original without learning how Drawer stores it.

**Suggested order.** Fix nickname semantics and picker eligibility first. Extract cleanup and prove it with clipboard text. Share the history cursor. Then move source-specific actions behind adapters one at a time and tackle durable identity separately. Defer a universal item type, workflow editor or common job runner. Clipboard serialization, shell launch threads and [cancelable conversions](src/converting.rs) have different lifetime requirements worth preserving.
