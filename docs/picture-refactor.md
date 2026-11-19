# The shared picture module

phewr, schnattr and youtr decode, shape and send pictures to the terminal with one module. Since
2026-11-19, that module is `tuilibr::pictures` of the sibling crate `../tuilibr` (phase 3 of
`tuilibr/docs/plan.md`). schnattr uses it as a path dependency with the features `turbo`, `heic`,
`jxl` and `sips`, and its tests get the helpers through the dev-dependency feature `test-support`.
The rules of the module and of its Kitty layer are in `tuilibr/docs/pictures.md`. `docs/plan.md`,
section 5.6, says how schnattr uses the module.

## History

- 2026-11-09: the maintainer decided on a copied module with phewr as the master. The old frame
  engine of schnattr merged into `pictures::kitty`, and `just pictures-sync` in phewr copied the
  module into schnattr (`8f45abc`) and youtr. Under herdr, the module lost 0 pictures in ten
  scrolls on 2026-11-11, where the old engine lost pictures on each scroll.
- 2026-11-19: the module moved from phewr `fc6e7af` into tuilibr. The `kitty-*` features, the
  copy, `tests/fixtures/` and the module dependencies left schnattr. `main` sets the app name with
  `set_app_name`, so the temp files, the threads and the `SCHNATTR_*` variables keep their names.

## What stays in schnattr

- The stand-in picture (`tui/images/stand_in.rs`), the cache of the box copies (`tui/images/mod.rs`),
  the `Pictures` implementation of the frame and the keys for the pictures.
- The "Pictures" checks of `docs/todo.md`, which the maintainer runs in a real terminal.
