# The shared screen frame: refactor plan

Status (2026-11-09): phases 1, 2, 3a and 4 are done in schnattr (`995ff3f`, `8b160c7`,
`ff9766a`, `e5e85da`). Five syncs into the youtr main checkout ran (3b). The last sync copied the
frame of `b9c608c`. Phase 3c, the youtr worker, and the move of youtr to the frame engine run in
youtr. The file list of `frame/` in the code is the current interface. The `Pictures` trait has
`size`, `place(shade, cells) -> bool`, `stand_in_size`, `place_stand_in(shade, cells)`,
`font_size` and `shows_pictures` (default `true`). With `shows_pictures` false, `draw_entry` has
no picture column, and `draw_header` has one row. The sketch below was the target before phase 1.

Phase 4 of `docs/picture-refactor.md` is merged in schnattr (`8f45abc`). The frame of schnattr has
no `kitty` module now. The engine is in the picture module (`src/pictures/kitty/screen.rs`), a
copy of phewr. youtr still uses `frame::kitty`. So `just frame-check ../youtr` reports a drift
(`kitty.rs`, `tests/kitty.rs`, the doc comments of `mod.rs` and `pictures.rs`).

CAUTION: Do not run `just frame-sync` into youtr before youtr takes the picture module (phase 6 of
`docs/picture-refactor.md`). The sync deletes the engine of youtr. The copy in youtr has no edits
of its own. Each sync needs the go of the youtr session.

The engine interface (`pictures::kitty`: `Pixels`, `KittyBackend`, and in `screen`: `Placements`,
`Screen`, `Placing`, `BEGIN_SYNC`, `END_SYNC`, and `terminal_images::TERMINAL_IMAGE_BUDGET`):

- During the draw, the app collects `Placements` (`place(id, cells)`, or `place_under(id, cells)`
  for a picture under the cell grounds). `Placements::cells()` returns a `Vec`.
- After `terminal.draw`, it calls `Screen::flush(out, backend, placements, deleted, pixels)`. The
  `backend` is the `KittyBackend` of the probe at the start. `pixels(id)` gives
  `Pixels { width, height, alpha, data, keep_alpha }`.
- A transfer is `a=T` with its placement (`C=1`, `q=2`). By default, only a new or a moved
  placement goes out (`Placing::Changed`). youtr keeps the placement of every picture on each
  frame with `Screen::default().with_placing(Placing::EveryFrame)` until phase 5 decides.
- After a focus gain, the app calls `focus_gained()`, so the pixels of every picture go out again
  at its next placement.
- It calls `Screen::resized(columns, rows)` at the start of each frame, `cleared()` after an
  explicit clear, and `delete_all(out)` at the quit.
- The app can write `BEGIN_SYNC` before its cells and `END_SYNC` after the flush, so the cells
  and the pictures show in one step.
- Overlays: `Placements::hide()` is the frame interface (an accepted change of step 5). The app
  calls it before it draws an overlay. Then that frame places no picture. The other project can
  drop its own `Hidden` wrapper and call `Placements::hide()`.
- youtr takes the module without `heic`, `jxl` and `turbo` (`default-features = false`) and links
  no native library. If youtr decodes through `sips`, it needs a time limit, as
  `images/converter.rs` in schnattr has. The `allow(unfulfilled_lint_expectations)` on
  `mod pictures;` applies to youtr too, until the next master of phewr.

schnattr and youtr draw the same screen: a list pane with two-row entries, a main pane with a
header, one divider line, a dimmed pane without the focus, a status bar and a help box. Both
projects implement this frame on their own today. This plan moves the frame into one master copy
in schnattr and copies it into youtr.

## Decisions of the maintainer

These decisions are from 2026-11-08:

1. schnattr is the master. Its frame code is older and has more tests. When the two projects
   differ, schnattr wins, except for the four items of decision 3.
2. The projects share the frame as a copied module, not as a crate. schnattr keeps the master copy
   in `src/tui/frame/`. A recipe copies it into youtr and finds a copy that drifted.
3. Four youtr behaviors go into the master copy, because schnattr does not have them:
   - The clock of the status bar redraws at each full minute.
   - The list picture takes its columns from the cell size of the font (`square_columns`).
   - The help box shows one column on a screen narrower than 80 columns.
   - Pictures go out as direct Kitty placements. This is phase 4, after the frame refactor.
4. The work starts after the `dim-pictures` worker of schnattr is merged.

## The frame today

