# Build, test and run the bots against the Beyond Aion server.
# `make help` lists the recipes. The defaults below are meant to be right as they are; override any of
# them on the command line, e.g. `make run BOTS=400-402 DURATION=600`.
# Run one bot process at a time. RUST_LOG=info,aion_client=trace logs every packet.

-include local.mk

# the server's data (quests, NPCs, geodata), read from this machine's disk: keep the aion-server submodule on
# the commit the live server was built from
SERVER_DATA ?= $(CURDIR)/aion-server/game-server/data
STATIC_DATA ?= $(SERVER_DATA)/static_data
# the login server; your own goes in local.mk (not in git): LOGIN = <address>:2106
LOGIN       ?= 127.0.0.1:2106
NAV         ?= nav

# bot accounts (`bot<index:04>`), e.g. 400-405,500,501
# By default we run 10 bots.
BOTS        ?= 0-9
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
# how many bots search for a difficult way at the same time (--search-threads), each on a thread
# besides those; the others wait in a queue, without a thread. Empty = half of THREADS;
# more = shorter waits, but more CPU use
SEARCH_THREADS ?=
# the status API for `make watch` (aion-botctl): plain HTTP, read-only, keep it on this machine;
# empty = off
API         ?= 127.0.0.1:7878
# ms between updates in `make watch`
WATCH_EVERY_MS ?= 1000
# pictures of the maps for its World tab (`make maps` makes them from maps/images)
MAPS        ?= maps
# 0: `make maps` only uses the pictures already there
DOWNLOAD    ?= 1
# testing: what the first bot does at once, one or more of recruit, bind, sell, broker, escape, siege,
# train, craft, instance, elite (`make run FIRST=siege`; `aion-bot --help` on --<name>-first)
FIRST       ?=
# any other aion-bot flags
EXTRA       ?=
# `make nav`: only the navmeshes of these maps, built again (MAP=210010000 or MAP="210010000 220010000")
MAP         ?=
# `make nav REBUILD=1`: every navmesh again, not only the missing ones
REBUILD     ?= 0
# `make audit LEVEL=20`: experience estimates at this level, not quest coverage
LEVEL       ?=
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
FIRST_FLAGS := $(patsubst %,--%-first,$(FIRST))
API_FLAG := $(if $(API),--api $(API),)
SEARCH_FLAG := $(if $(SEARCH_THREADS),--search-threads $(SEARCH_THREADS),)
BOT = ./target/release/aion-bot
BOTCTL = ./target/release/aion-botctl
export AION_STATIC_DATA = $(STATIC_DATA)
export AION_GEO = $(SERVER_DATA)/geo

.PHONY: help build test run watch nav maps audit clean-logs clean

help:
	@echo "make build       release build of the bot and the viewer"
	@echo "make test        unit tests and the checks against the server data"
	@echo "make run         run the bots, log to logs/ (FIRST=siege etc.: a test for the first bot)"
	@echo "make watch       TUI live view of a running 'make run', in a second terminal (crates/aion-botctl/README.md)"
	@echo "make nav         what the bots need to find their way: missing navmeshes (all: ~20 min, 1.3 GB), doors, fortress shields"
	@echo "make maps        map pictures for the viewer's World tab, missing images downloaded (DOWNLOAD=0: not)"
	@echo "make audit       quest coverage per race; LEVEL=20: what quests and hunting spots give per hour at that level"
	@echo "make clean-logs  delete logs/"
	@echo "make clean       cleans up build directory."

build:
	cargo build --release -p aion-bot -p aion-botctl

test:
	cargo test --release --workspace

run: build
	@mkdir -p $(LOG_DIR)
	RUST_LOG=$(RUST_LOG) TOKIO_WORKER_THREADS=$(THREADS) prlimit --as=$(AS_LIMIT) $(BOT) --login $(LOGIN) --bots $(BOTS) \
		--behavior $(BEHAVIOR) --quests $(QUESTS) --nav $(NAV) --data $(STATIC_DATA) \
		--duration $(DURATION) --max-rss-mb $(MAX_RSS_MB) $(SEARCH_FLAG) --stagger-ms $(STAGGER_MS) \
		--broker-price-factor $(BROKER_PRICE_FACTOR) --broker-relist-hours $(BROKER_RELIST_HOURS) --broker-relist-percent $(BROKER_RELIST_PERCENT) $(CHAT_FLAG) $(PROFESSION_FLAGS) $(INSTANCE_FLAG) $(PVP_FLAG) $(API_FLAG) --player-loot $(PLAYER_LOOT) $(FIRST_FLAGS) $(EXTRA) 2>&1 | tee "$(LOG_DIR)/$(LOG)"

watch:
	cargo build --release -p aion-botctl
	$(BOTCTL) --api $(API) --every-ms $(WATCH_EVERY_MS) --maps $(MAPS)

nav:
	cargo run --release -p aion-nav --bin aion-nav-build -- --geo $(SERVER_DATA)/geo --out $(NAV) $(addprefix --map ,$(MAP)) $(if $(filter 1,$(REBUILD)),--rebuild)

maps:
	cargo run --release -p aion-botctl --bin aion-map-images -- --images $(MAPS)/images --out $(MAPS) $(if $(filter 0,$(DOWNLOAD)),--no-download)

audit: build
	$(BOT) $(if $(LEVEL),--audit-xp --level $(LEVEL),--audit-quests --nav $(NAV)) --data $(STATIC_DATA)

clean-logs:
	rm -rf "$(LOG_DIR)"

clean:
	cargo clean
