# TODO

Bot behaviour still to build, in order.

1. **Heal targeting, sticking together, packs** (done)
   - Healers select the member before casting (the server casts at the selected target) and
     reselect the enemy afterwards.
   - Bots on the same map, same race, within 3 levels group up on their own (up to 6) through the
     group finder board; the leader waits for members who fall behind; members assist and heal.
   - Walking goes around packs of aggressive monsters; only lone ones are pulled on the way.
   - Solo quests (117: the handler sends the player into an instance of their own, or the quest's
     NPCs live only in instances that take one player, `instance_cooltimes.xml`): a grouped bot
     steps away and plays them alone, leaving the group after 20 min away. Bots also leave groups
     that stopped helping (outleveled, 10 min on another map than the leader, 30 min without quest
     progress) and stay out of groups for 10 min.
   - Groups led by players are left only when the player goes offline; players' invites are
     always accepted.
   - Moving on: when the map has no quest within 4 levels of the bot's, it picks one up on another
     map (closest to its level, fewest teleports/portals it can pay for) and travels there.
   - Stuck on a small piece of navmesh (5 paths in a row not found): given-up quests come back,
     wandering goes farther and may leap. Daevas' leap search no longer misses short jumps.
2. **Inventory and gear**
   - Done: equip the best wearable gear for the class (identifying it first when needed), and
     take the quest reward that improves the bot's gear most.
   - Done: other weapon groups after Ascension (the skill book follows the weapon in hand).
   - Done: bags. With 4 cube slots left (12 when a merchant is within 40 m) a bot sells what it
     doesn't need (not quest items, gear upgrades or potions/useful scrolls) at the nearest
     merchant, and restocks HP potions (and MP for casters) there; with no merchant on the map it
     throws away the cheapest junk.
   - Done: potions below 35 % HP (casters: mana below 25 %) and the class's buff scrolls in hard
     fights.
   - Done: dual wielding. Classes with a dual-wield passive (`wpndual`: scouts, gunners,
     gladiators) put their second-best one-handed weapon in the off-hand.
   - Done: groups share quests. While grouped with another bot, a bot shares its active quests
     (CM_QUEST_SHARE) and members take the ones they would do, so the coordinator's driver
     advances them for everyone.
3. **Market**: list loot on the broker; anything listed too long gets relisted at 50 % of its price
   or lower. Also buy buff scrolls there: no NPC sells them.
   - Take part in the player economy: buy stigmas, gear and other useful items (potions, buff
     scrolls) from other players at the broker, only what is useful to the bot's class (stigmas
     for its class, gear it can wear and that beats what it has).
   - Sell on the broker what the bot has no use for, and when the cube is running out of space.
   - Put the rarest items on the broker instead of selling them to NPC merchants. This changes
     the bag code (`crates/aion-bot/src/bot/bags.rs`): today `to_sell` sells everything not kept
     to the merchant, rare items included. It has to keep items the broker should get (by
     `ItemTemplate.quality`: e.g. RARE and above, by value in price,
     items such as buffs, and medals obtained from siege participation)
     out of the merchant sale and hand them to the broker listing instead.
4. **Abyss fortress sieges**: take part in the sieges the bots can manage, forming alliances when
   a siege starts.
5. **Group instances**: form groups for quests that send the player into a group instance.
   Open-world quests carry no group flag; a later hint could be kill targets rated
   `ELITE`/`HERO`/`LEGENDARY` in `npc_templates.xml`.
6. **Getting out of places with no way out**: when a bot can't get out of where it is (stuck on a
   piece of navmesh that no walk, jump, drop or glide leaves, cut off from every quest goal and
   teleporter), it uses the Return and Escape features to go back to the obelisk it is bound at,
   instead of wandering in place until the run ends.
