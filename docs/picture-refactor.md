# The shared picture module

phewr, schnattr and youtr each decode, shape and send pictures to the terminal. phewr does this
best: it is the fastest, it has the most formats, and it measured each step. So phewr owns one
picture module, and schnattr and youtr hold a copy of it. youtr holds the screen frame of
schnattr the same way (`docs/frame-refactor.md`). This file holds the decisions, the interface
and the sync. The master of the plan, with the status of each phase, is
`docs/picture-refactor.md` in phewr. `docs/plan.md`, section 5.6, says how schnattr uses the module.

Status (2026-11-11): phase 4 is merged in schnattr (`8f45abc`), and the syncs of phases 4b and 5
followed. youtr took the module in phase 6. Phase 7, the test matrix, is open. The "Pictures"
checks of `docs/todo.md` are the scenarios of schnattr, and the maintainer runs them.

## Goals

1. The same picture code in the three projects, with one owner: phewr.
2. Every picture shows, stays on screen, and comes back after a scroll, a resize, a focus change
   and an overlay. This applies in Ghostty, in Kitty, in WezTerm and inside herdr.
3. The time to the first picture, the bytes on the wire and the memory of the terminal are as low
   as phewr has them, or lower.
4. A terminal without the Kitty graphics protocol shows text, and the app says so once.
5. Each project keeps its own data: the files of phewr, the attachments of schnattr, the
   downloads of youtr.

## Why the pictures went away under herdr

herdr 0.9.5 keeps its own Kitty image store and relays pictures to the host terminal. When the
geometry of a placement changes while a transfer waits, herdr resets its delivery cache and
uploads every picture again (`herdr-issue-kitty-graphics-performance.md` in `~/Projects/dev`,
finding 2). The old engine of schnattr sent every picture inline (`t=d`), all new pictures in one
frame, and every placement again on each frame. A scroll then lost pictures. The module avoids
this: it uses `t=t`, at most 4 MB per pass and only changed placements. On 2026-11-11, ten
scrolls under herdr lost 0 pictures.

## Decisions of the maintainer (2026-11-09)

1. **A copied module, not a crate.** phewr keeps the master copy in `src/pictures/`. The code
   must pass the union of the lint tables of the three projects.
2. **Built from source, no release.** There is no release, no package and no installer for any of
   the projects. schnattr and phewr link the Homebrew `libheif` and `jpeg-turbo` at build time, so
   all decoders (`turbo`, `heic`, `jxl`, `sips`) run there. youtr decodes only JPEG, PNG and WebP
   thumbnails and links no native library: it takes the module with `heic`, `jxl` and `turbo`
   turned off.
3. **The frame engine moved.** `frame/kitty.rs` went into `src/pictures/kitty/`, merged with the
   phewr output. The frame keeps only the `Pictures` trait and stays free of pictures.
4. **Only changed placements.** Only a new or a moved placement goes out, as in phewr. The resend
   after a focus gain stays.

## The module

```text
src/pictures/
  decode/    the routes: the image crate, turbo (feature), heic (feature), jxl (feature), sips
             and qlmanage (macOS), embedded previews, the EXIF orientation, color management to
             sRGB, HDR tone mapping
  resize/    fast_image_resize: fit, cover, exact, the whole-cell pad
  shape/     the box copy of a place: the 1 px inset, round_corners (10 % of the shorter side),
             the alpha dim (x 0.5), the tile cut, the long-side cap
  jobs/      the decode pool: a bound on parallel decodes, the order of the screen, a panic guard,
             the memory LRU with frame pins, an optional disk cache of thumbnails
  kitty/     the probe, the transfer medium, the terminal store with its budget, the placements
             with ids and a z index, the per-pass byte cap, the synchronized update, the deletes,
             the resend after a clear, the cell size, the self check of the placements
```

The module builds and passes its tests with `heic`, `jxl` and `turbo` turned off. Each project
declares the dependencies of the module in its own `Cargo.toml`, with the same versions as phewr:
`image`, `fast_image_resize`, `moxcms`, `jxl-oxide`, `kamadak-exif`, `turbojpeg`, `libheif-rs`,
`base64`, `rayon` and `lru`. The `kitty-*` features turn on the parts of the Kitty layer.

The interface for an app:

- The app gives a source (a path, or bytes from a download) and a key.
- The app asks for a place: a key, the cells, and a shape (`Chat`, `Message`, `Tile`, `Fitted`,
  `Fullscreen`) with a shade (bright, dimmed) and a layer (above the text, under the cells).
