# Drawer rewrite plan

Status: carried out. This is the plan as it was; where the code differs, the code is right.

Rust code blocks are proposed shapes, not existing code, unless marked "today".

## Scope

Drawer is a Windows tray app in Rust (about 31,700 lines, 247 tests): layout swap, OCR, clean-up, dictation, clipboard history, search and file conversion. It uses GPUI for its windows.

The owner wants:

- Clear systems with APIs that features call.
- Obvious repeated primitives. OCR, dictation and copied text should all get clean-up the same way.
- No islands, meaning no feature that privately rebuilds shared plumbing.
- No overloaded primitives. Clean-up pairs with text, but a clipboard item must never pair with a search item.
- A clearer mental model for the user, not only tidier code.

The owner has said that scrapping and rewriting is fine, and that we shouldn't build gradually on subpar code.

The review decisions are incorporated below. Keep each phase independently testable and reviewable.

## 1. The model

**For the user**

- **Things you find:** apps, files, actions, links, saved items. Open, pin, nickname, give a shortcut.
- **Things you captured:** copies, dictations, screen text, screenshots. Copy, clean up, save, remove.
- **Saving is the only bridge.** Saving a capture makes a separate, named copy that search can find. Deleting the capture leaves the saved item alone.
- **Text steps** (clean up, swap layout, flip Caps Lock) apply to text wherever it came from.

**For the code**

- One owner per system. Features call it and don't know how it works.
- A primitive owns a decision. Cleanup decides whether output is valid, delivery decides whether replacement is safe, and naming decides whether a name is available. Callers choose what to do with the result.
- Dependencies point down only (section 3).
- A feature's code contains what is unique to that feature.

**The acceptance test:** how much does the next consumer have to know? Each phase ends by adding a small real or test-only consumer and listing the files it touched.

## 2. Ground rules

1. Snapshot the working tree on `main`, commit the Phase 0 hotfix separately there, then branch `rewrite` from the fixed baseline. Keep commits local unless publication is requested.
2. A feature moves completely. The old code is deleted in the same change. No adapters that keep an old path alive.
3. Working, hard-won code is moved, not rewritten (section 7).
4. User data is never lost. Every migration backs up first, can be run twice, and stops without writing if a file can't be read.
5. A read failure is never treated as "empty" or "defaults" by anything that will write.
6. Requests from another process are checked again in the tray, as today.
7. Clipboard contents, dictations, saved items and keys never go to the log. Lengths and outcomes only.
8. The shell is never called on a GPUI thread. Every external launch has its own thread, as today.
9. `tests/audit.rs` includes source files by path (`#[path = "../src/clipboard/store.rs"]` and others), so it must move with them.

## 3. Layers

```text
tray/   ui/                         processes: hotkeys and jobs / GPUI windows
   features/                        ocr, dictation, convert, youtube, zoom, layout...
      search/   collections/        never import each other
         core/                      content, text, delivery, refs, commands
            base/                   storage, messages, tasks, notices, settings
               platform/            Windows calls, processes, clipboard, http
```

- A module may import from its own layer or below. `search` and `collections` may not import each other.
- Saved items reach search through a small source in `features/saved`, which may see both.
- A test scans `use crate::` lines and fails on an upward import. It starts with an allow-list of today's violations, which may only shrink.

## 4. Foundations (`platform`, `base`)

### 4.1 Platform

Moves in from where it lives today:

| What | Today |
|---|---|
| `shell_execute`, `ComApartment`, `thumbnail_png` | `spotlight/sources/apps.rs` |
| `reveal`, a second shell launcher | `spotlight/sources/everything.rs` |
| Job objects (`new_job`) | `cleanup.rs`, and a second copy in `player.rs` |
| PNG encoding of a snip | `ocr.rs` |
| `wide()` | 15 definitions |