### What is the same

The two projects use the same rules and the same constants for these parts:

| Part | Rule in both projects |
|---|---|
| Split | From 60 columns, the list sits left of the main pane: `max(3/10, 36)` columns, at most half the width. Below 60 columns, the list sits above with 1/3 of the height. |
| Lines | One `│` or `─` in `DarkGray`, without joints. The divider stops at the bar. The header rule stops at the divider. |
| Focus | `dim_pane` sets `Modifier::DIM` on each cell of the pane without the focus. The list draws a dimmed copy of each picture (alpha × 0.5) while it is dimmed: schnattr through `ui::list_dimmed` and the dimmed keys, youtr through `Shade::Unfocused`. |
| Selection | `Black` on `Gray` (palette slots 0 and 7) in the focused pane, a `DarkGray` ground in the other pane, never reversed. |
| Second row | `secondary()`: `DarkGray`, or `DIM` on the accent ground, or `Gray` on the dark ground. |
| Pill | ` N ` in bold `Black` on `Yellow`. The name gets the cut with `…`, never the pill. The name is bold while it has a count or the selection. |
| Header | 4 rows, a picture of at most 12 columns at `x + 1`, the text 2 columns after it. Below 24 columns, one row without a picture. Nothing below 8 x 3. |
| Bar | Ground `Gray` on `Black`. The mode block is ` NAME ` in `REVERSED` and `BOLD`, one letter below 60 columns. `fit_parts` drops parts from the end. `fit_right` drops groups from the left and keeps the time. The separator is 2 spaces. The right side is `White`, with a name of at most 40 cells and `%a %-d %b %H:%M`. |
| Help | `Clear`, then a box with `Borders::ALL`, `Padding::horizontal(1)` and a title. Two columns with headings in bold `Yellow`. |

### What differs

| Part | schnattr (master) | youtr | Plan |
|---|---|---|---|
| Rows below the bar | A command row of 1 to 8 rows. It shows the status text while nothing is typed. | One message row | Each project keeps its own rows. The frame draws the bar and returns the area below it. |
| List picture | Fixed 4 x 2 cells | `square_columns(font, 2)` | The master gets `square_columns` (decision 3). A 1:2 cell gives 4 x 2 as today. |
| List scroll | The selection sticks to the last row. | The scroll moves as little as possible. Two pinned entries and a line stay at the top. | Each project keeps its own scroll. The frame draws one entry. |
| Header fallback | One row below a height of 6 | One row below a height of 13, because the grid keeps one cell of 8 rows | The frame takes the minimum height as a parameter. |
| Clock | No redraw while the app is idle. The clock shows an old minute. | A redraw at each full minute (`until_next_minute`) | The master gets the minute redraw (decision 3). |
| Help columns | `KEY_WIDTH` 11, `TEXT_WIDTH` 24, two columns always | 10 and 26, one column below 80 columns | The frame takes the two widths as parameters and gets the one-column form (decision 3). |
| Help box | The title and " any key closes " at the bottom right | A yellow border and a title | The master style wins. youtr changes its look. |
| Bar middle | Network tabs, the status text (red for an alert), then the hint | The hint only | The frame takes a list of spans. Each project fills it. |
| Lines | `draw_divider` with a widget | `draw_lines` with raw cells, plus the line under the pinned entries | The frame gets `divider()` and `rule()`. youtr draws its pinned line with `rule()`. |
| Text cut | `truncate_width` by grapheme, `display_width` | `truncate` by character, `cut` by word for titles | The frame gets `truncate_width` and `display_width`. youtr keeps its word cut for the grid titles. |
| Pictures | ratatui-image `StatefulProtocol`, one key per place, an LRU of 48 with frame pins | Direct Kitty placements (`a=p`), several placements per picture, an LRU of 256 | Phase 4 |

## Scope of the frame

The frame holds the parts that know nothing about chats or videos:

- The screen split, the divider, the rules and `dim_pane`.
- The styles: `selection`, `secondary`, `pill`, `dim`, `bar` and the mode block.
- One list entry of two rows: the picture box, the name, the pill and the second row.
- The header: the picture box, 4 rows of text, the one-row form and the rule.
- The status bar: the mode block, the middle parts, the right groups, `fit_parts` and `fit_right`.
- The help box: the box, the columns, the headings and the one-column form.
- The text helpers `truncate_width` and `display_width`.
- `square_columns` and `centered_cells` for the picture boxes.
- `until_next_minute` for the clock redraw.
- The trait `Pictures`, so that the frame can place a picture without a picture engine. The trait
  takes the shade of the place (bright, dimmed, header), so the dimmed list pictures of both
  projects go through the frame.