- After the draw of ratatui, the app calls one flush. The flush writes the deletes, the
  transfers up to the byte cap, and the changed placements, in one synchronized update.
- Events from the app: resize, clear, focus gain, overlay on, quit.

What stays in each app:

- the stand-in picture of schnattr
- the download of youtr
- the folder scan, the video and the loops of phewr
- the keys of each app for its pictures

## The rules of the Kitty layer

These rules make the output fast and keep every picture on screen:

1. **Transfer medium.** A local terminal gets `t=t`: the pixels go into a temp file, and the
   terminal reads and deletes it. A transfer then is about 100 bytes on the pty. If the session
   runs over SSH or the probe fails, the transfer is `t=d` or a PNG (`f=100`). An environment
   variable overrides the choice (`SCHNATTR_KITTY_TRANSFER`).
2. **Pixel format.** RGB (`f=24`) for an opaque picture, RGBA (`f=32`) only with transparent
   pixels.
3. **Byte cap per pass.** A pass writes at most 4 MB of new pixels, in the order of the screen,
   the cursor first. The next frame continues. A picture without its pixels in the terminal shows
   its placeholder text until it arrives.
4. **Placements.** One placement id per place. Only a new or a moved placement goes out. A
   placement that leaves the screen gets its delete. A z index below the cell grounds puts a
   picture under the cells (the more tile of schnattr).
5. **Terminal store.** The layer counts 4 bytes per pixel and stays under a budget of 128 MB. Above
   it, the oldest pictures off screen get `a=d,d=I`. A clear or a focus gain keeps their ids for a
   later delete (`maybe_stored`).
6. **Recovery.** After a resize, a clear, a focus gain or the end of an overlay, the next passes
   send the pictures on screen again. They stay within the byte cap.
7. **Self check.** The layer can place with `q=1` (`Screen::with_self_check`). Then the terminal
   answers an error for a picture that it does not hold (`ENOENT`), and the layer sends that
   picture again. The app feeds the APC answers through `AnswerKeys`, next to the key events.
   schnattr leaves the self check off, because it loses no picture.
8. **No pixel offsets.** No `X=` or `Y=`, because herdr stretches such a picture. A box copy has
   whole cells, padded with transparent pixels.
9. **Synchronized update.** One update around the cells of ratatui and the picture writes of a
   frame.

## The sync

phewr owns the sync. A change of the module starts in the phewr repository.

- `just pictures-sync <target>` in phewr mirrors the `.rs` files of `src/pictures/` into
  `<target>/src/pictures/` and the fixtures of the module tests into `<target>/tests/fixtures/`.
  It writes a `SOURCE` file with the sha256 sums into each copy. Then it runs `cargo fmt --check`
  in both projects and clippy in the target. If a copy has edits of its own, the sync refuses
  before it changes a file and lists them. `PICTURES_SYNC_FORCE=1` drops them.
  `PICTURES_SYNC_SKIP_CARGO=1` skips the cargo steps.
- If a copy drifted from the master, `just pictures-check <target>` in phewr fails.
- A sync into a project needs the go of the session of that project.
- The maintainer commits the synced copy. The sync changes no git state.
- Never edit `src/pictures/` in schnattr. A fix goes into phewr first, then the sync brings it.

## Phases

| Phase | Content | State |
|---|---|---|
| 1 | The module in phewr, pure motion | done in phewr |
| 2 | One Kitty layer: the frame engine of schnattr merged into `pictures::kitty` | done in phewr |
| 3 | The shapes and the caches in the module | done in phewr |
| 4 | schnattr takes the module | done, `8f45abc` |
| 4b | The `kitty-*` features, moxcms 0.9.2, the `sips` time limit | synced, 2026-11-11 |
| 5 | The self check of the placements, off by default | synced, 2026-11-11 |
| 6 | youtr takes the module without the native decoders | done in youtr |
| 7 | The test matrix: each app, each terminal, each scenario | open, the maintainer runs it |

The test matrix of phase 7: Ghostty, Ghostty inside herdr, Kitty, WezTerm, Terminal.app (text
only) and SSH to the same Mac. The scenarios are:

- the first start
- ten scrolls up and down
- a resize
- a focus change to another app and back
- the help overlay
- a chat with more than 500 pictures
- the quit

When no picture goes away, and each measure is equal to or better than the baseline of phewr,
the plan is done.
