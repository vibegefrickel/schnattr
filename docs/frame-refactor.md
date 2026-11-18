# The shared screen frame

schnattr, youtr and later agendr draw the same screen: a list pane with two-row entries, a main
pane with a header, a divider or boxes, a dimmed pane without the focus, a status bar and a help
box. Since 2026-11-19, this frame is the module `frame` of the sibling crate `../tuilibr`.
schnattr uses it as a path dependency and re-exports it as `tui::frame`, so the call sites in
`ui/` did not change. The plan, the rules and the status are in `tuilibr/docs/plan.md`. The
schnattr session orchestrates that plan.

## History

- 2026-11-08: the maintainer decided on a copied module with schnattr as the master, not a crate.
  Phases 1 to 4 of that plan ran in schnattr (`995ff3f`, `8b160c7`, `ff9766a`, `e5e85da`), and
  `just frame-sync` copied the module into youtr. Three youtr behaviors came into the master copy:
  the clock redraws at each full minute, the list picture takes its columns from the cell size,
  and the help box shows one column on a screen narrower than 80 columns.
- 2026-11-16 to 2026-11-18: the maximal layout (`split_boxed`, `pane_box`, `join_rule`,
  `7e92825`), the scrolled tabs (`draw_bar` with `current`), and the help box with rounded
  corners, the title after one line cell and one cell of padding (`2525ea9`, `2e78642`).
- 2026-11-19: the phewr session asked for a third copy. The maintainer decided on one crate
  instead. The frame moved into `tuilibr` as its first module, `pub(crate)` became `pub`, and
  the recipes `frame-sync` and `frame-check` left the justfile of schnattr.

## What stays in schnattr

- The data of an entry, the header rows, the mode names and the hint texts.
- The list scroll and the finder list. The timeline and the omnibox.
- The mouse hit tests. The frame returns the rectangles, and `App::hits` stores them.
- `age` with the `time` crate, and "yesterday" by calendar day.
- The snapshots. They cover the frame through the whole screen, so a frame change in tuilibr
  shows as a change of many `.snap` files. The report must name them.