One behaviour to settle here: declining the admin prompt is an error for apps (`apps.rs`) but success for files (`everything.rs`). It becomes its own outcome, `Declined`: nothing opens, no error toast, no pick is counted.

### 4.2 Helper processes

```rust
Helper::new(exe).args(..).timeout(d).on_line(Stream, f).run(&cancel) -> Result<Output, HelperError>
```

- Always hidden, always in a kill-on-close job, and in that job **before** it runs (started suspended, as `player.rs` does).
- Used by ffmpeg conversion, ffprobe, document previews and yt-dlp.
- Not used by the elevated helper, the unelevated restart or the video player's streaming, which have different needs. The player shares only the spawn and job parts.

### 4.3 Storage

```rust
storage::read(path) -> Result<Option<String>, StorageError>   // None = no file. Unreadable is an error.
storage::edit(path, |old: Option<&str>| -> Result<String, String>) -> Result<(), StorageError>
```

- `edit` locks a stable neighbour file, reads fresh, writes a temporary file, syncs, then renames with retries.
- Replaces the separate versions in `settings.rs`, `spotlight/history.rs` and both history stores, and the unsafe one in `spotlight/bias.rs`.
- Existing lock file names are kept. Data stays beside the exe.

### 4.4 Messages

Today there are five `WM_COPYDATA` tags in three encodings, plus several bare window messages.

```rust
enum ToTray   { Run { command, args }, History(HistoryRequest), Dictation(DictationRequest), SettingsChanged, PauseHotkeys(bool), OpenSettings, WindowReady }
enum ToWindow { Toggle(Mode), OpenSettings(Option<Page>), Changed(What) }
```

- One tag, a version number, JSON body. Adding `serde` derive is fine, since `serde` is already in the lock file.
- A send returns `Accepted`, `Refused` or `NotRunning`.
- Turning clipboard history off keeps its acknowledgement from the tray (`confirm_capture` today). This is a privacy guarantee.
- The sender still passes on the right to take the foreground.
- Stays separate: the speech engine's pipes and the elevated helper's request file.

### 4.5 Tasks

- Keep the shape of `tasks.rs`: `say`, `own`, `canceled`, `Finished`.
- A task is a record in a list. A toast is one view of it. The tray menu lists running tasks, each with Cancel, so losing the toast never loses the button.
- Starting the same task twice brings its toast back instead of replacing it with "Already on it".
- Progress callbacks can stop the work. `pdf::combine` and `pdf::separate` take a callback returning `ControlFlow`, and remove unfinished output when stopped.
- ffprobe is owned by the task and has a timeout.
- Dictation's live session and program launches are **not** tasks. They have different lifetimes.

### 4.6 Notices

```rust
struct Notice  { title, detail, kind, button: Option<Button> }
enum   Button  { Settings(Page), Windows(&'static str), ShowFile(PathBuf), CancelTask(TaskId), CopyHeld(HeldId) }
struct Problem { text: String, button: Option<Button> }   // From<String>
```

- Replaces matching English text such as "See Settings → OCR." in `toast.rs`.
- Text is redacted in one place before it is shown or logged. The GPUI process must load the real keys for this. Today it redacts against defaults there.

### 4.7 Settings

- Each simple setting is declared once: key, default, parse, print. Today it takes four edits.
- Unknown keys are kept on save. Today an older build erases a newer build's settings.
- Parsing touches no disk. Finding programs moves out of `parse`.
- A committed edit notifies the tray by itself. Callers can't forget to.
- `drawer.ini` stays the file and keeps its keys.

## 5. Core

### 5.1 Content

What a captured or saved thing *is*, separate from where it is kept.

```rust
enum Body  { Text { text, html, rtf }, Files(Vec<PathBuf>), Image(ImageRef) }
struct Content { body: Body, origin: Origin }
enum Origin { App(String), Screen, Dictation, Cleaned, Unknown }

impl Content {
    fn title(&self) -> String;  fn icon(&self) -> Icon;
    fn text(&self) -> Option<Cow<str>>;           // full text, never a preview
    fn formats(&self, plain: bool) -> Formats;    // what goes on the clipboard
    fn files(&self) -> Vec<PathBuf>;              // for dragging out
}
```