- The left group of the bar with the rectangles of its parts, for the network tabs of schnattr and
  their mouse hits. The time and the icons stay whole while the bar has room, and the left group
  gives way first.

These parts stay in each project:

- The data of an entry, the header rows, the mode names and the hint texts.
- The list scroll, the pinned entries of youtr and the finder list of schnattr.
- The timeline and the command row of schnattr. The grid, the downloads window and the message row
  of youtr.
- The mouse hit tests. The frame returns the rectangles, and each project stores them.
- `age`. schnattr uses the `time` crate and writes "yesterday". youtr uses `chrono`. A shared `age`
  is an open question.
- The picture engine, until phase 4.

## Rules for the frame code

The frame code compiles in two crates with two lint tables. These rules make sure that it passes
both:

- The code must pass the union of both lint tables. schnattr adds `cognitive_complexity` and
  `tests_outside_test_module`. youtr adds `unreachable_pub`, `let_underscore_must_use` and denies
  `unsafe_code`.
- Every item is `pub(crate)` or `pub(super)`, never `pub`, because youtr fails on `unreachable_pub`.
- Names are full words: `frame`, not `f`. youtr has no short names in its `clippy.toml`.
- The frame imports only `ratatui`, `ratatui-image` (`FontSize`), `unicode-width`,
  `unicode-segmentation` and `std`. It imports no `base64`, no `chrono`, no `time`, no `insta`,
  no `image` and no type of either app. `truncate_width` cuts by grapheme, so it needs
  `unicode-segmentation`. The `Cargo.toml` of youtr has `unicode-segmentation = "1"`.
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
  bar.rs       ModeView, BarView, draw_bar(), fit_parts(), fit_right()
  help.rs      HelpView, help_box(), the one-column form
  text.rs      truncate_width(), display_width()
  pictures.rs  the Pictures trait, centered_cells(), place_centered()
  clock.rs     until_next_minute()
  tests.rs     the tests of the frame
  SOURCE       the sha256 of the files above, written by the sync
```

A sketch of the interface, so the phase 1 worker knows the target:

```rust
pub(crate) enum Split { Hidden, Beside(Rect), Above(Rect) }
pub(crate) fn split(area: Rect, list_shown: bool) -> (Rect, Split, Rect);
pub(crate) fn divider(buffer: &mut Buffer, split: Split);
pub(crate) fn rule(buffer: &mut Buffer, row: Rect);
pub(crate) fn dim_pane(buffer: &mut Buffer, pane: Option<Rect>);

pub(crate) struct EntryView<'a> {
    pub(crate) name: &'a str,
    pub(crate) second_row: Line<'a>,
    pub(crate) count: usize,
    pub(crate) selected: bool,
    pub(crate) focused: bool,
    pub(crate) dimmed: bool,
    pub(crate) picture: Option<(&'a str, &'a str)>, // key and URL or path
}
pub(crate) fn draw_entry(
    frame: &mut Frame<'_>,
    pictures: &mut dyn Pictures,
    entry: &EntryView<'_>,
    area: Rect,
) -> Rect;

pub(crate) struct HeaderView<'a> {
    pub(crate) rows: [Line<'a>; 4],
    pub(crate) picture: Option<(&'a str, &'a str)>,
}
pub(crate) fn draw_header(
    frame: &mut Frame<'_>,
    pictures: &mut dyn Pictures,
    header: &HeaderView<'_>,
    area: Rect,
    min_height: u16,
) -> (Option<Rect>, Rect);

pub(crate) struct ModeView {
    pub(crate) name: &'static str,
    pub(crate) letter: char,
    pub(crate) color: Color,
}
pub(crate) struct BarView<'a> {
    pub(crate) mode: ModeView,
    pub(crate) left: Vec<Span<'a>>,
    pub(crate) middle: Vec<Span<'a>>,
    pub(crate) right: Vec<String>,
    pub(crate) time: String,
}
pub(crate) fn draw_bar(frame: &mut Frame<'_>, bar: &BarView<'_>, area: Rect) -> Rect;

