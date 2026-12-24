# Build, test and run the bots against the Beyond Aion server.
# Override any variable on the command line, e.g. `make run BOTS=400-402 DURATION=600`.

CARGO       ?= $(HOME)/.cargo/bin/cargo
# the deployed server's data if it is on this machine (it matches what the bots play on), else the
# aion-server submodule's
SERVER_DATA ?= $(firstword $(wildcard $(HOME)/aion_servers/game-server/data) $(CURDIR)/aion-server/game-server/data)
STATIC_DATA ?= $(SERVER_DATA)/static_data
LOGIN       ?= 127.0.0.1:2106
NAV         ?= nav

# bot accounts (`bot<index:04>`), e.g. 400-405,500,501
BOTS        ?= 400-405,500,501,502-580
BEHAVIOR    ?= quest
# campaign-first, or fastest: whatever gives the most experience per hour (quests by reward
# and time, hunting spots; the campaign stays in order)
QUESTS      ?= fastest
# seconds; 0 = until Ctrl-C
DURATION    ?= 0
# ms between bot logins: the game server warns above 30 connections a minute from one IP
# (network.properties flood.long.warn) and refuses above 60, so stay over 2000
STAGGER_MS  ?= 2100
# broker listings of items nobody else lists: the merchant price times this
BROKER_PRICE_FACTOR ?= 0.5
# hours a broker listing stays up before the bot takes it back and lists it again at
# BROKER_RELIST_PERCENT of its price (0 = never: until it sells or the server expires it, 8 days)
BROKER_RELIST_HOURS ?= 0
BROKER_RELIST_PERCENT ?= 75
# bot small talk (--chat): 1 on, 0 off
CHAT        ?= 1
# gathering and crafting, each 1 on, 0 off: essencetapping along the way (--gather), learning
# aethertapping and gathering aether in the air (--aethertap), a craft with its quests and work
# orders (--craft)
GATHER      ?= 1
AETHERTAP   ?= 1
CRAFT       ?= 1
# group instances and [Group] quests, 1 on, 0 off: bots get a party of three or more together
# for them, gather at the instance's door and go in together (--instances / --no-instances).
# Bots in a party a player leads follow the player into instances either way.
INSTANCES   ?= 1
# loot rolls in a party a player leads (--player-loot): pass (players get every rolled item),
# wanted (bots roll on what they would use themselves), roll (on everything, as among bots)
PLAYER_LOOT ?= pass
# PvP against players of the other race (--pvp): off (or 0: never fight players, run from one who
# attacks and cast Return once clear), defend (or 1: fight those who attack a bot or its group when
# the odds are good, run when not), pvp (attack the ones in sight too), mixed (each bot defend or
# pvp, by its name; a party goes by its leader)
PVP         ?= 1
# async runtime worker threads (TOKIO_WORKER_THREADS); bots are tasks shared by all workers,
# and path queries run on them, so more threads than cores adds no CPU
THREADS     ?= $(shell nproc)
# the status API for `make watch` (aion-botctl): plain HTTP, read-only, keep it on this machine;
# empty = off
API         ?= 127.0.0.1:7878
# ms between updates in `make watch`
WATCH_EVERY_MS ?= 1000
# pictures of the maps for its World tab (`make maps` makes them from maps/images)
MAPS        ?= maps
# 0: `make maps` only uses the pictures already there
DOWNLOAD    ?= 1
EXTRA       ?=
RUST_LOG    ?= info,aion_bot=debug
# memory guards: the bot's own watchdog, and a hard address-space cap from the kernel
MAX_RSS_MB  ?= 3000
AS_LIMIT    ?= 12000000000
LOG         ?= aion-bots-$(shell date +%Y%m%d-%H%M%S).log

LOG_DIR := logs

# translate some of the options into flags
CHAT_FLAG := $(if $(filter 1,$(CHAT)),--chat,)
PROFESSION_FLAGS := $(if $(filter 1,$(GATHER)),--gather,) $(if $(filter 1,$(AETHERTAP)),--aethertap,) $(if $(filter 1,$(CRAFT)),--craft,)
INSTANCE_FLAG := $(if $(filter 1,$(INSTANCES)),--instances,--no-instances)
PVP_FLAG := --pvp $(if $(filter 1,$(PVP)),defend,$(if $(filter-out 0,$(PVP)),$(PVP),off))
API_FLAG := $(if $(API),--api $(API),)
BOT = ./target/release/aion-bot
BOTCTL = ./target/release/aion-botctl
export AION_STATIC_DATA = $(STATIC_DATA)
export AION_GEO = $(SERVER_DATA)/geo

.PHONY: maps doors shields help build test watch run run-group run-broker run-escape run-siege run-train run-craft run-instance run-elite audit audit-xp nav

