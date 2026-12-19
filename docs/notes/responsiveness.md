# Responsiveness: the stall tests

Phase 2's stall tests time each call the window
waits on while a stall is held: a write held on the index (`AppState::hold_index_write`), the notes folder held
(`AppState::hold_notes_folder`), or the draft write held (`Drafts::hold_writes`). A call passes when it returns within
300 ms (`notrino_core::seams::BOUND`). Each test was `#[ignore = "phase 2: §N"]` until the task that fixed it, which
filled in "After"; all of them now run with the rest of the suite. To rerun them with the stall kept 3 s
(`seams::STALL`), so that each prints its real wait (`stall <name>: <ms> ms`; the two §3 tests print whether the index
lock was `held` or `free` while the read was stuck, the two §6 tests print `count <name>: <n>`):

```zsh
NOTRINO_STALL_MEASURE=1 cargo test -p notrino stall_ -- --nocapture --test-threads=1
NOTRINO_STALL_MEASURE=1 cargo test -p notrino-app stall_ -- --nocapture --test-threads=1
NOTRINO_STALL_MEASURE=1 cargo test -p notrino-core stall_ -- --nocapture --test-threads=1
cargo test -p notrino-core -- an_asset_without base_choice_diffs --nocapture
```

| Test | Stall | Call | Before (f9dd8aa) | After | Fixed in |
|---|---|---|---|---|---|
| `stall_index_search` | index write | panel search (`search_logic`) | 3006 ms | 0 ms | Task 2 (§2) |
| `stall_index_recent` | index write | Recent (`recent_logic`, then `tags_logic`) | 3006 ms | 0 ms | Task 2 (§2) |
| `stall_index_link_sources` | index write | link picker (`linkpick::load_sources`, then `labels_logic`) | 3005 ms | 0 ms | Task 2 (§2) |
| `stall_index_tags` | index write | tag popup (`tags_logic`) | 3005 ms | 0 ms | Task 2 (§2) |
| `stall_index_backlink_count` | index write | delete prompt's backlink count (`panel_trash::links_to`) | 3002 ms | 0 ms | Task 2 (§2) |
| `stall_index_loader_page` | index write | browse loader, Today (`load_page`) | 3008 ms | 1 ms | Task 2 (§2) |
| `stall_index_recent_reload` | index write | Recent reloading as the notes change (`HistoryCtl::notes_changed`) | 3005 ms | 0 ms | Task 2 (§2) |
| `stall_index_open_by_id` | index write | panel open of a moved note (`open_note_by_id_logic`) | 3005 ms | 0 ms | Task 2 (§2) |
| `stall_index_free_while_index_saved_reads` | notes folder | `index_saved`'s read: the index lock | held | free | Task 3 (§3) |
| `stall_index_free_while_commit_rereads` | notes folder | a rescan commit's re-read (`reconcile::commit`): the index lock | held | free | Task 3 (§3) |
| `stall_folder_browse_pin` | notes folder | browse pin | 3015 ms | 0 ms | Task 4 (§4) |
| `stall_folder_panel_delete_commit` | notes folder | panel delete's commit (`Ctl::commit_trash`) | 3006 ms | 0 ms | Task 4 (§4) |
| `stall_folder_browse_save` | notes folder | browse block save (`edit_tick`) | 3016 ms | 0 ms | Task 5 (§4) |
| `stall_folder_browse_save_conflict_merge` | notes folder | browse block save meeting an outside change | 3013 ms | 0 ms | Task 5 (§4) |
| `stall_folder_panel_save_new` | notes folder | panel save of a new note (`Ctl::save`) | 3009 ms | 3 ms | Task 6 (§4) |
| `stall_folder_panel_append` | notes folder | panel save of an append | 3014 ms | 3 ms | Task 6 (§4) |
| `stall_folder_panel_edit` | notes folder | panel save of an edit in place | 3011 ms | 4 ms | Task 6 (§4) |
| `stall_folder_panel_open_from_recent` | notes folder | panel note open from Recent (`NavCtl::open_note`) | 3008 ms | 0 ms | Task 7 (§4) |
| `stall_folder_panel_restore_read` | notes folder | restoring an edit draft (`NavCtl::open_draft`) | 3015 ms | 0 ms | Task 7 (§4) |
| `stall_folder_browse_open` | notes folder | browse block open (`edit_selected`) | 3007 ms | 0 ms | Task 7 (§4) |
| `stall_folder_browse_follow_disk` | notes folder | browse following a changed file (`follow_disk`) | 3006 ms | 0 ms | Task 7 (§4) |
| `stall_draft_autosave` | draft write | panel draft autosave (`Compose::tick`) | 3010 ms | 0 ms | Task 8 (§5) |
| `an_asset_without_its_note_is_not_read` | none | watcher on `X.assets/a.png` with no `X.md` (`visit_asset`): files read | 1 | 0 | Task 9 (§6) |
| `base_choice_diffs_at_most_20_in_full` | none | merge-base choice among 200 versions (`choose_base`): candidates diffed in full | 200 | 20 | Task 9 (§6) |