pub(crate) enum Shade { Bright, Dimmed, Header }
pub(crate) trait Pictures {
    fn picture(&mut self, key: &str, source: &str, shade: Shade) -> Option<(u32, u32)>;
    fn place(&mut self, key: &str, cells: Rect, shade: Shade);
    fn font_size(&self) -> FontSize;
}
```

The phase 1 worker can change these signatures when the schnattr code needs it. The worker must
keep the rules above.

## The sync

schnattr owns the sync. youtr has no recipe that names schnattr.

- `just frame-sync` in schnattr copies `src/tui/frame/` to `../youtr/src/tui/frame/`. Then it
  writes the sha256 of the copied files to `SOURCE` and runs `cargo fmt --check` and
  `cargo clippy` in both projects. It mirrors only the `.rs` files and removes every other file
  of the copy, except `SOURCE`. It refuses when the copy has edits of its own (its files do not
  match its `SOURCE`), and it lists them. `FRAME_SYNC_FORCE=1` drops such edits.
  `FRAME_SYNC_SKIP_CARGO=1` skips the cargo steps.
- `just frame-check` in schnattr compares the two copies and fails on a difference.
- `just check` in youtr computes the sha256 of its frame files and compares it with `SOURCE`.
  A local edit in youtr then fails `just check`. The error text tells the reader to change the
  master copy and to sync it.
- The doc of `frame/mod.rs` says in both copies: "Two projects share this module. Change it only
  in the master copy, then run the sync."
- A fix that starts in youtr goes into the master copy first. Then the sync copies it back.
- The maintainer commits the synced copy in youtr. The sync changes no git state.

## Phases

Each phase is one herdr worker with the tier `heavy`. Each phase is done only when `just check`
passes in both projects.

### Phase 0: preparation

1. Wait until the `dim-pictures` worker of schnattr is merged.
2. Make sure that both working trees are committed and clean.
3. Make sure that `just check` passes in both projects.

### Phase 1: extract the frame in schnattr

The change is pure code motion. The behavior and the snapshots stay the same.

1. Make `src/tui/frame/` with the files of "The module".
2. Move the generic code of `ui/mod.rs`, `ui/sidebar.rs`, `ui/header.rs`, `ui/status.rs`,
   `ui/help.rs` and `format.rs` into the frame. Leave the chat data in `ui/`.
3. Give the frame the view structs. `ui/` fills them from `App`.
4. Rename short names in the frame to full words (`f` becomes `frame`).
5. Change `pub` to `pub(crate)` in the frame.
6. Move the frame tests into `frame/tests.rs` without `insta`.

Done when:

- `just check` passes, and no `.snap` file changes.
- The frame imports no chat type, no `time` and no `insta`.
- The frame passes the youtr lints. Run `cargo clippy` with `unreachable_pub` and
  `let_underscore_must_use` once to make sure.

### Phase 2: the youtr behaviors in the master copy

This phase changes behavior in schnattr.

1. Add `until_next_minute` to `frame/clock.rs`. The schnattr event loop draws at each full minute,
   so the clock of the bar stays current while the app is idle.
2. Give the list picture `square_columns(font, 2)` in place of the fixed 4 x 2 cells.
3. Give the help box the one-column form below 80 columns. The column widths become parameters.
4. Add a test for each change.

Done when:

- `just check` passes. Each changed `.snap` file is named in the report, with the reason.
- With a cell of 1:2, the list looks the same as before.

### Phase 3: youtr uses the frame

1. Add the `frame-sync` and `frame-check` recipes to schnattr and run `just frame-sync`.
2. Add the `SOURCE` check to `just check` in youtr.
3. Delete the youtr copies of the frame code: in `src/tui/draw/` the split, the lines, `dim_pane`,
   the styles, the entry, the header and the bar, and in `src/tui/help.rs` the box.
4. Delete `truncate` in `src/tui/format.rs` and use `truncate_width`.
5. Keep `cut` for the grid titles.
6. Fill the view structs from the youtr `App`. Keep the pinned entries, the grid, the downloads
   window and the message row in youtr.
7. Draw the line under the pinned entries with `frame::rule`.
8. Give the header the minimum height of youtr (13 rows).
9. Take the help box style of the master. Remove the yellow border.
10. Done in the master copy (`ff9766a`): the `square_columns` re-export has no `#[cfg(test)]`,
    and the header stand-in box of the master is `square_columns(font, 4).min(12)` columns wide.
    The youtr header can call `frame::square_columns` or use the stand-in box of the frame header.
11. Add `unicode-segmentation = "1"` to the `Cargo.toml` of youtr.