- Used by clipboard history and saved items. Dictation uses only its text.
- It knows nothing about search, pins, history ids or retention.
- Methods that may read files are never called on a UI thread.
- Replaces saved items borrowing the clipboard store's `Entry`, and search importing `title` from the clipboard *window*.

### 5.2 Text operations

```rust
clean(text, &CleanConfig, progress: &dyn Fn(Stage), &Cancel) -> Result<Change, CleanError>
enum Change { Unchanged, Changed(String) }
enum CleanError { NoKey, EngineMissing, EngineFailed(String), TooLong, Empty, Refused, Cancelled }

layout::swap(text, &Keyboard) -> Change         // pure; Keyboard = the target's layouts and Caps Lock state
layout::flip_caps(text, &Keyboard) -> Change    // pure

struct TextStep { meta: Arc<Meta>, needs_keyboard: bool, run: Arc<dyn Fn(&str, &StepContext) -> Result<Change, Problem> + Send + Sync> }
```

Clean up, swap layout and flip caps register as `TextStep`s in one list. Shortcuts, menus and History ask the list instead of naming a step. `StepContext` carries progress, cancel and, for a selection, the `Keyboard`. A step that needs it is offered only on a selection. Switching the keyboard after a swap stays with the layout feature. `Meta` (5.5) is defined in phase 2 for this.

`clean` guarantees:

- Leading and trailing whitespace, including line breaks, is kept.
- The input's line-ending style is kept. "Unchanged" ignores line-ending differences.
- A cut-off answer is an error. Check Claude's `stop_reason` and Gemini's `finishReason`. The local path already checks. Accept only a normal finish, so a refusal is an error too.
- The output limit scales with the input. Claude is fixed at 4,096 tokens today.
- Empty output for real input is an error.
- Choosing the engine, starting the server and redacting errors all happen inside.
- It never touches the clipboard, pastes or saves. It blocks, so callers run it on a worker.

| Caller | `Unchanged` | `Changed` | Error |
|---|---|---|---|
| Selection | Leave it, say so | Deliver as a replacement | Leave it |
| Screen text (OCR) | Copy the recognised text | Copy the cleaned text | Copy the raw text and say so |
| Dictation | Save and deliver | Save and deliver, keep raw | Save and deliver raw |
| Clipboard entry, saved item | Copy the original text | Copy the cleaned text | Leave the clipboard alone |

Rules:

- Clean-up never runs on history or saved items by itself. Only when asked.
- If the text will go to a cloud service, the command says so before it runs.
- "Transcribe again" replaces the old text only once the new result is final.

### 5.3 Delivery

**Rule: Drawer never replaces something the user copied after asking for the job.**

Two places break it today, even when the paste works: clean selection copies its result after pasting (`jobs.rs`, `clean_selection`), and dictation copies before pasting (`dictation/session.rs`, `paste`).

```rust
struct Request { content, to: To, since: Baseline, history: Record }
enum To      { Replace(Target), Copy }
enum Outcome { Pasted { on_clipboard: bool }, Copied(Why), Held(HeldId, Why), Failed(Problem) }
```

| Situation | Clipboard unchanged | User copied something newer |
|---|---|---|
| Target in front | Paste, leave the text on the clipboard | Paste, then put the user's copy back |
| Focus moved | Copy and say so | Hold it, offer **Copy** |
| Paste refused | Copy and say so | Hold it, offer **Copy** |
| A copy-only job | Copy | Hold it, offer **Copy** |

