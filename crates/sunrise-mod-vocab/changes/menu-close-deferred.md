# MenuRef::close deferred commit, unified menu_extra MAX_DATA, and persistent AttachedStacks bounds

- `MenuRef::close` inside a client transaction now defers sending `ContainerClose`
  and tearing down the local container screen until the outermost client transaction
  commits; aborting the transaction or replacing the menu before commit drops the
  close. Returning `true` means accepted for commit (or closed immediately outside
  a transaction); returning `false` means refused (including send-credit backpressure
  or an unavailable play hold incarnation while joined and not reconfiguring).
- `sunrise:menu_extra` now uses one extra-data budget (`1,048,547` bytes, vanilla's
  1 MiB clientbound custom payload limit minus the 29-byte rev-3 envelope) across all
  revisions for both `menu_extra_data` and `PlayerRef::open_mod_menu`. For revisions
  1 and 2, this is 8 bytes stricter than the previous `1,048,555`-byte budget.
- Persistent `AttachedStacks` stock handlers now refuse writes whose slot index or
  amount exceeds `i32::MAX` (NBT `Int` bounds) at write time, preventing whole-inventory
  save loss; non-persistent `AttachedStacks` handlers remain unrestricted.
