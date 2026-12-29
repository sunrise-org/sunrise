# `PlayPacketRequest::PlayerAction` ordinals 7, 8 and 9

`PlayPacketRequest::PlayerAction::action` is vanilla's `ServerboundPlayerActionPacket.Action` ordinal, and 26.4 inserts `CANCEL_USE_ITEM` after `RELEASE_USE_ITEM`. The field is still an `i32`, so a mod that sends the old numbers compiles and asks for another action.

| Action | 26.3 | 26.4 |
|---|---|---|
| Release use item | 6 | 6 |
| Cancel use item | none | 7 |
| Swap item with offhand | 7 | 8 |
| Stab | 8 | 9 |

Ordinals 0 to 6 are unchanged. A number outside 0 to 9 is refused with `PacketBuildError::UnknownAction`.

## Migration

Send 8 to swap hands and 9 to stab.