- **Baseline** is taken when the user asks: on the shortcut, or for dictation when they stop talking. It means "the last clipboard change that wasn't Drawer's". A bare sequence number isn't enough, because borrowing the clipboard changes it. It also numbers what the user asks for: something may replace what they picked in Drawer before asking for it, even if that pick had to wait for a job, but never what they picked after.
- The final check happens while the clipboard is open, so there is no gap. `clip.rs` already works this way.
- **Held** keeps the five most recent undelivered results in tray memory only. Each gets a unique ID and retains its original privacy and history policy. Evict oldest first and clear on exit. Never include contents in logs or notification actions.
- A toast copies only its own ID. If expired, say so. “Copy last result” targets the newest remaining result. A tray submenu lists the rest by operation and time. Closing a toast, or another toast replacing it, doesn't remove the result. Remove a result only after successful copy, dismissal in the tray submenu, eviction or exit. Test two out-of-order completions, a stale button, failed copy and private saved text.
- **Never retry a paste.** "The program didn't read it in time" can mean it is slow, and a retry would paste twice.
- The target window is checked right before the keys are sent, as today.
- Text is always offered with its language, so older programs don't show Hebrew as question marks.
- `Record` says whether clipboard history keeps it. Saved items are never recorded, and are marked private for other clipboard managers.

### 5.4 References

```rust
struct ItemRef { source: String, id: String, title: String }   // today: spotlight::bias::Saved
```

