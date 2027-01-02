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
   - A visit collects sold and expired listings and lists up to 10: 5 % under the cheapest
     listing of the item, else the item's price × `--broker-price-factor` (default 3); when that,
     less the 2 % fee, isn't more than a merchant pays (20 % of the item's price), the merchant
     gets it.
   - Listings stay up until they sell or the server expires them (8 days). The server puts an
     expired listing into the seller's settle list at the broker (not the mail) and shows the
     settle icon at login: that sends the bot to a broker on its map, however far, and what comes
     back unsold goes to a merchant. `--broker-relist-hours N` (Makefile `BROKER_RELIST_HOURS`,
     default 0 = off): a listing up N hours is taken back and listed again at
     `--broker-relist-percent` (75) of its price, to the merchant once that is no more than he
     pays; listings from earlier runs are aged by the server's whole days left. (Until 2026-11-13 every listing was taken back after a day
     and relisted at half price, never under the item's full price: 209 take-backs against 65
     listings in one run, most of it ending at merchants. That emptied the broker.)
   - Stacks of one item are put together before listing (CM_SPLIT_ITEM onto the other stack, up
     to `max_stack_count`): one listing instead of several.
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
5. **Abyss fortress sieges** (built, unit/data-tested; live test pending: needs Daevas of level 30
   with the Abyss entry quests done, and a siege started with `//siege start 1131`)
   - Daevas of level 30+ join a siege of a lower Abyss fortress (boss level ≤ 45: Siel's Western
     1131 and Eastern 1132, Sulfur 1141) that their race doesn't hold, as attackers; group members
     join the fortress another member of their group is on, whatever their level. They come after
     the siege starts (the server moves everyone of another race out of the fortress then).
   - On the way: teleports and portals to Reshanta (the Abyss gate statues need quest 1044 /
     2042; portal quests and prices now count), then through the air to open ground outside
     the nearest gate, where they wait up to 2 min for group members.
   - Through the air (`bot/airways.rs`, any goal on a map where flying is allowed everywhere):
     a chain of flights from island to island, searched (A*) over landing spots all over the
     map's navmesh, each flight within one flight time; land, wait for the flight time, take
     off again. A teleport or flight transport from the island the bot stands on is taken
     first when that is quicker (teleports that stay on the map are shortcuts now, like flight
     transports: the Abyss landings' teleporters to the Shards of Latesran; those into a
     fortress only for the race that holds it). Data test: from Teminon and Primum to all three
     lower fortresses in 2-5 flights, 6-14 min.
   - Fortress shields (`make nav` writes `nav/shields.txt`: the meshes with material 11 in
     the geodata, as the server's `SiegeShield`): flights and walks never go through the
     shield of a fortress our race doesn't hold. The shield is the dome over the walls, not
     the FORT zone (that takes in the whole island).
   - In order: the gate in the way, guards along the way, the shield's field generator, the boss, as
     one force (TODO 46); attackers are fought first.
   - Fixed 2026-11-14 (found by simulating on the Reshanta navmesh, not live): the gathering
     spot was looked for outside the FORT zone, where there is no ground (every bot left with
     "no staging spot"); island hops only looked along the straight line to the goal (Elyos
     never got off Teminon); a death now leads back to the gate.
   - They leave when the siege is over or the fortress is theirs, after 5 deaths, or after 20 min
     at the fortress with nothing to attack, and don't join that fortress again for 70 min (5 min when
     they found no way to the Abyss).
   - `--siege-first` (`make run FIRST=siege`): the first bot joins any siege going on (upper fortresses
     too, any level), its group with it. Gates (5.6 M HP) aren't scaled by the siege HP settings
     (`gameserver.siege.health.multiplier.fortress` scales only LEGENDARY bosses): `//damage` a
     gate to test.
   - Not done: defending our race's fortresses, artifacts, alliances, siege weapons, kisks;
     the upper fortresses' routes are untested; shields count as up even after the generator
     died (the server's shield state isn't read); flights don't avoid rock, only shields.
