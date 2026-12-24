# A fox finishes a mod's item

A fox that ate a mod's food kept nothing in its mouth when the item's finish returned a remainder without a `use_remainder` component, unlike vanilla's `Fox.aiStep`, which keeps what `finishUsingItem` returns. `living_entity_use_item_finish` is now also asked then, on the server, with the fox's entity id in `entity`. Vanilla items in a fox's mouth do not ask it. A listener that assumed a finishing mob could only be a player should check `entity`.
