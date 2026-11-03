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
3. **Market** (done)
   - Bots use the broker on maps that have one (none in Poeta/Ishalgen). Loot worth more there
     (tradeable and RARE or better, or buff scrolls for the other class line) is held back from
     merchants, the 6 most valuable stacks; the rest goes to the merchant as before.
   - A visit collects sold and expired listings, takes back listings up a day or more (fewer than
     7 of 8 days left) and relists them at half price (expired ones too), and lists up to 10:
     5 % under the cheapest listing of the item, else the merchant price × `--broker-price-factor`
     (default 3); never under the merchant price (then the merchant gets it).
   - Buying: gear that beats what the bot wears (best gain per kinah, one per slot) and buff
     scrolls of its class (up to 5), with at most 40 % of the kinah above 2000, never its own
     listings. `--broker-first` sends the first bot to the nearest broker for testing.
4. **Stigmas** (built, unit-tested; live test pending on level-20 bots)
   - The stigma quests (Elyos 1929, Asmodian 2900) unlock the slots: their step that waits for
     the quest stigma to be equipped (`onEquipItemEvent`) is a quest task now.
   - Slots: 1/2/3 regular from level 20/30/40, advanced 1/2/3 from 45/50/55, filled in order.
     The bot wears the stigmas whose skills its skill book would cast (attacks first, then
     heals, then buffs), only into empty slots, and only with the equip fee (25 000 kinah,
     LEGEND 50 000, UNIQUE 100 000) plus a reserve on hand.
   - Stigma bundles and sacks are opened; selectable ones (the quests' Stigma Support Bundle)
     get the best stigma for the bot picked (SM_SHOW_DECOMPOSABLE → CM_SELECT_DECOMPOSABLE).
   - Stigmas of the bot's class and unopened bundles are kept; other classes' go to the broker.
     The broker buys one stigma per visit for a free slot no held stigma fills.
   - Not done: no NPC sells 4.8 stigmas (none in the server data); swapping a worn stigma for a
     better one; enchanting (charging) stigmas.
5. **Abyss fortress sieges**: take part in the sieges the bots can manage, forming alliances when
   a siege starts.
6. **Group instances**: form groups for quests that send the player into a group instance.
   Open-world quests carry no group flag; a later hint could be kill targets rated
   `ELITE`/`HERO`/`LEGENDARY` in `npc_templates.xml`.
7. **Getting out of places with no way out** (done)
   - A bot whose goals that lead elsewhere (quest goals, teleporters and flights, the group
     leader, merchants, brokers, obelisks) have all found no path for 5 minutes, with no leap or
     flight started meanwhile, casts Return (on the ground, 20 min cooldown) or else Escape
     (also in the air, 1 h cooldown) and the server takes it to its bound obelisk. Not in
     instances (those are left and relogged out of), not when that obelisk is right here.
   - Bots saved off the navmesh (inside the ground or above it) step onto the nearest navmesh
     up to 30 m up or down first; walks follow the ground between path corners, so they don't
     end up there any more.
   - `--escape-first` makes the first bot cast at once, and again a minute after an interrupted cast (testing).