The master shows the help in one column only when two columns do not fit the width and one
column fits the height. youtr shows one column below its two-column width at every height today.
So a low youtr screen keeps two columns after phase 3: the report names this visible change.

Phase 3 runs in three steps. A schnattr worker adds the recipes, and it tests them against a
temporary target (3a). The schnattr orchestrator runs `just frame-sync` once, when the youtr tree
is ready (3b). A youtr worker of the youtr orchestrator does items 2 to 11 in youtr (3c).

Done when:

- `just check` passes in both projects, and `just frame-check` passes in schnattr.
- youtr shows the same screen as before, except for the help box style. The report names each other
  visible change.

### Phase 4: the picture engine

This phase starts only after phase 3 is merged. It needs a decision of the maintainer on each step.

Since `8f45abc`, the engine of schnattr is `pictures::kitty::screen` in the picture module, not
`frame/kitty.rs`. The steps below show the state before that move.

The facts:

- herdr 0.9.5 turns the Unicode placeholders of ratatui-image into its own placements. In youtr
  under herdr, all pictures went away after some scrolling (measured on 2026-11-03).
- Pictures that a program places with `a=p`, `c=` and `r=` stay in herdr. youtr and phewr place all
  pictures this way.
- A clear of the screen (`ESC [ 2 J`) deletes every picture without a placement. ratatui clears the
  screen on each size change, so the engine sends every picture again after a resize.

The steps:

1. Make the youtr file `src/thumbs/kitty.rs` the engine of the frame (`frame/kitty.rs`). It sends a
   picture once (then `a=t`, now `a=T` with its placement) and places it per frame with a diff.
   It gives one picture several placements, so one key can show in several places.
2. Add three parts from phewr (`kitty_output/`, `docs/grid-and-kitty.md`):
   - RGBA (`f=32`) only for a picture with transparent pixels, and RGB (`f=24`) for the others.
   - One synchronized update around each picture write.
   - A budget for the pictures that the terminal stores. The engine deletes the oldest pictures
     that are not on screen above the budget. Ghostty evicts at 320 MB, and herdr stores each
     picture twice.
3. Move schnattr from `StatefulProtocol` to the engine. ratatui-image stays only for the query of
   the cell size, as in youtr today.
4. Remove the separate list keys of schnattr (`avatar:list:`, `stand-in:list:`) where several
   placements replace them.
5. Hide the pictures under an overlay with the `Hidden` wrapper of youtr. A `Clear` does not remove
   a Kitty picture.
6. Use the alpha dimming of `dim-pictures` in both projects: the dimmed copy multiplies the alpha of
   each pixel by 0.5 and goes out as RGBA. The transparent corners of the stand-ins stay
   transparent.
7. Keep the message pictures of schnattr (`Fit`, large sizes) in the budget.
8. Round the corners of the channel and chat pictures and of the stand-ins: an alpha mask with a
   radius of 10 % of the side and a soft edge of about 1 px. The dimmed copy takes the mask
   first. Grid thumbnails and message pictures keep hard corners. schnattr has the mask since
   `2f3f354` (now `pictures::shape::corners::round_corners`, `CORNER_RADIUS`). It is pure and
   uses only `image`, so it moves into the engine with the decode, the dimmed copy and the
   stand-in. The frame stays without the `image` crate. The two projects scale differently today: schnattr
   masks the full bitmap, and ratatui-image scales it into the box with `FilterType::Triangle`,
   which keeps the soft edge. youtr shrinks each box copy to the exact pixel size of its box
   first (`FilterType::Triangle`), then masks it, and the terminal shows it 1:1. The engine
   takes the youtr order, because the engine places pictures without a scale.

Done when:

- `just check` passes in both projects.
- The maintainer scrolled the list and the timeline under herdr, and no picture went away.
- The report gives the memory of the terminal before and after, for the same chat.

## Notes for the session that runs the plan

The plan came from a youtr session. That session knew these facts, and a schnattr session does not
load the youtr memory:

### Rules of youtr

- Do not name schnattr, phewr or viewr in youtr. This covers code comments, doc comments, test
  messages, `AGENTS.md`, `docs/PLAN.md`, `README.md` and the error text of the `SOURCE` check. The
  maintainer removed such names twice. Describe the behavior or the reason instead.
- Before a youtr report, search the youtr diff for `schnattr`, `viewr` and `phewr`.
- A youtr worker follows `.claude/worker-rules.md` of youtr. It runs no git command, also no
  read-only one. It does not edit `docs/PLAN.md`, `AGENTS.md` or `README.md`, and it puts notes for
  them into its report.