- Used by shortcuts, pins, nicknames and "off in this program" rules.
- **An id is unique across all sources.** Ids already carry a prefix (`action:`, `text:`, `shell:AppsFolder\`) or are a file path. The source is only a hint for who can resolve it. This keeps today's matching by id.

Naming has one API, used by the bar and Settings:

```rust
names::add(item, name) | rename(old, new) | remove(name) | clear(item)   -> Result<(), NameError>
enum NameError { Empty, Invalid, Taken { by: ItemRef } }
```

- A taken nickname is refused everywhere, with a message saying what has it. Today Settings refuses and the bar silently moves it.
- "Change nickname" renames. Today it adds a second one.
- An item may still have several nicknames. Renaming keeps the nickname's icon and place, and fails if it changed meanwhile. Emptying the field removes that one nickname. Today it removes all of the item's nicknames.

### 5.5 Commands

Today the same idea exists four times: `actions::ALL`, `patterns::ALL`, `keys::ALL`, and the bar's hand-built row menu. The shared part is only the description and the offer:

```rust
struct Meta  { id, title, subtitle, keywords, icon, default_key: Option<Hotkey>, place: Place }
struct Offer { meta: Arc<Meta>, label: Option<String>, act: Act }
```

Three kinds of command, each with its own typed input:

| Kind | Input | Examples |
|---|---|---|
| **Global** | The window in front | Swap layout, Dictate, Capture the screen |
| **On text or files** | Recognised text, or paths | Download video, Convert, Combine PDFs |
| **On a row** | The owner's own type | Copy URL, Pin, Transcribe again, Copy cleaned text |

- Row commands come from the owner: `source.offers(&item)` or `collection.offers(&entry)`. A clipboard command therefore can't appear on a search result.
- Owners register command definitions once, when Drawer starts. `Meta` owns its strings, so nothing assumes a definition is built in. Settings lists their `Meta` even with no active row. An `Offer` binds a definition to an eligible target, and its `Act` executes on that target. Menu and keyboard dispatch use the same availability check and revalidate the target on invocation.
- Making the list of offers must be instant and must not read the disk. Slow work happens when the command runs.
- **An offer does the work. It doesn't hand back data.** "Copy URL" on a saved link must keep the link out of clipboard history, because it may hold a key. Returning a bare URL would lose that.
- `How` (exclusive, selection, launch, instant) stays on global commands.
- Existing ids in `drawer.ini` keep working.
- Ids starting with `plugin:` are reserved. A shortcut, pin or nickname whose target isn't registered is kept and shown as missing, never deleted.

There is deliberately no universal item type, no workflow editor and no command chaining.

## 6. Features on top

### 6.1 Collections

```rust
trait Record { fn id(&self) -> &Id; fn to_json(&self) -> Value; fn from_json(&Value) -> Option<Self>; }
struct Collection<R: Record, P: Policy>   // load, commit, roll back, ids, change notices
trait Policy { fn trim(..); fn retire_files(..); fn on_open(..); }
```

- Shared: list format, ids, atomic commit, rollback, "one damaged line stops loading and changes nothing", the worker thread, change notices, typed requests.
- Not shared: how files are deleted. Dictation protects recordings that are being processed. The clipboard deliberately leaves unknown files alone.

| Collection | Writer | Own rules |
|---|---|---|
| Clipboard | Tray | Dedupe, count limit, 1 GB image limit, kept entries exempt |
| Dictation | Tray | Recordings, transcription state, raw and cleaned text, crash recovery, kept recordings exempt from automatic trimming |
| Saved | Either process, under the storage lock | Unique name, never trimmed |

Saved items leave `drawer.ini` and become a collection in `clipboard\saved`. They get a **stable id** and the name becomes a label, so renaming no longer rewrites pins, shortcuts and nicknames in two files, and no longer loses the item's rank.

The content hash used for dedupe must be a fixed algorithm. Today it is Rust's `DefaultHasher`, which isn't guaranteed to stay the same between Rust versions. Store the algorithm with the hash. An older entry gets the new hash when its content is next read, and until then may appear twice if copied again.

### 6.2 One History

- One window mode over two stores, merged by time. Filters: All, Text, Links, Files, Images, Dictations, Screen text, Kept.
- `Ctrl+Alt+V` opens it, on All. "Dictations in History" opens it filtered to dictations.
- A dictation appears once, as a dictation, not again as a copy.
- Screen text and cleaned text show where they came from. Today they show "Drawer".
- "Pin" becomes "Keep in history" here. In search it stays "Pin".
- Both stores persist Keep. Kept recordings survive restarts and automatic trimming. Unkeep restores normal retention. Keep explicit deletion available. Use a collection and local ID together for merged selection. Suppress duplicate copies at delivery by origin, never by matching equal text, and only once the dictation itself is saved. If saving it failed, the clipboard history records the copy.
- Clearing History leaves kept entries, in both stores. Today only the clipboard does that; clearing dictations removes all of them.
- Text entries, dictations and saved items get **Copy cleaned text**. Images get **Read text** and **Read and clean up**.
- The original entry never changes.

### 6.3 Lists and window modes

- **Cursor:** pure logic, no GPUI: `reconcile(old, new)`, `move_by`, `page`. Selection is by id. Two policies: stay on the entry (History), or follow the best result until the user moves (Search, picker).
- **List:** the filter box, arrow, page and Esc keys, scrolling, right-click menu and toolbar, all driven by offers.
- **Mode:** one trait (`opened`, `closed`, `on_key`, `size`, `view`). `shell.rs` stops matching on every mode in about seven places.
- Previews, playback and dragging stay with their feature.
- Settings' drag-to-order rows stay separate. They are an editor, not a result list.

### 6.4 Search

```rust
trait Source {
    fn name(&self) -> &str;                   // not 'static: a source may be registered while running
    fn search(&self, &Query, &AtomicBool) -> Result<Vec<Item>, String>;
    fn activate(&self, &Item, Activation) -> Result<Opened, Problem>;
    // Everything below has a default.
    fn resolve(&self, id) -> Option<Item>;
    fn provisional(..); fn first(..); fn quick(&self) -> bool;
    fn weight(&self) -> Weight;               // Ordinary | Launch | Exact
    fn offers(&self, &Item) -> Vec<Offer>;
    fn files(&self, &Item) -> Vec<PathBuf>;   // dragging out
    fn preview(&self, &Item) -> Option<Preview>;
}
```

- `weight` replaces the lists of source names in `rank.rs` and `engine.rs`.
- `Item` gains an `icon`. Score, highlights and nickname move to a separate `Ranked` wrapper, since they belong to the ranker.
- **One search session** for the bar and the Settings picker: query, results, cancelling, and Enter pressed before results arrive. It has no GPUI code. The bar and the picker each run their own loop today.
- "Everything isn't running" becomes a notice with a button, not a fake result that can be pinned or nicknamed.
- Checks for source names outside the owning source go to zero.
- `Item` owns its source name. No code outside a source reads that source's private data, so results could come from another process.
- Keep the source contract small. New operations such as cleanup and conversion use offers or feature adapters. Add no per-operation methods to `Source`.
- Filter ranked candidates for eligibility before the display limit. Resolve on workers and distinguish candidate budget from visible count. Test a valid third hit behind two rejected hits with a two-row limit.

### 6.5 Convert

- Convert becomes a command on files. Its options screen stays, as a mode opened by that command.
- Opened with no files, it shows a file list from the search session instead of writing Everything's query syntax itself.

### 6.6 Breaking up `main.rs`

`tray/window` (message loop), `tray/hotkeys`, `tray/exclusive` (one job at a time, and what waits), `core/delivery` (paste, target checks), `features/layout`.

- Removing, keeping and clearing history entries stop waiting behind a running clean-up. Only jobs that use the clipboard, keyboard or screen need the exclusive slot.

## 7. Moved, not rewritten

- `clip.rs`: borrowing, restoring, delayed rendering, private markers.
- The search engine's timing: hold, settle, debounce, first and provisional answers.
- Ranking scores and nickname matching.
- `pdf.rs`, `convert.rs`, `media.rs`, `player.rs`.
- The speech engine process and microphone capture.
- `elevate.rs`, `update.rs`, and program lookup ("a chosen path is never silently replaced").
- The snip overlay and the toast's drawing.
- CopyQ import, calibration.

## 8. Phases

Each phase leaves a working app, passes its gate, and stops for the owner's review.

### Phase 0: baseline
- Snapshot the current work and record test results before changing code.
- Fix bias updates separately. Only a missing file gets defaults. Read under a stable lock, reject unreadable or damaged input, and replace atomically.
- **Gate:** prove failed reads and failed commits preserve pins and nicknames, verify concurrent edits, then branch from the fixed baseline.

### Phase 1A: platform and storage
- Move Windows calls and storage into their owners. Add the layer test. Remove duplicate writers, job object constructors and `wide` copies.
- **Gate:** unreadable files survive edits, concurrent changes survive replacement, and declining elevation never counts as a pick.

### Phase 1B: messages, notices and settings
- Move all callers to typed messages and notices. Remove the five old tags and text-matched toast buttons. Centralize settings declarations.
- **Gate:** a test-only message and setting each need one declaration. Verify capture-off acknowledgement and preservation of unknown settings.
- Fix PDF cancellation and keep Cancel reachable from the tray here, independently of the later task refactor. Test cancellation after another toast appears and check for partial output. Give ffprobe a timeout and let Cancel end it here too: a Cancel that is always reachable has to work for every task.

### Phase 2: text and delivery
- Build content, text operations, delivery, "Copy last result". Take selection and paste out of `main.rs`.
- Move selection clean-up, layout, caps, OCR and dictation over.
- **Delete:** `jobs::clean_text`, `session::clean`, the three separate paste flows.
- **Gate:** every cell of the tables in 5.2 and 5.3 has a test. "Copy cleaned text" works in today's clipboard window using only three calls: get, clean, deliver. A test-only text step registers in one place and works on a selection and a clipboard entry.

### Phase 3: references and commands
- Build `ItemRef`, the naming API, `Meta` and `Offer`.
- Move actions, patterns, window keys and the row menu over.
- **Delete:** `keys::Command`, the bar's hand-built menu, both sets of nickname rules.
- **Gate:** a new row command needs one registration. Settings shows it without a selected row. The menu and key agree on eligible rows. Test nickname conflicts and in-place renames from every editor. A command registered while running works like a built-in one, and its shortcut survives the command being absent.

### Phase 4A: collection infrastructure
- Share the cursor first, then list behavior, requests and collection persistence. Keep the two history stores and their policies separate. Remove duplicated implementations as each moves.
- **Gate:** a test collection needs only its entry type and rules. Verify selection after refresh, trimming and failed writes in both stores.

### Phase 4B: saved-item identity
- Move saved items to the collection API and migrate references per section 9. Retire the old writer after successful migration.
- **Gate:** interrupt and retry at every write boundary. Verify a rename preserves shortcuts, nicknames, pins and rank. Rehearse restoration on a copy.

### Phase 4C: unified History
- Build the mode trait and merged view, then remove the separate history windows. Keep existing shortcuts as entry points.
- **Gate:** verify duplicate suppression, Keep across restarts and trimming, custom key conflicts, playback and selection across filters.

### Phase 5: search
- Build the search session, the new `Source`, and `Ranked`. Move all sources. Make Convert a command on files.
- **Delete:** the picker's own loop, `links.rs`'s per-source switch, source-name checks.
- **Gate:** a new open-only source touches its own file and the registration list, nothing else.

### Phase 6: tasks, helpers and finish
- Complete the task registry and helper process migration. Delete redundant launch plumbing after moving its callers. Test cancellation of child processes and cleanup of partial outputs.
- Empty the layer test's allow-list. Update the README, shortcuts and labels. Remove dead code.
- **Gate:** the full test suite, plus one agreed manual pass with the owner.

**Why this order:** messages and storage come first because everything else would otherwise be built on the versions being replaced. Commands come before History so that its menu and keys are built once.

## 9. Data

Files today, all beside the exe:

| File | Change |
|---|---|
| `drawer.ini` | Keys stay. Saved items move out. Shortcuts to saved items get new ids. |
| `drawer-bias.tsv`, `drawer-history.tsv` | Format stays. Saved items' ids are rewritten. |
| `drawer-searches.txt`, `drawer-usage.ini` | None |
| `clipboard\history.jsonl` | Optional new fields (origin) |
| `dictation\history.jsonl` | Optional `kept` flag, false for older entries |
| `clipboard\saved\items.jsonl` | New saved collection index |

**Saved-items migration (4B)** runs in the tray before windows or background writers start.

1. Acquire exclusive migration access across processes and exclude existing writers. Check for an unfinished journal first. Validate `drawer.ini`, `drawer-bias.tsv`, `drawer-history.tsv` and saved attachments. Distinguish missing optional files from read errors. Stop on damage or ambiguity.
2. Back up those three files and `clipboard\saved` to a unique dated folder. Verify the backup and record absent paths. Never replace the original backup during recovery.
3. Atomically persist a durable journal containing the backup location, migration version, name-to-ID map and progress before replacing live files. Stage outputs from the backup. Two saved items with the same name each get their own ID, and references go to the first, as lookup does today. A reference to a saved item that no longer exists is left as it is and counted in the result. It must not stop the migration: once a saved item has been picked, renaming or removing it leaves its old ID in the ranking file today.
4. Publish `clipboard\saved\items.jsonl`, then bias and ranking, then `drawer.ini` last. Rewrite only reference fields from `text:<name>` to `saved:<id>` in shortcuts, off rules, pins, nicknames, pushed-down items and ranking. Remove legacy saved lines in the same settings replacement.
5. Checkpoint each atomic replacement. Verify all references and attachments before marking complete. On restart, resume under the same lock from the original backup and map, including a crash between replacement and checkpoint. Block writes to these files until recovery succeeds. If it can't, say so and offer to restore the backup. Shortcuts, dictation and both histories keep working meanwhile.

- Stopping at any point and starting again must give the same result. The map is saved first, so ids don't change on a second run.
- Backups contain saved texts and API keys in plain text, like `drawer.ini` does today. The user is told where they are.
- **Going back:** restore the old exe and the backup. Saved-item changes made after the migration are lost. The old build doesn't know `kept` or `origin` and drops both when it next saves. It would then delete kept recordings over the limit at the next dictation. So before starting it, set `dictation_keep` in the restored `drawer.ini` to at least the number of dictations.

## 10. Checking

- Pure logic (clean-up rules, delivery decisions, cursor, naming, offers, migration) is tested without Windows, using fakes for the clipboard and the engine.
- Failure tests, not only success: read refused, write refused, killed between steps, cut-off answer, target lost, newer copy, damaged line.
- Clipboard, focus and hotkey behaviour needs a short real run. It takes over the PC, so it happens only with the owner's go-ahead, once per phase, in about two minutes.
- A dev build uses the data beside its own exe, not the installed one's. The installed Drawer must be closed first, because they share hotkeys.
- `packaging\deploy.ps1` publishes to the everyday install. On this branch, run it only after a phase passes review, not after each change.

### Known bugs and where they go

| Bug | Phase |
|---|---|
| Pins and nicknames wiped after a failed read | 0 |
| Cancel ignored by PDF jobs | 1B |
| Cancel button lost when another toast shows | 1B |
| ffprobe can't be cancelled and has no timeout | 1B |
| Declined admin prompt handled two ways | 1A |
| Cleaned selection lost when focus moves | 2 |
| Newer copy overwritten by clean-up or dictation | 2 |
| Cut-off cloud answers accepted | 2 |
| Whitespace stripped at the edges | 2 |
| "Transcribe again" loses the old text if clean-up fails | 2 |
| Saved items not marked private for other clipboard managers | 2 |
| "Change nickname" adds a second one; the bar takes names silently | 3 |
| Renaming a saved item loses its rank | 4B |
| Emptying the nickname field removes all of an item's nicknames | 3 |
| The picker cuts the list before removing results that can't be picked, so a valid one can be missing | 5 |
| "Everything isn't running" can be nicknamed | 5 |

Suspected, to confirm when reached: "Show in folder" for apps whose path has spaces; Hebrew shown as question marks in older programs after a plain copy.

## 11. Open decisions

Each has a default, used unless the owner or the reviewer objects.

1. **Dictations in clipboard history.** Today a dictation is in both. Default: once, as a dictation. Its limit is then the dictation limit (200), not the clipboard's (500).
2. **`Ctrl+P` in History.** It means Pin in Clipboard and Play in Dictation. Default: always Keep, with Play on `Ctrl+Space`. Shortcuts the user changed are kept.
3. **Local clean-up prompt.** It says "Clean the dictated text" and is used for all text. Default: leave it, because the model was tuned for it, and compare on real OCR text before changing.
4. **Where running tasks show.** Default: the tray menu.
5. **Zoom room.** Its address is fixed in the source. Default: make it a setting.
6. **Merging the two history limits into one setting.** Default: keep them separate, as two numbers in the one History section of Settings, with one Clear.

## 12. Not doing

- A universal item type, a workflow editor, command chaining.
- One job runner for tasks, launches and dictation.
- A database.
- Changing the split between the tray and the window process.
- Encrypting stored data. It's worth its own discussion, but it isn't part of this.

## 13. Later: plugins

Not part of this rewrite, and to be decided after phase 5. The rewrite only keeps them possible, through the registration, naming and missing-target rules in 5.2, 5.5 and 6.4. Build no loader, plugin settings or permissions now.

The likely shape is a folder with a small description file and a program in any language, exchanging JSON lines. It would run outside Drawer, so a crash can't take Drawer down. Text steps come first, then search sources that answer to a keyword. Plugins would get only the text or query they are given, never history, saved items or keys.
