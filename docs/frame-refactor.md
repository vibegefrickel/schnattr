# The shared screen frame

schnattr and youtr draw the same screen. It has a list pane with two-row entries and a main pane
with a header. One divider line, a dimmed pane without the focus, a status bar and a help box
complete it. Both projects share this frame as one module. schnattr holds the master copy in
`src/tui/frame/`, and a recipe copies it into youtr. This file holds the rules of the module and
of the sync.

Status (2026-11-11): the plan of 2026-11-08 is done. Phases 1, 2, 3a and 4 ran in schnattr
(`995ff3f`, `8b160c7`, `ff9766a`, `e5e85da`). Phase 3c ran in youtr. Six syncs copied the frame
into youtr, the last one on 2026-11-11 (youtr `31fbeba`). On 2026-11-16, the maximal layout
added three items to the master copy (`split_boxed`, `pane_box`, `join_rule`, schnattr
`7e92825`). `draw_bar` got a fourth argument `current`, so the tabs scroll to the current one.
youtr must pass it at its one call (`0`, or its current tab). That sync ran on 2026-11-17. On
2026-11-18, `help_box` got rounded corners (`BorderType::Rounded`), then the title after one
line cell like `pane_box` and one cell of padding on every side. `help_size` counts the padding,
so a help needs 2 rows more. Both syncs into youtr ran the same day.
The picture engine of phase 4 moved on into the picture module (`docs/picture-refactor.md`), so
the frame has no `kitty` module. The file list below is the current interface.

## Decisions of the maintainer (2026-11-08)

1. schnattr is the master. When the two projects differ, schnattr wins, except for the three
   youtr behaviors of decision 3.
2. The projects share the frame as a copied module, not as a crate.
3. Three youtr behaviors are in the master copy:
   - The clock of the status bar redraws at each full minute.
   - The list picture takes its columns from the cell size of the font (`square_columns`).
   - The help box shows one column on a screen narrower than 80 columns.

## Scope

The frame holds the parts that know nothing about chats or videos:

- The screen split, the divider, the rules and `dim_pane`.
- The styles: `selection`, `secondary`, `pill`, `dim`, `bar` and the mode block.
- One list entry of two rows: the picture box, the name, the pill and the second row.
- The header: the picture box, 4 rows of text, the one-row form and the rule.
- The status bar: the mode block, the middle parts, the right groups, `fit_parts` and `fit_right`.
  The left group returns the rectangles of its parts, for the network tabs of schnattr and their
  mouse hits. The time and the icons stay whole while the bar has room. The left group gives way
  first.
- The help box: the box, the columns, the headings and the one-column form. The column widths are
  parameters.
- The text helpers `truncate_width` and `display_width`.
- `square_columns` and `centered_cells` for the picture boxes, and `until_next_minute` for the
  clock.
- The trait `Pictures`. The frame places a picture through it, without a picture engine. The
  trait takes the shade of the place (bright, dimmed, header). With `shows_pictures` false,
  `draw_entry` has no picture column, and `draw_header` has one row.

These parts stay in each project:

- The data of an entry, the header rows, the mode names and the hint texts.
- The list scroll, the pinned entries of youtr and the finder list of schnattr.
- The timeline and the command row of schnattr. The grid, the downloads window and the message
  row of youtr.
- The mouse hit tests. The frame returns the rectangles, and each project stores them.
- `age`. schnattr uses the `time` crate and writes "yesterday". youtr uses `chrono`.
- The picture engine. Both projects use the picture module of phewr.

## Rules for the frame code

The frame code compiles in two crates with two lint tables. These rules make sure that it passes
both:

- The code must pass the union of both lint tables. schnattr adds `cognitive_complexity` and
  `tests_outside_test_module`. youtr adds `unreachable_pub`, `let_underscore_must_use` and denies
  `unsafe_code`.