help:
	@echo "make build      release build of the bot"
	@echo "make test       unit tests + server-data tests (AION_STATIC_DATA=$(STATIC_DATA))"
	@echo "make run        run BOTS=$(BOTS) for DURATION=$(DURATION) s, log to aion-bots-<time>.log (CHAT=0: no small talk)"
	@echo "make run-group  same, with --recruit-first (the first bot recruits a group at once)"
	@echo "make run-broker same, with --broker-first (the first bot goes to a broker at once, travelling to a map with one)"
	@echo "make run-escape same, with --escape-first (the first bot casts Return, or Escape, to its obelisk at once)"
	@echo "make run-siege  same, with --siege-first (the first bot and its group join any siege going on: //siege start <id>)"
	@echo "make run-train  same, with --train-first (the first bot goes to a master for a gathering skill or its craft at once)"
	@echo "make run-craft  same, with --craft-first (the first bot goes to its craft's master for work orders at once)"
	@echo "make run-elite    same, with --elite-first (the first bot recruits a group and takes it to the nearest ELITE of its level; the party's tank pulls)"
	@echo "make run-instance same, with --instance-first (the first bot gets a party for the nearest group instance of its level and leads it in)"
	@echo "make watch      live view of a running \`make run\` (aion-botctl on API=$(API)): bots, their stats, buffs, tasks, time spent; see crates/aion-botctl/README.md"
	@echo "make maps       the maps behind the bots in its World tab, from the images in $(MAPS)/images; downloads the missing ones (DOWNLOAD=0: doesn't)"
	@echo "make audit      per-race quest coverage report"
	@echo "make nav        build missing navmeshes into $(NAV)/ (all maps: ~20 min, 1.3 GB), and doors.txt"
	@echo "make doors      only $(NAV)/doors.txt: the boxes of every door in the geodata (a second; bots ignore doors without it)"
	@echo "make shields    only $(NAV)/shields.txt: the fortress shield meshes in the geodata (bots fly through shields without it)"
	@echo "Test flags for the first bot via EXTRA, e.g. EXTRA=--sell-first (sell now), --bind-first, --recruit-first, --broker-first, --escape-first, --siege-first, --train-first, --craft-first, --instance-first, --elite-first."
	@echo "Group instances and [Group] quests: INSTANCES=$(INSTANCES) (parties of 3+ bots; 0 turns it off, bots still follow a player who leads them into an instance)."
	@echo "Loot rolls in a player's party: PLAYER_LOOT=$(PLAYER_LOOT) (pass, wanted or roll)."
	@echo "PvP: PVP=$(PVP) (0 or off: never fight players, run from them; 1 or defend: fight attacking players of the other race when the odds are good; pvp: attack the ones in sight too; mixed: each bot defend or pvp, a party as its leader)."
	@echo "Gathering and crafting: GATHER=$(GATHER) (essencetapping along the way), AETHERTAP=$(AETHERTAP) (aether in the air), CRAFT=$(CRAFT) (a craft, its quests, work orders); 0 turns one off."
	@echo "Logins are STAGGER_MS=$(STAGGER_MS) ms apart; broker listings nobody undercuts: merchant price x BROKER_PRICE_FACTOR=$(BROKER_PRICE_FACTOR)."
	@echo "Runtime worker threads: THREADS=$(THREADS) (default: CPU cores)."
	@echo "Run one bot process at a time; RUST_LOG=info,aion_client=trace logs every packet."

build:
	$(CARGO) build --release -p aion-bot -p aion-botctl

test:
	$(CARGO) test --release --workspace

$(LOG_DIR):
	mkdir -p "$(LOG_DIR)"

clean-logs:
	rm -rf "$(LOG_DIR)"

run: build $(LOG_DIR)
	RUST_LOG=$(RUST_LOG) TOKIO_WORKER_THREADS=$(THREADS) prlimit --as=$(AS_LIMIT) $(BOT) --login $(LOGIN) --bots $(BOTS) \
		--behavior $(BEHAVIOR) --quests $(QUESTS) --nav $(NAV) --data $(STATIC_DATA) \
		--duration $(DURATION) --max-rss-mb $(MAX_RSS_MB) --stagger-ms $(STAGGER_MS) \
		--broker-price-factor $(BROKER_PRICE_FACTOR) --broker-relist-hours $(BROKER_RELIST_HOURS) --broker-relist-percent $(BROKER_RELIST_PERCENT) $(CHAT_FLAG) $(PROFESSION_FLAGS) $(INSTANCE_FLAG) $(PVP_FLAG) $(API_FLAG) --player-loot $(PLAYER_LOOT) $(EXTRA) 2>&1 | tee "$(LOG_DIR)/$(LOG)"

# the World tab's map pictures, from the images in $(MAPS)/images, the missing ones downloaded (crates/aion-botctl/README.md)
maps:
	$(CARGO) run --release -p aion-botctl --bin aion-map-images -- --images $(MAPS)/images --out $(MAPS) $(if $(filter 0,$(DOWNLOAD)),--no-download)

# in a second terminal while `make run` is going
watch:
	$(CARGO) build --release -p aion-botctl
	$(BOTCTL) --api $(API) --every-ms $(WATCH_EVERY_MS) --maps $(MAPS)

run-group:
	$(MAKE) run EXTRA="--recruit-first $(EXTRA)"

run-broker:
	$(MAKE) run EXTRA="--broker-first $(EXTRA)"

run-escape:
	$(MAKE) run EXTRA="--escape-first $(EXTRA)"

run-siege:
	$(MAKE) run EXTRA="--siege-first $(EXTRA)"

run-train:
	$(MAKE) run EXTRA="--train-first $(EXTRA)"

run-craft:
	$(MAKE) run EXTRA="--craft-first $(EXTRA)"

run-instance:
	$(MAKE) run EXTRA="--instance-first $(EXTRA)"

run-elite:
	$(MAKE) run EXTRA="--elite-first $(EXTRA)"

audit: build
	$(BOT) --audit-quests --nav $(NAV) --data $(STATIC_DATA)

# what `QUESTS=fastest` thinks quests and hunting spots give per hour: `make audit-xp LEVEL=20`
LEVEL ?= 10
audit-xp: build
	$(BOT) --audit-xp --level $(LEVEL) --data $(STATIC_DATA)

nav: doors shields
	$(CARGO) run --release -p aion-nav --bin aion-nav-build -- --geo $(SERVER_DATA)/geo --out $(NAV) --all --skip-existing

doors:
	$(CARGO) run --release -p aion-nav --bin aion-nav-build -- --geo $(SERVER_DATA)/geo --out $(NAV) --doors

shields:
	$(CARGO) run --release -p aion-nav --bin aion-nav-build -- --geo $(SERVER_DATA)/geo --out $(NAV) --shields