- A youtr worker does not change `Cargo.toml`, `Cargo.lock`, `src/main.rs`, `src/model.rs`,
  `src/msg.rs`, `src/config.rs` or `src/paths.rs`. It writes the exact change into its report, and
  the orchestrator applies it.
- youtr workers run with `--review auto`. The orchestrator lists each finding of the pre-review and
  the answer of the worker in the merge report.
- `just check` in youtr runs fmt, clippy with `-D warnings`, nextest, rustdoc and cargo deny. The
  rustdoc step and `doc_markdown` need backticks around code words in doc comments.
  `doc-valid-idents` of youtr allows only `YouTube`.
- A youtr test module above about 300 lines moves into a `tests/` directory with one file per
  topic.

### The state of youtr on 2026-11-08

- The youtr working tree holds uncommitted work of 2026-11-08: the review fixes and a first form of
  the dimmed channel pictures. The maintainer commits it before phase 0.
- The dimmed channel pictures of youtr use the key `<key>:dim:box-<width>x<height>`. They take
  the alpha dimming of `dim-pictures`: the alpha of each pixel times 0.5, rounded, sent as RGBA
  with `f=32`. The cache makes the dimmed copy from the decoded bright copy, so a focus change
  decodes no file. youtr has no 128 px cap, because its copies already have the size of the box.
- The draw of youtr asks for the dimmed copy with `Shade::Unfocused` and for the bright copy with
  `Shade::Focused` (`src/tui/draw/channels.rs`). After a focus change, the other copy shows until
  the wanted copy is ready, so no box goes empty. The header uses `Shade::Header` and stays bright.
- youtr gives one Kitty picture one placement id per place (`Placements` in `src/thumbs/kitty.rs`).
  Before this fix, `All` and `Unwatched` showed the same picture, and only one of them got it.

### Layout facts of youtr that the frame must keep

- Under a header of 4 rows, the header rule is on the same row as the line under the two pinned
  entries (`PINNED_ROWS` = 5). The frame header must keep its rule on row 5 of the pane.
- Below 7 rows, the youtr list is compact: the pinned entries scroll with the channels, and the
  pinned line goes away.
- The youtr grid keeps one whole cell of 8 rows. So the header of youtr falls back to one row below
  a grid area of 13 rows.
- While the help or the downloads window is open, youtr places no picture (`Hidden` in
  `src/tui/draw/pictures.rs`), because Kitty draws pictures above the text.
- The draw of youtr stores the rectangles of the entries and the grid cells for the mouse
  (`ScreenLayout` in `src/tui/mouse/layout.rs`). The frame must return these rectangles.
- The youtr event loop draws only after a change. It drains all waiting messages into one draw, and
  it draws at each full minute for the clock (`src/tui/session/mod.rs`).
- The help texts of youtr are up to 26 columns wide, for example "refresh channels, avatars". The
  schnattr `TEXT_WIDTH` of 24 is too narrow for them, so the widths are parameters.

### Facts for phase 4

- Ghostty gives the DIM text of a terminal about half the brightness (`faint-opacity` 0.5). This is
  the reason for the alpha factor 0.5.
- Without the Kitty protocol, youtr shows no pictures. It logs this at the start.
- phewr places a picture in whole cells only, because herdr shows a pixel offset as a stretched
  picture.

## Risks

- The two lint tables can reject the same code for different reasons. The phase 1 worker must run
  the youtr lints on the frame before the sync exists.
- A sync can overwrite a fix that a youtr worker made in the copy. The `SOURCE` check fails such an
  edit before the maintainer commits it, and `frame-sync` refuses to overwrite it.
- The snapshots of schnattr cover the frame only through the whole screen. A frame change shows as
  a change of many `.snap` files. The report must name them.
- Phase 4 changes the picture path of schnattr completely. It needs a test under herdr and in plain
  Ghostty before the merge.

## Open questions

- Do both projects share `age`? schnattr writes "yesterday" by calendar day, and youtr counts the
  days. A shared `age` needs one time crate or an input in seconds and calendar days.
- Do both projects share the list scroll? schnattr keeps the selection on the last row, and youtr
  moves the scroll as little as possible.
- Does the bar of youtr show its status text in the middle, as schnattr does? youtr shows it in its
  message row today.
- Does agendr or phewr take the frame later? agendr has a list and a main pane too.
