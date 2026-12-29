# Drawer audit

`tests/audit.rs`, named below, is gone: the storage and rank tests beside the code cover its cases.

*Written before the rewrite (`REWRITE-PLAN.md`): files, lines and windows named below may be gone.*

## Remediation

All seven findings below have code changes in this worktree. The original report and failure results follow for comparison. The four isolated regression checks passed after the changes.

- Clipboard storage now has a single worker. It publishes a complete index before deleting retired files and rolls back failed edits. A damaged index stops history loading. Unknown attachments are preserved for recovery. Commit notifications replace the 300 ms poll.
- Selection jobs carry the intended window through the queue. Copy and paste use short clipboard transfers with ownership and change checks. Failed or incomplete input delivery reports an error. Conversion logs contain character counts only.
- Settings and ranking edits lock a stable sibling file, read the current state and replace the destination atomically. The privacy switch waits for tray acknowledgment. Search settings expose a separate recent-query clear action.
- The tray tracks its starting search process. Each new opening or mode switch invalidates earlier launch callbacks. Clipboard window tests parse independent fixtures in memory.

Run `cargo test --locked --offline` and `cargo test --locked --offline --test audit -- --ignored`. The latter explicitly selects the four original failure cases. Automated checks cover storage, settings, session invalidation and missing targets. Live multi-window focus changes, Windows paste delivery and cloud cleanup remain manual checks.

### Settings startup

Settings opens a separate window in the prewarmed Search process. Closing it releases its settings panel, recording subscription and window state. The original 920 × 640 logical size, theme and title bar are unchanged. In a local development build, three warm opens took 22–50 ms from the request to finding a visible Settings window. The test issued each request twice, closed the window between runs and verified that Search still opened in the same process. Cold startup still initializes GPUI.

## Original audit

Reviewed the working snapshot on top of 055514e, including the uncommitted shared-window changes. No production code changed. The review covers ordinary failures, privacy, and consistency across the tray, Settings and search processes. It does not establish exploitability or cover the full installer, elevation helper, or third-party dependencies.

## Fix first

### 1. A failed clipboard write can replace good history

In `src/clipboard/store.rs:214–229`, a write error skips the first rename. If history.tmp exists, the loop discards the error at line 226 and tries renaming that file on the next pass. An older or partially written file can become the live index and the operation can return success. On restart, lines 93–107 and 171–202 silently skip malformed rows and then delete every matching payload absent from the parsed list. One broken row can cost a pinned image or long text. A missing index is also treated as empty.

There is a second failure path. Add and remove/clear delete the old attachments before saving (245–265, 387–393). If saving fails, the index can point at missing files. The in-memory list already reflects the failed edit.

**Change the order.** Stage a candidate list and new attachments. Propagate write errors immediately. Retry only replacement of a completely written temporary file. Publish the new in-memory state after replacement succeeds, then reclaim old payloads. Skip automatic deletion if the index is missing or any row fails validation. Preserve a recoverable copy. Include pin changes and import in the same commit discipline.

### 2. Focus checks expire before the operation they protect

Search runs exclusive actions even if `give_focus_back()` returns false (`src/main.rs:541–548, 231–238`). Language swap and cleanup then pick the current foreground window (main.rs:423–475 and jobs.rs:186–205). Cleanup can send that selection to the configured cloud engine (jobs.rs:161–168). Screen snipping and editing a selection have different targeting needs even though both use How::Exclusive.

Clipboard paste restores focus, waits up to three seconds for key release, writes the clipboard, updates history, waits again and sends Ctrl+V (`src/clipboard/mod.rs:131–150`). The saved Boolean cannot tell whether the same window still has focus. The text replacement path also waits after its check (`src/main.rs:388–404`).

**Carry the intended window with the request.** Require a verified target for selection actions. Check it after waits immediately before copy or paste. Cancel on a mismatch and explain what happened. Test with two disposable editors, switching focus during key release and during cleanup. Verify the second editor never receives input and no selection is submitted after failed focus restoration.

### 3. Disabling clipboard history can appear to work while capture continues

The switch in `src/settings_ui/tools.rs:40` calls `update` in settings_ui/mod.rs:38–46. When saving fails, the code logs the failure, displays the edited settings and still tells the tray to reload the old file. Capture consults the tray's value (main.rs:654–658, clipboard/capture.rs:81–85). Even an unreadable settings file can turn capture back on because settings.rs:231–237 falls back to legacy settings or defaults, and line 187 defaults capture to on.

**Only display a committed change.** Keep the last good settings on read failure. Distinguish first run from read failure, surface failed writes in the panel and verify the tray applied privacy changes. Test a denied write with capture initially enabled and an unreadable file with capture previously disabled.

### 4. A separate log retains the user's text

`src/main.rs:493` logs both the original and converted selection for keyboard language and Caps Lock operations. This can include an automatically selected line (475–481). The logger appends to drawer.log beside the executable (log.rs:9–15, 31–36). Turning off capture or clearing clipboard history does not clear this separate record.

**Log lengths and outcomes only**, as cleanup already does (jobs.rs:178). Explain how to remove existing logs. Exercise conversion with a unique synthetic marker and assert that neither input nor output is in the log.

## Other failures worth fixing