6. **Group instances and `[Group]` quests** (built, unit/data-tested; live test pending: the first
   group instance, Nochsana Training Camp, takes level 25, Fire Temple 27, so it needs 4-6 bots
   of one race at 27-28). Switch `--instances` (on by default, `--no-instances` turns it off;
   Makefile `INSTANCES`, default 1).
   - Which quests: one with an NPC (to talk to, kill, loot, use) found only in instances for 3
     or 6 players (354 quests, 38 instances), and every quest whose name starts with a `Group`
     tag (`[Group]`, `[Spy/Group]`, …: the open world's group flag). `[Alliance]`/`[League]`
     quests and instances of other sizes (233) are never taken: no alliances.
   - Waiting for a party: such a quest is neither picked up, played nor taken when shared until
     the bot is in a group of 3 or more (members online) and its level is inside the instance's
     range (`instance_cooltimes.xml`). It isn't shelved, it just waits; everything else goes on.
   - Recruiting: the bot looks at the group board at once and posts or joins
     `LFG <instance or quest> #<instance map> @<map>`. Bots after the same instance apply from
     other maps too and travel to the leader. In a party, goals that take the party drive first.
   - The door: the driver waits at the instance's portal until every member who may enter is
     within 30 m, at most 3 minutes; then in with 3 or more, else the quest waits 10 minutes.
     The server puts the others into the same instance as they take the portal. Refusals are
     read (group needed, entry cooldown, level, alliance only, the portal's "no right" page)
     and keep the instance out of routes for 5 minutes to an hour.
   - Inside: the party stays while a member has a goal there (a goal leading out, or a member
     who didn't get in, doesn't drive). The dead wait 30 s for a resurrection, then revive at
     the instance's start (CM_REVIVE 6) instead of the bind point. Three wipes or 45 minutes:
     the run is given up and the instance's quests wait an hour. The leave rules (other map,
     no progress, levels) rest during a run.
   - Out: through the exit portal when the data has one; else the bots leave the group and the
     server moves them to the instance's exit 30 s later (16 of the 38 have no exit portal).
   - A player's party (always, whatever the switch): bots follow the player into a group
     instance with any group size, fight and heal there, revive at the start, and leave when
     the player does (exit portal, else the leave button). A refusal at the door: they wait
     outside and whisper, trying again when the player changes map or after 5 minutes.
   - `--instance-first` (`make run FIRST=instance`): the first bot gets a party for the nearest group
     instance of its level and leads it in without a quest, hunts there up to 10 minutes.
   - Entries: the server tells each player how many entries of every instance are used and
     when the count resets (SM_INSTANCE_INFO: all at login, a member's when they go in, the whole
     group's when asked with CM_INSTANCE_INFO). An instance with no entry left is closed to the
     bot until the reset: its quests wait, it isn't recruited for or routed to. At the door the
     driver doesn't wait for members who have none left, and gives up at once when the rest is
     fewer than three. Coming back into the group's own instance is no entry. A cooldown
     refusal at the door now holds until the reset (15 minutes when the count wasn't known).
   - Loot rolls (all groups, not only instances): a group rolls for every RARE or better drop
     by default, and the server waits 17 s for each member's answer. Bots answer after 1-3 s
     (CM_GROUP_LOOT): with room in the cube they roll on what they want (gear upgrade, stigma
     of their class, an active quest's item) and, among bots, on everything else; in a player's
     party `--player-loot` decides (item 13); bids are passed. An item won with a full cube waits
     on the corpse: the bot sells and comes back within 5 minutes. Stats `rolls`, `rolls_won`.
     Rolls among bots seen live (run of 2026-11-14: 104 rolls won); entry counts only as far
     as the login list (no bot has used an instance up yet).
   - Not done: alliances; keys and levers inside instances (item 14); elite packs and bosses
     (item 15); changing the group's loot rules; bidding; instances entered through a fortress
     or by registration (Abyss chambers, Dredgion: no portal route in the data).
7. **Getting out of places with no way out** (done)
   - A bot whose goals that lead elsewhere (quest goals, teleporters and flights, the group
     leader, merchants, brokers, obelisks) have all found no path for 5 minutes, or that keeps
     flying or leaping (twice in a row or more) without then finding a walk or advancing a quest,
     casts Return (on the ground, 20 min cooldown) or else Escape
     (also in the air, 1 h cooldown) and the server takes it to its bound obelisk. Not in
     instances (those are left and relogged out of), not when that obelisk is right here.
   - Bots saved off the navmesh (inside the ground or above it) step onto the nearest navmesh
     up to 30 m up or down first; walks follow the ground between path corners, so they don't
     end up there any more.
   - `--escape-first` makes the first bot cast at once, and again a minute after an interrupted cast (testing).
8. **Instance portals in travel routes** (done)
   - The bug (2026-11-03 run): `travel_edges` treated every portal as a link between maps,
     instance entrances included (100 of 156 portal paths), so a route could go through an
     instance. Bot 533 (Morheim, 1661 kinah, probably too little for the teleporter) tried
     Nochsana's portal 800510 for quests 24014-24016; the server refused without a group
     (`STR_MSG_ENTER_ONLY_PARTY_DON`).
   - "teleporter/portal did nothing" came 75 times (74 on those quests) from 03:32 to the end of
     the run, 20 s each: a failed hop is held against the quest (`failed(quest, "travel failed")`),
     not the route, so the next quest takes the same portal.
   - Now: an instance is only ever a route's destination: 1-player ones for anyone, 2-6 players
     with a group, bigger ones never (no alliances). Hops that do nothing are left out of all
     routes for 20 min.
   - Not done: instance level limits and entry cooldowns aren't checked first; the failed hop
     covers them after one 20 s try.
9. **Gathering, seen live on 2026-11-07**
   - Done: a gather runs as long as the server sends progress (a low skill takes about 40 s, the
     old fixed 30 s gave up first); a plant someone else is gathering (action 8) just means
     another plant; a kind the server refuses (no skill, too low) is left alone from then on.
   - Not live-tested: the last two; no bot met them in the final test.

10. **Gathering skills, aethertapping and crafting** (built; live-tested 2026-11-10: gathering
    for the skill, learning a craft at the master, work orders with bought materials. Not yet
    seen live: aether in the air, buying a grade at 99, a [Craft] quest, an order given up).
    Three switches, each on its own: `--gather`,
    `--aethertap`, `--craft` (Makefile `GATHER`, `AETHERTAP`, `CRAFT`, default 1).
    - Why: [Gather] quests want a gathering skill level (2301 "Teleporter Troubles": aethertapping
      100 on airborne vortexes; 2453 "Firewood for Cooking": essencetapping 110), and about 200
      quest items are only crafted. Without the skill the bots skip those quests.
    - Essencetapping (`--gather`): a node within 25 m of where the bot stands or walks to a quest
      goal is gathered while that still raises the skill (node level at most 40 below the skill,
      skill not waiting for its next grade, character level, 4 cube slots free, no pack on it),
      one node (its 3 gatherings) per 3 minutes. Group followers don't.
    - Masters: at 99/199/299 the next grade is bought (17 000 / 115 000 / 460 000 kinah, with
      twice the price on hand) from the master in Sanctum or Pandaemonium: when the bot is on that
      map anyway, else one trip per 2 hours. The same errand learns aethertapping and the bot's
      craft (3 500 each, Daevas from level 10). `--train-first` (`make run FIRST=train`) sends the first
      bot at once.
    - Aethertapping (`--aethertap`): aether hangs in the air. For the skill and for [Gather]
      quests the bot takes off inside a fly area when its flight time covers the flight, the
      gathering (about 30 s at the node's level, less above) and the way down, hovers 1.5 m from
      the node, and flies down when the flight time runs low.
    - Crafting (`--craft`): every bot has one craft by its account number (alchemy twice in eight).
      A quest item its craft makes (a recipe it knows, or one that comes with the skill level) is
      crafted at the tool (forge, loom, …) in the capital, the components bought or gathered first.
      On the master's map it takes work orders, the highest its skill allows, up to 5 a visit: the
      order hands out the recipe and the special materials, the vendor sells the rest. An order
      that failed crafts left without materials is given up and taken again after 10 minutes.
      Handing an order in takes it again in the same talk; untouched, it is given back when a
      higher order is due or the visit's 5 are done.
      `--craft-first` (`make run FIRST=craft`) sends the first bot to its master's map at once.
    - Fixed 2026-11-15: an order whose master or tool is out of reach is shelved like any quest
      and then left for 10 minutes (it used to come back on every step: 115 tries in one run),
      and Ascension, the Abyss entry quests and a player's unlock chain go before work orders
      (GM-leveled bots start in the capitals, at their master, and did orders all run long).
    - Not done: the expert/master grade quests (skill 399+), the bonus item (craft type 1),
      morphing, crafting gear or potions for own use or the broker, gathering runs when a quest
      needs more skill than the bot has, node spots remembered across the map.

11. **Doors** (built, unit/data-tested; not seen live: of the maps with doors only instances from
    level 30 up are on the bots' way, Nochsana and Fire Temple have none)
    - Why: the navmesh is built without door meshes (they can despawn), and the server lets a
      character walk through a closed door, so bots walked through doors no player could pass.
    - `make nav` writes `nav/doors.txt`: the box of every door mesh in the
      geodata, 858 of the 889 doors in `staticdoor_templates.xml` (63 maps, all but one
      instances). Without the file the bots ignore doors and say so once.
    - Door states come as the doors come into sight (SM_GATHERABLE_INFO: 9 open, 10 closed) and
      change with SM_EMOTION OPEN_DOOR/CLOSE_DOOR; they are remembered until the map changes.
    - A closed door on the bot's way that players can open (clickable, and no key or its key in
      the cube) is opened from within 4 m: CM_OPEN_STATICDOOR. The server takes the key.
    - A closed door they can't open (570 of 889 are clickable, 248 want a key; the others only
      open by script: a boss dies, a lever is pulled) is a wall: a path through it counts as no
      path, and a walk that comes up to one stops and plans again. A door not seen yet has no
      say: the bot walks up and looks.
    - Not done: getting keys (drops of named monsters) or doing what opens a script's door;
      another way round a shut door (the path search doesn't know doors, it only refuses the
      path it found); the 31 doors without a mesh; house doors; fortress gates (they are NPCs,
      see sieges).
12. **Leveling as fast as possible** (`--quests fastest`, the Makefile's default `QUESTS`)
    - What things give: quest rewards (`<rewards exp>`), and kills by the server's formula
      (`maxHp × (rating 2/2.2/4/5.4/6.4 + 0.2 × rank) × 1.25` on open maps, 100 % from two levels
      below us to our level, +5 % a level above up to +20 %, 90/60/50/… % further below).
    - What things take: walks by distance, fights by the bot's own measured damage per second
      and time between kills (`bot/pace.rs`; a guess until it has fought), 8 s a talk, 90 s a
      map change, 30 s for each step the data doesn't describe, 10 min for a quest item with no
      known source. Once bots finished a quest three times, the median of the time they spent
      on it replaces the estimate (`xp-ledger.txt`, shared by the bots of a run and kept between
      runs); quests given up far more often than finished count a quarter.
    - The choice: Ascension first. The campaign keeps its order: only its next step is looked
      at, it goes first once the bot is 2 to 4 levels past it (older missions, back in the
      starting zones, compete like the rest), and counts double (so do
      side quests a mission needs). Against it: side quests in progress, those offered on the
      map, the best-fitting one on another map, and the best hunting spot on the map (4 or more
      spawns of NORMAL monsters from 2 levels below to 1 above within a 40 m square; packs of
      aggressive ones count half; ELITE only in a group). What the bot is doing is kept until
      something else gives 25 % more; a hunting spot at least 5 minutes or until the level-up.
    - Bots know their experience now (SM_STATUPDATE_EXP): every 5 minutes each logs its level,
      experience per hour (run and last 10 minutes), damage per second and what it is doing; the
      status line has `xp=`. `make audit LEVEL=20` prints the estimates without a run.
    - Not done: repeatable quests; hunting in instances; spots on other maps than the bot's;
      bots sharing a spot (nothing spreads them out); the experience split in groups (the
      driver's choice leads, as for all quests); repose energy; real respawn times (90 s guessed).
13. **CLI argument for loot rolling** (built, unit-tested; not yet tried with a player)
    - If a bot is in a player-led party, the bots should tell the server that they pass on
      to allow players to obtain loot.
    - `--player-loot pass|wanted|roll` (Makefile `PLAYER_LOOT`, default `pass`): in a party a
      player leads, `pass` answers every roll with a pass 1-3 s after it opens (no 17 s wait
      for the players), `wanted` rolls only on a gear upgrade, a stigma of the bot's class or
      an active quest's item, `roll` rolls on everything as among bots.
    - Not done: items that aren't rolled for (below RARE, or the leader changed the rules) are
      still looted by the bot that gets to the corpse.
14. **Keys and levers in instances** (built, unit/data-tested; not seen live: the first instance
    with such doors on the bots' way takes level 40+)
    - Where keys drop: the drop rules (`global_drops/rules` rules that name their monsters,
      `custom_drop.xml`) give the monsters for 231 of the 248 locked doors on their own map.
    - What scripts open: the instance handlers are read for `setDoorState(id, true)` /
      `openDoor(id)` under a monster's death (`onDie`) or an object's use
      (`handleUseItemFinish`, dialogs): 52 of 305 script doors. The rest open on timers, waves,
      at the instance's start, or are arena gates (144): nothing a bot can bring about.
    - The bot: a shut door that stood in the way of a walk is worked on before the quests go on
      (for 2 minutes after it last blocked a path): use its lever, else hunt the monster that
      drops its key or whose death opens it, at its spawn points on the map. The key is looted
      like any drop and item 11 then opens the door. What can't be reached or found (the way
      there leads through the same door, the monster is 3+ levels above the bot) is left alone
      for 10 minutes and the door stays a wall.
    - Fixed on the way: door data was read through the quest planner, which is taken out of
      the bot while a quest task runs, so during quest walks every closed door counted as shut,
      plain clickable ones included (item 11). It is read through the shared data now.
    - Not done: another way round a shut door (the path search doesn't know doors); keys from
      quest rewards or NPC shops; rules that name no monsters (17 keys); doors opened after
      several kills are worked on one kill at a time; in a party only the driver does it.
15. **Elite packs and bosses** (built, unit-tested; not live-tested)
    - ELITE/HERO/LEGENDARY monsters are pulled like any other today. To do: the party fights
      them together (tank first, the others assist, healers stay back), pulls one pack at a time
      and rests to full between pulls; nobody pulls alone.
    - Bosses: wait for the whole party and full HP/MP before the pull, keep out of ground
      effects and frontal attacks where the skill data tells, and after a wipe come back
      together instead of one by one.
    - Built (`bot/pulls.rs`, asked by every fight's start): tough = rated ELITE (elite) or
      HERO/LEGENDARY (boss) and less than 6 levels below the bot. A fight already on (the
      monster is hurt, hits a member, a member is at it) is always joined, so the others come
      in after the puller has its attention. Nobody pulls a tough monster alone: a bot without
      a group leaves it be (2 minutes, then looks again). A party of bots pulls when every
      member on the map is within 25 m of the puller and alive, the puller at 70 % HP and the
      others at 60 % (boss: three or more, 90 % / 85 %, the puller's mana at 70 %). Until then
      the puller stands and waits, up to 60 s (boss 150 s): the rest between pulls, and the
      regrouping after a wipe. Then it pulls with whoever is there if they are enough, else
      leaves the monster be. In a player's party the player decides; bots don't wait.
    - Roles (built, unit/data-tested; not live-tested). The puller is the party's best tank
      among its bots on the map (templar, gladiator, warrior, chanter, other melee, ranged,
      casters, healers last; the lowest object id among equals, so every bot names the same
      one). A member whose goal the monster is calls the pull, walks up to 20 m from it and
      waits; the puller comes over, the party gathers around it, and it starts the fight when
      the rules above say so (one clock for the whole party). 15 s past the wait the caller
      stops waiting for the puller and decides for itself. The party attacks the puller's
      target first.
    - Healers (priests, clerics) stay 20 m from an elite or a boss (just inside their spells
      when those are shorter), never close in for auto-attacks, and below 40 % mana only heal;
      of two members equally hurt the puller is healed first.
    - A pack is one pull: the monster and the aggressive ones within 8 m of one another (up to
      6) come together. The toughest decides elite or boss, and every tough one asks for one
      more member (two elites: three of us; at most four).
    - Sitting (CM_EMOTION SIT 2 / STAND 3; the server regenerates HP and MP eight times as
      fast, and a sitting character can't attack and isn't stood up by walking): bots sit for
      the rest after a fight (below 50 % HP, casters below 30 % mana, then until 85 % / 70 %)
      and while waiting for a pull, the members who are there too; they stand up before every
      walk, fight and cast, and at once when hit. Stats `pulls`, `rests`.
    - Quests with elites to kill (a kill or a quest drop all of whose monsters are ELITE or
      tougher: 62 quests that aren't group quests otherwise) wait for a group of two or more
      and are recruited for like `[Group]` quests, while the bot is less than 6 levels above
      the elites; with `--no-instances` they are played as before.
    - `--elite-first` (`make run FIRST=elite`): the first bot recruits a group at once and takes it
      to the nearest ELITE of its level (3 below to 1 above) on the map.
    - Not done: ground effects and frontal attacks; a healer that gets the monster's attention
      doesn't run to the tank; the puller doesn't use a ranged pull or a taunt first; packs
      whose members stand more than 8 m apart but are linked; solo bots without `--instances`
      still give up quests whose targets are elites of their level.
16. **PvP** (first step built, unit-tested; not live-tested). Only with `--pvp` (Makefile `PVP`,
    default 0): without it bots never fight players (item 17).
    - Fighting back: a player of the other race who hits a bot is fought, before whatever else
      it was doing (a monster it was fighting included) and for 10 s after the player's last
      hit; group members join in, as they do against a monster that attacks one of them.
      Players who never hit a bot or its group are left alone.
    - How: SM_PLAYER_INFO is read up to the HP (the server's enemy byte, race, class, state,
      name), and its level, abyss rank and target from the packet's fixed 36-byte tail; enemy
      players are kept among the monsters (`NpcInfo.player`), so targeting, skills, chasing
      and death work as for monsters. `pvp_fights` / `pvp_kills` in the stats.
    - Not done: no hunting of enemy players (sieges, the Abyss); routes don't avoid them.
17. **PvP: knowing the odds** (built, unit-tested; not live-tested)
    - The switch `--pvp` (Makefile `PVP`, default 0 = off). Off: bots never fight players, and
      group members don't join a fight against one; a bot a player hits runs (below), and
      healers still heal it. On: the odds decide (`bot/pvp.rs`).
    - The odds: our side is the bot, its group members on the map within 30 m and the guards
      of its race (tribe `GUARD` / `GUARD_DARK`) within 20 m; theirs is every enemy player
      within 30 m (a gank pack counts whole). Strength grows 1.3 times a level above ours
      (unknown level: ours), times HP; a guard counts 1.5. Below 0.45 the bot runs, above 0.7
      it fights, in between it keeps its last choice; also it runs below 25 % HP against an
      attacker above 60 % when the odds are below even. Re-checked every step of the fight.
      In a party a player leads, bots fight while the leader is within 30 m.
    - Running (on foot; a flying bot lands first): to the nearest guard of its race within
      150 m, else to a group member 30-200 m away, else 40 m straight away from the player (or
      to the sides, never back). No hit for 6 s with the player still about: Return (else
      Escape), not in instances or at the bound obelisk. The run ends when the player is gone
      or 60 m off with no hit for 10 s, or stands about without attacking for 20 s. With
      `--pvp` it turns into a fight when the odds turn (the guards or the group reached), when
      there is nowhere to run (cornered), or after 60 s. Stats `pvp_runs`, `pvp_returns`.
    - Healers heal a member a player of the other race attacks before the tank (anyone below
      35 % still comes first).
    - Duel partners and our own race: the server flags only players of the other race (and
      everyone in free-for-all events) as enemies (`Player.isAggroIconTo`), so duel partners
      are never fought, and bots don't accept duels. In free-for-all events the server gives
      enemies the race opposite to ours, so a same-race attacker can't be told apart.
    - Not done: crowd control and escape skills (skill effects aren't read yet); flying away;
      calling solo bots nearby for help; class in the odds (only the level); the player's
      target from SM_PLAYER_INFO is parsed but not used (it is only the target at spawn).
18. **PvP: hunting**
    - In a siege: defenders of the other race near the gate, the generator and the boss are
      fought (healers and casters first), by the group together.
    - In the Abyss and other PvP areas: enemy players of about our level that a group comes
      across are attacked; solo bots keep away from them (routes avoid them).
    - Abyss points and ranks: what a kill gives and what a death costs, to pick fights by.
19. **Legions** (invites built, unit-tested; not live-tested)
    - A bot asked into a legion (SM_QUESTION_WINDOW 80001) accepts, whoever asks; the server
      only asks characters in no legion. `legion_joins` in the stats.
    - Not done: anything a member does (legion chat, the warehouse, legion tasks); leaving a
      legion; bots founding or inviting; a way to tell bots to refuse.
20. **Navmesh pieces that should be joined** (investigated 2026-11-27; the training ground fixed
    with the server's arena teleports, not the navmesh)
    - Seen 2026-11-15 (logs/aion-bots-20261115-155122.log): every Asmodian shelved Abyss entry
      quest 2945, because Therf (204088, 933 1601 224) stands in Pandaemonium's training ground
      and `nav/120010000.nav` doesn't join it to the city.
    - Not a navmesh bug: the training ground is an arena the server's geodata walls in. Its
      floor (z 222.2, raised above the streets, not sunken; Therf, Berling, Frinda, Gunnar) has
      the 9.75 m wall of the stands around it and, on the south-east, a 2.5 m step up to Garm's
      stage (224.7) with no stairs. No agent size or climb joins it. The server takes players in
      and out by dialog (`DialogService`, hard-coded): Garm (204089) ENTER_PVP 36 to (984, 1543,
      222.1), Gunnar (204087) LEAVE_PVP 37 to (1005.1, 1528.9, 222.1); the same in Sanctum
      (203764 / 203875) and Eltnen (203981 / 203982).
    - Done: `aion_data::travel::DIALOG_TELEPORTS`; they are same-map flights (`Flight.dialog`,
      taken as `Hop::Portal { dialog }`: talk, press the action, the arrival is the own
      SM_PLAYER_INFO). A flight is now tried before the straight `last_stretch`/`first_stretch`
      walk when there is no path. Test `therf_through_the_arena_teleports`.
    - Ruled out on the way: walk-obstacle meshes (none there), the dropped contours (rerecast
      0.5.0 bugs, see below), tile stitching (no unmatched seams). The suspicious "ramp" and
      "stripes" were the stage top cut up by truss-like vertical planes, and the undersides of
      stairs and of a 60 x 60 m `nowalk_nocamera` slab under the floor (every triangle is
      faced up, so undersides become walkable layers inside solid geometry: still so).
    - rerecast 0.5.0 -> 0.5.1: 0.5.0 overflowed `u16` in `triangulate` (wrong ears, then a
      hard "Invalid contour" error that dropped whole contours) and paired wrong vertices in
      `remove_vertex`. 0.5.1 keeps what it can triangulate, as Recast; `drop_bad_contours` is
      gone. Reachability in Pandaemonium unchanged.
    - Leaps through floors: `find_leap` "dropped" off the arena floor's edge to a stair
      underside 8 m under that same floor (a signboard's erosion had removed the floor's
      polygons over the landing). Tiles now store each polygon's ceiling (the geodata's next
      span up; `.nav` version 2, version 1 still loads without them) and
      `NavMap::through_floor` refuses a fall whose landing is roofed below the take-off, or a
      jump up whose start is roofed below the ledge. Walls between the two ends are still not
      checked (the bots have no geometry; would need per-edge clearance from the builder).
    - Tools: `examples/cut.rs` (pieces, near misses, gap chains, probes of the geodata at a
      point), `examples/reach.rs` (NPC spawns reachable from a point). Pandaemonium: 43 of 388
      spawns unreachable from the city: the arena (now by teleport), a district at z 209.8
      (x 1296-1383), the museum (z 206), the Abyss gate guards (z 231.8). Not looked at yet;
      the bot's straight-stretch fallback stays for them.
    - Not done: navmesh pieces over all maps; the other capitals' unreachable spawns.
21. **Bugs from the run of 2026-11-22** (logs/aion-bots-20261122-193811.log: 87 bots, 2 h 33 min,
    219 quests and 16 levels in all; most bots ended at the level they started). Most costly first.
    1. Aethertechs (class 13, RIDER) never ride their mech. Most of their skills have
       `<useconditions><ride_robot/>` (the server's `isInRobotMode`); the mech is the toggle skill
       Embark (2767+, needs a KEYBLADE), its state SM_RIDE_ROBOT. 61-87 % of the seven
       Aethertechs' casts were cancelled (msg 1300023 "The skill was cancelled", 11 660 in the run).
       Fixed (unit/data-tested, not live-tested): `SkillTemplate.ride_robot`/`mounts_robot`,
       SM_RIDE_ROBOT parsed, the skill book skips mech skills outside the mech and gets in with
       Embark before a fight (`Bot::mount_step`; once per 5 s, a second cast would take it out).
       To check live: whether the GM-leveled Aethertechs hold a keyblade (else they don't get in,
       and only their other skills are used).
    2. Quest 1929 (Elyos stigma mission, can't be given up) stuck outside its instance at vars
       93/94/98 (logged as var0 29/30/34): Morai (203164) sends players in only at var 2; bots
       pressed QUEST_SELECT 56 times and tried him as a portal 22 times. The handler puts those
       vars back to 2 on death or on entering the world outside 310070000 (a relog). 18 handlers
       combine a private instance with such an `OnEnterWorld` reset. Also most of the 851 "solo
       quest: stepping away from the group".
       Fixed (unit/data-tested, not live-tested): `QuestScript::resets_on_relog`; two failed hops
       for such a quest outside every instance make the bot relog ("relogging to reset quest",
       `Brain::instance_hop_failed`), at most once per quest per 30 min.
    3. The same leap ~610 times each (502, 550, 570) in Theobomos, onto broker 798218's own spot
       (2209.1, 2099.74, 62.04), whom the bots never saw (`Broker { object_id: 0 }`, 2 189 times);
       Return/Escape led straight back. `start_leap` sets our position to the leap's start
       wherever we are. And a full cube goes to the broker (`market_step`) before a merchant
       (`bag_step`): 556 set out three times for a broker 1.6 km away with 0 free slots.
       Cause: the broker stands in a little round booth the navmesh doesn't enter; every trip
       planned "walk 900 m, then jump in", monsters on the way cut it short (225 times for 502),
       and the leaps counted as being trapped (Return/Escape back to the obelisk). Fixed (unit/
       nav-tested, not live-tested): NPC goals walk to a point within 5 m (`within_reach`; the
       server allows talk distance + 1 m, no line of sight) before trying to fly or leap; a leap
       carried out twice within 10 min is refused for 30 min (`leap_refused`); with 2 or fewer
       free slots the merchant goes before the broker.
    4. (See 25.1: rank-I heals.) Chanters heal themselves without end: 549 cast 2 646 heals in 2 h at 52-74 % HP (heals
       below 75 %), never above ~75 %, "recent damage" 530-750 with no attacker, no experience,
       140 min on one talk (513, 570, 405 the same). Cause unknown.
       Guarded (not the cause): 5 heals over 30 s that don't raise a target's HP by 5 points leave
       it for 60 s, with a warning ("heals don't raise its HP"). Own HP updates are logged at trace
       level (`RUST_LOG=aion_client::world=trace`) for a live run with 549 to find the cause.
    5. Group leave loop: 538 sent "leave group" 10 times a second for the last 4 minutes, all
       ignored by the server (509 did the same before). It began when the leader left; that
       leader's name was never known, so `player_led()` had counted the group as a player's.
       Fixed (not live-tested): one leave request per 10 s; the second goes the other way (group/
       alliance), after the third the group is dropped on our side with a warning. A leader whose
       name we don't know is a bot when it posts goals to the coordinator.
    6. Bot 548 never entered the world: no SM_PLAYER_SPAWN within 30 s, 226 relogins every 40 s.
       Fine in the run before. Needs the game server's log; the bot should back off.
       Bot side done: after two sessions in a row that end within 5 min, the waits between
       reconnects double up to 10 min. The cause still needs the server's log.
    7. GM-leveled bots (40+) have no kinah (15-1 062): 119 STR_MSG_NOT_ENOUGH_KINA (901285) at
       teleporters; 544 tried 393 times to pick up quest 1701 in the Abyss, 15 levels below it,
       through a teleport that never worked; quest choice switches every few seconds.
       Fixed: SM_PRICES is read and teleports/flights are checked against the server's price
       (`World::service_price`: prices x modifier x taxes, Abyss influence included). The 393
       "picking up" lines were the planner's candidate logged at every look, not trips: that
       line is debug now; 544 worked on other quests meanwhile. The kinah itself: GM-leveled
       bots need some from a GM (`//add <name> kinah <amount>`).
    8. Quest-share spam: 20 693 shares, 1 658 offers received. Every active quest is shared,
       whatever its level, and all again whenever the group grows.
       Fixed: only quests that fit our level and aren't shelved are shared; one goes out again
       only for a member who joined since, and not within 5 min.
    9. Grind spots crowded: 10-15 bots on each of two spots (about 90-100k XP/h against 140-360k
       on spots of their own).
       Fixed: bots claim their hunting spot with the coordinator; a spot's estimate is divided by
       1 + the other bots on it.
    10. Pandaemonium's brokers in the z 209.8 district are cut off on the navmesh (132 "broker
        out of reach", npcs 798056, 798314, 798315).
        Not cut off after all: they stand on stalls, and points 3 m away are reachable (about
        300 m from the city start). Fixed with 3 (`within_reach` for NPC goals).
    11. Quest 24014 still stuck past its last step, needs a GM (36 warnings).
        A mission that can't be given up; 17 Asmodians were left at var 6 before 7005b3a fixed
        the button: Bottj, Bottl, Bottn, Bottp, Bottz, Botub, Botuf, Botuh, Botun, Botur, Botut,
        Botuz, Botvd, Botvh, Botvl, Botvr, Botvt. For each: `//quest <name> 24014 set START 5 0`.
    12. Level-40 followers lose experience to deaths: 506 died 5 times and ended further from its
        next level than it started.
        Causes found: 506 died three times to the same monster (79743), fought again "on the
        way" to its obelisk after each death; and it sat down to rest while losing HP (27 % then
        10 %, then dead). Fixed: a monster that killed us isn't picked as an on-the-way fight for
        10 min (unless it is at us); any own HP loss in the last 3 s counts as being attacked for
        sitting and standing up.
22. **Bugs from the run of 2026-11-27** (logs/aion-bots-20261127-173603.log: 87 bots, 36 min on 7af628b,
    50 quests and 3 levels in all). Seen working live: Aethertech casts no longer cancelled, 548 enters the
    world, at most 4-5 bots per grind spot, no leave loop. Most costly first.
    1. Quest vars above 63 never match: 1929's handler uses 93-98 (`getQuestVars()`, the whole int), the bot
       compares 6-bit `var(0)` (98 shows as 34), so `TalkRun::next` never presses SELECT5_3 (2546) at Ecus
       (205111); bots now get into 310070000 but stall there at 98.
       Fixed (unit/data-tested, not live-tested): `sm::at_step` (steps past 63 are the whole value, as
       the equip step already did) for talk buttons, the avoid list and the NPC hints; `TalkRun` keeps
       all vars. Test `stigma_mission_buttons_past_63`: 2546 first at 98 on page 2375.
    2. Every shelving counts as a give-up in the ledger (`shelve_for` calls `gave_up`, `hold()` too though it
       says it doesn't): 416 of 526 quests in xp-ledger.txt are "hopeless" (gain x 0.25), mostly from the 3 297
       bulk "nothing left to try" shelvings (1002: 372 give-ups, 8 runs).
       Fixed (unit-tested): "nothing left to try" is `set_aside` and `hold()` doesn't count either; a quest
       already shelved isn't counted again. The give-up column of xp-ledger.txt was zeroed (old file:
       xp-ledger.txt.bak-20261127).
    3. Quest sharing almost never lands: of ~2 750 shares 1 493 got 1100000 (no member within group range),
       1 153 got 1100003 (member fails the start conditions), 107 worked (CM_QUEST_SHARE.runImpl).
       Fixed (unit-tested, not live-tested): shares only while an online bot member is on our map within
       90 m (server range 100), and only quests whose level range takes such a member (`level_allows`).
       Other start conditions (prerequisites) we can't see for members still fail.
    4. 2947 loops var 5 <-> 6 (~12 Asmodians, 555 23 times): Garm's SETPRO3 starts the kill-10 timer in the arena
       (320090000), the bot goes to Aegir (acts only at 7) instead, the timer ends at 6, back to Garm.
       Cause: the handler scans ran past `onDialogEvent` into `onKillEvent`, whose var checks (5, 9, 2, 3)
       went to the NPC named last (Aegir, in the REWARD branch): at 5 he was "the NPC of this step".
       Fixed (data-tested, not live-tested): the var-hint and button scans stop at the next event method
       (`dialog_scope`; 196 quests lose such stray hints, no dialog action lost); test
       `arena_step_of_following_through`. Inside, three monsters behind a closed door took two of the
       four minutes (three tries each): unchecked spawn spots now come before such retries.
    5. Logging in after 320090000 puts the bot at Pandaemonium (275.9, 295.7, 163.5), a navmesh island
       (501, 507, 539: 742 "no path", ~7 min each; 507's 59 "merchant out of reach" in the run before).
       Cause: server data, `instance_exit.xml` gives 320090000's (and 320120000's) Asmodian exit as the
       arena's own start point (noted in the RE skill's server-differences.md). Fixed (unit-tested): stuck
       within 2 min of arriving (`LANDED_STUCK`) counts as trapped after 1 min, not 5 (`Trap::landed`).
       The server data could also be fixed (portal exit 1200103: 981.6, 1553.0, 210.5).
    6. The 620 s wait for an instance to go isn't always enough (538 came back inside 310070000 and stopped
       again); the stop is logged as "bot stopped: unexpected packet".
       Cause: the server checks empty instances once a minute (`EmptyInstanceCheckerTask`), so one goes
       600-660 s after the last player. Fixed: wait 675 s, logged as "logged out until the instance is gone".
    7. Chanter 549 logs in at 16 % HP and stays at 15-18 % all run, Healing Light every 3 s, ~690 recent damage
       with no attacker, never follows its group (leader 513 died 9 times). The heal guard (21.4) only throttles
       it and also fires for Bards in ordinary fights (401, 503, 509). Trace run with 549 still to do.
    8. Elyos work orders 5400/5500/5100 are refused at the NPC (page 4), 6 tries per bot (15 bots) before
       "work order out of reach".
       Cause: not the orders: QUEST_ACCEPT_1 answers 1300622 "You cannot receive any more quests". The
       quest log was full: 40 QUEST-category quests in progress (`gameserver.basic.questsize.limit`;
       `QuestStateList.getNormalQuests`), and with it full nothing but NON_COUNT/EVENT quests starts.
       737 refusals from 45 bots in the 36-min run, 534 from 33 in the 30-min one; bots never gave
       anything up. Fixed (unit-tested, not live-tested): QUEST-category pickups (and shares taken)
       stop 2 short of the limit (`Brain::log_has_room`); at 39, or when the server says 1300622, one
       quest is given up (`log_room_step`, CM_DELETE_QUEST, one per 5 s): shelved first, then
       outleveled, then hopeless, then the lowest, never `cannot_giveup` (now parsed) or a hand-in;
       it's held 1 h. Test `quest_log_room`.
23. **Bugs from the run of 2026-11-27 evening** (logs/aion-bots-20261127-192940.log: 87 bots, 30 min on
    a166b15, 46 quests, 2 levels, ~10.5 M XP/h as before). Seen working live: 1929 done by 574 (2546 and
    2720 pressed), ledger only 3 "hopeless" quests, "no members in range" shares 1 493 -> 178 and
    successful ones 107 -> 239, 2947 bots go into the arena, 4 of the 5 bots landing off Pandaemonium's
    ground cast Return within ~1 min. 22.6 (instance wait) didn't come up.
    1. 2947 arena: 24 of 34 finished attempts ended in death. Bots of level 25-27 (mostly Bards and
       Clerics) go in alone (one player only) against packs of 4-5 level-25 spirits (11 in all, three
       spots); 2 bots (505, 555) reached the 10 kills by the end of the log. Gear matters too:
       GM-leveled 553 (level 43 Assassin, starting gear) took ~15 s per level-25 spirit and died with 4
       on it (see 24). Fixed in part (unit-tested, not live-tested): two deaths in a solo instance on one
       quest within 30 min hold the quest 30 min (`died_in_solo_instance`). Holds now outlast quest
       progress (`Brain::holds`; `progressed()` used to end them at the next var change, which also
       undid 23.2's hold). Fighting packs alone stays open.
    2. Back into the arena within 10 min: the same instance, its dead monsters don't come back; 4
       attempts walked between empty spots the whole four minutes (519, 501, 509, 553: 0 kills).
       Fixed (not live-tested): every spawn spot of a solo instance checked with nothing left, the
       instance is refused and the quest held for `INSTANCE_DESTROY_WAIT`.
    3. Talks with walking NPCs fail: "You are too far to have a conversation" (1300346, 22 times; 6 of
       them 1929 at Ludina 203852, who walks a route in Sanctum). Fixed (not live-tested): a talk goal
       paths again when its NPC moved `TALK_DRIFT` from where the walk ends, and on arrival when the NPC
       is more than `NPC_REACH` + 1 m away.
    4. Quest shares refused for start conditions: 2 147 times 1100003 for 1 546 shares. Members already
       have the quest or lack its prerequisites; the bots could tell each other their quests (COORD).
       Fixed (unit-tested, not live-tested): bots in a group publish their level and quests every 10 s
       (`COORD.publish_quests`, `QuestView`); a quest is shared only if an in-range bot member could take
       it (`QuestView::could_take`: levels, not taken or done, start conditions), else by level alone.
    5. 529 landed off Pandaemonium's ground but cast Return only after 5 min: something cleared
       `Trap::landed` before the minute was up.
       Cause: dropping work order 6004 (status 0) is a quest update, and every update cleared the trap,
       `landed` with it. Fixed (unit-tested): updates to status 0 don't clear it, and `landed` lasts
       until the next arrival (`Trap::arrived` on respawn/teleport), not the next way out.
    6. 567 couldn't buy 169300005 (quest 2960) from stall merchant 798056 in Pandaemonium (z 209.8):
       no list came back (`purchase failed stage=List`, 6 tries in 42 s), no system message.
       Cause: 798056 is a broker (`func_dialogs` 33, no 2 BUY) with an `npc_trade_list.xml` entry.
       Fixed (data-tested): `sold_by` keeps only NPCs that offer BUY (`NpcTemplate::sells`) or list no
       dialogs at all; 1 108 sellers for 15 602 items remain. Test `sellers_offer_buy`.
    7. 556 with a full cube took 10 min to reach a merchant 938 m away (fights on the way, 6 "cube full"
       refusals of loot meanwhile).
       Looked at, not changed: 8 pulls of aggressive monsters on the path (on purpose: one at a time
       rather than a pack dragged along), 6 rests at 13-45 % HP, the loot tries cost seconds (kinah and
       existing stacks still fit). Idea: with the cube full and the merchant far, Return (if ready) when
       the bind point's town has one, as players do.
    Still open from 22: 7 (Chanter 549: 0 XP again, 12 heal warnings) and 8 (work orders).
24. **Gear for bots that skipped their levels** (not built). GM-leveled bots (40+) wear their starting
    gear: 553 (level 43 Assassin) needed ~15 s per level-25 spirit in 2947's arena and died with 4 on it;
    the level-40 bots are also most of the 25 with no experience. Two ways:
    - do the campaign quests in order: their rewards include gear (weight the campaign's gear rewards
      higher for an under-geared bot; `--quests campaign-first` already plays them in order);
    - buy gear from the coin merchants with the bronze, silver, gold and platinum coins picked up while
      leveling: the best piece per slot the coins in the cube afford, compared by gear score (as
      `best_reward` / `bot/gear.rs` choose rewards).
    Coin shops built (unit/data-tested, not live-tested): `npc_type="REWARD"` trade lists load into
    `QuestData::coin_sold_by` (17 906 items; 7 247 with a price, `ItemTemplate::coin_price` from
    `<acquisition type="REWARD">`; the server charges just that, no kinah, and no abyss points for
    REWARD prices). `bot/coins.rs`: every 5 min the item on this map's coin shops (our race) that
    improves its slot most (`gear_gain`/`worth_it`) and that the cube's coins pay for (not in a
    currency an active quest wants); bought through the shopping flow with quest 0, put on by
    `gear_tick`; a failed one is left 1 h. Logs "buying gear with coins" / "bought with coins".
    To check live: that SM_TRADELIST comes at a coin shop and CM_BUY_ITEM 13 buys there, and how many
    coins the GM-leveled bots hold. Still open: other maps' coin shops (only this map's for now),
    and the campaign-gear half (weighting gear rewards for under-geared bots). Both built in 36, not live-tested.
25. **A healer left its group member to die** (logs/aion-bots-20261127-205750.log, the end: Chanter
    549 Botvd leading Assassin 529 Botuj, 513 away in the arena). 549 pulled 9081 on the way to its
    quest 24051; healing 529 15 times took it from 69 to 45 % (03:12:20-52); then "heals don't raise
    its HP: leaving it a while", it sat down to rest, walked on to its quest and pulled 9250; 529
    died to 9081 (03:13:14), 9081 came on to 549 (healing itself 67 -> 15 %), dead at 03:13:39.
    1. Every healer healed with rank I: the skill book knew every rank of a skill, they tie in
       `choose_heal` (same cast time and cooldown) and `min_by_key` took the first, the lowest id
       (Healing Light I, 110 HP, for a level-40 Chanter of 4 034 HP; V heals 290+). Buffs went out
       once per rank (Protectorate's Prayer 1685, 1686, 1687, 1688, 1689 in a row). Fixed (data-
       tested): `SkillBook::refresh_known` keeps only the highest rank of each skill (same name and
       group), as the retail client casts. Test `highest_rank_only`. Very likely also the cause of
       22.7 (549 healing itself at 16 % for hours with rank-I heals).
    2. The heal guard (21.4) left a member being hit. Fixed: it never leaves a member losing HP, nor
       ourselves while attacked (`heal_guard_applies`).
    3. The leader walked off while its member still fought its pull: `group_enemy` counted a member's
       fight 8 s after its last swing, and 529 was feared / buffing. Fixed: 30 s while the member keeps
       losing HP (`member_still_fighting`); resting waits for that too.
    All unit-tested, not live-tested.
26. **Bots walk on in the looting animation** (seen by the user in game, 2026-11-27). Observers end
    another player's looting animation only on SM_EMOTION 41 END_LOOT, which the server broadcasts
    from `DropService.closeDropList` (CM_START_LOOT CLOSE); the client's SM_EMOTION handler takes 40/41
    on its no-payload path (RE skill address-map, `0x1036c110`). The bot left loots open: a corpse
    opened a second time gave no `LootListOpened` (`World::loot_taken` drops lists of corpses seen,
    the server re-sends them after every item), so only the 3 s timeout in `State::Looting` closed
    it, and anything that took the bot out of that state first (a heal, the group, the corpse gone)
    skipped the CLOSE. Fixed (unit-tested, not live-tested): `Bot::loot_open` + `close_left_loot` at
    every step sends the CLOSE once we aren't at that corpse's loot any more; opening a corpse clears
    it from `loot_taken`.
27. **Errands break quests; rare loot isn't kept** (logs/aion-bots-20261127-213928.log, 27 min): 270
    trips (149 merchant, 121 broker), 170 of them < 90 s after quest work; 68 broker trips for <= 2
    stacks, 11 of those > 500 m (Botvd went 1 494 m for one stack and died on the way). A merchant
    trip is due at <= 4 free slots wherever the merchant is; the broker is "urgent" at 6 stacks or any
    stack with <= 4 free. Throwing away happens only without a merchant, cheapest first, rarity never
    counted; a full cube leaves a better drop on the corpse.
    Wanted (the user): finish the quest first, keep the rarest and most valuable, throw away the less
    valuable to make room.
    Fixed (unit-tested, not live-tested): a stack's `value` = merchant price x count x rarity
    (`quality_factor`: JUNK 0.5 … RARE 3, LEGEND 8, UNIQUE 20, EPIC 50, MYTHIC 100), x2 broker-worthy;
    throwing away goes least valuable first. On a quest (`Bot::on_quest`: a quest task, not within
    60 s of a hand-in) a merchant or broker trip starts only within `ERRAND_DETOUR` 100 m, when
    passing one, or when the cube is stuck (`sell_trip_due`, `broker_trip_due`); otherwise, at <= 2
    free, common and junk stacks are thrown away to get 4 back (`make_room`, rare ones never). With too
    few slots for a corpse's drops, our least valuable stacks go for drops worth more, and what an
    active quest wants is worth the most (`room_for_loot` / `room_for_drops`). Off a quest the broker
    no longer goes across the map for 1-2 stacks (urgent: 6 stacks, or 3 with the cube nearly full).
28. **Bots walk into packs and don't see aggro coming** (same run: Botvd 68 -> 31 % in a second).
    The server aggroes within the template's `srange` (5-10 m mostly, 1 600+ monsters 15/20/50 m) in
    front within `sangle`, and broadcasts SM_LOOKATOBJECT 40 {npc, target, heading} on the target
    change (`NpcController.onTargetChanged`), which is how a client knows; the bot reads neither and
    uses fixed 10 / 8 m radii. The pack detour is planned once at the walk's start, so packs that come
    into view on a long walk are walked into; `path_threat` never takes packs apart (monsters don't
    call for help, only guards, so a member pulled from outside the others' aggro range comes alone).
    Built (unit/data-tested, not live-tested), `bot/aggro.rs`:
    - `NpcTemplate::aggro_range` / `aggro_angle` (`srange` / `sangle`: 14 303 monsters, 2 320 at 15 m
      or more); `would_aggro` mirrors the server (range, cone, short range all round, 10 levels).
    - SM_LOOKATOBJECT parsed (`ServerPacket::LookAt`): `World::targeted_by`, `WorldEvent::TargetedBy`.
      Walking on foot, a monster that turns on us is taken on where we stand ("aggro'd: a monster
      turned on us"); `path_threat` takes the nearest one targeting us before it hits.
    - While walking, packs within their own aggro range (+3 m) of the next 30 m make the walk be
      planned again from there, around them (once per pack; "a pack ahead: planning the walk again");
      the start-of-walk detour uses each monster's range too.
    - `engage` pulls a pack member from a `stand_point`: in our attack range of it, clear of every
      neighbour's aggro range + 2 m, on the navmesh, nearest us ("pulling it out of its pack from
      here"), when walking straight up to it would aggro a neighbour; none: as before.
    Not done: running away from several at once (the PvP flee needs a refuge; for monsters it
    would want its own rules), pulling with a ranged skill on purpose (the stand point is at our
    engage range, so casters pull from afar, melee only where the pack leaves room).
29. **A job schedule: quests first, errands after, none starved** (the user, 2026-11-28). Measured in
    logs/aion-bots-20261127-222324.log (87 bots, 100 min ≈ 8 700 bot-minutes, TODO 27 in): errands
    took ≈ 2 300 bot-minutes. Work orders 622 (1 058 min, picked by the brain ahead of quests),
    broker 273 (462 min, 99 right after quest work), merchant 431 (457 min, 190), coin shop 89
    (182 min, 25), binding 19 (151 min), plus skill-up gathering and master trips. Each errand step
    in `choose_turn` runs before quests and decides alone. Wanted: long-running jobs (a walk to an
    NPC or place, maybe far) wait for the quest's end, and gain weight while they wait until they may
    interrupt; anything needing action now (fights, heals, rest, escape, looting by us, room in the
    cube, the group, binding) stays immediate. Sieges are jobs too.
    Built (unit-tested, not live-tested): `bot/jobs.rs` `JobQueue` (the rule also in CLAUDE.md).
    Jobs: siege, merchant, broker, coin shop, master, skill-up gathering, work orders (binding stays
    immediate). A step asks right before it sets out; granted when it must, off a quest (just after
    a hand-in, hunting, no quest, the heaviest waiting job first), as a detour of <= 100 m, or once
    its weight (base + aging x minutes waited) passes the quests' 100: siege after ~7 min, merchant
    8, work order ~13, master 17, broker 18, gathering ~23, coin shop ~32 ("job overdue"). One job at
    a time; it ends when its plan does (`release_jobs`); a job not asked for in 2 min starts its wait
    again. Following a group's driver counts as being on a quest. Every 5 min a "jobs" line: per
    kind run/overdue, average/longest wait, what waits now.
    Simulated (`no_job_starves_in_simulated_workloads`: 5 workloads x 20 seeds x 4 h, every kind
    wanted again and again): no kind starves; every wait stays under its bound (overdue time + one
    turn of each other kind). The simulation found two flaws, fixed: overdue jobs went to whichever
    step asked first (a master waited 50 min behind siege and merchant), and by weight alone a slowly
    aging job lost to quickly aging ones under constant load (a coin shop 101 min); now an overdue
    job goes before any that isn't, the longest overdue first.
    Sieges first (the user): a siege is overdue after 2 min on a quest (60 + 20/min) and goes ahead
    of every other waiting job, overdue ones too; only a job overdue for 20 min (starving) goes
    before it (with sieges wanted back to back the simulation starved every other job, ~3.9 h).

30. **A live view of the bots** (the user, 2026-11-28: see every bot, what its AI does and is focused
    on, where it is, HP/MP/DP, flight time, buffs/debuffs; a separate CLI talking to an API of the
    bot process). Built (unit-tested, smoke-tested against a dead login address; not live-tested in
    the world). `aion-bot --api 127.0.0.1:7878` (Makefile `API`, on by default; empty = off) serves
    read-only JSON over plain HTTP (`api.rs`, axum): `/api/bots`, `/api/bots/{index}`, `/api/process`,
    `/api/time`; types in the new crate `aion-botview`. Bots publish a `BotDetail` once a second
    (`bot/status_view.rs` → `status::STATUS`), `bot::run` the connection state (connecting,
    reconnecting in N s with the error, stopped). Buffs/debuffs: SM_ABNORMAL_STATE (49) is now decoded
    (retail handler layout checked, address-map.md) into `World.effects` with end times.
    `aion-botctl` (`make watch`, ratatui): tab 1 the bot list (filter line `/` with
    `race: class: lvl:20-30 hp:<50 mp: map: act: conn:` or text, quick race/class cycles `r`/`c`, sort
    `s`/`S` by index, name, race, class, level, hp, map, activity) beside the selected bot's details
    (state, goal, task, job queue, target, attacker, group, effects with timers, kinah, kills/deaths,
    its time split); tab 2 time spent per activity (quest, grind, siege, instance, sell, broker, coin
    shop, train, gather, work order, bind, escape, rest, follow group, flee, dead, idle, offline) and
    per motion (fighting, walking, flying, at an NPC, …), grouped by all/race/class/level band (`g`),
    with the bot filter applied or not (`f`). The time is counted in the bot process from the start
    of the run, so restarting the TUI keeps it.
    Not done: commands (stop/relog a bot, push a job); others' effects (SM_ABNORMAL_EFFECT 50);
    names of enemy players and items in the text (ids shown).

31. **The Triniel arena (2947) is never won; bots die there all run** (logs/aion-bots-20261128-040519.log:
    87 bots, 8 h 42 min). 2947: 0 wins in 366 tries, 35 Asmodians held 518 times for "keeps dying in its
    instance" (~10 times each, back in every 30 min), 452 deaths inside. 1922 (Elyos, 310080000): 24 wins
    in ~170 tries, 18 bots held 65 times. The arena: 240 s for 10 kills (a timeout or death sets var0 6
    and the kill count var4 back to 0); 11 spirits (Elyos 12) of level 25 in three cells of 4/4/3, each
    behind a door (doors 1, 2, 10), tribe AGGRESSIVESUPPORTMONSTER (a pull brings the cell); instance
    spawns don't come back.
    1. GM-leveled bots (lvl 40-43) never died but stopped at exactly 8 kills (132 tries): the east cell's
       three warriors were shot at through closed door 1 (1300030 no line of sight) and blacklisted at
       once; blacklisted quest targets were only retried within 60 m, so with the other two cells done
       the instance was called cleared with them alive. Fixed: the first sight refusal per target walks
       up to it (`close_in_for_sight`; the walk opens the door, `door_step`); in a solo instance the
       kill task looks over the whole map (`SOLO_INSTANCE_RADIUS`) and remembers targets seen
       (`seen_targets`); the instance is called cleared only after their last places were looked at.
    2. Level 25-28 bots (mostly Bards) walked off while being hit: of the 452 deaths 293 came after a
       walk to the next spawn spot mid-fight, 155 after "no path goal=Attack". `engage` sent them to a
       pull point that was a navmesh island of its own (the door frames' feet), the no path
       blacklisted the attacker, `path_threat` skips blacklisted ones, so all three mages were dropped
       and the bot walked into the next cell. Fixed: no pull point for a monster already at us
       (`fighting_us`); an unreachable pull point falls back to the plain approach; a monster
       hitting us within our reach (`reach`: ranged skills or melee) that has no path is fought from
       where we stand (`start_attacking`), not blacklisted.
    3. After a death the bots were back inside the same instance within ~2 min (the same monster ids):
       with kills spent there 10 more were impossible (25 tries got no kill at all). Fixed: for a timed
       quest (`QuestScript::timed`, handler registers OnQuestTimerEnd) in a solo instance the vars are
       followed (`InstanceRun`); an update whose counters went down after kills (`vars_went_back`)
       refuses the instance and holds the quest for `INSTANCE_DESTROY_WAIT`.
    4. "Keeps dying" holds now double each time (30 min, 1 h, 2 h, 4 h at most) and start over after a
       level-up (`solo_deaths_hold`).
    Tests: `solo_death_holds_double_until_a_level_up`, `arena_try_started_over`,
    `triniel_arena_cells_reachable` (data + nav). The bot-level changes (engage, no path, sight
    refusals, target memory) have no unit tests (no Bot harness); not live-tested.
    Run 2 (logs/aion-bots-20261128-131850.log, 87 bots, 27 min, these fixes): still no 2947 win (5 tries
    finished, 4 deaths in the arena vs 452 in 8.7 h before). Seen working: close-in opens doors 1/10/2
    (549, level 40: 8 kills in 75 s), "the try started over" refused the used-up instance 10 times, 549
    stayed out 11 min then went back. The 37 "nothing left" were bots logging in inside the previous
    run's emptied instances. Found and fixed:
    5. The first spirit of each cell was blacklisted anyway: a cast lost on the door as it opened went
       unanswered (blacklisted while not "fighting": only a hit counted). It then stood next to the bot
       hitting it, ignored because `path_threat` skips blacklisted monsters, and 549 ended at 8 again.
       Fixed: `path_threat` takes a blacklisted monster that hit us or turned on us after it was
       blacklisted as a threat again; "fighting" (for unanswered casts) includes turned on us
       (`fighting_us`). Test: `monsters_on_the_way`.
    6. A loop from fix 2: an attacker 17.6 m off (in skill reach 25, past engage 15) with no path:
       re-approach -> no path -> fight from here -> re-approach, 10 times a second for a minute, no cast
       (500 and 580, 1 205 lines). Fixed: `holding_ground` (set by the no-path fight-from-here, cleared
       by `engage`): no re-approach or auto-attack close-in while it is within `reach`.
    7. Classes with ranged auto-attacks closed in to `range * 0.7` (10 m and more) for sight refusals,
       so they didn't move: 244 Bard re-refusals within 1.5 s (Gunners, Aethertechs too), then the
       blacklist. Fixed: close in to `SIGHT_CLOSE_IN` (2 m).
    Run 3 (logs/aion-bots-20261128-140242.log, 87 bots, 12 min, fixes 1-7): no death in the 2947
    arena; close-in and doors work for every class seen. But 16 Asmodians (403, 501, 505, 507, 511,
    513, 515, 517, 519, 525, 531, 535, 539, 543, 559, 579) went in at var0 5 with no cutscene, cleared
    it (7-15 kills each) and got no quest update: the arena was already won. 2947 keeps var0 at 5 and
    puts the 10 kills in var4 (`QUEST_SELECT` at Garm checks `getQuestVarById(4) == 10` → 2034,
    SETPRO4 → 7); the handler's `onEnterWorldEvent` resets only when var4 isn't 10, and these bots got
    no reset at login. Counted by vars, the earlier runs had wins after all: ~15 Asmodian 10-kill tries
    in the 8.7 h run, 5 in run 2 (539, 549, 577, 579, 517); "0 wins" above counted only var0 7.
    8. Fixed: `QuestScript::kill_counters` (`(var, done)` from 5-argument `defaultOnKillEvent(env,
       npcs, from, to, var)`, 10 handlers) and `QuestEntry::counter` (vars as packed, var4 included:
       `var()` masks the top byte). With every counter at its total the kill task is off and the
       talks come next (`active_task`). The parser read the var index from `c.get(4)` (the regex
       has 3 groups), so such calls never counted as "another var"; their ranges still go into
       `kill_vars` as before. Test: `arena_step_of_following_through` (Garm at var4 10, the arena
       at 9; 1922 counts the same). Not live-tested: the hand-in page flow at Garm (2034, SETPRO4).
    Elyos 562 (1922): one cell of 4 killed, the next 4 at once, dead at 5 kills.
    Run 4 (logs/aion-bots-20261128-143216.log, 87 bots, 8 min, fix 8): 2947 handed in at last: 27
    Garm talks to var0 7 (page 2034, SETPRO4 10003), 21 completed at Aegir and went straight on to
    2042 (19 at var 9 by the end); 7 more at REWARD when the log ended. Live arena wins: 553 (lvl 43,
    110 s), 527 (Bard, lvl 26) and Elyos 562 (1922). 7 deaths in all (0.9/min, run 2 3.4/min).
    9. With the count full the talk fallback took the nearest talk NPC: Aegir (a flight in Morheim)
       and Kvasir before Garm (16 + 20 talks that did nothing, ~2.5 min each). Fixed:
       `QuestScript::counter_npcs` (`(npc, var, value)` from `getQuestVarById(var) == value` in an
       NPC's dialog case; 2947: Garm 4 == 10); a full count goes to that NPC first. Test as above.
    Still open: fighting a whole cell of 4 alone at level 25-26 (Bards); gear for GM-leveled bots (24).

32. **Spiritmaster spirits; buffs saved for fights** (the user, 2026-11-28). Built (unit/data-tested, NOT
    live-tested).
    Found: the 7 Spiritmasters of logs/aion-bots-20261128-040519.log never summoned: `SkillBook::usable`
    took only ATTACK/DEBUFF on an enemy, self heals/buffs and friend heals, so summons (`SUMMON`), spirit
    commands (`NONE` + `<petorderuseultraskill>`) and the spirit's heals/buffs (`MYPET`) were never
    cast: 123 of 301 active Asmodian Spiritmaster skills. Buffs went out whenever ready (max(cooldown,
    120 s) since the last), mostly out of fights: 753 of the active self-buffs last 30 s or less.
    Server (aion-server): a spirit is the client's to drive. It moves on CM_SUMMON_MOVE, hits on
    CM_SUMMON_ATTACK (one per attack speed), casts a spirit command's skill when SM_SUMMON_USESKILL is
    answered with CM_SUMMON_CASTSPELL, and is let go past 50 m. Without a spirit a command is cast to
    no effect. Client layouts checked with objdump (RE skill address-map.md "Summons"; CM_SUMMON_CASTSPELL
    ends in a float, server-differences.md). aion-proto's opcode 73 was misnamed SM_SUMMON_PANEL_REMOVE
    (it is SM_RESET_SKILL_COOLDOWN; there is no such remove packet).
    Built:
    - aion-proto: SM_SUMMON_PANEL/UPDATE/OWNER_REMOVE/USESKILL, `cm::summon_command/summon_move/
      summon_attack/summon_cast_spell`, `NpcInfo.creator/speed/attack_speed` (SM_NPC_INFO's creator,
      speed and attack speed). `Mover::start_summon` walks the spirit with CM_SUMMON_MOVE.
    - World: `summon: Option<OwnSummon>`, events `SummonUp/SummonGone/SummonOrder`.
    - aion-data: `SkillTemplate.summon (npc, Spirit)` (`Spirit` by group: Lava = FIRE and Tempest =
      WATER by element), `pet_order/pet_release/unsummons`, `buff_ms`; `is_spirit_command/is_pet_heal/
      is_pet_buff/is_long_buff` (5 min, `LONG_BUFF_MS`); SUMMONHOMING servants count as offensive;
      `NpcTemplate.attack_range`; `SkillData::spirit_of_npc`.
    - SkillBook: Context `in_fight/summon_hp/buff_left` (from `World.effects`). Buffs: long ones kept
      up (missing or < 30 s left), short ones only in fights and not while on (`buff_due`, guard half
      their time). Spirit commands only with a spirit out; the spirit's heal below 50 %, its buffs by
      timer; `summon_choice`, `spirits`; never Spirit's Empowerment or Kamikaze. Stigma value 2.5.
    - `bot/summon.rs`: `pick_spirit` (the user's rule: Lava/Tempest once learned; else Wind with
      `--pvp` on an Abyss/Balaurea map, Fire in a group, Earth alone; else the first learned),
      `summon_step` out of fights (a wrong spirit is let go after 20 s out, RELEASE), `summon_tick`
      every step (follow 2 m behind past 4 m, ATTACK command + walk to the target + one attack per its
      attack speed, orders cast once in range). Stats `summons`, `spirit_orders`; botctl detail
      "spirit" line.
    Tests: `spirit_skills_and_buff_times` (data), `buffs_kept_up_or_saved_for_fights`,
    `spirit_skills_need_a_spirit`, `which_spirit`, `summon_layouts`, `summon_packets`.
    To check live: the spirit follows (CM_SUMMON_MOVE accepted, no 50 m releases), its attacks land (no
    AuditLogger "speed up summon auto-attack"), orders are carried out, Spiritmaster deaths per kill.
    Not done: Ranger traps (SUMMONTRAP), Gladiator banners; the spirit's own effects (not tracked).

33. **Run review 2026-11-29** (logs/aion-bots-20261129-172841.log, 87 bots, 3 h 56 min, master 7502e6c).
    Built on branch `run-fixes-1129` (unit/data-tested, NOT live-tested):
    1. Abyss entry ring quests 1044/2042 never handed in (41 Asmodians timed out of 2042 14-166 times;
       Elyos 1044 the same). After the timer talk the bot talked to the hinted NPC (page 3143) and
       the other NPCs first, then the Rings task failed during FLY_REUSE and it went hunting: it
       took off ~50 s late and timed out at ring 5 of 6. Group members went back to following.
       Fix: aion-data `QuestScript.ring_vars` (`onPassFlyingRingEvent` steps); `Brain::ring_run`
       goes first in `active_task` for a timed quest at a ring step, from that step's ring on;
       the Rings task waits out FLY_REUSE ("rings: waiting to take off"); a Rings want is `solo`
       (members step away). Test `ring_runs_go_first_on_the_clock`.
    2. The floating Heiron Abyss gate 730061 (47 m up) was flown to ~200 times (552: 65) and never
       used: no walk path → `FlyTo`, which dropped the Hop goal; it hovered, landed, walked back.
       Fix: `Bot.fly_then` keeps a Hop/Talk/Use goal for a flight to a spot in the air; the flight's
       end within `FLY_THEN_REACH` (6 m) runs that goal's arrival.
    3. Followers ping-ponged between the leader's map and their own quest's map (576: 109 teleport
       pairs, 504: 52), every 9 s, paying each time: no walk path to the leader → `Free` → own quest
       on another map. Fix: `Brain::set_stay` (own routes off this map shut) while on the leader's
       map with the leader out of reach (`GroupPlan.stay`, cleared every other turn / out of a group).
    4. `--quests fastest` ping-ponged between quests on two maps (556: 173 teleports; 516, 548):
       `leg` priced another map's NPC at a flat 180 s and didn't move `from`. Fix: the hops + the walk
       from the teleport's arrival point (`teleport_locations`; else `OTHER_MAP_WALK` 500 m) to the
       NPC, and the walk on starts there. Test `other_map_legs_count_the_walk_there`.
    5. 141 merchant trips sold nothing (507: 3 merchants in a row), 2994 throw-aways, 122 cube-full:
       the sale trigger counted stacks `to_sell` leaves out (held for the broker, price 0), and the
       keep rules kept every potion kind (10-15), every stigma copy and every small upgrade. Fix:
       trigger = `!to_sell(..).is_empty()`; `potions_to_keep` (2 strongest drinkable per sort), one
       of each stigma and none for worn groups, "upgrade" only if `gear::worth_it`. Test
       `only_the_best_potions_are_kept`.
    Not fixed: 263 of 366 spirit losses follow a teleport (fewer with 2-4); 26/399 summons brought no
    spirit; quest-share refusals 1100002/1100003 ~1300 each; deaths 465 (350 to monsters at or below
    our level: combat tuning).
    Live checks: 2042/1044 `status=4`; a portal use at 730061 (552); no repeated `teleport select`
    pairs (556, 576 + leader); no `selling stacks=0`.

34. **Code review 2026-12-13** (six read-only review agents over the whole workspace on `run-fixes-1129`
    b82447c; the top findings re-checked by hand). Fixes on branch `review-fixes-1213`.
    Found clean: packet layouts vs the server's readImpl/writeImpl, crypto and framing, `Reader` bounds
    (server input can't panic), `.nav` v1/v2, tile maths and coordinate swaps, start-condition OR/AND,
    route visited-sets, float sorts (`total_cmp`), `Instant` maths, chat rate limits, driver choice.
    Tier 1 (bots stuck, dying or wasting hours) - all fixed, `make test` green, NOT live-tested:
    1. **Dead bot never revives after dying mid identify/soul-bind.** `bot.rs` step: `gear_tick`, the only
       place that times `gear.using` out, is skipped while Dead, and `gear.busy()` returns early every step.
       Fixed: `GearPlan::cancel` on `IDied`; no busy check while Dead.
    2. **Our own DIE emotion never handled.** `aion-client/src/world.rs`: the catch-all own-speed `Emotion`
       arm comes before the `emotion::DIE` arm (DIE carries the speed), so `dead`/`resting`/`IDied` only
       come from SM_DIE (500 ms later, none with a pending auto-revive teleport); `Die` doesn't clear
       `resting`. Fixed: the own-speed arm skips DIE; `Die` sets `resting = false`. Test
       `own_death_emotion_with_speed_is_a_death`.
    3. **Sell job never ends after 2 failed sales.** `bot/bags.rs` `bag_step`: `failed_sales >= 2` with
       free > `DISCARD_AT` returns with `pending` still set → Sell stays running, every other job starves.
       Fixed: the plan is dropped there, and no new one is made while `failed_sales >= 2`.
    4. **Potions sold below level 10** (b82447c). `bags.rs` `potions_to_keep` keeps `item_level <= level`;
       every potion is level 10+, `restock` buys at `level.max(10)` → bought and sold every visit.
       Fixed: the same `level.max(10)`. Test `only_the_best_potions_are_kept` (level 5).
    5. **Kill objectives ignore `step`/`seq`.** aion-data `QuestKill` has only var/count; the server counts
       kills only at var0 == step and `seq > 0` replaces the var (MonsterHunt). 10031/10034/10035/
       20031-20035/20504 hunt kills that never count, shelve, repeat. Var 4 read without `counter()`.
       Fixed: `QuestKill.step`, `seq` → var, `count` u16 (one is 500: it parsed as 1), `QuestTemplate.data_driven`;
       `QuestKill::counts_now`/`progress`/`left` (next vars as higher digits, var 4 from the top byte);
       active_task chases only kills that count now, the estimate counts earlier steps done. Tests
       `kill_counters_like_the_server`, server_data 20031.
    6. **Fallback routes skip the shut-door and enemy-shield checks.** `bot.rs` move_to_at: only the first
       path is checked; `within_reach`, leaps, `last_stretch`/`first_stretch`, `walk_then_leap`, way-off
       paths can walk through a fortress shield (kills) or a shut door. Fixed: `Bot::route_blocked` /
       `leap_blocked` (walk + leap segment) on within_reach, both leaps, the stretches and `way_off`.
    7. **`max_step` misses `qs.getQuestVarById(0) == N`.** aion-data quests.rs: 2288, 30227, 30327 are
       shelved an hour as "stuck past its last step". Fixed: `RE_VAR_CMP` takes them. Tests `max_steps`,
       server_data 2288.
    8. **Healer heals no one when the lowest member is out of range.** `bot/group.rs` try_heal_group:
       candidates to 40 m, heal range 25 m → `Ok(false)` every step. Fixed: the neediest one a heal
       reaches (out-of-reach picks dropped in turn).
    9. **Stale `stranded` logs out bots already out of the instance.** `bot.rs`: cleared only in the brain
       block of choose_turn; after the 30 s leave a long sale/rest/follow → STRANDED relog at 180 s and
       675 s offline. Fixed: the play tick clears it whenever the map isn't an instance.
    Tier 2 (wrong behaviour) - all fixed, `make test` green, NOT live-tested:
    10. **Phantom own damage from SM_ATTACK_STATUS.** world.rs sets own HP from a truncated percent and
        records the drop as damage → `attacked_now()` blocks resting. Fixed: a percent the known HP already
        rounds to changes nothing. Test `own_hp_percent_rounding_is_no_damage`.
    11. **`Respawned` twice per map change.** The self SM_PLAYER_INFO answering CM_LEVEL_READY counts as a
        same-map teleport (escape/revive hooks run twice, 3 s more idle). Fixed: `World.spawn_info_due`
        (the first own PLAYER_INFO within 2 m of the spawn is no event). Test `level_ready_answer_is_no_respawn`.
    12. **`reach_of`/`angle_of` read `self.brain`** (None during quest tasks) → 10 m / 240° for every monster
        on quest walks. Fixed: templates via `self.travel.data` (also flypaths in bot.rs and pace.rs).
    13. **`spot_unreachable` skipped during quest tasks** (brain taken) → `bad_spots` never fills, same
        unreachable spawn spot again. Fixed: Talk/Approach tasks call `spot_unreachable` when the walk
        doesn't start (`Location::position`).
    14. **Group `Stalled` timer counts time without a goal** → a follower that gets a goal after 35 min
        leaves at once. Fixed: `leave_check` restarts the clock while there is no goal.
    15. **Local group drop skips cleanup** (after 2 ignored leaves): no `COORD.leave`, `group_id`, `guide`,
        `recruiting` reset. Fixed: runs `on_group_event(GroupChanged)` after the drop.
    16. **`SIEGERS` outlive the session**; `members_on` ignores `online`. Fixed: `siege::session_over` after
        play, `members_on` online only.
    17. **xp ledger "hopeless" is permanent** (give-ups unbounded, runs capped at 20); non-atomic save.
        Fixed: give-ups capped at `LEDGER_KEEP`, halved by every finished run; save via tmp + rename.
        Test `ledger_medians_and_file`.
    18. **`stay` (b82447c) shuts errand routes too** (merchant, master, broker, siege) and quests set aside
        during it stay shelved. Fixed: `Entry::Errand` / `Brain::route_errand` (master, broker, siege
        trips) ignore `stay`; quests set aside during a stay are unshelved when it ends.
    19. **Shield ↔ off-hand weapon swap loop; two-hander judged against the main hand only.** `gear.rs`.
        Fixed: a dual wielder never swaps an off-hand weapon for a shield; a two-hander's `current` adds the
        off-hand's score. Test `shield_and_off_hand_weapon_dont_take_turns`.
    Tier 3 (low) - all fixed, `make test` green, NOT live-tested:
    20. world.rs PlayerSpawn keeps `attacked_by`/`damage`/`targeted_by`; teleported dead player set alive.
        Fixed with 34.11: cleared on PlayerSpawn; own PLAYER_INFO takes `dead` from its state bits.
    21. `game.rs` `expect`: a decode error on an unrelated packet aborts login. Fixed: logged, passed on.
    22. `session.rs`: a refused SM_ENTER_WORLD_CHECK waits 30 s and reports a timeout. Fixed: LoginFailed.
    23. Mover panics on empty corners (`movement.rs`; callers guard today). Fixed: a move to `from`. Test
        `empty_path_is_already_there`.
    24. aion-nav `find_path`'s first corner is the start point (doc says after); untrimmed users send a
        START to our own position. Fixed: leading corners within 0.3 m of `from` dropped.
    25. `coord.rs` `driver_closest` refreshed on every call for a goal on another map (`f32::MAX`). Fixed.
    26. QUEST_RELOG drops the connection without CM_QUIT and counts as a disconnect (backoff). Fixed: logs
        out like STRANDED; planned logouts leave the failure count alone.
    27. `fly_wait_until` never cleared → `on_the_way()` true for stale waits. Fixed: cleared by move_to_at.
    28. Queued `!leave` whispers each send a leave packet in one step. Fixed: one per step, queue max 4.
    29. `pulls.rs` early `Pull::Go` never ends the COORD pull call. Fixed: `end_pull` for the pack's key.
    30. `instance.rs` door rally flag never goes stale → leave rules off, old timestamp at the next door.
        Fixed: `rally_seen` + `RALLY_STALE` 30 s (`Bot::rallying`); a stale rally restarts on arrival.
    31. `stigma.rs` bundle that can't be opened is used again forever. Fixed: `OPEN_TRIES` 3 per stack count.
    32. `bags.rs` keeps gear the server refused as an "upgrade". Fixed: `gear.refused` skipped.
    33. `bags.rs` `worn()` uses `all` groups, `spare_stigmas` `any`. Fixed: `any`.
    34. `quests.rs` per-step tried key ignores var 4 (2947 Garm skipped after the kills). Fixed:
        `attempts_key` (u64: status + all 32 var bits).
    35. aion-data ignores `<finished reward=>` start conditions (57 blocks) → trips to unoffered quests.
        Fixed (the reward given isn't visible to us): `StartCondition.reward_dependent`, such quests not
        offered are left 12 h (`NOT_OFFERED_REWARD_FOR`), not 30 min. Server-data test 1762.
    36. botctl `http.rs` tries only the first resolved address (`localhost` → ::1); one failing endpoint
        drops the fetched bot list. Fixed: every address in turn; parts stored as they arrive.
    37. aion-nav `NavRegistry::get` loads a map under the global mutex; a panic poisons it for every bot.
        Fixed: one `OnceLock` cell per map, loaded outside the lock; poisoned lock recovered.
    Deferred (design work): escort speed lost on re-plan; job aging resets during long walks
    (`FORGOTTEN_AFTER`); `leg()` cross-map `from`; timed ring quests with computed steps (1354); nav build
    instance box clamp; nav build validation loop's last pass.

35. **Run review 2026-12-14** (logs/aion-bots-20261213-221412.log, 87 bots, 76 min, a56ab6b: the first live
    run with TODO 33 and 34). Confirmed live: 1044 handed in (572, 576); no `selling stacks=0`; no
    disconnects or relogs. Not seen in this run: 2042's hand-in, the portal 730061.
    Fixed (unit/data-tested, NOT live-tested):
    1. **Quests one step past the handler's last check written off as stuck.** `max_step` doesn't see
       `setQuestVarById(0, var + 1)` at the last check; 2501 at 3 only had to go back to its giver, who
       checks no step. 41 handlers have that pattern (in some that step also ends the quest). Fixed: at `max_step + 1`, `active_task`
       tries the NPCs in no `npc_vars` (giver, end, talk) before the warning; `RE_STEP_TOKEN` also reads
       `getQuestVarById(0) == N` as an NPC's step.
    2. **14024 led into a dead end** (five bots at step 4). At step 2 both Hierni 204003 and the captured
       Gardugu 204004 answer; Hierni's buttons go to 3 and 4, where nothing goes on (server handler). Fixed: aion-data
       `DEAD_ENDS`. Bots already at 3 or 4 need a GM: 402, 508, 520, 550, 564.
    3. **Teleport ping-pong between the leader and an own quest** (156 round trips, 14 bots; 532 51, 540 30).
       A teleporter near the leader counted as a goal nearby (`goal_nearby`, `Want.by_hop`); `stay`
       compared the group leader's map, not that of the driver followed.
    4. "picking up a quest on another map" (1455 lines) is trace now: followers work their goal out every turn.
    Still open from the log: deaths (567 21, 541 20); 73 "the server says the cube is full" (9 bots);
    28 "broker out of reach" (20 bots); a stigma bundle 188053783 that doesn't open; 566 stood by
    its driver for 4 min.
    Geodata (2026-12-23): aion-nav reads the server's new format, all navmeshes rebuilt; not live-tested.
    Live checks: no `travelling quest=N` followed by `travelling to the leader's map` within 30 s; no
    "stuck past its last step" for 2501.
36. **Gear, errands, shelving** (2026-12-23, from the runs of 2026-12-13 and logs/aion-bots-20261222-191049.log,
    87 bots, 11 min, e6881b8). TODO 35 live: ping-pong 2 round trips (156 before).
    Built (unit/data-tested, quest audit unchanged, NOT live-tested):
    1. **Gear quests first for under-geared bots** (`Brain::gear_task`, `Bot::under_geared`,
       `sync_gear_quests` every 15 s). Campaign and dark blue quests (`IMPORTANT`, `SIGNIFICANT`) with gear
       better than ours, and what must come before them, go ahead of everything but Ascension, however far
       below our level. Under-geared: from level 20, weapon 10+ levels old or 3 of 7 main slots old or empty.
       After 2 give-ups a quest loses that priority until the next level. Rewards from class lists are
       weighed now (1043, 1922, 2947 always gave the first item).
    2. **Coin shops on other maps**, only for under-geared bots with no gear quest to do; one trip per 30 min.
    3. **Packs**: an under-geared bot alone leaves targets that bring 3+ monsters at once with nowhere to
       pull from (`too_many_at`; the 3 is a guess). Quest targets are tried anyway when nothing else is left.
    4. **Deaths count against the quest worked on**: 3 within 30 min hold it for an hour (`died_on`).
    5. **Leaving `stay` undid longer shelvings** (400's 14024 back after 23 s): only its own now.
    6. **Broker**: the nearest one with a path; cut-off ones are remembered 20 min; else, alone and with a lot
       to list, to another map.
    7. **Full cube**: common materials go first, then outgrown potions, then the rest; gear, accessories and
       stigmas are for sale and go last. "Cube full" no longer cancels a sale trip; drops worth less than
       what we carry stay on the corpse.
    8. **Stigma bundles**: not a server bug as far as we can tell: openings were canceled (33 of 98), most
       likely by our own weapon-away emotion in the same step. Weapon away first, only when calm, hold still;
       a cancel is no try. Other races' stigmas are sold too.
    Gear is NOT shown to be why level 40+ bots die: 13 of 18 are under-geared, but they averaged 7.0 deaths
    against 6.2 for the other five (5.8 without 567), and well-geared 530 died 12 times.
    Still open: Eltnen's town (x 255-388, y 2670-2797, z 260-273; 74 spawns with brokers, merchants, teleporters
    203919/203920) has no walking path to the rest on our navmesh: a real gap or a mesh fault? Bots leap down
    there from z 186 to 142 to 0. 511's soul bind of item 52788 refused 10 times (1300489). 566's 4 idle minutes.
    Future: bots out of cube space store stigmas and unopened bundles in the warehouse; to spot spare copies
    they must then count the warehouse too, by checking it or remembering its contents.
    Live checks: `under-geared: a gear quest first` and then `equipping`; 1400453 per `opening a stigma bundle`;
    one `going to sell` per trip; `keeps killing us`; deaths per hour against 2026-12-13.
37. **Run review 2026-12-22** (logs/aion-bots-20261222-200650.log, 87 bots, 65 min, f64da4b: the first live run
    with TODO 36), against the first 65 min of 2026-12-13. Confirmed live: stigma bundles (1 of 74 openings
    canceled, 33 of 98 before), cube full (1 warning), brokers (0 out of reach, 348 listed against 115), 14024
    stays shelved. Not better: deaths 240 (209), level 40+ 136 (109); all 12 under-geared bots still were at the
    end, though 28600 and 24020 were handed in and gear from them worn (529, 547).
    Fixed (unit/data-tested, NOT live-tested):
    1. **Sale trips that kill** (517, 549, 567: 44 deaths on the way to 798094 in Beluslan, no sale, no quest;
       567 the same on 2026-12-13). After 2 deaths on the way within 30 min no trips to that map's merchants
       for an hour (`BagPlan::trip_death`): junk is thrown away and quests go on.
    2. **Escorts** (24053: 505 lost the survivor on a flight transport every 80 s for 49 min). The step and the
       destination come from the handler for all 20 escort quests (`QuestScript.escorts`: NPC, point or zone);
       `Task::Escort` goes before everything else, at 3.5 m/s, so without flights, and counts as solo in a group.
       After 10 s at the end with nothing happening, or with no way there, the step's other ways are tried.
    Still open: the other level 40+ deaths (92 of 136), no proven cause.
    Live checks: `task=Escort` followed by 24053 at var0 4; `the way to the merchant keeps killing us` and then
    quest tasks for 517, 549, 567; level 40+ deaths.
38. **Level 40+ deaths, Eltnen's town, waiting jobs** (2026-12-23, from the same run as 37: 92 level 40+ deaths without
    517/549/567). 90 died in a group, but in 75 of the 92 no member's log names a monster the dead bot was fighting.
    Built (unit/data-tested, quest audit identical to 70a88bc, NOT live-tested):
    1. **Potions**: no bot had ever bought one: the shops' `shop_remedy_*` / `shop_potion_*` weren't known as potions.
       Only what suits our level counts as stock (`potion_suits`); the strongest is bought and drunk first, below 40 / 55 /
       70 % HP with 1 / 2 / 3+ monsters on us (was 35 %; the numbers are a guess). Merchants up to Beluslan and Heiron sell
       level 30 ones at most, level 40 ones are in Inggison and Gelkmaros.
    2. **Packs in a group**: `too_many_at` counts members within 30 m with 50 % HP (`helpers_near`); from level 40 every bot
       without one near keeps away from packs, not only under-geared ones.
    3. **No healer near**: rest below 70 % HP (casters 50 % MP); the driver waits for dead, revived and resting members,
       30 s without progress or 180 s at most, then not again for 5 min (`GroupWait`). Player-led groups are unchanged.
    4. **Skills that need a state** (`target_status`): the server drops them without a word, and we waited 3 s: 1 454 of
       2 048 casts (Remove Shock 685 of 947, Springing Slice 324 of 421, Crashing Blow 211 of 315). Now only while the
       state is there: ours, or the target's from SM_ABNORMAL_EFFECT (`ServerPacket::CreatureState`, `Npc.abnormals`).
    5. **Second monster**: put to sleep or rooted while we finish the first (`SkillTarget::Other`), no area skills
       meanwhile; casts of up to 1 s first while being hit; in a fight one buff, then an attack.
    6. **Eltnen's town**: only a lift goes up (an open shaft at x 284-292, y 2770-2776, z 142-263); it isn't in the
       server's data, so its stops and times are unknown (ridden since 66; it ends in the Abyss gate's chamber). They take the flights of 203920 and
       205250, now also when following a bot or on an errand with no path (`cut_off` in `move_to_at`).
    7. **Leap through a floor**: from the Abyss gate's chamber (z 142.8) to z 0.2. Falls of 51 m+ through a narrow hole are
       refused (`narrow_opening`); works with the present nav files. Files built from now on also store high ceilings.
    8. **Jobs** keep their place in the queue during walks and flights (`JobQueue::turn`; was deferred in 34).
    The `killed by` line now has our hits, the attackers and each member's distance.
    Still open: a bot whose goal changes in the gate's chamber has only the gate or Return; the broker step still drops
    brokers that only a flight reaches; `path_threat` doesn't know which monsters are held. 511's soul bind (36) worked in
    the 2026-12-22 run.
    Live checks: `buying potions`; `holding another monster`; casts of Remove Shock followed by a 3 s gap; `waiting for the
    group` never for long; `nearest_m` in `killed by`; `taking a flight transport quest=0` without ping-pong; level 40+ deaths.
39. **Deadly errands, stranded bots, warehouse** (2026-12-23, still from the run of 2026-12-22, logs/aion-bots-20261222-200650.log).
    Found: 48 of the 92 level 40+ deaths counted in 38 happened on trips to a broker (510, 518, 530, 404: 1 to 2.6 km, all
    hour, one visit between them); 38 took them for hunting deaths.
    Built (unit/data-tested, quest audit identical to acf4dad, NOT live-tested):
    1. **Deadly errands**: 2 deaths within 30 min on a broker, coin shop, master or warehouse trip call that job off for an
       hour, unless its place is at hand (`JobQueue::died`). Merchants have it by map since 37.
    2. **Too poor to leave**: 541 (1154 kinah, Beluslan, 2500 needed) and 563 (129 in Pernon, 500 needed) stood still run
       after run. Bound elsewhere: Return at once; else sell what we can and pay no broker fees (`Bot::needs_fare`). Alone with
       nothing to do on a map 5+ levels above us: to the map that suits us best (`Brain::leave_task`).
    3. **Stalled quests**: "no path" to an NPC holds only near where it was found (1498); a monster with 1-2 spawn spots is
       waited for up to 6 min (24021); inside an instance its quests go first (1469); 1354's computed ring steps are read.
    4. **Drivers**: a goal driven 10 min without progress goes behind the other members' for 30 min (`coord::STALLED_AFTER`).
    5. **Work orders**: 15 min at the tool per hour while quests are left, walks not counted; no walk longer than the crafting
       it is for; done alone, not left open to follow the group; one stuck for 15 min is given back.
    6. **Warehouse** (`warehouse.rs`): class stigmas for later and unopened bundles, with the cube nearly full; what is stored
       counts as a copy. Contents come at login. Only keepers on the map we are on.
    7. **Leftovers**: a held monster is no target while another is on us (`next_threat`); brokers reached by flight; dead ends on
       the navmesh are trapped after 60 s; the builder's grid keeps to the map and `make_valid` finishes. No rebuild needed.
    Skill gathering needed no change: it only takes nodes within 25 m of the way.
    Closed: 511's soul bind (36); 549 earns XP again (22.7: 132 k in the run).
    Still open: 508's 41-minute work order; whether 541 has 2500 kinah worth of loot; 1354 needs ~9 m/s in the air; stored
    stigmas nobody wears fill the 24 slots in time; fighting whole packs alone.
    Live checks: `keeps killing us: no such trips`; `too poor for any way off this map`, then 541 and 563 with XP; `our quest gets
    nowhere: another member drives`; work orders per hour; warehouse visits that move something, once per trip.
40. **Run review 2026-12-22 22:45, groups together, safer errands, broker gear** (logs/aion-bots-20261222-224458.log, 87 bots,
    67 min, 48dd066: the first live run of 37-39). `scripts/run_report.py` sums runs up the same way every time.
    Against the first 66 min of the run before: deaths 238 -> 166 (level 40+ 136 -> 72), on errands 102 -> 35, quests handed in
    137 -> 172, XP 75 M -> 121 M, no bot without XP (541 and 563 are off again). One run each: part of it may be chance.
    Found: 72 deaths over 100 m from the nearest member, 46 without a group. 56 of 63 members that left a group had `Stalled`
    quests (30 min; turns at the wheel take longer), and most groupless deaths came within 10 min of that. 112 of 125 broker
    searches found nothing: only the 250 best upgrades were asked for, which nobody lists.
    Built (418 tests, quest audit identical to 48dd066 and 70a88bc, NOT live-tested):
    1. **Groups** (`coord.rs`, `group.rs`): the driver calls a meeting when most are over 100 m away (4 min at most, 5 min apart);
       a follower that can't catch up (5 min, 60 s without getting nearer, 2 deaths) does its own quests for 5 min (`Chase`);
       flights to catch up; drivers in company first, one that waited 20 min for the wheel before all; stalled after 60 min.
    2. **Dangerous ways** (`danger.rs`): an errand's route is worth its worst 20 m of aggressive monsters. The limit refuses 30 of
       35 routes that killed and 2 of 57 that didn't, but was chosen on those same routes. Then another merchant or broker, or
       the job is held (`JobQueue::hold`). Danger alone never throws gear away; a full cube with only gear left goes anyway.
       Members near each other go together. The first far broker trip is spread over 20 min after login.
    3. **Gear** (`gear.rs`, `market.rs`): up to 20 searches a visit, slots far behind (empty or 10+ levels old) first, at most 150 % of
       the template price for those, else 100 %; 500 kinah per level stay in reserve. Merchants only for what the broker lacked.
    4. **Quests** (`quests.rs`): no more talks with NPCs of other steps (`idle_npcs`; 14042 step 3 waits for fortress 1141); Kimeia
       (14022) is reached from Eltnen's town and from 205250 (`both_stretches`); trapped only where we haven't moved 150 m.
    Still open: 1469 (400 and 402 stood at the Fire Temple's door with 4 of 5 and never went in); 14023's skyrays on a temple floor
    without a known way in; 566's group hunted level 16 monsters for no XP; flights up to Eltnen's town just as the leader comes
    down (40 round trips within 10 min); 508's work order and the full warehouse from 39.
    Live checks: `nearest` and `waits` in the run report; `the group is spread out: meeting first`, then `the meeting is over met=true`;
    `can't catch up with the group`; `the way there is too dangerous`, but bots still sell; `broker search` with picks, `buying on the
    broker`; 547 and 567 with more HP; fewer groupless deaths; no bot broke.
41. **A better viewer** (the user, 2026-12-23: slicker, easier to use, the two sides' logos). Built in `aion-botctl` (tested with
    made-up bots and a fake API, NOT yet with real ones): opening screen and header with ASCII logos (`logo.rs`, after the pictures
    on aion.fandom.com), rates and graphs, what needs a look (`!`), events (`tracker.rs`), detail views (`v`), help (`?`), mouse,
    columns that make room for "doing". `BotSummary` has `deaths` and `xp_gained`; without them (an older aion-bot) the two columns
    are left out. In the game's own logos the Elyos are blue and the Asmodians orange; the viewer keeps green and blue (`theme.rs`).
42. **World tab** (the user, 2026-12-23: another tab, fun, useful and flashy). `aion-botctl/src/world.rs`: a live map with land, trails,
    groups, a red X per death for the whole run, maps by region, leaders, follow and tour. New in the API: `/api/deaths/{from}`,
    `/api/terrain/{map}` (`aion-nav/src/raster.rs`, 0.3 s at most, once per map, off the bots' threads) and `BotSummary::group`; an older
    aion-bot gives a grid and the deaths seen since the viewer started. On the game's maps x grows SOUTH and y EAST (checked with the
    server's north/south and east/west zone names). Tested with made-up bots and a fake API, NOT yet with real ones.
    Since then (the user, 2026-12-23): the game's own maps in faint ASCII behind the bots, `b` for the navmesh as before. Pictures
    from aion.fandom.com, placed by `map-images.json` (checked against navmeshes and zone names), made by `make maps` into `maps/`
    (not in git; it downloads the pictures that aren't in `maps/images`). 56 instance maps have pictures since 2026-12-24 (placed by their navmeshes and
    the server's spawns), and 76 have names of places (from the server's zones, also those without a picture). Missing, nothing on the wiki: Cloister of Kaisinel, Convent of Marchutan, both Underground Arenas, Space of
    Destiny, Sliver of Darkness, Adma, Indratu, Esoterrace, Shadow Court, Padmarashka's Cave, the crucibles and arenas. Raksang's picture there
    is of the old instance, not Raksang Ruins. Pandaemonium is a drawn map: a zone map would be better. (aiondb.wiki has zone maps, but its
    terms forbid scripts and copying.)
    Then (the user, 2026-12-23): the maps in their own colors, and Reshanta a layer at a time (lower, core, upper; `z`, `Layer::of` in
    `world.rs` by height, checked against the server's spawns). The core's picture is a drawn one of 2010: later ones only show its ice.
    `make maps` has to run again after this: the viewer ignores the older grids without color.
    Then (the user, 2026-12-23): names of places (`places.rs`, `map-names.json` from the pictures' spelling and the server's zones; `p`),
    a tint behind the ASCII, motion (water, sparks, brawl glow, ring, sweep; no clouds, the user didn't want them), dragging and HJKL,
    an overview when zoomed in. NOT yet seen with real bots.
    Later: a faction war (Elyos against Asmodians on XP, quests, deaths, a winner each hour); a run replayed on the map from its log.
43. **Run review 2026-12-23 20:10: the death loop at Beluslan's drake camp** (logs/aion-bots-20261223-141002.log, 87 bots, 3 h 10 min).
    The user saw 45 deaths around one spot: 45 within 100 m of (1250, 750), 61 of Beluslan's 109 with the paths next to it, 29 of
    them 547's. They revive at the obelisk (1277, 839) and walk into the drakes 155 m on; half were dead again within 2.5 min.
    47 of the 61 had soul sickness (-30 % HP, -50 % speed), against 1 of the other 48. Only errands looked at the danger.
    Built (NOT live-tested):
    1. **Soul sickness** (`soul_heal.rs`): after a revive to a soul healer (DIALOG 35, question 160011) when the price can be spared, the
       way is safe and it is quicker than waiting; else sitting at the obelisk until it is over, 5 min at most. Not in instances or with
       a player leading. Beluslan's nearest healer to that obelisk is 700 m off: there they wait.
    2. **Ways round** (`danger.rs` `safer_route`): every long walk goes round spots above the limit where the navmesh has a way. From that
       obelisk 7 of 8 routes tried get safer (west: worst spot 2.1 -> 1.2, 81 m longer).
    3. **Refused walks**: quests (held 5 min, no failure), following and meetings from `WALK_LIMIT` 3.5 on. Measured on 449 quest walks
       of the run (51 deadly): it would refuse 8 deadly and 27 fine ones, so it is only for the worst.
    4. **Deadly places**: 2 deaths within 60 m in 30 min weigh 2.5 monsters for that bot for an hour. Nothing but refused ways for 5 min:
       it goes anyway, once well.
    Live checks: `scripts/run_report.py`; under 10 deaths within 100 m of (1250, 750), XP and quests no lower (198 M, 364 in 190 min);
    `soul sick:`, `over the soul sickness`, `healed by the soul healer`; `going round a dangerous spot`; `a dangerous way refused=true`,
    not all the time.
    Still open: the mine around (1470, 1050), 21 deaths; 547's gear (2900 HP at level 39).
44. **Kromede's Trial, in and out** (logs/aion-bots-20261223-181040.log). Botvk (n=556) went in 144 times in 2 h, every 35 s, for 18602;
    about 225 times in the 14:10 run. Door 2 was shut and its key out of reach: quest shelved, out for the next one, the server puts
    18602 back to step 0 for leaving, that counted as progress and ended the shelving. Built (NOT live-tested):
    1. **A step back is no progress** (`quests.rs` `progressed`, `stepped_back`): the shelving and failures stay. `QuestChanged` carries
       the state before. Not for Ascension. A few handlers go forward to a lower step (1929: 97 -> 8, 2900, 1002, 2002): shelved just
       then, they stay so until it runs out.
    2. **Doors' boxes are turned with them** (`aion-nav` `doors.rs`; `make nav`, new format, the old one still loads, but a bot built
       before this ignores the new file). Door 2 is a slab of 15.3 x 2.1 m that took 12.6 x 12.3 m, the key's carrier (216967) inside.
       Paths are followed along the ground at a door (`crossed_along`): on slopes the straight line between corners passed over it.
       Compared on 19,703 routes from 12-45 m around 417 doors: every crossing found before is still found, 497 more.
    3. **The Relic Key** (185000109, from Divine Hisen 216968, for Maga's Potion 730308): left out here, wrongly. In the 20:37 run
       Botvk got to the potion without it, Hisen at its back, and died. Done in 45.
    Live checks: 556 goes in a few times at most; `opening the door on the way` for door 2 of 300230000; 18602 at var0=2.
    Still open: doors hanging more than 0.4 m over the floor are never seen as crossed (300230000 door 360: 0.6 m), as before.
45. **Kromede's Trial, step by step** (logs/aion-bots-20261223-203701.log, 5 bots): 16 entries, 8 deaths, 8 long logouts, nobody past the
    first quest step inside. Built (NOT live-tested):
    1. **The logout** (`bot.rs` `not_stranded`, `has_business`, `gives_up_on_instance`): 7 of 8 came exactly 180 s after "no quest to
       advance", the bot on its way to door 2's key. Being on the way to a goal, a door or a guide's step now stops that clock.
    2. **A guide** (`aion-data` `guide.rs`): the twelve steps with what shows each is done. Hamam, Angerr and Wyr must be dead before the
       treasury is entered, else the Kaliga that comes (217006) doesn't count. Held against the server's files and the navmesh by tests.
    3. **Following it** (`bot/guide.rs`): before errands, doors and quests. Rests to 95 % HP before a boss, fights its elites alone
       (`pull_gate` otherwise skips them), takes the safe door 700924 within the map. A step that fails ends the visit. Keys of the map's
       doors and the guide's are never sold or thrown away (`bags.rs` `keys_here`; worth 1 kinah, they were the first to go).
    4. **Doors behind doors** (`doors.rs` `DoorPlan::chain`): the captain with 325's key stands behind 326.
    5. **Getting out** (`escape.rs` `leave_instance_step`): an exit we can walk to, else Return or Escape. After a death once Hisen is dead we
       revive in the manor, with no walk to either exit. 556 ignored the exit 18 m away because the route's edges came out of a hash map
       in another order each run and only one of two equal portals was ever tried: sorted now, and the nearest we can walk to is taken.
    6. **Too hard** (`HOLD_UNTIL_LEVEL`): two deaths in there at one level hold the quest until the next one (or until gear that was behind
       our level no longer is). Kept over a relog (`TOO_HARD`), not over a restart of the program.
    Live checks: count `guide: next step` by `step`; no logout on the way to a key; one bot at `all done`; two deaths, then no more entries.
    First live (logs/aion-bots-20261223-234037.log and -20261224-011826.log): 11 visits, none past step 1; see 48.
46. **Sieges: from the gate to the boss together** (logs/aion-bots-20261223-234037.log, 1132, 87 joins): the gate and the generator fell,
    then 37 bots stood in the courtyard until the end, without one hit on the boss. Built (NOT live-tested):
    1. **The boss is worth the walk** (`bot.rs` `walk_worth_it`): it is 39 m from the courtyard in a straight line and 231 m on foot, and
       fights more than twice the straight line + 10 m away were refused. Not in a siege any more. A target without a way is left out
       for 2 min and the next one taken, where it was asked for again for ever.
    2. **As one force** (`bot/siege.rs` `march`): stops every 60 m before the target until half of the force (12 at most) is there or 20 s
       are over, across parties. Guards within 15 m of the next stretch first. The bots tell each other where they are (`SIEGERS`).
    3. **The way in**: at 1141 no walk leads to the boss, the ramp starts under a hole in the courtyard, 6.8 m down (`drop_in`). At 1131 held
       by a player race the generator is behind a shield: straight to the boss. Tested from every gate of 1131, 1132 and 1141.
    4. **Players** (`--pvp` only): the other bots on the siege within 30 m count in the odds, and one under attack is helped when they are good.
    5. **Getting there**: a teleporter or portal out of reach, or tried 8 times in a minute or more without leaving, is left out and the
       next way taken (25 bots gave up at the first). The 20 min without a target start at the gate (18 left on the way, or after dying).
    Live checks: `siege: going on together` with `force` and `waited_s`; `siege: attacking` with `role=Boss`; count `leaving the siege` by `why`.
    Still open: bots arrive one at a time at a gathering spot among level 40 guards and die there before the others come; kisks (group
    kisks per party: 50) and artifacts before the siege (51) are planned next.
47. **Sieges, second run** (logs/aion-bots-20261224-011826.log, 1131, 84 joins, 65 at the gate; the Asmodians took it after 20 min): bots came
    one at a time and died by the gate, then at a boss that stands next to the generator; 21 in the user's alliance never got there while in it.
    Built (NOT live-tested):
    1. **With a player leading** (`group.rs` `siege_with_leader`): when they are in Reshanta and a siege we can join is on, the bots join it
       as on their own. Else they follow, now by the next way when a portal is out of reach (`ways.rs`, shared with the siege; 661 vain
       tries at such portals), island by island, and to the ground nearest to a player in the air.
    2. **Gathering** (`siege.rs` `muster_spot`, `sets_out`): one place per race, out of all guards' notice, 50 to 250 m on foot from the gate.
       On when two thirds of those who can come are there, or 12 after 5 min, or anyone after 10 min; later ones in waves of 6 or after 60 s.
       The two races' bots take different gates where there are two.
    3. **The boss** (`aims`, `boss_call`): before the generator where that stands in its notice (1131 held by the Balaur). Once it fights one
       of ours, all within 50 m on foot go for it. Fewer than 12 wait at the last stop up to 90 s for more within 800 m.
    4. **Guards**: `DEFENDER` counts too (gallowglasses, snipers); those outside the gate first.
    5. **Walks to a take-off point** go round dangerous spots, or are put off (16 of the 22 deaths on the road were on such walks).
    Live checks: `siege: where our race gathers` (`safe=true`), `siege: to the gate together` (`here`, `coming`, `waited_s`), few deaths before it.
    Still open: 14 min of flight from Reshanta's Abyss portal to Siel's; walks to a leap aren't checked for danger (4 deaths); a way
    refused as dangerous holds a bot up to 5 min; kisks next, then artifacts.
48. **PvP modes** (the user). Built (NOT live-tested): `--pvp off|defend|pvp|mixed` (`bot/pvp.rs`; Makefile `PVP`, 0 = off, 1 = defend, the default).
    1. `defend` is what `--pvp` did. `pvp` also attacks enemy players within 40 m on foot, at odds it wouldn't run from; `mixed` makes each bot
       one of these two by its name. A party goes by its leader; with a player leading, bots defend and attack whoever that player attacks.
    2. Not in or next to towns, in instances, on escorts, soul sick or for 3 min after dying; not players over 8 levels below. A chase ends
       after 60 m or 15 s out of reach. A player who died near one of our bots is left alone by all for 5 min.
    3. In a siege: sight 25 m, chase 35 m, and a bot at the boss or a guard finishes that first.
    Live checks: `an enemy player in sight: attacking`, `leaving the player alone` by `why`; `pvp_kills` against deaths; quests still get done.
    Still open: a player who keeps hitting a bot can pull it past the chase limit; log lines have only the enemy player's object id.
49. **Alliances** (not built): bot parties on the same siege join in one alliance; alliance kisks (24 members) need it.
48. **Three quest blockers; deaths far from the group** (the same two logs, and 20261223-141002). Built (NOT live-tested):
    1. **Kromede's gatekeeper** (`bot/guide.rs` `walk_up_first`): seen through the wall and attacked from there, a walk of over twice the
       straight line, which `walk_worth_it` refuses for a fight: given up after 7 tries. A boss with more than 40 m to walk is now walked up
       to like a place, to 25 m, fighting what is on the way (a fight's own walk ignores it), then rest and fight. And worth any walk.
    2. **24022, the Dead Fire** (`QuestTemplate::step_items`): it wants Red Abex Meat (182215365), which only a `quest_drop` with a
       `collecting_step` tells of. 6 bots at step 3, none past it. Hunted first now. The only quest like it.
    3. **Pages after a use bar** (`bot.rs` `resume_talk`): dropped before, now the talk goes on. A text search finds 1141, 1158, 1561,
       2122, 2919, 3090, 3208, 20034 and 21111.
    Looked into, nothing built: deaths over 100 m from the nearest member (215 of 341, then 72 of 153). Distance is where they happen, not
    why: 76 and 70 % are lost to one or two monsters. No single cause stands out: out of mana 13 / 18 %, a refused attack 17 / 19 %;
    31 / 23 % had also died within the 10 min before. Not known: how much of their time bots spend that far away.
    Still open: healers go on casting heals that the server refuses in an abnormal state (1300066: 493 and 190 times), several a second; the
    mine around (1470, 1050), 23 and 12 deaths, always the same eight or so level 39-43 bots, for 24051, 2643, 28601 and 28602.
    Live checks: `guide: next step` with `step` over 1; 24022 at var0=4; `a page after the use bar`, then a quest update.
50. **Kisks for sieges** (`bot/kisk.rs`, `siege.rs` `early_step`; rules read from the server's code). Built (NOT live-tested):
    1. **Who**: two bots of a group bring a Group Kisk, two of an alliance an Alliance Kisk, a bot alone a Group Kisk (Personal ones aren't sold in
       Reshanta). Bought where they arrive, with 50,000 kinah left after it. Without one a bot goes to the siege all the same.
    2. **Early**: SM_FORTRESS_STATUS announces sieges on the hour before. Bots set out 45 min before the start (51) and wait outside every FORT zone
       (enemy kisks inside are destroyed at the start), 120 to 650 m on foot from the gate; then all go (53).
    3. **Late** (also `//siege start`): placed where they land outside the gate (53), or at most 80 m from it where that is in a no-bind zone.
    4. **Deaths**: back at the kisk 17 s after dying, then straight to the gate. `MAX_DEATHS` doesn't count while it has revives left.
    Live checks: `siege: bought a kisk`, `siege: our kisk stands`, `bound to a kisk`, `back to life at our kisk`; `the kisk wasn't placed` by `why`;
    `siege: waiting for it to start` before a scheduled one.
    Still open: bots a player leads don't go early; with both kisks of a team gone new ones are bought only by who comes past a merchant.
51. **Artifacts before a siege** (`bot/artifact.rs`, `siege.rs` `early_step`, `kisk.rs`; the user's own strategy, settled 2026-12-25). Built (NOT live-tested):
    1. **Before**: bots set out 45 min before the start (`EARLY`). One artifact per race and siege, drawn from the 3 with the shortest way from kisk ground to the
       gate, the nearer the likelier. They gather out of notice until enough are there (8 at least, one per 25,000 HP; from level 65 the HP times 0.02, as the
       server's config has it), kill the guards, then the protector. Not begun 10 min before the start, or 10 deaths: the waiting place off the gate (50.2).
    2. **Kisks** as near the artifact as zones allow, a walk of 900 m at most to the gate, or one flight (60 s of flight
       time) to where we land before it: by air is fine (the user, 2026-12-31).
    3. **Once the siege is on** the fight for an artifact is broken off, its guards are only fought by those they hit, and nobody retakes it. Deaths for it
       don't count towards `MAX_DEATHS`.
    4. **A destroyed kisk**: before the start the next carrier places its own there; with none left one bot fetches another on foot, if there is time. During the
       siege one carrier leaves the fight and places it where we land (`kisk_replace`). One by an artifact we lost is given up.
    5. **Which ones** (test `artifacts_before_the_sieges`, all Balaur-held, first gate): Siel's Western (1131): 1135, 1133 by air (282, 356 m); Eastern (1132): 1134, 1135,
       1133 by air (194 to 463 m); Sulfur (1141): 1142 on foot (167 m), 1143, 1146, 1144, 1145 by air (286 to 468 m). 8 to 16 min from the landings. 1011: 9, 1211: 4,
       Inggison and Gelkmaros 3 to 5 each, Kaldor 7012. None for 1221, 1231, 1241 and 1251.
    6. **Server** (from its source): stand-alone artifacts are always vulnerable; most damage on the protector takes it; one that walks home forgets the damage.
       Their spawns are under `siege_mod` PEACE. The guards of ten in upper Reshanta (1222 to 1224, 1232, 1233, 1242, 1243, 1401 to 1403) have no `abyss_type`.
    7. **Left out for now**: the artifact's own power; taking more than one; defending it.
    Live checks, at a scheduled siege (`//siege start` skips all of it): `siege: the artifact we take` once per race (`drawn_from`), `enough of us, for the artifact`
    (`here`, `need`), `the artifact is ours, or lost again` (`starts_in_s`, `deaths`), `nobody fights for the artifact any more`, `it has started, leaving the
    artifact`; kisks by it at the start; `our kisk is gone`; protector HP from level 65 on; whether 8 are enough.
    By air: minutes from `back to life at our kisk` to `at the gate`, and waits for flight time after a death (`by_air` in the line of the draw).
52. **Attacking enemy kisks** (not built): in a siege, destroy the other race's kisks near the fortress.
53. **Sieges, third run: no waiting once it is on** (logs/aion-bots-20261224-032335.log, 1141 from 09:41; a build without 48 and 50). 91 of 150
    deaths in Reshanta were within 25 m of a gathering place, 76 by one guard (264740, 448,689 HP) 17 m from the Asmodians'. Built (NOT live-tested):
    1. **Templates without `sangle` see all round** (360, `NpcTemplate.aggroAngle`); we read 0, "never notices us": 23,427 of 39,517 aggressive
       ones, most guards. Replayed on 1,668 logged quest walks: 112 refused instead of 95, 0.2 % longer in all; limits left as they were.
    2. **No gathering, waves or stops during a siege** (the user: it only costs time; replaces 46.2, 47.2 and the wait in 47.3). `approach` takes the
       gate with the safer way and lands out of all notice; from there, the waiting place or a kisk they walk to the gate (`to_the_gate`), led round
       the guards. Who carries a kisk places it where it lands; others bind within 40 m of their way. Waiting is only for before the siege.
    3. **Together**: a guard or monster at one of ours is fought by all within 30 m (`ally_foe`), also while waiting and on the way. Guards with over
       25,000 HP for each of us near are left alone unless they attack or stand within 5 m of the way (`beatable`).
    Live checks: `siege: the way our race takes` (`safe=true`), minutes from `joining the siege` to `siege: at the gate`, `helping a bot under attack`,
    deaths by killer (264740 above all), `force` at the gate; quest walks: count `a dangerous way` with `refused=true`.
    Still open: late bots come a few at a time; helpers may die one after another to a guard too strong for them.
54. **Overnight run 2026-12-24** (logs/aion-bots-20261224-043058.log, 8 h 23 min, 87 bots, 789 deaths, 1,102 hand-ins). Built (NOT live-tested):
    1. **Stranded without the fare**: 548 stood on Teminon Landing from 13:34 with 703 kinah (2118 for the cheapest way off). `broke_step` (Return to
       the bound obelisk) now runs in bot groups too, and `search_but` takes no trip to a map whose cheapest way off costs more than what
       is left, unless leaving where we are costs even more.
    2. **Rides back and forth**: 553 took two Pandaemonium teleports 3,333 times, five more bots likewise (about half of 10,213 rides). Both ends had
       a `last_stretch` to the NPC (204253; Eltnen's 203996, 203998), and a ride went before our own. Now it has to beat it (`ride_pays`);
       and the same ride towards the same place at most twice in 20 min (`ridden_in_vain`).
    3. **Monsters led somewhere** (`bot/lure.rs`, `QuestScript::lure`): 24043's count only within 15 m of Sinjah, the nearest spawns 85 m off. Make one
       turn on us, walk there, hit it every 7 s, fight it there; alone (a solo goal for the group). Also 1157, 1604, 3057, 4077.
    4. **Old missions**: five or more levels below us they no longer count double, and members whose quest suits the group's average level drive
       first (`Want::outleveled`). A mission with a too dangerous way waits for more members near us, or 45 min (`hold_for_group`).
    5. **Where to fight**, each bot for itself (the user: no sharing of deaths): `FightRisk` weighs what notices us within 6 m more. At 2 it tells of
       41% of 683 deaths and 9% of 2,662 other fights, but also of all 8 hunting spots for level 28 in Eltnen. So 2 only chooses: quest
       targets and spawn spots that are safer first, all of them where there are none (17 of Morheim's 63 kill quests). Hunting stops at 3.5 (10% and 1%).
       A hunting spot with three deaths in 30 min is left alone for an hour.
    Live checks: `keeps killing us: leaving the hunting spot alone`, `leading a monster to where it counts` and 24043 at var 3, rides per bot, kinah of
    the poorest, minutes in Morheim of the level 40s, deaths per hour in Eltnen (290) and Morheim (193).
    Still open: 24025 (204414 behind mist mane pawsoldiers, danger 14: too much for any group of ours), 1469, and deaths far from the group (54.5 helps little).
55. **Sieges, fourth run: one force that keeps the boss busy** (logs/aion-bots-20261224-151341.log, 1141, 1132 and 1131 from 22:00; none taken).
    Sulfur's boss fell to 81 %, Siel's Eastern's to 88 %; both healed whenever nobody fought them. Built (NOT live-tested):
    1. **Bugs**: 36 bots stood at the drop to Sulfur's boss for 20 min, since the same leap twice was refused for 30 min: not in a siege any more, and
       a death clears the count. Guards long dead were attacked 60 times: a revive at a kisk is a teleport on the same map, after which the
       server sends what is in sight again, but not what is gone; we forget all of it now (`world.rs`), and share siege deaths (`FALLEN`).
       Helping against a guard asks whether we can beat it (`beatable`; 160 Elyos died to 117519, 448,689 HP). 1300066 stops casts for 1 s.
    2. **One fortress per race** (`Force`, `choice`): the first to join settles it, another only once that is won. Not the other race's where there
       is a choice, and one of a player race before one of the Balaur. Who gives up joins none for 70 min. Not for bots a player leads.
    3. **The boss's guards first** (`boss_or_guard`): those within 25 m that we can beat, mages, scouts and archers in front. A third of
       those near, 8 at most, hold the boss once it fights.
    4. **Together after a reset** (`regroups`; the user: 5 min at most): nobody fought it for 25 s, then 10 gather 40 to 80 m before it, or 30 at the
       drop of 1141, or all there are. The first time nobody waits.
    5. **Another gate** (`died_at_gate`): 10 deaths in 5 min within 60 m of a gate that still has 95 %.
    6. **Kisks** (`kisk.rs`): three carriers a team; at 5 revives left the next carrier to come back there places its own beside it; with none left
       they go for another one (up to 800 m to a merchant) instead of leaving, for 20 min or two more deaths. All 15 Elyos kisks at 1141 were
       used up by 22:28, and only one was placed there after that.
    Live checks: `siege: our race goes for this fortress` once per race; `attacking` with `role=Boss` per minute; the boss's lowest `hp=` in the death lines;
    `siege: for the boss together` (`here`, `waited_s`); `too many of us die at this gate`; `siege: no kisk left`; no `leap refused` at (1382, 1175, 1514).
    Still open: bots lived 14 s at Eastern's boss and need 2 min to come back; a carrier places a successor only when nothing is at it.
    7. **Out of the hall again** (first live run, logs/aion-bots-20261224-212123.log, 1141): the Asmodians left gate 0 after 10 deaths and broke gate 1. In the
       hall they were within 60 m of gate 0, took themselves for standing at the gate they had left, and flew to gate 1, through the walls,
       every 30 s (28 of them, about 300 drops in 8 min). Only from outside is one at a gate now (`at_gate`), and who is inside doesn't go
       back out for the landing place (`inside_fortress`). Flights know walls since 57.
    8. **The open gate** (second live run, logs/aion-bots-20261224-215804.log): gate 1 of 1141 was broken, the Elyos went in, and the Asmodians hit gate 0 for
       minutes. Which gates are broken is shared by all bots now, of both races (`watch_gates`: 5 s within 50 m of its place without seeing it),
       and an open one goes before all others; who is at another one leaves it, unless it has 20 % or less left. No walk to a gate leads
       through one that stands. Live check: `siege: a gate is open` (`open=true`), then no `role=Gate` elsewhere.
56. **Area attacks, tanks, healers and buffs** (logs/aion-bots-20261224-215804.log, Sulfur's boss, 03:58 to 04:32). 209 to 228 deaths there by two counts; the boss
    never fell below about 69 %. Most died of its normal hits (every 2.1 s, up to 37 m away, 1,000 to 1,500 on one bot at a time); area hits show in about a
    quarter of the deaths. Healers died with 87 % (Clerics) and 94 % (Bards) of their mana. Built (NOT live-tested):
    1. **Dodging** (`bot/dodge.rs`): whoever an enemy's area cast will hit, its target or not, runs out when there is time, else takes a defensive buff. The
       server picks who is hit when the cast ends, around its target then; the target itself is always hit. Our position goes out every 200 ms
       meanwhile, not every second. Sulfur's (17553: 17 m, 2.5 s) can be left from 5.3 m from its target on; the guards' (7 m, 1.5 s) from 1.5 m.
       What a skill takes is learned from the hits, shared by all bots.
    2. **The edge of the range** (`engage_range`): 2 m inside the longest attack, not 15 m at most; closer only for a shorter skill when nothing that
       reaches is ready within 2.5 s. No line of sight: closer in steps (`close_in_for_sight`).
       Only for classes that fight from afar (`ranged_class`): in the first live run (logs/aion-bots-20261224-233035.log) Templars and Gladiators
       stood off until their one long-range skill was ready again, 18 to 30 s.
    3. **Tanks first** (`bot/stance.rs`), at elites, bosses, and siege guards and bosses: tanks taunt until one has it, the others hold back up to 4 s, use no taunts, and
       stand 6 m apart (melee 2.5 m).
    4. **Skills** (`combat.rs`): Bards cast mana songs as heals (41 % of the Asmodian ones); follow-ups went out without the skill before them (76 of 81
       Soothing Counterpoints) and each refusal (1300107) cost 3 s. Heals are chosen by what they give; big instant ones wait for those about to die.
       Of blessings that replace each other only the strongest is cast.
    5. **Healing** (`group.rs`, `coord.rs`): Bards are healers; in sieges and by tough foes everyone of our race is healed, players too; one healer per target, more
       for the worst (`claim_heal`). A healer close to dying heals itself first (35 %, 45 % when something is on it), then others about to
       die, whoever the foe is on, healers, the lowest. A refused heal no longer drops the enemy.
    6. **Buffs for others** (`bot/buffs.rs`): out of a fight, long buffs for anyone of our race in reach who lacks them, 60 % mana kept (40 % while a siege gathers
       for its boss, which waits up to 20 s for them).
    Live checks: `enemy area attack` with its `decision`, `area attack landed` (`hit`, `lost_percent`, `died`); no 1300107 after Soothing Counterpoint; `group heal` with
    `in_group=false`; `buff for another player`, and few `didn't show`; how long bots live at the boss (22 to 27 s then) and its lowest HP.
    Open: whether tanks hold it (its 37 m reach hits everyone); casters standing idle with nothing ready; the HP we assume for players outside our group.
57. **The bugs of the first won siege** (logs/aion-bots-20261224-235016.log, 1141, the Elyos took it at 06:04). Built (NOT live-tested):
    1. **Kisk first** (`kisk.rs`, `siege.rs`): 22 of 87 were bound to one; 29 of 31 who came back at a kisk fought again before the end, 4 of 46 others. Who
       carries one places it before the gate (tries for 45 s, helps nobody against guards before), the rest of the group waits where it lands, 90 s a
       siege at most and only while a member brings one. 150 m to one that stands. After a death far away one is bought by the way (Morheim's
       merchant stands by the portal). Not when a player leads.
    2. **Refused buffs** (`buffs.rs`): a refusal (out of sight, too far) keeps only that bot off the target, for 5 s, not all buffers for 1 to 30 min.
    3. **Heals into walls** (`group.rs`, 118 of about 1,000): refused for sight, a target is left to others until one of the two moved 5 m (20 s at most).
       Healers stand where most of the group is in range (`better_place`), and go after one out of reach only when nobody in reach needs them.
    4. **Melee at bosses** (`dodge.rs`, `stance.rs`, `combat.rs`): defensive buffs are saved for areas nobody next to the target gets out of, matched to
       the attack: evasion, magic resistance, else a general one. 17553, 17991 and 17994 are physical and can be evaded. Assassins, Chanters and
       Aethertechs go in only with HP for two of them, else they wait outside to be healed, 20 s at most.
    5. **A lost fortress** (`leave_lost_fortress`): out at once, Return or Escape first, else on foot or by air.
    6. **Flights through walls** (`aion-nav/walls.rs`, `airways.rs`): the server's collision meshes are read at run time (`AION_GEO`, else the submodule).
       Of 204 legs of that run flown again in a copy of the planner, 170 went through something solid. Glides went through floors too.
    7. `killed by` names the area attack (`area=`) and its caster; 30 deaths said "nothing hit us lately".
    Live checks: `waiting for our group's kisk` and why it ends; `bound to a kisk` (22 of 87); `heal refused`; `sheltering from an area attack` (`kind`); how
    long melee bots are out (`stepping out of its areas`, `going back in`); `the fortress is lost`, deaths after the end; `taking off` with its corners.
    Open: nobody flies out of the hall of 1141 any more: without Return or Escape bots stay there and defend themselves. Trips across Reshanta take longer round
    the rock. Doors and houses don't stop flights. "Last stretch straight" walks aren't checked. Low-level melee have few defensive skills for bosses.
68. **Bug hunt** (ten searches of code and logs up to 20261227-004840, each finding checked by a second look). Built (unit/data-tested, NOT live-tested):
    1. **Dead for good**: a bot that died flying was still "flying" (24 deaths, 9 of them the server's full 30 min); a dead bot moved, shown a cutscene or raised late
       is noticed now. Landings beside an edge (7 deaths) go to the ground beside first.
    2. **Fights**: a target called invalid just before it died was never looted (about one kill in eight); positions after dashes, pulls and on a
       monster's walk (`position_now`); no walks on the spot under a monster; 400 ms between skills; silenced or bound; only heals while sitting.
    3. **Rangers** never wore a bow: two daggers beat it by the numbers. Now a bow first, never back. A worn two-hander counted twice, for every class.
    4. **Groups**: the second leave of the same group went the wrong way and the server kept the bot in it for hours (121 times); stale applications;
       a player leader who goes offline ends the party after 3 min, unless another player is in it; members in another copy of the map are no help.
    5. **Quests**: objects are selected before use (24012); a teleporter out of reach no longer costs the far NPC (502: 39 quests); items used on the map of their
       zone; the last monster of 14013, 14054 and 3502; deaths in 14047's instance count; repeatables were shelved after three hand-ins.
    6. **Errands**: no broker trip with all listings taken, no undercutting ourselves; plans end with a change of map; merchants put off by spot.
    7. **Danger and flights**: a place where we keep dying weighs more with each death (up to 5.5); 9 m/s before the first take-off, running buffs left out.
    Live checks: `check1/gaps.py`'s question (no death over 75 s to the rebirth message); `looting corpse` per kill; Rangers' bow skills and the broker's bows;
    `leaving again the other way` gone; 24012 at var0 3; visits with `listed=0` and 10 listings; `keeps dying in its instance` for 14047;
    `dead, but busy with something else`; `flight ended by the server`; `no ground right below`.
    8. **Walls**: the older .geo layout isn't read (it was for a day; the old files were only a leftover copy, see 62). Most town flights of the logs go through a roof into an office no walk leads to (190 of 193 on five maps blocked, 167 with no
       other way), so where `m.fly` is off a flight goes through a wall when no take-off point and no landing helps (`air_route_anyhow`). Reshanta stays strict.
    9. **Rare stacks** aren't thrown away while a sale only waits for its turn.
    10. **14047** waits at step 2 until level 43 (`NOT_YET`): its boss is level 45.
    Live checks for these: `walls loaded` and no `no walls … truncated`; `flying through a wall: no other way`, `through_wall=true`; 14010-14012, 24010, 24011 and
    2501 still handed in; `no air route, no take-off point`; `cube nearly full: throwing away` without rare items; memory (about 150 MB more for 12 maps).
    Open: leaps have no way through walls (85 of 139 in the logs would be refused, most of them rightly): look for bots stuck where they used to leap.
    Merchants and 55 quest NPCs that stand somewhere only at some hours (`temporary_spawn`, SM_GAME_TIME unread).
    Nobody goes to buy potions. Drivers that lose the lead after a change of map. 14013's bots walk back to 203129 after each kill.
58. **Bots standing about in Morheim and Altgard for up to an hour** (same log). A leader invited all applicants in the same moment; the server
    (`PlayerGroupService.createGroup`) made one group per answer, 5 of 23 times, and kept only the last as the leader's. The others stood where they last saw
    the leader, until `Stalled` (60 min). Built (NOT live-tested): the first applicant is invited alone (`invites_now`), updates about another group
    are ignored (`world.rs`; they made groups of up to 11), and a member whose leader is in another group or none leaves after 10 s (`LeaderElsewhere`).
    Live checks: no `leaving the group reason=LeaderElsewhere` to speak of, no `Party { size: 7` or more, one `group leader=true members=[]` per new group.
    Open: 121 of 122 visits to a broker did nothing (all 10 listings taken, nothing found to buy), after walks of 7 to 13 min in Morheim.
59. **Resting with the player who leads** (asked for 2026-12-25). An idle bot in a player's party sits while the leader does, whatever its HP, and gets up when
    they do (`rest_with_leader`, `Friend::resting`); one that is low itself still sits until rested. It gets up to fight, heal, buff or follow as before.
    Built (NOT live-tested). Live check: `the leader rests: so do we`.
60. **Asmodians stuck in Morheim instead of Beluslan** (logs/aion-bots-20261225-122522.log, 18:25 to 21:40 UTC). None of the 33 of level 29-34 was seen in
    Beluslan; 549, 567 and 547 (39-40) were mostly in Morheim too. Built (NOT live-tested):
    1. **24023 "A Blazing Rescue"** went first 286 times, its NPC 204408 never reached on foot (364 `no air route`). A mission shelved for want of a way, or
       held for a too dangerous one, no longer goes first until the next level or until it moves on (`out_of_reach`); under-geared bots drop it after two
       such shelvings, or one refusal as too dangerous (more helpers near bring it back).
    2. **Quests on other maps**: only the nearest map's quest closest to our level was compared, and its trip counted twice. Now the 5 with the most
       experience of every map are rated (`best_offers`), Beluslan's from level 35 (`DRAWN_FROM`; taken out again on 2026-12-26: the user wants no map tied to a level). `fastest: next` logs `maps=`, the best per map.
    3. **The way to 204408**: a roof in a fly zone, 334 m from the nearest ground one can walk to; take-off points were looked for within 190 m. Now as far
       as the flight time reaches (`fly_points`), and back again (`landing_point`). A look that finds nothing takes about 0.16 s.
    4. **Flying speed**: CHANGE_SPEED comes before FLY and was taken for the ground speed, so flights were planned at half the real speed (7 for 12.6 m/s).
       All flights are now planned with the real one: watch `flight ended by the server`.
    Live checks: minutes per map, `the campaign fell behind` for 24023, `no path: flying to ground that leads there`, XP per hour and deaths at 29-34 and 35+.
    Open: 24023's step 2 wants portal 730045 (1686, 1143, 200) into the solo instance 320050000, which nothing handles. The host's geodata didn't
    load (`no walls … truncated`, Morheim, Eltnen and Reshanta among them), so flights ignored walls (an old copy, see 62). Hunting looks at our own map only.
    **Live results** (logs/aion-bots-20261225-162254.log, first 69 min): the flight to 204408 works (15 of 15 from a take-off point landed, none
    `ended by the server`), so the real flying speed is right. Level 40+ Asmodians: 304 to 517 bot-min in Beluslan. Missions still went first 180 times (61.11).
61. **Quests that got nowhere** (same log, 87 bots, 53 quests handed in; times are upper bounds, with fights and followers). Built (NOT live-tested):
    1. **14052** (275 min): its four NPCs hand their items over in a talk; bots went to kill them. `item_buttons` (npc, button, item, vars) from the handlers.
    2. **24052** (184 min): SETPRO1 was pressed before SELECT1_2, which gives the item of the next step. Such buttons come first now. Bots
       already past it are held, with `the item of this step is gone: needs a GM`.
    3. **1470, 1702, 1452** (136 min): no talk to the giver while there are kills to make that we can't get at.
    4. **1393, 2367** (68 min) and others: page 1003 is also an ordinary page of a started quest, not only "accepted".
    5. **14047** and 20 more: `npc_ids[2]` in a handler was read as all of them, so every NPC counted for every step.
    6. **1971** (`report_to_many`): SETPRO at the last NPC leads past the end for good. SELECT_QUEST_REWARD there; those past it give it up and take it again.
    7. **2333, 24013, 2393, 14014**: items are used in their `usearea`; 2333's bucket is looted first; work items that do nothing aren't "used".
    8. **Portal 730062** (519 flew up and down for 2.5 min to the end of the log): whether a flight ends up in the air is asked of its end, not of the object.
    9. **Groups**: the stay on our map survives a rest; members say themselves what they would take (`QuestView::takes`; 242 of 245 shares were
       declined); a driver on its way to a flight keeps the wheel, 15 min at most; a dangerous way stays refused for 5 min at least, and until more come than last time.
    10. **Rating**: a quest under way takes at least its measured time for the part ahead (1469: 864 s against 3050).
    11. **Going first**: a mission stops going first as soon as its step's NPC, or its monsters, have no way (14023 and 24022: 88 times).
    12. **On hold** (`NOT_YET`), until somebody builds the way; missions after them stay shut:
        - 24023: from step 2 its items are in three rooms of 320050000, each behind its own door in Morheim (730041, 730043, 730045; out by 730042, 730044,
          730046). The first can be walked; the second takes a glide 57 m from the landing, the third two in a row, and `find_leap` finds one, within 40 m.
          The door for a monster is not the one with the nearest landing: hop over the map's spawn points, the longest jump is at most 41 m
          within a room and at least 188 m between rooms. Drops don't count for `solo_quests` yet.
        - 14023: no way into the Eracus temple but through an invisible wall (`nowalk_nocamera__08m01.cgf`) and the floor.
        - 14045, 24045: the agents' islet in Reshanta is 712 m from any other ground. With 76 s of flight there is a way on paper (Elyos 278506 to loc
          40 or 42, 278515 loc 41 or 278513 loc 43; Asmodians 278006 loc 50, 278014 loc 51; then to (600, 1863, 2709)), but the search runs into `MAX_FLIGHTS`.
    Live checks: `needs a GM`; 14052 and 24052 moving on; `the campaign fell behind` (180); `can't reach the leader` (300); `shared quest offered` with
    `take=true` and `in_log`; `no way through the air` with `why`; quests handed in per hour (53 in 69 min).
    Open, about quests:
    - 24022 (245 min) needs portal 730052, within Morheim, with title 58 worn: neither is supported. 24046 falls back from step 5 to 3, cause unknown.
    - Sanctum's upper hall (z 806) has no path, only a lift (66, 79): 3910, 3922, 3923, 3927, 1926, 19075, 14047.
    - Kromede's Trial (18602, 28602): 145 min, 10 bots, 5 deaths inside, never done; under-geared bots are sent there first.
    - Quests on other maps are chosen and dropped at once to follow the group (4924-4929 26 times).
    - A bot on its way to a flight accepts a group invite and turns round (17 of 38 trips cut short). 33 waits for members begin within 5 s of a meeting's
      end; the meeting place is picked without a look for a path.
    - `env.getTargetId() == X` isn't read for `npc_vars` (92 handlers). 24014 at 6 of 5 needs a GM.
62. **Other bugs of the same log**, not worked on:
    - **Walls**: `no walls … truncated` (10 maps) came from an old copy of the server's data in `~/aion_servers` on the bots' machine, which `make` preferred
      to the submodule's; it said nothing about the live server. `make` uses the submodule's now.
    - **Broker**: 120 of 120 visits did nothing, all 10 listings taken: about 586 min. `broker_wanted` (`market.rs`) should wait until something is sold or runs out.
    - **Deaths**: 57 of 59 with no helper near; 517 (level 40) and 541 (30) died 6 times each on long walks alone. The soul healer costs up to
      684,888 at level 40: 83 min sat out.
    - **1735**: the purchase is tried again after 1400353 (purchase limit exceeded), 12 times by 574.
    - **Thrown away**: a design worth 960,000 for a drop, two minutes before selling (539); elixirs. A full cube should break off a walk to the broker (112 stacks).
63. **Quests: maps, levels, ratings** (logs/aion-bots-20261225-195108.log up to 17:52 UTC, 87 bots, 16 h; times are upper bounds).
    Built (NOT live-tested):
    1. **To and fro between maps** (3,607 picks on another map, most replaced within 2 min): "no path to this NPC" counts from other maps too, for
       20 min, then 1, 3 and 4 h; `leg` rates a trip from the map it imagines us on; a pick on another map is kept until the quest moves on, 30 min
       at most (not after a death or a level-up), and taken up again after a "stay" for the group. Dropped on arrival: left alone 20 min and longer.
    2. **Level rule** (`outgrown`): no side quest 5+ levels below, taken or in the log, but for what a mission or a fitting quest needs first,
       `ABYSS_ENTRY`, and gear steps while under-geared. A quest ready to hand in is still handed in. With nothing to do or hunt here: to a map with hunting spots.
    3. **Full logs**: pickups stopped at 38, giving up began at 39, so logs stayed full of old quests. Outgrown ones are given up from 30 on, any from 38 on.
    4. **Ratings** (`Ledger::cost`): measured times below what the talks and kills need, or below a quarter of the median, are ignored; time lost on
       quests given up counts (`lost=` in xp-ledger.txt); drops use the data's chance; hunting counts 0.55 of the estimate. New times only from quests
       taken and moved on as the bot's own task, without work orders.
    5. **Repeatable quests** with something to kill or bring (180 Elyos, 171 Asmodian): taken, and again while the server allows it. Not faction dailies or exchanges.
    6. **Wrong class**: Clerics went for the Chanters' 4929 and Chanters for the Clerics' 4928. Only the exact class counts now.
    7. **Stuck**: 1393's flight is a round trip (7,223 flights), now on foot to the bastion; 14052 and 24052 give their items in an older handler form; 2989 talked in circles
       (needs 4,000 divine power), now left alone after 3 rounds; 24024 at 2 goes to the altar in Morheim, not to 278004 in Reshanta; quests that
       start from an item are no longer fetched from an NPC; [Gather] quests beyond our skill are skipped.
    8. **On hold** (`NOT_YET`): 24022 from step 4, 2951, 1352, 2373, 18602 and 28602 with their repeats 18605-18607 and 28605-28607, 24046 until 44, 24051 until 39, 14047 from step 2 until 43.
       Givers in Sanctum's upper hall were left out (`NO_WAY_TO`) until 79.
    Live checks: `came here for it and got nowhere`, `talks go round in circles`, `a round trip`, `leaving it`; hand-ins on other maps; quests given up for room;
    XP per hour at 30-34; repeatables taken again; quests in the log after an hour.
    Open: starting quests from an item in the bag; what groups cost (at 30-34 solo 0.87M XP/h, driving 0.42M, following 0.31M, not
    looked into); hunting looks at our own map only; `leave_task` picks a map for its hunting, not its quests.
64. **Siege of 1132 (Siel's Eastern) in circles** (logs/aion-bots-20261226-142626.log, 22:24 UTC on): in by gate 0, the ramp down to the boss passes 35 m
    under gate 1, which still stood; `at_gate` took the bots for outside of it and sent them back to the open gate, a lap every 56 s. Built (NOT live-tested):
    at a gate only within `GATE_STOREY` of its height. Live check: no `walking to the gate` from a bot that has been `at the gate` and hasn't died.
65. **Spiritmasters heal their spirit for good** (logs/aion-bots-20261226-163550.log, 22:41 UTC on; all of 20261225-195108): "Replenish Element" refused
    (1300030, 1402920) was cast again every 0.4 s and took every turn (404: 67,881 times in 15 h), and the group stood behind its driver. Heals didn't count
    either (they come as SM_ATTACK_STATUS only), so 548 healed a spirit again and again with its own HP. Built (NOT live-tested): 5 s to 80 s between refused
    tries, the spirit let go after 3 in a row, no such heal below half of our own HP. Live check: `the spirit is out of reach`.
    Open: a follower waits for a driver that does nothing.
66. **Lifts** (logs/aion-bots-20261225-195108.log: 803 "no path" lines to Sanctum's upper hall, 35 NPC spots with the quests of Fasimedes, Jumentis,
    Thrasymedes, ...). The server knows no lifts and takes the height we report. Built and live (20 rides up to Sanctum's hall on 2026-12-31, talks with 203703 there): `crates/aion-nav/lifts.txt` (shaft,
    floors, speed) and `NavMap::find_lift`; `bot/lift.rs` rides where no walk leads or the walk is far longer, on its own schedule, reporting every 0.5 s;
    nothing interrupts a ride; followers go to the floor their leader is nearer to. In the file: Sanctum (590-805) and the shaft from Eltnen's town (264) down
    to the Abyss gate (143).
    **From the logs up to 2026-12-27**: 19 rides started and finished. A player's moves name Sanctum's platform: id 9, part 0, cruising at about 13.2 m/s.
    Not just 13 in `lifts.txt`: `LONGEST_STEP` (0.9 s) would then lose 11.9 m in one move, and over 10 m is fall damage; about 0.6 s with it.
    The speed (8 m/s) is a guess. Our moves don't name the platform (its id is in the client's files), so other players may see us beside it.
    Live checks: `taking a lift`, `riding a lift`, `off the lift`; talks with 203700 and 203707; no fall damage; no ping-pong. A player riding near a bot logs
    `a player on a platform` with its id, height and place on it: that gives the stops, and the speed from two lines.
    Open: is there a lift in Eltnen's shaft at all (only the open shaft is known)? Other lifts: `--example islands` looked at all cities and the Elyos maps
    up to Cygnea (not Morheim, Altgard, Beluslan, Brusthonin, Gelkmaros, Enshar): the rest it lists there looks like gaps in cliffs. In Pandaemonium no
    part with NPCs needs a lift. The client's `Data/FlightPath` and level files for ids and times.
67. **Chanters stood off** (logs/aion-bots-20261226-194529.log and -231351.log): 33-44 % of their fights had long-range skills only (Assassins 19-20 %,
    Gladiators 15-20 %, Templars 7-9 %), 4 of them before the first melee skill (median, 6 s). Melee classes stopped at 15 m to open and stayed while
    anything reached, and Smite is ready every 2 s. And `awr` in the skill data (the weapon's range on top, 1,473 skills) was ignored: from 2 to 3 m a
    staff's melee skills counted as out of reach. Built (unit/data-tested, NOT live-tested): `skill_reach` adds the weapon; a melee class opens with one
    long-range skill and its follow-ups, then goes right up (`attacks_for`; 4 s wait for one pulled out of its pack); no slow attack that is ready again at
    once (`is_filler`: Smite) unless there is no way there, it flies or it stands aside from an area attack. `cast` lines have `distance`.
    Live checks: Chanter fights with long-range skills only down to the Templars' share; deaths per hour of Chanters and Assassins; `cast refused` TooFar.
69. **`\\lead`**, whispered to a bot that leads: hands the lead of its group or alliance to the player who asks, if they are in it (`bot/commands.rs`).
    Built (unit-tested). Live once (2026-12-27): the lead was passed, but the player led for 9 s only. Live check: the bots follow the player.
70. **Bug hunt, second** (logs/aion-bots-20261227-164509.log, 107 bots, 7 h, 782 deaths; times are upper bounds and overlap). Built (unit/data-tested, NOT live-tested):
    1. **Binding** (about 105 deaths, 24 bots; 600 alone 20): the walk to the obelisk is refused when too dangerous, may take a flight, and a death on it ends the
       plan and leaves that obelisk alone for an hour.
    2. **Drivers** lost the lead on trips over several maps and at an instance's door (1931, 4523: 24 h of driving, never finished). Nearer counts per map, waiting
       doesn't count (at most 10 min a turn), no wait for the group during a rally.
    3. **[Group] quests** of the open world want two others within 100 m (`Bot::company`), for 3 min after they were; else other quests. Those in instances gather at the door.
    4. **No path to the leader**: four looks in 30 s, then own quests for 5 min, near the group too (it was one look, then off by flight and back).
    5. **Quests**: monsters whose counter is full are left (14013); a zone counts as visited on arrival (24024, 24015); no talk that sets the quest back (24015); its last totem;
       kills that don't count are noticed despite loot; nodes that need a tool we don't have (28819); Java quests no NPC starts aren't travelled for (1847).
    6. **Broker**: listings are kept in `broker-listings.txt` between runs; 15 places instead of 10 (the last 5 cost 4 %, not 2 %).
    7. **Merchants**: errands walk the last stretch straight as quests do (203108: 61 trips, no sale); one not reached in time, or whose way killed us, is left for another.
    8. **Dangerous ways** of quests: held 5, 10, 20, 40, then 60 min; a level-up ends it.
    9. **Aether nodes**: one sum for up, gathering and down (223 flights in vain). At skill 1 most of 1301's nodes take more than 60 s of flight time: skipped.
    10. **The Eye of Reshanta** is a shell of flame that kills whoever crosses it (5 deaths): flights go round it, or through the hole at the top (`through_core`).
    11. **Reshanta's upper islands**: to a transport down on another island first; no way found for 5 min, whatever the hops between: Return.
    12. **Diseased**: no heals or HP potions, for us or others.
    Live checks: `died on the way to the obelisk`; 1931, 4523 and 14013 handed in; `entering the instance`; `who of the party is with us`; `still no way to the group`;
    `going to sell` to 203108 followed by a sale; `loaded broker listings` after the second start, listings above 10; `to a teleport or flight transport on another island`;
    no `died, nothing hit us lately` near the Eye.
    Open: `MAX_TURN` still ends a turn after 10 min of walking, trips of 1931 and 4523 may take longer. Buying an Essencetapper (169405200, Pernon) for 28819 and the like.
    Merchants are chosen as the crow flies; trips to them don't hop islands. The shells round Reshanta's two start areas kill the other race; walks don't check any of them.
    584 probably drowned twice, at (2085, 579, 89) and (2047, 556, 89): about 5 % of max HP a second, no attacker. Likely the navmesh leads through water (not checked);
    a fix in `geo.rs`/`build.rs` needs `nav/` regenerated. Ranger 590 has no bow. 1003 at steps 8-10; 18208, 28208 and 24030 need one more kill than we do.
    15 stuck campaign quests (14024, 24014, 24052) need a GM.
71. **Speed as the server has it.** Slows, speed buffs, roots and stuns count at once, as in the retail client (`aion-client-re`, address map after `0x1001bd70`).
    1. **Speed** (`Bot::speed_now`, `match_speed` after every packet): no limits of our own any more (0.6 m/s was walked at 1.2), known from the login on (our
       SM_PLAYER_INFO). SM_EMOTION's state tells a flying speed from a ground one. A change over 0.3 m/s on the way sends a new START.
    2. **Held** (`world::HELD`: the client's list, without sanctuary): the walk stops and goes on afterwards. Thrown, pulled or feared: not even a STOP is sent.
    3. **Moved by the server** (knocked back, pulled, feared): the walk is planned again from there; before, the old walk went on from where it had been.
    4. **Glides** at our own speed, none when snared or at 5.999 m/s or less; a slowed jump only as far as it carries. Escorts at 3.5 m/s at most, also after a new plan.
    5. **Running scrolls**: every class keeps and buys up to 5, and reads one with 200 m or more to walk (`RUN_SCROLL_WALK`, to be tuned).
    Ours differs from the client: START_TO_POINT where it sends a direction (0xC0), which the server takes for a jump when it points up.
    Check with `RUST_LOG=info,aion_bot=debug,aion_client::session=trace` (`move sent`): distance over time against `speed changed`.
    Live (2026-12-31, logs/aion-bots-20261231-004627.log, 26 min): walked speed within 0.5 % of the server's (median, most speeds from 0.6 to 12 m/s); Celerity
    Mantra and running scrolls count at once; 3 walks planned again after a knockback. Not seen yet: a root or stun in the middle of a walk, a glide ended by the server.
72. **Chanters: mantras, Words, heals.** Built; 6 and the heals for the dying NOT live-tested. Before, no mantra was ever cast (they are toggles, class 11).
    1. **Mantras** (`bot/mantras.rs`): three at most, one step at a time: the least wanted off (CM_TOGGLE_SKILL_DEACTIVATE), then the new one. Invincibility and
       Shield stay, the third is Celerity (walking, running away, players), Hit (monsters; Revival below 39), Revival (rest) or Wind (flights of 60 m or more). What is
       on: SM_SKILL_ACTIVATION. Wind ends Celerity and blocks all mantras for 10 s.
    2. **Two Chanters** of a group within 25 m: the one with the higher object id takes Revival as its third, once it sees the other's (SM_MANTRA_EFFECT).
    3. **Words**: Quickness only in tough fights with a caster near; the group Words with a member within 20 m, or in tough fights; Instigation, Elemental Screen and
       Block Curtain were never cast before; Word of Life is a heal, from two hurt on. Protective Ward waits for the first hit.
    4. **Mana** for two heals is kept with members near. No direct heal while a heal over time covers the wound; the rest is left to a Cleric that can heal.
       Every healer: below half health no heal over time on itself while the same one runs (`choose`, as `choose_heal` always did).
       Nor on anyone about to die. The 8 s without a skill after a hit broke it off (`on_cancel`) are deliberate: leave them.
    5. **Running from a player**: Celerity, then Binding Word, else Protective Ward (`shake_off`).
    6. **Rage Spell** (+15 % attack, slower heals; `rage_step`): on alone or beside a Cleric that can heal, off (CM_REMOVE_ALTERED_STATE) as the group's only
       healer. A change after 60 s; cast between fights, from 50 % mana on. Binding Word at any monster is fine (decided 2026-12-31).
    Live (2026-12-31, logs/aion-bots-20261231-022400.log, 32 min): 497 mantras, none refused; +1 m/s; fights 12.5 s instead of 14.4 (median).
    Live checks: `mantra` lines (on, off, situation, role) with few `mantra refused`; walking speed +1 m/s; fight length, deaths and mana of 405, 501, 513, 525, 543, 549,
    570, 571 against logs/aion-bots-20261231-004627.log; `another Chanter in the group`. Open: Swiftwing still goes out on the ground; Binding Word may be
    on cooldown when it is needed, fights use it too.
73. **Searches for a way no longer hold up the other bots** (`bot/search.rs`). Built, NOT live-tested. logs/aion-bots-20261231-040604.log, 22:06 to 22:09 UTC: some 20 bots, shut in under
    the hall of 1141 after its siege, looked for ways to one goal after the other (0.8 s each, most of it for take-off and landing points); for a minute few others
    got a turn, nor did the status API.
    1. **Shut places** (`Shut`): no flight leaves, nor a teleport, walk (100 m), leap or glide: true for any goal, so the bots of a race there don't search again for 60 s.
    2. **Every goal's failed searches** are remembered for 60 s (`InVain`), each of the searches by itself. Gates or shields changed (`sky_key`): both forgotten.
    3. **Shut in for 30 s** (`SHUT_IN_FOR`): Return or Escape. Not on a siege, nor behind a player, nor once out after all (`still_shut_in`).
    4. **A few search at once** (`Turn`, `searching`): half as many as there are workers (`SEARCH_THREADS`), each on a thread of its own (`block_in_place`). The others
       wait in a queue, idle and without a thread: about 20 threads in all with 8 workers, for 10 bots or 1,000. Every 5 s, and when its turn comes, a waiting bot asks
       for its way again; until then `on_the_way` is true (`waits_for_turn`: neither a try nor a success). Hit, it fights back at once and gives up its place.
       The status API has its own thread.
    Live checks, after a siege of 1141: `threads, however many bots there are`; `no way out of here by foot, leap or flight`, then `casting` Return within a minute; few `a slow turn` and `a long search`, `our turn to search` (`waited_ms`); no
    `the threads are too busy`; `make watch` without errors.
    Open: right after a landing `air_hop` forgets that no flight leaves (`nowhere`) before `note_shut` asks: that place is found shut with a later goal only.
    A turn that comes while a bot heals or buffs is lost, it queues again at the end; a wait of 20 s uses up
    most of the time a group meeting gives its members to get nearer.
    Searches outside `move_to` still run on the workers, some with a lock held (`APPROACHES`, `WAITING`, artifact `DRAWS`): `a slow turn` will show whether they matter.
    Long flight searches that do lead somewhere take up to 3 s in Reshanta (`MAX_FLIGHTS`). Cheaper take-off points: 74.
74. **Cheaper take-off and landing points** (`fly_points`). Not built: first see in a live run how long bots wait for their turn (`our turn to search`, `waited_ms`).
    Why: threads no longer grow with the bots, but the queue can. A failed search takes about 0.8 s, so with 100 bots waiting and 4 at once the last one waits 20 s. In the
    room under 1141 two calls of `fly_points` took 0.75 s of it, the search for flights 25 ms.
    Cause: for about 150 points round a place (rings up to 190 m) it snaps to the navmesh every 12 m of height, from 60 m under the lower end of the trip to the upper end. In
    Reshanta that can be over 100 heights a point, nearly all of them empty air, and it is done twice a goal (`take_off_point`, `landing_point`).
    1. **Ask once a point**: a query in `aion-nav` that gives all ground at (x, y) between two heights, from the polygons of the tile there, instead of a snap a height. Then the
       fly area check (`can_fly_at`) as now.
    2. **Keep the points** found round a place for all bots, by map and place (say a 10 m grid) with all its heights: they depend on the map alone. The heights of the trip, the
       reach and the order (nearest first) are applied to what is kept. Limit how many places are kept.
    3. **Check**: a test over places in Reshanta and a map with fly zones compares old and new points, so that none gets lost (new ones between the 12 m steps are fine),
       and prints the times. `a_flight_to_the_roof_in_morheim` and `nothing_leads_out_of_the_room_under_1141` still pass.
75. **Sieges of the other fortresses** (`bot/siege.rs`, `aion-data/src/siege.rs`). Built, NOT live-tested: Roah 1211 and Asteria 1251 (level 50), Krotan 1221, Kysis 1231 and Miren 1241
    (65) in the upper Abyss; Divine 1011 (65) since 76; Inggison's 2011 and 2021 for Elyos, Gelkmaros's 3011 and 3021 for Asmodians (65).
    1. **Who joins** (`joins_from`; the user): from 7 levels below the boss, so 43 and 58; the lower three from 30. The server takes 10 % off a player's damage per level the target is
       above them but for the first two, all of it from 12. A group member's siege too.
    2. **Which one** (`siege_ready`, `most_can`, `worth_it`): every bot says every 20 s what it could join (level, and a way to that map). 45 s after the first, the race settles on
       the hardest one that at least half of those who can join any can join; of level 65 only with 24 bots (a guess).
    3. **Ways in** (`entrances`): a gate with a way to the boss, not behind another one. Gates that aren't `DOOR` (`more_gates`: inner ones of 1221) are broken where they stand
       in the way. Guards without an `abyss_type` (1221, 1231, 1241) count as guards.
    4. **Shield** (`SHIELD_DOWN`): down once the generator fell. In Inggison and Gelkmaros the boss is behind it. At 2011 the way to the generator goes round its edge (`round_shield`).
    5. **Towers** (`TOWERS`): the boss there can't be hurt until both are gone. A few hold it, the others take the towers, one after the other.
    6. **Long fights**: a gate (24 million HP at level 65) isn't given up when it loses nothing for a minute, nor counts as `no target for 20 min`.
    7. **From the capital** (`from_the_capital_to_the_fortresses`): a flight to the land, then a walk. `Goal::Siege` takes one where flying isn't allowed everywhere.
    Live checks: `siege: our race goes for this fortress` once per race, and which; `at the gate` with `force`; minutes until `a gate is open`; `the shield of the fortress` `down=true`;
    `attacking` with `role=Tower`, then the boss losing HP; deaths by guards of level 65 (`hp_each` is a guess).
    Off for now (`NOT_FOR_US`, `gets_to`):
    - **Kaldor 7011**: holes in the navmesh on the way from both settlements (near 576,1101 to 598,1127 and near 1068,1030), perhaps bridges the builder missed.
    - **The other race's land**: in Silentera Canyon no walk leads from the entrance to the exits; glides of 24 and 60 m would (`GLIDE_LIMITS` is 45 wide, 16 down).
    Open:
    - **Kisks once the siege is on**: kisk ground is 250 to 540 m from the gates of 1221, 1231 and 1241, `LATE_REACH` is 80 m. So only those placed before the start.
    - **Kisk merchants** in Inggison and Gelkmaros: not checked live; bought on the way there where one stands.
    - **With a player leading** (`siege_with_leader`) only the map is compared: with several sieges in Reshanta a bot may be at another one than its player.
    - The boss's skill 18009 does 100,000 damage to one target: who holds it will die.

76. **Wings, wind serums and the Divine Fortress.** Built, NOT live-tested.
    1. **Wings** (`gear.rs`; the user): the most flight time wins, nothing else counts; never skins, never changed in the air. Most get theirs from missions: +50 s from 14047 (Elyos, level 35)
       and 24046 (Asmodians, 33); 14031 and 24031 give +30 s. Bought only with what other gear leaves of the budget (the user: quest wings are good enough, no saving up).
    2. **Wind serums** (`consumables.rs` `serum_step`): up to 3 from level 30, the strongest from the broker, else the shop's (12 s). Flights over Reshanta are planned without them first, then with
       one of each kind (normal and Divine: two cooldowns). Drunk in the air when the flight time left isn't enough for the way ahead or down, once all of it fits. One that gives nothing in 4 s:
       not counted on for 10 minutes. On other maps they aren't planned with, only drunk when short.
    3. **Into the core** (`core_ways`, `plan_flights`): the hole at the top is full of rock but for three shafts (`CORE_SHAFTS`). First to a rock at the hole, then one flight of up to 785 m (`CORE_FLIGHT`):
       72 s at 12.4 m/s, 96 s at 9. From both races' landings 3 flights, 9 to 13 minutes. Out again the same way.
    4. **Who goes to 1011** (`flies_into_core`): bots with that flight time, serums included; then the rules for level 65 (58 or higher, 24 of them).
    Live checks: `putting on wings with more flight time` and a higher `max_fp` after it; `drinking a wind serum`, then `the wind serum gave flight time` (not `did nothing`); `only with wind serums`;
    nobody dying at the shell on the way to 1011 (near 2140,1925,2900).
    Open: a bot that has never flown counts with 9 m/s, so it may think 1011 too far until its first flight.

77. **Level 45-48 quests.** Built, NOT live-tested. logs/aion-bots-20261231-180709.log (2 h): the 14 bots at 45-48 handed in 3 quests, the 55 at 35-39 handed in 135.
    1. **A bot that takes a flight transport** is followed to its landing, as a player was already (`guide_took_flight`, `coord::Ride`; it says so itself, so it need not be in sight).
       117 of 126 "stuck on a small piece of navmesh" were bots looking for a path to their driver in mid-air. Someone off the navmesh no longer counts for being stuck (`says_where_we_stand`).
    2. **Elite guards only as a group** (the user). The ways to 14054 and to 2671, 2635, 2674 and 2676 pass two elites (6.8 to 7.6). The driver calls everybody to a quiet place 40 m before them
       (`gather_for_guards`, `Coordinator::call_guards_meeting`) and waits up to 15 min for all who can come, at 85 % HP; the limits want 2 others at least (HP counts: 6.8 is 5.1 at 5,700 HP).
       From 120 m before to 120 m past them it stops when one is behind, down or hurt (`guards_tick`). No more daring elites alone. Assisting and sharing quests were there already.
       Too few in the party: the quest goes on the board (`party_goal`), and all quests behind the same guards wait together (`hold_behind_guards`) until enough are near.
    3. **Spots without a way** (`NoWays`): no path, leap or flight, from two places 200 m apart on the main ground: left out until the next start, for all bots of the race. 3038's NPC stands in a
       crater whose walls are too steep for the navmesh (48 degrees at the least; 45 is the limit). Whether the retail client gets up there wasn't checked.
    4. `run_report.py`: quests picked, accepted and handed in by level.
    Live checks: `elite guards on the way: gathering before them`, then `the meeting is over met=true` and no deaths there; 14054 moving on, 2671 accepted; few `stuck on a small piece of navmesh`;
    `left out until the next start` only for 3038 and the like; `quests by level` at 45+; 24052, 14024 and 24014 (reset by the user) moving on.
    Open:
    - Two small parties that want the same guards don't merge; only single bots join one.
    - Three bots against two elites at once is the least the limits allow: raise `need` if they die there.
    - Time: at 45+ following, resting and fights on the way take most of it, quests of their own 3 to 9 %.
78. **Old quests leave the log** (the user). Built, NOT live-tested. logs/aion-bots-20261231-180709.log (2 h): at least 53 of 107 logs at 37 or more of 40, 49 of them at level 35-39; 440 quests
    given up, 339 of them less than 5 levels below the bot, 173 taken from a share in the same run: one out, the next share in.
    1. **Never given up** (`Brain::keeps`, `note_kept`): missions, Ascension, the Abyss entry quests; what those, any quest of our level or higher, or a quest that opens a way (1636) needs first, all
       the way back (`requires`, `pre_quests`, `acquired`); what leads to gear while under-geared; hand-ins.
    2. **10 levels below us or more** (`LOG_OLD`): given up however empty the log is, coin quests and those that don't count for the limit too. Not work orders, faction dailies or events.
       5 to 9 below: from 30 in the log on, as before. Ones that get nowhere: at 38. Any other: only at 39, or when the server says the log is full.
    3. **Shared quests** only into a log of fewer than 30, but for what something needs and what the group's driver is at (`Coordinator::driven_quest`): those up to 38.
    4. **Quests from items** (`Brain::quest_from_item`, `item_quest_step`): an item in the bag that starts a quest is used when we would pick the quest up from an NPC too. 156 quests start that way;
       none leads to a mission, an Abyss entry quest or a way, so they are given up like any other. Nobody goes out to farm the items. Live check: `taking a quest from an item`, then `quest update`.
    Tested on the server's data for both races, levels 25 to 65, with every quest in the log (`nothing_ahead_loses_its_way`).
    Live checks: `quests in the log` (once per bot: `far_below`, `kept`), `giving a quest up to make room` with its `why`; `logs` and `given up` in `run_report.py`: few with "the log is full".
79. **Sanctum's upper hall** (the user). Built, NOT live-tested. `NO_WAY_TO` left out the quests of seven NPCs there, from ten hours before the bots could ride lifts (66); it is gone.
    1. Back for Elyos: 3933 and 3934 (level 45, 5.4M XP each), 3058 and 30264 from their items, 1460, the preceptors' quests 3922-3925, 3928, 3929, 19074, 19075 (level 31).
    2. **Bought at a step** (`QuestTemplate::step_buys`): 3933 and 3934 take an Oath Stone, 4937 and 4938 a Pure Holy Water, which only their Java handlers name; merchants sell both (base price 3.4M
       kinah). Bought at that step; the quest is only taken when it costs at most a quarter of our kinah. Asmodians had got stuck at 4937's.
    3. Left out in `NOT_YET`: 3910, 3912, 3926, 3927 and their twins 4931, 4933, 4926, 4927 (casts of a skill nobody has, on the dead, or on an enemy). 3935 wants ten medals from nowhere we know, and
       3938-3940 come after it.
    4. **First what we rode up for** (`lift_errand_step`, 2 min at most): 6 of 20 bots went straight down again for a work order, a meeting or the group's next quest.
    The time of a ride was in the estimates already: the height counts as a walk (36 s for 28).
    Live checks: `taking a lift`, then talks with 203701 and 203704-203707; 3933 accepted and handed in; 4937 past step 6; hardly any ride down within 5 s.
80. **Spiritmasters wake no others** (the user). Built, NOT live-tested. logs/aion-bots-20261231-212546.log: 17 % of Blade of Earth and 16 % of Sandblaster casts had a new monster on the bot within 8 s,
    most other attacks 0 to 9 %; Fear was part of the rotation (460 casts). Only for class 8 (`bot/crowd.rs`, `aion-client` `crowd.rs`); on a siege not against the
    fortress's own NPCs.
    1. **Area skills** only when nobody who isn't in the fight (on us, the group or a spirit) is within their reach + 2 m.
    2. **Fear, the Curses** at a monster: nobody within 60 m of it in the 60° it runs to, nor within 12 m of it or its way (`may_fear`); never one below 20 % HP; or overwhelmed (3 on us, or HP below 50 %), then first one we don't fight. With two or more in
       15 m Fear Shriek before that (never cast until now: `TARGETORME`).
    3. **A feared monster** is left alone, by the spirit too, while it or the way to it is within 12 m of others; another one on us or the group meanwhile.
    4. **Players** are feared first, and chased.
    5. Monsters that call friends of their tribe when hit: see 81.
    Live checks: `cast` lines have `unpulled` for area skills (always 0) and `why` and `on_us` for fears; Fear Shriek goes out; `fear on the one we fight` with `waits`; the 16-17 % down to the others'.
81. **What held back level 45-49** (the user). Built, NOT live-tested. logs/aion-bots-20270101-024410.log (12 h, 107 bots): 0.35 quests handed in per bot-hour at 45-49 against 1.13 at 35-39;
    Botuk (530) handed in 3, Botty (518) 2.
    1. **The daily sell limit** (`bags.rs`): the server buys 12,050,047 kinah a day from an account at level 41-55, until its midnight. Botuk, Botty, Bottt and Botut had sold 11.8 to 12.0M before this
       run began. 1094 of 1265 sales at 45+ freed nothing, and the next merchant was tried each time (Botut 3.4 h, Botty 3.2 h). Message 1400938 names what is left: only what fits is sold, no trip for
       fewer than 5 stacks, and room is made by throwing away until the reset, ordinary gear too. Potions are still bought within 100 m.
    2. **Hand-in NPCs** (`aion-data` `branch_end`, `encloses`): the REWARD branch was read past its end, so 109 Java quests had the wrong hand-in NPC or none (3035, 3076, 3081, 3091, 3095, ...).
    3. **3076** was called a GM's case when its giver was only out of reach for the moment (the stay on the leader's map): now it waits.
    4. **Friends called** (`aggro.rs` `friends_called`, `QuestData::helps`): 547 of the 996 extra attackers of the ten best Elyos turned on them within 6 s of their first hit on another monster. They count for
       `too_many_at` (an elite for two, a boss for three). In a party from level 40, three or more at once are pulled like an elite: gathered, rested, a member for every two (`pulls.rs` `CROWD`).
    5. **Area skills** that would hit someone not in the fight: no class uses them now (80.1 was for Spiritmasters only).
    Looked at and left: 3094 (the walk is fine, sales and group errands broke it off until its 30 min were over); the dangerous ways of 14054, 2671, 2647 and 2649 (all 289 refusals with two companions or
    fewer). Open: backing off from a fight that gets too big; all 21 Adma runs given up ran into the 45 min, with two wipes at most (watch whether gathering makes them slower).
    Live checks: `the daily sell limit` with `left`, once or twice a day per bot, and hardly any `sale over sold=false`; 3076 handed in to 798155; `a tough monster: waiting for the party` in Adma, attackers per death
    down (168 of 213 deaths had two or more, 111 three or more); `cast` lines with `unpulled` 0 for area skills.
82. **From the review of 81.** Built, NOT live-tested.
    1. **Selling** (`bags.rs`): one more offer per sale after the limit's message, not one a second without end (only where a server pays more than `SELL_PERCENT`); a sale refused for another reason
       counts as failed and its worth is still left of the limit; at the limit gear is thrown away before rare stacks and those the broker takes; no potion trips while we lack the fare off a map.
    2. **Pulls** (`pulls.rs`): who comes along is counted from where we fight from (`come_along`), not from the target, and loose neighbours out of range don't count; no wait for a crowd without a
       member on our map; a friend hurt by a stranger doesn't start the fight; the key is the pack's without the friends, and a crowd left be is left be under all its keys.
    3. **Quests past their last step** wait only for an NPC that stands somewhere we can get to, else they are shelved for a GM again.
    4. **Cones and lanes** (`aion-client` `crowd.rs`): only who stands in them counts, not everyone around us.
    Open: after a sale for the fare off a map, half of the kinah above 1,000 still goes on potions (`restock`), as before 81.
    Live checks: `selling what still fits in the daily limit` at most once per `selling`; no `a tough monster: waiting` with `expected: 0` for ordinary monsters; `quest stuck past its last step` not for 3076.
83. **Taunts that go out** (the user). Built, NOT live-tested. logs/aion-bots-20270101-024410.log (12 h, 107 bots): not one Taunt, Incite Rage or Provoking Roar, and none of the skills that lower
    hate: `SkillBook` only knew attacks (subtype ATTACK, DEBUFF), and these have subtype NONE or BUFF or start from the caster.
    1. **Tanks in a party** (`bot/hate.rs`, `SkillBook::hate_choice`) taunt their elite, boss or siege guard while it isn't on them, and any monster on a member who isn't a tank: tough ones first, then
       those on healers, then by HP. The nearest tank of our bots does it. Provoking Roar for two or more within 8 m; Incite Rage only for a tough one on somebody else. No second taunt at the same monster
       within 3 s.
    2. **The others in a party** lower the hate of what is on them with a tank of the party within 30 m: tough ones always, ordinary ones below 60 % HP.
    3. **Never** without a party, nor at players and their spirits; no Roar with an enemy player in reach, or with a monster in it that isn't in the fight. Attacks that raise hate too (Empyrean Chastisement,
       Ripclaw Strike) go out as before.
    Open: no stigma slot is filled for Incite Rage or Stability (`would_use`), so they only go out if worn already; Gunslingers' Memory Manipulation wants two pistols, which the skill book can't tell (never
    cast); healers below 40 % mana at a tough foe don't shed (they only heal then); hate toggles (Defense Preparation, Mounting Frustration), Aethertechs as tanks, Emnity Swap.
    Live checks: `taunt` and `shed` lines (`was_on`, `turned`, `after_ms`), most of them `turned=true`; none from bots without a party; healers' deaths in groups down.
84. **The right weapons and armour for each class** (the user). Built, NOT live-tested. Two one-handers counted as the sum of both, so a Gladiator's two daggers beat any greatsword; Chanters were scored as
    casters, Gunslingers and Aethertechs as fighters.
    1. **One table** (`aion-data` `loadout.rs`): first choice, stand-ins and armour kind per class. Gladiators a greatsword or polearm (then swords and maces, daggers only with nothing else), Templars
       sword or mace with a shield (then a greatsword), Assassins two daggers, Rangers a bow, Clerics only mace and shield, Chanters only a staff (the mace until they have one), Gunslingers two pistols,
       Aethertechs the cipher-blade, Songweavers the harp, Sorcerers and Spiritmasters orb or spellbook by score.
    2. **Whole sets** (`bot/hands.rs`) out of all we own, worn or not. A stand-in wins only when ten levels newer than the first choice; never for Gladiators, Rangers, Clerics, Chanters, Aethertechs and
       Songweavers. Parts of a first choice are kept and bought until it is complete; stand-ins are worn and taken as rewards, never bought.
    3. **Armour**: the class's own kind before a lighter one, until the piece is ten levels behind ours.
    4. **Scores**: damage per hit and per second, with the mastery's percent; magical or physical as the server has it, for buff scrolls too. Gunslingers and Aethertechs now drink mana potions like the other
       magical classes; Chanters still do.
    5. **Shield and two-weapon skills** (`<lefthandweapon>`) are cast, when the off-hand holds what they need: ten of the Templars', 36 of the Gunslingers' (Memory Manipulation of 83 too).
    Open: a Templar with a greatsword or a Gladiator with daggers counts as under-geared from level 20, so it does gear quests first. An off-hand weapon we no longer want stays until something else goes there.
    Live checks: `equipping` lines settle within a minute of the start and don't alternate; no daggers on Gladiators who own a two-hander, no staff on Clerics; Shield Bash, Shield Counter and the two-pistol skills
    in `cast` lines, without refusals; `broker search` with `behind` finds greatswords, staves and shields.
85. **The rest of each class's skills** (the user). Built, NOT live-tested. About a third of what each class learns never went out: skills around ourselves, toggles, resurrections, cleansing, charged skills,
    servants, traps, leaps, hides. Each has a `Kind` now (`aion-client` `combat/kinds.rs`), its rules in `combat/<kind>.rs` and `bot/<kind>.rs`; what goes first is in `bot/special.rs`. The numbers
    (HP, mana, how many foes) are estimates, to be set by a run.
    1. **What was there, better** (`combat/purpose.rs`): animation times for two pistols and two weapons; chain steps that repeat (`selfcount`) or need the one before twice (`precount`); Assassins burst at
       5 runes, at 3 when nothing adds more or the target is dying; Robust Blow before Rage; Ignite Aether with two of our effects on the target; buffs only when they serve (hurt, hit, flying, a
       player, a tough one); divine power is saved for a skill of 4,000 that is nearly ready. The Lava and Tempest Spirit only with their 2,000. Attack stigmas count by damage, not all the same.
    2. **Toggles**: Slaughter, for a Gladiator that tanks Defense Preparation; Breath of Nature and Sharpen Arrows; Stable Stance in fights; Kinetic Battery when hit, Kinetic Bulwark below 75 % HP or at a tough
       one, Stability Thrusters in long fights (mana from 40 %, off at 25 %); Benevolence and Exultation in a party, Sacrificial Power and Impassion alone; Sprinting, Mobility Thrusters and Power
       Sprint on long walks. One at a time (two for Rangers and Aethertechs, the mech counted), mantras apart.
    3. **Mana and cooldowns**: Gain Mana and Spirit Absorption below 60 %, Recharge and Power Flux below 30 %; Exchange Vitality and Reverse Condition below 25 % HP; Reload and Autoload when Gunshot has over
       5 s left.
    4. **Around ourselves**, never with a bystander, a held monster or (outside PvP) a player in reach: Absorbing Fury, Pressure Wave, Roiling Hack, Seismic Billow, Severe Precision Cut, Whirling Advance, Chilling
       Wave, Riplash on cooldown; Piercing Rupture, Earthquake Wave, Exhausting and Revival Wave, Punishing Wave, Winter Binding, Illusion Storm, Blinding Burst, Requiem for two or when hurt; Meteorite,
       Tremor, Annihilation Barrage for three, Wrathful Wave for four; Howl and Battle Call only for a tank in a party.
    5. **On the ground**: Flaming Meteor, Ice Sheet, Mounting Explosion where two will stand, or a tough one that stands still. Aether's Hold, Aether Flame, then Magic Fist.
    6. **Traps** when the target is or soon will be within 5 m, two at most: Blazing, Poisoning, Sandstorm, Spike Bite, Skybound, then the rest. Nimble Fingers with two ready.
    7. **The dead are raised** by Clerics, Chanters and Songweavers (Loci for two or more): nothing on us, nobody below 50 % HP; healers first, then tanks; one raiser each; a walk of 30 m at most. A dead bot
       waits up to 60 s while somebody is on the way. Hand of Reincarnation on tank, healer, others; who has it rises once the monsters are gone.
    8. **Cleansing**: disease, silence, sleep, root on someone who has to move, heavy damage over time; three casts at an effect, then it stays.
    9. **Protecting**: Panoply below 60 % HP, Bodyguard for a healer, Prayer of Victory as a boss or siege fight begins, Noble Grace with two hurt. Acquittal and Brilliant Protection with three below 50 %.
    10. **Charged skills** (empty CM 234): held to the step we want, let go at the second once hit, or when the target is dying or leaves. Kinetic Slam, Ravager Cannon, Steel Storm, Aether Recharge, Particle
       Whip, Fiery Descant, Dragon Song, Harpist's Pod, Fiery Requiem; heals: Flash of Healing, Healing Splendor, Soothing Hymn.
    11. **Servants and spirits**: Holy Servant and Noble Energy at what lives 8 s more, Healing Servant in big fights; Wrath Position, Wall of Protection, Preserve (shields us), Bodyguard, Absorb Wounds, Burn-to-Ashes, Pique;
       Summoning Alacrity when the spirit dies in a fight.
    12. **Getting away**: casters leap off melee below 60 % HP or rooted, all leap from players and out of areas they can't run from; only onto walkable ground that wakes nobody (`lands_well`). Charge only after one
       that runs or shoots, or to flee (it was an ordinary buff: 2,500 casts each for Gladiators and Templars). Heal Wings and Fuel Reserves below half the flight time.
    13. **Stealth**: an Assassin or Ranger alone hides past what `safe_way` would refuse, when the hide lasts long enough. Shadow Illusion and Night Haze out of a lost fight.
    Left out: cannon skills, linked stigmas, Kamikaze, Summon Rift, Sonicportation, Cloaking Word, Trap of Clairvoyance, Stubborn Spirit and Barricade of Steel (any cast ends them), Mounting Frustration, Half-Stop,
    Emnity Swap. Open: single raises of a body among idle monsters; errands don't hide; on a siege areas have no crowd check; `walk_off` breaks a charge off instead of letting it go.
    Live checks: `cast` lines with `kind` for every kind, `cast refused` no more frequent than before, per skill; `let the charge go`, hardly any `again=true`; `offered a resurrection` then `resurrected where we
    died`; `rising where we fell`; `toggle off` not within seconds of the cast; `leapt` with `metres` over 5, no `took us nowhere`; `past them: out of hiding` more often than `no longer hidden`;
    `unpulled` 0 for `kind=Some(Around)`; no second death right after rising.
