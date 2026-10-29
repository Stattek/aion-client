# TODO

Bot behaviour still to build, in order.

1. **Heal targeting, sticking together, packs** (done)
   - Healers select the member before casting (the server casts at the selected target) and
     reselect the enemy afterwards.
   - Bots on the same map, same race, within 3 levels group up on their own (up to 6) through the
     group finder board; the leader waits for members who fall behind; members assist and heal.
   - Walking goes around packs of aggressive monsters; only lone ones are pulled on the way.
2. **Inventory and gear**
   - Done: equip the best wearable gear for the class (identifying it first when needed), and
     take the quest reward that improves the bot's gear most.
   - Left: keep bags from filling up (sell to merchants, discard junk), use buff items (scrolls,
     potions) when fighting, other weapon groups after ascension (the skill book has to follow
     the equipped weapon), dual wielding.
   - Group play: members only escort the leader, so their own quests stand still; a group should
     pick quests its members share.
3. **Market**: list loot on the broker; anything listed too long gets relisted at 50 % of its price
   or lower.
4. **Abyss fortress sieges**: take part in the sieges the bots can manage, forming alliances when
   a siege starts.
5. **Group instances**: form groups for quests that send the player into a group instance.
