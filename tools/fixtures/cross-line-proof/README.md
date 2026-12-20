# Cross-line proof fixture

One small mod made for whichever game line the test builds it for. It has:

- a **native part**: `BlockPart::random_tick` on the block `cross_line_proof:ticker`, attached in
  `Hooks::register`;
- **content**: that block, the item `cross_line_proof:token` and the recipe that crafts it
  (`data/` and `assets/`).

`sunrise-mod.toml` carries the placeholders `GAME` and `HEAD` in `[native]`; no file here names a game line.
The tests copy the folder and fill them in:

- `crates/sunrise-mod-package/tests/cross_line_proof.rs` reads the copy as a package for the line the
  game implements (`sunrise_core::version::VERSION_ID`) and for another line. No SDK is needed.
- `crates/cargo-sunrise-mod/tests/cross_line_proof.rs` (daily, `own-sdk`) builds the copy against the run's
  SDK, starts a dedicated server with it, then starts the same installation with the build identity of
  another game build: the game must refuse it by name.

At startup the mod reports what it found in the loaded game and ends the run, as the other native fixtures
of the daily do (`m2m_mod_events`, `convention_tags`).
