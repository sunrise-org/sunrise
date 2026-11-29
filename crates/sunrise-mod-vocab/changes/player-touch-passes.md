# The pickup passes run the touch's sequence (#6126)

The host's and the guests' own pickup passes now run the same sequence as `PlayerRef::touch_item` and `touch_orb`:

- Each pass picks the orb it touches as `Player.aiStep` does, `Util.getRandom(orbs, this.random)` with the player's own random, every tick an orb is in reach, also while `takeXpDelay` runs (before, the host's pass took the first orb in reach and the guests' pass drew from the level's random). Mending chooses the item it repairs with the player's random too (`EnchantmentHelper.getRandomItemWith`).
- The take (`LivingEntity.take`) goes to every client tracking the item, orb, arrow or trident (`ServerChunkCache.sendToTrackingPlayers`) and is its pickup sound and animation: from the host's and the guests' item and orb passes, the guests' arrow and trident pickups, a mob's item pickup, `touch_item` and `touch_orb`. The host's orb pass sends it instead of a positional sound, and the host's item pass now sends one too. An item's take goes after `item_picked_up_post` and before the statistic and the criterion, with the count before `Inventory.add`; the statistic counts that too (`awardStat(ITEM_PICKED_UP, orgCount)`), also when only part of the stack fit. An orb's take is not sent when a `player_exp_cooldown_change` listener discarded the orb.
- While an orb's pickup runs, a `touch_orb` of it from any of its callbacks (`pickup_xp`, `player_exp_cooldown_change`, `player_item_mend`, `player_xp_change`), for any player, is `Ok(false)`.

No hook or method signature changed.