### 5. Cleanup can overwrite a newer copy and report false success

`src/jobs.rs:198–229` restores a pre-cleanup snapshot on failure, unchanged output and completion, even if the user copied something else while the model ran. The changed-window fallback writes over the clipboard too. The capture thread defers collection while borrowed (clipboard/capture.rs:69–78). A newer copy may never reach history. If paste_text returns None because the clipboard could not be opened (main.rs:390–392), the successful cleanup toast still runs. keys.rs:56–65 only logs incomplete input delivery.

**Release the clipboard before model work.** Borrow it briefly for each transfer, check ownership and sequence before restoring, and propagate explicit outcomes for copied, paste requested, cancelled and failed. Test a new copy during a delayed model response and a failed clipboard open.

### 6. An old launch can close a new session

The new shell retains both pane entities (spotlight/shell.rs:18–23, 75–90). A launch finishing in Search always hides the shared window on success (spotlight/bar.rs:362–385). Clipboard's Open command does the same (clipboard/window.rs:235–245). Neither callback verifies the active pane or whether the user reopened the window. A late error can also land on a subsequent search.

**Give each opening or mode change a generation number.** Allow completion to update usage history, but only let it change visibility or errors for its originating session. Test with a delayed launch, switch modes, then complete it. Repeat after closing and reopening the same pane.

### 7. Search has two memories and a reset race

Ranking persists normalized queries and item IDs in drawer-history.tsv. Up-arrow recall separately writes up to 100 queries in drawer-searches.txt (spotlight/history.rs:73–95, spotlight/recent.rs:4–30). Settings accurately labels its action “Reset all ranks” (settings_ui/search.rs:376–379). It leaves recall intact. The clipboard action also skips recall while recording a rank (spotlight/bar.rs:355–359, 374–379).

A process can reset ranks while another has cached counts. Inside the 500 ms recheck interval, a pick can write the old counts right back (spotlight/history.rs:9–11, 51–69). **Route ranking mutations through one writer.** Keep the recheck delay for display reads only. Give users a separate way to clear recent queries and make the clipboard action follow the same recording policy.

## What has outgrown its job

- **The tray is a synchronous storage server and an input loop.** Clipboard capture, import and UI commands take one store mutex (clipboard/mod.rs:29–43, 88–106, 159). Image scaling and full index writes run inside it (clipboard/store.rs:214–229, 316–325). Pin and remove run inline while the UI waits on a two-second message timeout (actions.rs:226–240). A timeout can leave the caller uncertain whether the edit committed. Move writes onto the existing clipboard thread or a single worker, return completion after commit and give the window a revision to refresh. The window currently checks disk every 300 ms and reparses the list on a change (clipboard/window.rs:144–168).
- **Several processes own the same settings file.** Settings, shortcut recording, calibration and CopyQ import can all rewrite the whole file (settings_ui/mod.rs:38–46, spotlight/bar.rs:471–490, calibrate.rs:247, clipboard/mod.rs:159–165). A fresh read only reduces the race. One writer applying small edits with atomic replacement would remove the competing snapshots. Keep the existing file format.
- **Visibility and readiness are inferred separately.** Prewarm and toggle both spawn based on a window-title lookup (spotlight/mod.rs:75–81, 95–105). The child independently checks for a window, starts the control listener, then creates its UI (spotlight/shell.rs:120–145). A shortcut during startup can start a second child that exits without forwarding the requested mode. Track startup in the tray, retain the pending mode and deliver it when the shell signals readiness. Test both hotkeys during cold startup.

Start with the clipboard commit order, target checks and privacy failures. Keep the shared window and existing process split while fixing ownership. No new database or general-purpose event framework is needed to test these changes.

## Verification

Run the ordinary suite with `cargo test --locked --offline`. Run the four audit assertions separately with `cargo test --locked --offline --test audit -- --ignored` in this disposable worktree. They specify the desired behavior and are excluded from the ordinary suite. The clipboard cases use temporary directories. The ranking case creates its own file beside the test executable and refuses to overwrite a pre-existing history.

### Observed results

All four isolated assertions failed on the reviewed snapshot. The fixtures never read the live clipboard.

| Check | Observed result |
| --- | --- |
| damaged_index_preserves_payload | Reopening a malformed index removed the 20,000-byte text attachment. |
| failed_clear_preserves_payload | A lock prevented index replacement. Clear returned an error and the old row remained, but its attachment was gone. |
| failed_write_does_not_publish_old_temp | A write-denied, rename-allowed temporary file containing “stale” became the actual index. |
| external_rank_reset_survives_next_pick | Clearing the ranking file between two picks brought the first query back on the second save. |

The original binary suite passed 97 tests, failed one and ignored 16 in parallel. With `cargo test --locked --offline --bin drawer -- --test-threads=1`, 98 passed and 16 were ignored. The parallel failure was finds_by_words_and_kind at clipboard/window.rs:525, which received zero rows. That test and titles both create, write and remove the same process-ID-only fixture directory (507–539). This is consistent with interference between tests. Give each call a unique directory or parse the fixture directly.

The remaining findings are code review results. No live focus, cloud, or GUI scenarios were run. The original checkout changed during the build, including new dictation work. Those later changes are outside this snapshot.