- Every item is `pub(crate)` or `pub(super)`, never `pub`, because youtr fails on `unreachable_pub`.
- Names are full words: `frame`, not `f`. youtr has no short names in its `clippy.toml`.
- The frame imports only `ratatui`, `unicode-width`, `unicode-segmentation` and `std`. The
  cell size is its own `pictures::CellSize`. It imports no `base64`, no `chrono`, no `time`, no
  `insta`, no `image` and no type of either app.
- The inputs are plain view structs, for example `EntryView` and `BarView`. The frame reads no app
  state.
- The tests use `TestBackend` and plain asserts, because youtr has no `insta`. The snapshots of
  schnattr stay in schnattr.
- The comments follow ASD-STE100. They name neither project.
- `rustfmt.toml` is the same in both projects. The sync runs `cargo fmt --check` in both.

## The module

```text
src/tui/frame/
  mod.rs       the module doc, the re-exports, the copy note
  split.rs     Split, split(), list_width(), NARROW_BELOW
  lines.rs     divider(), rule(), dim_pane()
  style.rs     selection(), secondary(), pill(), dim(), bar()
  entry.rs     EntryView, draw_entry(), square_columns()
  header.rs    HeaderView, draw_header()
  bar.rs       ModeView, BarView, BarText, draw_bar(), fit_parts(), fit_right()
  help.rs      HelpView, help_box(), the one-column form
  text.rs      truncate_width(), display_width()
  pictures.rs  the Pictures trait, Shade, centered_cells(), place_centered()
  clock.rs     until_next_minute()
  tests/       the tests of the frame, one file per topic
  SOURCE       the sha256 of the files above, in the copy only, written by the sync
```

## The sync

schnattr owns the sync. youtr has no recipe that names schnattr.

- `just frame-sync` in schnattr copies `src/tui/frame/` to `../youtr/src/tui/frame/`. Then it
  writes the sha256 of the copied files to `SOURCE` and runs `cargo fmt --check` and
  `cargo clippy` in both projects. It mirrors only the `.rs` files and removes every other file
  of the copy, except `SOURCE`. If the copy has edits of its own (its files do not match its
  `SOURCE`), the sync refuses and lists them. `FRAME_SYNC_FORCE=1` drops such edits.
  `FRAME_SYNC_SKIP_CARGO=1` skips the cargo steps.
- `just frame-check` in schnattr compares the two copies and fails on a difference.
- `just check` in youtr computes the sha256 of its frame files and compares it with `SOURCE`.
  A local edit in youtr then fails `just check`. The error text tells the reader to change the
  master copy and to sync it.
- The doc of `frame/mod.rs` says in both copies: "Two projects share this module. Change it only
  in the master copy, then run the sync."
- A fix that starts in youtr goes into the master copy first. Then the sync copies it back.
- Each sync needs the go of the youtr session. A clean youtr tree does not change this.
- The maintainer commits the synced copy in youtr. The sync changes no git state.
- The snapshots of schnattr cover the frame only through the whole screen. A frame change shows as
  a change of many `.snap` files. The report must name them.

## Rules of youtr for a sync session

- Do not name schnattr, phewr or viewr in youtr. This covers code comments, doc comments, test
  messages, `AGENTS.md`, `docs/PLAN.md`, `README.md` and the error text of the `SOURCE` check.
  Describe the behavior or the reason instead.
- A youtr worker runs no git command, also no read-only one. It does not edit `docs/PLAN.md`,
  `AGENTS.md`, `README.md`, `Cargo.toml`, `Cargo.lock` or the core files of youtr. It writes the
  exact change into its report, and the orchestrator applies it.
- `just check` in youtr runs fmt, clippy with `-D warnings`, nextest, rustdoc and cargo deny.
  `doc-valid-idents` of youtr allows only `YouTube`.

## Open questions

- Do both projects share `age`? schnattr writes "yesterday" by calendar day, and youtr counts the
  days. A shared `age` needs one time crate or an input in seconds and calendar days.
- Do both projects share the list scroll? schnattr keeps the selection on the last row, and youtr
  moves the scroll as little as possible.
- Does the bar of youtr show its status text in the middle, as schnattr does? youtr shows it in its
  message row today.
- Does agendr or phewr take the frame later? agendr has a list and a main pane too.
