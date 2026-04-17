## Plan: Search-First Online Music + Synced Lyrics

Replace the local file explorer flow with a search-first TUI flow: user types a song name, app auto-picks the first online result, downloads audio via yt-dlp 2.7.2, fetches synced lyrics (YouTube captions first, LRCLIB fallback), plays through existing audio engine, and toggles Spectrum/Lyrics with C while cleaning temp files when playback ends.

**Steps**
1. Phase 1 - Core state/model migration: replace explorer-centric state in App with search-centric state and player view state. Remove ExplorerEntry/explorer path list fields and add Search mode input state, async job state, lyric payload state, and player sub-view enum (Spectrum/Lyrics). *blocks steps 4, 5, 7, 8, 9*
2. Phase 1 - New online and lyric modules: add a module for online fetching/downloading orchestration and a module for lyrics parsing/lookup. Include types for search request/result, download metadata, synced/plain lyric structures, and active lyric line resolution by playback time. *parallel with step 1 after interfaces are agreed*
3. Phase 1 - Dependency changes: in Cargo.toml remove unused file manager dependency and add yt-dlp 2.7.2 + required runtime/network/JSON crates for worker + LRCLIB calls. Keep current rodio/ratatui stack unchanged. *depends on step 2 interface decisions*
4. Phase 2 - Background online pipeline: create a dedicated worker (thread + tokio runtime) that receives search queries, finds first YouTube result, downloads best audio stream to temp cache, extracts subtitle/caption data, and returns resolved track metadata plus lyric payload. *depends on steps 1-3*
5. Phase 2 - Lyrics source priority/fallback: implement source priority exactly as decided: YouTube subtitles/captions first for synced timing; fallback to LRCLIB syncedLyrics; fallback again to LRCLIB plainLyrics while staying in lyric view. *depends on step 4*
6. Phase 2 - Playback integration: when worker result arrives, load the downloaded file into existing AudioEngine flow, build spectrum cache for that file, switch to Player mode, and reset playback/visual/lyric cursors. Keep auto-pick-first behavior and robust user-facing status messages. *depends on steps 4-5*
7. Phase 2 - Temp file lifecycle and end-of-track cleanup: tag downloaded tracks as temporary, stop replay loop for single-temp-track completion, delete temp file immediately when playback finishes, and perform final cleanup on app shutdown. *depends on step 6*
8. Phase 3 - Input handling rewrite: replace explorer keymap with search-input keymap (typing, backspace/delete, cursor movement, Enter submit). Preserve q and Ctrl+C quit behavior; reserve plain c/C in player mode for Spectrum/Lyrics toggle. *depends on steps 1 and 4*
9. Phase 3 - UI rewrite: replace explorer panel with Search panel (input box + loading/error/result status) and update player top panel rendering to switch between spectrum chart and synced/plain lyric panel based on c/C toggle. Update footer help text accordingly. *depends on steps 1, 6, and 8*
10. Phase 3 - Startup flow change: remove required music-directory startup argument and initialize app directly in Search mode with empty query. *depends on step 1*
11. Phase 4 - Tests and reliability checks: add targeted tests for lyric timestamp parsing and active-line selection, plus cleanup policy tests for temp tracks. Add integration-level checks for worker success/failure state transitions. *depends on steps 2, 6, and 7*
12. Phase 4 - Validation pass: run compile/tests and perform manual run-through covering search submit, auto-play, C toggle, synced/plain fallback, and post-playback temp deletion. *depends on all prior steps*

**Relevant files**
- /home/sapnap/Documents/Code/Cpp/tui_music_player/Cargo.toml - remove local file-manager dependency and add online fetch/runtime dependencies.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/main.rs - remove directory parsing requirement and bootstrap Search mode startup.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/app.rs - primary migration point for mode/state/input/tick pipeline and temp-file cleanup behavior.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/ui.rs - render Search panel and Lyrics/Spectrum toggle panel in player view.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/audio.rs - minor integration hooks if needed for end-of-track non-loop + cleanup handoff.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/spectrum.rs - reused analysis pipeline for downloaded audio files.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/online.rs - new module for yt-dlp search/download and provider orchestration.
- /home/sapnap/Documents/Code/Cpp/tui_music_player/src/lyrics.rs - new module for subtitle/LRC/plain lyric parsing and active-line logic.

**Verification**
1. Run cargo check and cargo test and confirm no compile/test failures.
2. Launch app without a music directory argument and confirm Search panel is initial view.
3. Submit a query and confirm first result auto-selection, download status updates, then playback start.
4. Confirm c/C toggles Spectrum <-> Lyrics in player mode, while Ctrl+C still exits.
5. Validate lyric rendering behavior: synced highlight when timestamps exist, plain text fallback when synced data is unavailable.
6. Confirm end-of-track behavior deletes temporary downloaded audio file immediately and updates status message.
7. Confirm quitting mid-playback also cleans any remaining temporary downloads.

**Decisions**
- Audio source implementation: yt-dlp crate 2.7.2 (GPL-3.0), as explicitly chosen.
- Result selection: auto-pick first result and play immediately.
- Synced lyric priority: YouTube subtitles/captions first, LRCLIB fallback.
- Plain lyric fallback: stay in lyric view with plain text.
- Startup behavior: Search mode first; no required music-directory argument.
- Scope included: search -> fetch -> play one selected online result with spectrum/lyrics toggle and cleanup.
- Scope excluded: multi-result browser UI, playlist queue management, account-auth cookie management UI.

**Further Considerations**
1. Subtitle language selection default should be English-first then any-available to maximize sync success.
2. yt-dlp/network failures should include retry/backoff and explicit, non-blocking status states in the search panel.
3. GPL-3.0 dependency implications should be considered for downstream distribution workflow.


│Message: Failed to start playback: unable to begin playback for downloaded track: unsupported or unreadable audio file: /tmp/tui_music_player_cache/downloads/1-xGerv5FOk_1_177641428│
