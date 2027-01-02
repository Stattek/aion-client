//! Client packet builders. Each returns an unencrypted body (header + payload).

use super::client_packet;
use super::opcodes::cm;
use super::types::{Gender, Position, Race, StartClass};

/// CM_VERSION_CHECK: u16 207, u16 42 (NPC script interface), u32 ANSI code page, u32 OS major,
/// u32 OS minor, u8 lite flag. Retail on Windows 10 without a manifest reports 6.2.
pub fn version_check() -> Vec<u8> {
    let mut w = client_packet(cm::VERSION_CHECK);
    w.u16(207).u16(42).u32(1252).u32(6).u32(2).u8(1);
    w.into_inner()
}

/// CM_TIME_CHECK: u32 tick count in ms.
pub fn time_check(tick_ms: u32) -> Vec<u8> {
    let mut w = client_packet(cm::TIME_CHECK);
    w.u32(tick_ms);
    w.into_inner()
}

/// CM_L2AUTH_LOGIN_CHECK (`Login_SendL2AuthLoginCheck`): playOk2, playOk1, accountId, loginOk, u64 passport key.
pub fn l2auth_login_check(key: &crate::login::SessionKey) -> Vec<u8> {
    let mut w = client_packet(cm::L2AUTH_LOGIN_CHECK);
    w.u32(key.play_ok2).u32(key.play_ok1).u32(key.account_id).u32(key.login_ok).u64(0);
    w.into_inner()
}

/// CM_MAC_ADDRESS (`Send_CM_MAC_ADDRESS` 0x10333650): u8 flag, u16 hop count, u32 hops, wstr MAC
/// (`XX-XX-XX-XX-XX-XX`), wstr disk serial, u32 first local IP. Authenticates the session.
pub fn mac_address(hops: &[[u8; 4]], mac: &str, hdd_serial: &str, local_ip: [u8; 4]) -> Vec<u8> {
    let mut w = client_packet(cm::MAC_ADDRESS);
    w.u8(0).u16(hops.len() as u16);
    for hop in hops {
        w.bytes(hop);
    }
    w.str_z(mac).str_z(hdd_serial).bytes(&local_ip);
    w.into_inner()
}

/// CM_CHARACTER_LIST: u32 playOk2.
pub fn character_list(play_ok2: u32) -> Vec<u8> {
    let mut w = client_packet(cm::CHARACTER_LIST);
    w.u32(play_ok2);
    w.into_inner()
}

/// CM_CREATE_CHARACTER: u32 account id, wstr account name, name as a 26-char fixed string,
/// u32 gender, u32 race, u32 class, 76-byte appearance, u8 type (0 = create, 1 = open window).
pub fn create_character(
    account_id: u32,
    account_name: &str,
    name: &str,
    gender: Gender,
    race: Race,
    class: StartClass,
) -> Vec<u8> {
    let mut w = client_packet(cm::CREATE_CHARACTER);
    w.u32(account_id).str_z(account_name).str_fixed(name, 26);
    w.u32(gender as u32).u32(race as u32).u32(class as u32);
    // appearance (AbstractCharacterEditPacket.readAppearance): voice, skin, hair, eye, lip
    w.u32(0).u32(0x00c0_a0e0).u32(0x0020_2020).u32(0x0060_4020).u32(0x00a0_6060);
    // 50 slider bytes; index 6 is the constant 6 the client always sends
    let mut sliders = [0u8; 50];
    sliders[6] = 6;
    w.bytes(&sliders);
    w.u16(0).f32(1.0); // padding, height scale
    w.u8(0);
    w.into_inner()
}

/// CM_ENTER_WORLD: u32 character object id.
pub fn enter_world(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::ENTER_WORLD);
    w.u32(object_id);
    w.into_inner()
}

/// CM_LEVEL_READY: empty; sent once the map has loaded (`Level_OnLoadedSendReady`).
pub fn level_ready() -> Vec<u8> {
    client_packet(cm::LEVEL_READY).into_inner()
}

/// CM_PING: u16 (retail sends a global that starts at 0). Every 180 s.
pub fn ping(arg: u16) -> Vec<u8> {
    let mut w = client_packet(cm::PING);
    w.u16(arg);
    w.into_inner()
}

/// CM_PLAYER_LISTENER: empty. Every 300 s in the world.
pub fn player_listener() -> Vec<u8> {
    client_packet(cm::PLAYER_LISTENER).into_inner()
}

/// CM_MAY_QUIT: empty. Starts the server's 10 s quit countdown.
pub fn may_quit() -> Vec<u8> {
    client_packet(cm::MAY_QUIT).into_inner()
}

/// CM_QUIT: u8 stayConnected (1 = back to character selection).
pub fn quit(stay_connected: bool) -> Vec<u8> {
    let mut w = client_packet(cm::QUIT);
    w.u8(stay_connected as u8);
    w.into_inner()
}

/// CM_EQUIP_ITEM: u8 action (0 equip, 1 unequip, 2 switch weapon sets), u64 slot mask, u32 item.
/// The server picks the slot itself for weapons (main hand, or both hands for two-handed).
pub fn equip_item(object_id: u32, slot_mask: u64) -> Vec<u8> {
    let mut w = client_packet(cm::EQUIP_ITEM);
    w.u8(0).u64(slot_mask).u32(object_id);
    w.into_inner()
}

/// CM_EQUIP_ITEM action 1: take an item off (it goes back to the cube; a stigma's skills go).
pub fn unequip_item(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::EQUIP_ITEM);
    w.u8(1).u64(0).u32(object_id);
    w.into_inner()
}

/// CM_SELECT_DECOMPOSABLE: u64 bundle object id, u8 row index of SM_SHOW_DECOMPOSABLE. Picks
/// the item of a selectable bundle (opened with CM_USE_ITEM).
pub fn select_decomposable(object_id: u32, index: u8) -> Vec<u8> {
    let mut w = client_packet(cm::SELECT_DECOMPOSABLE);
    w.u64(object_id as u64).u8(index);
    w.into_inner()
}

/// CM_TUNE: u32 item, u32 tuning scroll (0: identify an unidentified item, a free 5 s use the
/// server cancels on movement; unidentified equipment can't be equipped).
pub fn identify_item(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::TUNE);
    w.u32(object_id).u32(0);
    w.into_inner()
}

/// CM_INVITE_TO_GROUP: u8 type (0 group), name.
pub fn invite_to_group(name: &str) -> Vec<u8> {
    let mut w = client_packet(cm::INVITE_TO_GROUP);
    w.u8(0).str_z(name);
    w.into_inner()
}

/// `ChatType` ids for CM_CHAT_MESSAGE_PUBLIC / SM_MESSAGE (server `model/ChatType.java`).
pub mod chat {
    /// Normal (white) chat: players in sight.
    pub const SAY: u8 = 0;
    /// Shout (orange): on this server the same range as SAY.
    pub const SHOUT: u8 = 3;
    pub const WHISPER: u8 = 4;
    /// Group chat (blue); the server drops it when we aren't in a group.
    pub const GROUP: u8 = 5;
    /// Alliance chat (aqua): what group chat is in an alliance.
    pub const ALLIANCE: u8 = 6;
}

/// CM_CHAT_MESSAGE_PUBLIC (builder 0x1033d790): u8 chat type, wstr message. Text starting with `//` or
/// `.` is taken as a command by the server.
pub fn chat_public(chat_type: u8, text: &str) -> Vec<u8> {
    let mut w = client_packet(cm::CHAT_MESSAGE_PUBLIC);
    w.u8(chat_type).str_z(text);
    w.into_inner()
}

/// CM_CHAT_MESSAGE_WHISPER (builder 0x1033d9a0): wstr target name, wstr message. The server refuses
/// it below `gameserver.chat.whisper.level` (10) and to the other race.
pub fn chat_whisper(name: &str, text: &str) -> Vec<u8> {
    let mut w = client_packet(cm::CHAT_MESSAGE_WHISPER);
    w.str_z(name).str_z(text);
    w.into_inner()
}

/// CM_QUESTION_RESPONSE: u32 question code, u8 answer (1 yes), u8 0, u16 0, u32 sender, u32 0, u16 0.
pub fn question_response(code: u32, yes: bool, sender_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::QUESTION_RESPONSE);
    w.u32(code).u8(yes as u8).u8(0).u16(0).u32(sender_id).u32(0).u16(0);
    w.into_inner()
}

/// CM_PLAYER_STATUS_INFO GROUP_REMOVE_MEMBER (6) on ourselves: leave the group.
pub fn leave_group(own_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::PLAYER_STATUS_INFO);
    w.u8(6).u32(own_id).u32(0).u32(0);
    w.into_inner()
}

/// Leaves our party: a group ([`leave_group`]), or an alliance (CM_PLAYER_STATUS_INFO
/// ALLIANCE_LEAVE, 14).
pub fn leave_party(own_id: u32, alliance: bool) -> Vec<u8> {
    if !alliance {
        return leave_group(own_id);
    }
    let mut w = client_packet(cm::PLAYER_STATUS_INFO);
    w.u8(14).u32(own_id).u32(0).u32(0);
    w.into_inner()
}

/// Hands the lead of our party to `member` (CM_PLAYER_STATUS_INFO GROUP_SET_LEADER, 3, or
/// ALLIANCE_SET_CAPTAIN, 17). The server ignores it from anyone but the leader.
pub fn set_leader(member: u32, alliance: bool) -> Vec<u8> {
    let mut w = client_packet(cm::PLAYER_STATUS_INFO);
    w.u8(if alliance { 17 } else { 3 }).u32(member).u32(0).u32(0);
    w.into_inner()
}

/// CM_FIND_GROUP (group finder board, own race). Group type 0 = group.
pub mod find_group {
    use super::{client_packet, cm};

    /// 0: list the recruitments (SM_FIND_GROUP 0).
    pub fn list_recruitments() -> Vec<u8> {
        let mut w = client_packet(cm::FIND_GROUP);
        w.u8(0);
        w.into_inner()
    }

    /// 2: post a recruitment (`id`: own object id while solo).
    pub fn recruit(id: u32, message: &str) -> Vec<u8> {
        let mut w = client_packet(cm::FIND_GROUP);
        w.u8(2).u32(id).str_z(message).u8(0);
        w.into_inner()
    }

    /// 1: take our recruitment down (solo: our object id; the server id byte is only echoed).
    pub fn remove_recruitment(id: u32) -> Vec<u8> {
        let mut w = client_packet(cm::FIND_GROUP);
        w.u8(1).u32(id).u8(1).u8(0).u8(0).u8(16);
        w.into_inner()
    }

    /// 4: list the players looking for a group (SM_FIND_GROUP 4).
    pub fn list_applications() -> Vec<u8> {
        let mut w = client_packet(cm::FIND_GROUP);
        w.u8(4);
        w.into_inner()
    }

    /// 5: take our application down.
    pub fn withdraw(id: u32) -> Vec<u8> {
        let mut w = client_packet(cm::FIND_GROUP);
        w.u8(5).u32(id);
        w.into_inner()
    }

    /// 6: post ourselves as looking for a group.
    pub fn apply(id: u32, message: &str, class_id: u8, level: u8) -> Vec<u8> {
        let mut w = client_packet(cm::FIND_GROUP);
        w.u8(6).u32(id).str_z(message).u8(0).u8(class_id).u8(level);
        w.into_inner()
    }
}

/// CM_OPEN_STATICDOOR: u32 door static id (client builder `0x10337710`, length 11). The server
/// opens it when we stand within 5 m of the door's mesh and hold its key, if it has one.
pub fn open_static_door(door_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::OPEN_STATICDOOR);
    w.u32(door_id);
    w.into_inner()
}

/// CM_INSTANCE_LEAVE: empty (the "leave instance" button; only some instance handlers act on it).
pub fn instance_leave() -> Vec<u8> {
    client_packet(cm::INSTANCE_LEAVE).into_inner()
}

/// CM_DISCONNECT: u8 (retail sends 0).
pub fn disconnect() -> Vec<u8> {
    let mut w = client_packet(cm::DISCONNECT);
    w.u8(0);
    w.into_inner()
}

/// Movement mask bits (server `MovementMask`).
pub mod move_type {
    /// Stop / turn in place.
    pub const STOP: u8 = 0x00;
    pub const GLIDE: u8 = 0x04;
    pub const FALL: u8 = 0x08;
    pub const VEHICLE: u8 = 0x10;
    pub const ABSOLUTE: u8 = 0x20;
    pub const MANUAL: u8 = 0x40;
    pub const POSITION: u8 = 0x80;
    /// Start moving towards a point (mouse click): followed by the target xyz.
    pub const START_TO_POINT: u8 = POSITION | MANUAL | ABSOLUTE;
    /// Start moving in a direction (keyboard): followed by the direction vector.
    pub const START_DIRECTION: u8 = POSITION | MANUAL;
    /// Position update while moving towards the point set by `START_TO_POINT`.
    pub const UPDATE_TO_POINT: u8 = POSITION | ABSOLUTE;
    /// In the air after jumping or walking off an edge (the server's `updateFalling`; a move
    /// without it ends the fall, `stopFalling`, with fall damage above 10 m). Also ends a glide.
    pub const FALL_UPDATE: u8 = POSITION | ABSOLUTE | FALL;
    /// Gliding (Daevas; `switchToGliding`) towards a point; a glide byte follows.
    pub const START_GLIDE: u8 = POSITION | MANUAL | ABSOLUTE | GLIDE;
    pub const GLIDE_UPDATE: u8 = POSITION | ABSOLUTE | GLIDE;
}

/// CM_MOVE: f x, f y, f z, u8 heading, u8 type; with POSITION|MANUAL set, the target xyz
/// (ABSOLUTE) or the direction vector (without ABSOLUTE) follows. `extra` is that point/vector.
pub fn move_packet(pos: &Position, move_type: u8, extra: Option<(f32, f32, f32)>) -> Vec<u8> {
    use move_type::*;
    let mut w = client_packet(cm::MOVE);
    w.f32(pos.x).f32(pos.y).f32(pos.z).u8(pos.heading).u8(move_type);
    if move_type & (POSITION | MANUAL) == POSITION | MANUAL {
        let (a, b, c) = extra.unwrap_or((pos.x, pos.y, pos.z));
        w.f32(a).f32(b).f32(c);
    }
    if move_type & GLIDE != 0 {
        // glide flag: 0 = plain glide (upwinds/geysers set higher bits)
        w.u8(0);
    }
    w.into_inner()
}

/// CM_TARGET_SELECT: u32 object id (0 clears), u8 1 = select the target's target.
pub fn target_select(object_id: u32, target_of_target: bool) -> Vec<u8> {
    let mut w = client_packet(cm::TARGET_SELECT);
    w.u32(object_id).u8(target_of_target as u8);
    w.into_inner()
}

/// CM_ATTACK (`Player_SendAutoAttack`): u32 target, u8 attack number (increments), u16 attack
/// delay ms, u8 type. The server rejects hits faster than the attack speed minus 300 ms.
pub fn attack(target: u32, attack_no: u8, delay_ms: u16) -> Vec<u8> {
    let mut w = client_packet(cm::ATTACK);
    w.u32(target).u8(attack_no).u16(delay_ms).u8(1);
    w.into_inner()
}

/// CM_CASTSPELL (`Build_CM_CASTSPELL` 0x101212c0): u16 skill, u8 level, u8 target type 0 + u32 target
/// object, u16 hit time ms, u32 0. The server audit-logs hit times shorter than its own
/// `Skill.updateHitTime` (motion delay + time until the first hit of the animation + ammo flight).
pub fn cast_spell(skill_id: u16, level: u8, target: u32, hit_time_ms: u16) -> Vec<u8> {
    let mut w = client_packet(cm::CASTSPELL);
    w.u16(skill_id).u8(level).u8(0).u32(target).u16(hit_time_ms).u32(0);
    w.into_inner()
}

/// CM_CASTSPELL at a place instead of a target (`targetType` 1): 3 × f32 where the target's id would be. For skills
/// with `first_target="POINT"` (Flaming Meteor).
pub fn cast_spell_at(skill_id: u16, level: u8, at: &Position, hit_time_ms: u16) -> Vec<u8> {
    let mut w = client_packet(cm::CASTSPELL);
    w.u16(skill_id).u8(level).u8(1).f32(at.x).f32(at.y).f32(at.z).u16(hit_time_ms).u32(0);
    w.into_inner()
}

/// CM_USE_CHARGE_SKILL (234), no body: lets the charged skill go that we are casting.
pub fn use_charge_skill() -> Vec<u8> {
    client_packet(cm::USE_CHARGE_SKILL).into_inner()
}

/// CM_TOGGLE_SKILL_DEACTIVATE (34): u16 skill, 2 × u16 the server skips. Ends one of our toggles
/// (a mantra, a stance); SM_SKILL_ACTIVATION is the answer.
pub fn toggle_off(skill_id: u16) -> Vec<u8> {
    let mut w = client_packet(cm::TOGGLE_SKILL_DEACTIVATE);
    w.u16(skill_id).u16(0).u16(0);
    w.into_inner()
}

/// CM_REMOVE_ALTERED_STATE (35): u16 skill, 2 × u8 the server skips. Takes one of our own effects off
/// (no debuff: the server logs that as cheating); the next SM_ABNORMAL_STATE comes without it.
pub fn remove_effect(skill_id: u16) -> Vec<u8> {
    let mut w = client_packet(cm::REMOVE_ALTERED_STATE);
    w.u16(skill_id).u8(0).u8(0);
    w.into_inner()
}

/// `SummonMode` (CM_SUMMON_COMMAND).
pub mod summon_mode {
    pub const ATTACK: u8 = 0;
    pub const GUARD: u8 = 1;
    pub const REST: u8 = 2;
    pub const RELEASE: u8 = 3;
}

/// CM_SUMMON_COMMAND (121, `Send_CM_SUMMON_COMMAND` 0x10347ea0): u8 mode, 8 zero bytes, u32 target.
pub fn summon_command(mode: u8, target: u32) -> Vec<u8> {
    let mut w = client_packet(cm::SUMMON_COMMAND);
    w.u8(mode).u32(0).u32(0).u32(target);
    w.into_inner()
}

/// CM_SUMMON_MOVE (201, builder at 0x101f4581): u32 summon, then the CM_MOVE body (f x,y,z, u8
/// heading, u8 type), with the destination xyz only for POSITION | MANUAL | ABSOLUTE (the
/// server's `CM_SUMMON_MOVE` reads no direction vector).
pub fn summon_move(summon: u32, pos: &Position, move_type: u8, dest: Option<(f32, f32, f32)>) -> Vec<u8> {
    use move_type::*;
    let mut w = client_packet(cm::SUMMON_MOVE);
    w.u32(summon).f32(pos.x).f32(pos.y).f32(pos.z).u8(pos.heading).u8(move_type);
    if move_type & (POSITION | MANUAL | ABSOLUTE) == POSITION | MANUAL | ABSOLUTE {
        let (a, b, c) = dest.unwrap_or((pos.x, pos.y, pos.z));
        w.f32(a).f32(b).f32(c);
    }
    w.into_inner()
}

/// CM_SUMMON_ATTACK (203, `Send_CM_SUMMON_ATTACK` 0x103521d0): u32 summon, u32 target, u8 attack
/// number, u16 hit time ms, u8 type. The server drops attacks faster than the summon's attack
/// speed (50 ms tolerance).
pub fn summon_attack(summon: u32, target: u32, attack_no: u8, hit_ms: u16) -> Vec<u8> {
    let mut w = client_packet(cm::SUMMON_ATTACK);
    w.u32(summon).u32(target).u8(attack_no).u16(hit_ms).u8(0);
    w.into_inner()
}

/// CM_SUMMON_CASTSPELL (205, `Send_CM_SUMMON_CASTSPELL` 0x103523a0): u32 summon, u16 skill, u8
/// level, u32 target, f32 (the client's hit time in seconds, likely; the server reads it as an
/// unused u32). Carries out the order SM_SUMMON_USESKILL announced.
pub fn summon_cast_spell(summon: u32, skill: u16, level: u8, target: u32, hit_s: f32) -> Vec<u8> {
    let mut w = client_packet(cm::SUMMON_CASTSPELL);
    w.u32(summon).u16(skill).u8(level).u32(target).f32(hit_s);
    w.into_inner()
}

/// CM_START_LOOT: u32 corpse id, u8 action (0 open, 1 close).
pub fn start_loot(corpse: u32, close: bool) -> Vec<u8> {
    let mut w = client_packet(cm::START_LOOT);
    w.u32(corpse).u8(close as u8);
    w.into_inner()
}

/// CM_LOOT_ITEM: u32 corpse id, u8 index from SM_LOOT_ITEMLIST.
pub fn loot_item(corpse: u32, index: u8) -> Vec<u8> {
    let mut w = client_packet(cm::LOOT_ITEM);
    w.u32(corpse).u8(index);
    w.into_inner()
}

/// CM_GROUP_LOOT (`Send_CM_GROUP_LOOT` 0x10347370): the answer to an SM_GROUP_LOOT that opened a
/// roll or bid. u32 group, then the offer's index, count, item and three bytes echoed, u32
/// corpse, u8 mode (2 roll, 3 bid), u32 roll (1 roll, 0 pass), u64 bid (0 pass). The server
/// rolls the dice itself; no answer within 17 s (roll) or 32 s (bid) counts as a pass.
pub fn group_loot(offer: &crate::game::sm::GroupLoot, roll: bool, bid: u64) -> Vec<u8> {
    let mut w = client_packet(cm::GROUP_LOOT);
    w.u32(offer.group).u32(offer.index).u32(offer.count).u32(offer.item_id).zeros(3);
    w.u32(offer.corpse).u8(offer.mode).u32(roll as u32).u64(bid);
    w.into_inner()
}

/// CM_INSTANCE_INFO: u32 0, u8 update type. 1 asks for the instance entries of every team
/// member (the leader's first, then the others three at a time), 0 and 2 for the leader's (our
/// own when not in a team). Answered with SM_INSTANCE_INFO.
pub fn instance_info(update: u8) -> Vec<u8> {
    let mut w = client_packet(cm::INSTANCE_INFO);
    w.u32(0).u8(update);
    w.into_inner()
}

/// CM_PLAY_MOVIE_END: echoes SM_PLAY_MOVIE (u8 type, u32 object, u32 quest, u32 movie, u8, u8 skip flag).
/// Ends the server's WATCHING_CUTSCENE state and fires quest movie-end triggers.
pub fn play_movie_end(m: &crate::game::sm::PlayMovie) -> Vec<u8> {
    let mut w = client_packet(cm::PLAY_MOVIE_END);
    w.u8(m.is_movie).u32(m.object_id).u32(m.quest_id).u32(m.movie_id).u8(m.unk).u8(m.no_skip);
    w.into_inner()
}

/// CM_EMOTION types the bot sends (server `EmotionType`); none of them carry a payload.
pub mod emotion_type {
    /// Draw the weapon while running (ACT_EVENT_GOTO_COMBAT_MODE).
    pub const ATTACKMODE_IN_MOVE: u8 = 24;
    /// Sheathe the weapon while running (ACT_EVENT_GOTO_PEACE_MODE).
    pub const NEUTRALMODE_IN_MOVE: u8 = 25;
    /// Draw the weapon standing (ACT_EVENT_DRAW_WEAPON).
    pub const ATTACKMODE_IN_STANDING: u8 = 38;
    /// Sheathe the weapon standing (ACT_EVENT_PUTIN_WEAPON).
    pub const NEUTRALMODE_IN_STANDING: u8 = 39;
    /// Sit down (ACT_EVENT_SIT_DOWN): the server's resting state, 8 × the HP and MP regeneration;
    /// a resting character can't attack, and only STAND ends it (moving doesn't).
    pub const SIT: u8 = 2;
    /// Stand up (ACT_EVENT_STAND_UP).
    pub const STAND: u8 = 3;
    /// End of a flight teleport (ACT_EVENT_PATH_FLY_LAND).
    pub const LAND_FLYTELEPORT: u8 = 7;
    /// Take off (fly zones, Daevas only).
    pub const FLY: u8 = 13;
    /// Land.
    pub const LAND: u8 = 14;
}

/// CM_EMOTION with a payload-less type. The server sets or clears WEAPON_EQUIPPED for the
/// attack/neutral modes, cancels the current skill first, and echoes SM_EMOTION to everyone in sight.
pub fn emotion(emotion_type: u8) -> Vec<u8> {
    let mut w = client_packet(cm::EMOTION);
    w.u8(emotion_type);
    w.into_inner()
}

/// CM_SHOW_DIALOG (`Send_CM_SHOW_DIALOG` 0x1033a480): u32 object id. Talking to an NPC (or using a
/// quest object); the server answers SM_DIALOG_WINDOW.
pub fn show_dialog(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::SHOW_DIALOG);
    w.u32(object_id);
    w.into_inner()
}

/// CM_CLOSE_DIALOG: u32 object id of the NPC whose window is closed.
pub fn close_dialog(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::CLOSE_DIALOG);
    w.u32(object_id);
    w.into_inner()
}

/// `DialogAction` ids (server `model/DialogAction.java`) the quest logic sends.
pub mod dialog_action {
    /// + index (0..14) for the selectable reward picked.
    pub const SELECTED_QUEST_REWARD1: u16 = 8;
    pub const SELECTED_QUEST_NOREWARD: u16 = 23;
    pub const QUEST_ACCEPT: u16 = 29;
    pub const QUEST_SELECT: u16 = 31;
    pub const CHECK_USER_HAS_QUEST_ITEM: u16 = 39;
    /// Merchant "buy": the server answers with SM_TRADELIST.
    pub const BUY: u16 = 2;
    /// Merchant "sell": the server answers with SM_SELL_ITEM.
    pub const SELL: u16 = 3;
    /// Warehouse keeper: opens the character (and account) warehouse, to store and to take out.
    pub const DEPOSIT_CHAR_WAREHOUSE: u16 = 26;
    /// Broker: opens its window; the broker packets need it targeted.
    pub const OPEN_VENDOR: u16 = 33;
    /// Soul healer: the server asks for the price (question 160011), or heals at once when it is free.
    pub const RECOVERY: u16 = 35;
    /// Teleporter "flight and teleport": the server answers with SM_TELEPORT_MAP.
    pub const AIRLINE_SERVICE: u16 = 44;
    /// Remote report of a finished `can_report` quest (quest journal, target = self).
    pub const SELECTED_QUEST_AUTO_REWARD: u16 = 108;
    pub const QUEST_ACCEPT_1: u16 = 1002;
    pub const ASK_QUEST_ACCEPT: u16 = 1007;
    /// Closing a quest page (`NpcDialogWnd_Close_SendFinish`).
    pub const FINISH_DIALOG: u16 = 1008;
    pub const SELECT_QUEST_REWARD: u16 = 1009;
    /// Page of step 1; step n is `SELECT1 + (n - 1) * SELECT_STEP` (SELECT2 = 1352, …, SELECT10 = 4080).
    pub const SELECT1: u16 = 1011;
    pub const SELECT_STEP: u16 = 341;
    /// SETPRO1..SETPRO255 = 10000..10254: advance the quest to step n.
    pub const SETPRO1: u16 = 10000;
    pub const QUEST_ACCEPT_SIMPLE: u16 = 20000;
    pub const CHECK_USER_HAS_QUEST_ITEM_SIMPLE: u16 = 20002;
}

/// CM_DIALOG_SELECT (`Send_CM_DIALOG_SELECT` 0x1033a7e0): u32 target, u16 action, u16 extended
/// reward index, u16 last page, u32 quest id, then the page text echoed back as a NUL-terminated
/// UTF-16 string (always empty; the server reads those 2 bytes as an "unk" u16).
pub fn dialog_select(target: u32, action: u16, ext_reward: u16, last_page: u16, quest_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::DIALOG_SELECT);
    w.u32(target).u16(action).u16(ext_reward).u16(last_page).u32(quest_id).str_z("");
    w.into_inner()
}

/// CM_TELEPORT_ANIMATION_DONE: empty. Sent when the teleport animation of SM_TELEPORT_LOC has
/// played; the server then spawns the player at the destination.
pub fn teleport_animation_done() -> Vec<u8> {
    client_packet(cm::TELEPORT_ANIMATION_DONE).into_inner()
}

/// CM_TELEPORT_SELECT (`Send_CM_TELEPORT_SELECT` 0x10336b20): u32 teleporter NPC, u16 location id,
/// u32 0 (the server reads two u32 + u16, the same bytes for ids below 65536).
pub fn teleport_select(npc: u32, loc_id: u16) -> Vec<u8> {
    let mut w = client_packet(cm::TELEPORT_SELECT);
    w.u32(npc).u16(loc_id).u32(0);
    w.into_inner()
}

/// CM_BUY_ITEM from an NPC shop: u32 seller, u8 action (13 = shop buy), u8 0, u16 entries, then
/// per entry u32 item id and u64 count (server `CM_BUY_ITEM.readImpl`).
pub fn buy_item(seller: u32, items: &[(u32, u64)]) -> Vec<u8> {
    let mut w = client_packet(cm::BUY_ITEM);
    w.u32(seller).u8(13).u8(0).u16(items.len() as u16);
    for &(item, count) in items {
        w.u32(item).u64(count);
    }
    w.into_inner()
}

/// CM_BUY_ITEM selling to an NPC shop: action 1 (`TradeAction.SHOP_SELL`), entries are item
/// object ids (retail builder `0x1033ac8c`, the same layout as buying). The server takes at most 36.
pub fn sell_items(npc: u32, items: &[(u32, u64)]) -> Vec<u8> {
    let items = &items[..items.len().min(36)];
    let mut w = client_packet(cm::BUY_ITEM);
    w.u32(npc).u8(1).u8(0).u16(items.len() as u16);
    for &(object_id, count) in items {
        w.u32(object_id).u64(count);
    }
    w.into_inner()
}

/// CM_BROKER_SELL_WINDOW: u32 item object id (`0x1033c570`). The server answers with the lowest
/// and highest price of that item on the broker (SM_BROKER_SERVICE type 7).
pub fn broker_sell_window(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::BROKER_SELL_WINDOW);
    w.u32(object_id);
    w.into_inner()
}

/// Largest item id list sent in one broker search.
pub const BROKER_SEARCH_MAX_IDS: usize = 300;

/// CM_BROKER_SEARCH: u32 broker, u8 sort, u16 page, u16 category mask (0: by the item ids), u16
/// count, u32 item ids (`0x1033b8e8`). Sort 6 is the price per piece, cheapest first.
pub fn broker_search(broker: u32, sort: u8, page: u16, item_ids: &[u32]) -> Vec<u8> {
    let ids = &item_ids[..item_ids.len().min(BROKER_SEARCH_MAX_IDS)];
    let mut w = client_packet(cm::BROKER_SEARCH);
    w.u32(broker).u8(sort).u16(page).u16(0).u16(ids.len() as u16);
    for &id in ids {
        w.u32(id);
    }
    w.into_inner()
}

/// CM_BROKER_REGISTERED: u32 broker (`0x1033bb30`): our listings.
pub fn broker_registered(broker: u32) -> Vec<u8> {
    let mut w = client_packet(cm::BROKER_REGISTERED);
    w.u32(broker);
    w.into_inner()
}

/// CM_BUY_BROKER_ITEM: u32 broker, u32 listing id (the listed item's object id), u64 count
/// (`0x1033bce0`). Less than the whole stack only when the seller allowed splitting.
pub fn buy_broker_item(broker: u32, listing: u32, count: u64) -> Vec<u8> {
    let mut w = client_packet(cm::BUY_BROKER_ITEM);
    w.u32(broker).u32(listing).u64(count);
    w.into_inner()
}

/// CM_SPLIT_ITEM (`0x10339330`): u32 source item object id, u64 count, u8 source storage (0 =
/// cube), u32 destination item object id, u8 destination storage, u16 slot. With a destination
/// stack of the same item the server merges `count` into it (as much as fits); with 0 it splits
/// `count` off into `slot`.
pub fn split_item(source: u32, count: u64, source_storage: u8, destination: u32, destination_storage: u8, slot: u16) -> Vec<u8> {
    let mut w = client_packet(cm::SPLIT_ITEM);
    w.u32(source).u64(count).u8(source_storage).u32(destination).u8(destination_storage).u16(slot);
    w.into_inner()
}

/// CM_MOVE_ITEM: u32 item object id, u8 from storage, u8 to storage (0 = cube, 1 = character
/// warehouse, `sm::CHARACTER_WAREHOUSE`), u16 slot; the whole stack. 0xFFFF: onto stacks of the same
/// item first, then the first free slot (`ItemMoveService.moveItem`). A warehouse has to be open
/// (`dialog_action::DEPOSIT_CHAR_WAREHOUSE`), for taking out too.
pub fn move_item(object_id: u32, from: u8, to: u8, slot: u16) -> Vec<u8> {
    let mut w = client_packet(cm::MOVE_ITEM);
    w.u32(object_id).u8(from).u8(to).u16(slot);
    w.into_inner()
}

/// CM_REGISTER_BROKER_ITEM: u32 broker, u32 item object id, u64 price per piece, u64 count, u8
/// splitting allowed (`0x1033be98`). The fee is 2 % of the total (4 % past 10 listings, at least 10).
pub fn register_broker_item(broker: u32, object_id: u32, unit_price: u64, count: u64, split: bool) -> Vec<u8> {
    let mut w = client_packet(cm::REGISTER_BROKER_ITEM);
    w.u32(broker).u32(object_id).u64(unit_price).u64(count).u8(split as u8);
    w.into_inner()
}

/// CM_BROKER_CANCEL_REGISTERED: u32 broker, u32 listing id (`0x1033c060`): the item comes back.
pub fn broker_cancel_registered(broker: u32, listing: u32) -> Vec<u8> {
    let mut w = client_packet(cm::BROKER_CANCEL_REGISTERED);
    w.u32(broker).u32(listing);
    w.into_inner()
}

/// CM_BROKER_SETTLE_LIST: u32 broker, u16 page (`0x1033c210`): sold and expired listings
/// waiting (SM_BROKER_SERVICE type 5).
pub fn broker_settle_list(broker: u32, page: u16) -> Vec<u8> {
    let mut w = client_packet(cm::BROKER_SETTLE_LIST);
    w.u32(broker).u16(page);
    w.into_inner()
}

/// CM_BROKER_SETTLE_ACCOUNT: u32 broker (`0x1033c3c0`): collect the kinah of sold listings and
/// the expired ones.
pub fn broker_settle_account(broker: u32) -> Vec<u8> {
    let mut w = client_packet(cm::BROKER_SETTLE_ACCOUNT);
    w.u32(broker);
    w.into_inner()
}

/// CM_QUEST_SHARE: u32 quest id (`Send_CM_QUEST_SHARE` 0x1033b330, the quest journal's share
/// button); members in range get SM_QUEST_ACTION type 5.
pub fn quest_share(quest_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::QUEST_SHARE);
    w.u32(quest_id);
    w.into_inner()
}

/// CM_DELETE_ITEM: u32 item object id (`Send_CM_DELETE_ITEM` 0x10337a70); only breakable items.
pub fn delete_item(object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::DELETE_ITEM);
    w.u32(object_id);
    w.into_inner()
}

/// CM_MOVE_IN_AIR: u32 client world id, f x, f y, f z, u8 heading, u32 progress (ms into the
/// path). Position on a flight transport or windstream (`Send_CM_MOVE_IN_AIR` 0x103363f0).
pub fn move_in_air(world_id: u32, pos: &Position, progress_ms: u32) -> Vec<u8> {
    let mut w = client_packet(cm::MOVE_IN_AIR);
    w.u32(world_id).f32(pos.x).f32(pos.y).f32(pos.z).u8(pos.heading).u32(progress_ms);
    w.into_inner()
}

/// `WindstreamState` for CM_WINDSTREAM / SM_WINDSTREAM.
pub mod windstream_state {
    pub const ENTER: u32 = 0;
    pub const ENTERED: u32 = 1;
    pub const LEAVE_GLIDING: u32 = 2;
    pub const LEAVE: u32 = 3;
    pub const LEFT: u32 = 4;
    pub const RESET: u32 = 5;
}

/// CM_WINDSTREAM (`Send_CM_WINDSTREAM` 0x103365d0): u32 windstream id (path × 1000 + n), u32
/// progress ms, u32 state.
pub fn windstream(id: u32, progress_ms: u32, state: u32) -> Vec<u8> {
    let mut w = client_packet(cm::WINDSTREAM);
    w.u32(id).u32(progress_ms).u32(state);
    w.into_inner()
}

/// CM_USE_ITEM type 0: u32 item object id, u8 0 (`Send_CM_USE_ITEM` 0x1001ea80).
pub fn use_item(item_object_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::USE_ITEM);
    w.u32(item_object_id).u8(0);
    w.into_inner()
}

/// CM_GATHER: i32 action (0 start gathering the target, -1 stop).
pub fn gather(start: bool) -> Vec<u8> {
    let mut w = client_packet(cm::GATHER);
    w.i32(if start { 0 } else { -1 });
    w.into_inner()
}

/// CM_CRAFT (builder inlined at 0x100094fb; body 16 + 12 per material): u8 flag (129 = morphing,
/// which needs no tool; the server looks at nothing else in it), u32 tool template id, u32
/// recipe id, u32 tool object id, u16 material count, u8 craft type (1 = with the craft's
/// bonus item), then per material u32 item id and u64 count: the recipe's component set in use
/// (the server picks the set by its first item).
pub fn craft(tool_template: u32, recipe: u32, tool_object: u32, materials: &[(u32, u64)]) -> Vec<u8> {
    let mut w = client_packet(cm::CRAFT);
    w.u8(0).u32(tool_template).u32(recipe).u32(tool_object).u16(materials.len() as u16).u8(0);
    for &(item, count) in materials {
        w.u32(item).u64(count);
    }
    w.into_inner()
}

/// CM_RECIPE_LIST (builder 0x103396d0): no fields; the server answers SM_RECIPE_LIST.
pub fn recipe_list() -> Vec<u8> {
    client_packet(cm::RECIPE_LIST).into_inner()
}

/// CM_DELETE_QUEST (`Send_CM_DELETE_QUEST` 0x1033b180): u32 quest id. Gives a quest up.
pub fn delete_quest(quest_id: u32) -> Vec<u8> {
    let mut w = client_packet(cm::DELETE_QUEST);
    w.u32(quest_id);
    w.into_inner()
}

/// Revive types (server `ReviveType`).
pub mod revive_type {
    pub const BIND_POINT: u8 = 0;
    /// Where we fell, by a rebirth on us (Hand of Reincarnation): SM_DIE says when.
    pub const REBIRTH: u8 = 1;
    /// Accept a resurrection someone cast on us (SM_RESURRECT).
    pub const SKILL: u8 = 3;
    /// The instance's start point (`PlayerReviveService.instanceRevive`: a quarter of HP and MP;
    /// the bind point when the instance has no start position).
    pub const INSTANCE: u8 = 6;
    pub const OBELISK: u8 = 8;
    /// At the kisk we are bound to: the client allows it 10 s after the death window opens, the
    /// server lets a request sent earlier wait until then (at the bind point when the kisk is gone).
    pub const KISK: u8 = 4;
}

/// CM_REVIVE: u8 revive type.
pub fn revive(revive_type: u8) -> Vec<u8> {
    let mut w = client_packet(cm::REVIVE);
    w.u8(revive_type);
    w.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Reader;

    #[test]
    fn create_character_payload_size() {
        let body = create_character(1, "bot0000", "Botty", Gender::Male, Race::Elyos, StartClass::Warrior);
        // header 5 + id 4 + "bot0000\0" 16 + name 52 + 12 + appearance 76 + type 1
        assert_eq!(body.len(), 5 + 4 + 16 + 52 + 12 + 76 + 1);
    }

    /// CM_PLAYER_STATUS_INFO as the server reads it: command, member, alliance group, second member.
    #[test]
    fn set_leader_layout() {
        for (alliance, command) in [(false, 3), (true, 17)] {
            let body = set_leader(5002, alliance);
            let mut r = Reader::new(&body[5..]);
            assert_eq!((r.u8().unwrap(), r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap(), r.remaining()), (command, 5002, 0, 0, 0));
        }
    }

    /// Body sizes as the game.dll builders store them (header excluded).
    #[test]
    fn broker_packet_sizes() {
        assert_eq!(broker_sell_window(1).len() - 5, 4);
        assert_eq!(broker_registered(1).len() - 5, 4);
        assert_eq!(buy_broker_item(1, 2, 3).len() - 5, 16);
        assert_eq!(register_broker_item(1, 2, 3, 4, true).len() - 5, 25);
        assert_eq!(broker_cancel_registered(1, 2).len() - 5, 8);
        assert_eq!(broker_settle_account(1).len() - 5, 4);
        assert_eq!(broker_settle_list(1, 0).len() - 5, 6);
        let body = broker_search(7, 6, 0, &[100, 200]);
        let mut r = Reader::new(&body[5..]);
        assert_eq!((r.u32().unwrap(), r.u8().unwrap(), r.u16().unwrap(), r.u16().unwrap(), r.u16().unwrap()), (7, 6, 0, 0, 2));
        assert_eq!((r.u32().unwrap(), r.u32().unwrap(), r.remaining()), (100, 200, 0));
        let many: Vec<u32> = (0..1000).collect();
        assert_eq!(broker_search(7, 6, 0, &many).len() - 5, 11 + 4 * BROKER_SEARCH_MAX_IDS);
    }

    /// CM_CRAFT as the client builds it (0x100094fb): 16 bytes, then 12 per material.
    #[test]
    fn craft_layout() {
        assert_eq!(craft(150000013, 155001262, 77, &[]).len() - 5, 16);
        let body = craft(150000013, 155001262, 77, &[(152010314, 1), (169400010, 2)]);
        assert_eq!(body.len() - 5, 16 + 2 * 12);
        let mut r = Reader::new(&body[5..]);
        assert_eq!((r.u8().unwrap(), r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap(), r.u16().unwrap(), r.u8().unwrap()), (0, 150000013, 155001262, 77, 2, 0));
        assert_eq!((r.u32().unwrap(), r.u64().unwrap(), r.u32().unwrap(), r.u64().unwrap(), r.remaining()), (152010314, 1, 169400010, 2, 0));
        assert_eq!(recipe_list().len() - 5, 0);
        assert_eq!(delete_quest(5000).len() - 5, 4);
    }

    #[test]
    fn chat_public_layout() {
        let body = chat_public(chat::GROUP, "hi");
        let mut r = Reader::new(&body[5..]);
        assert_eq!((r.u8().unwrap(), r.str_z().unwrap().as_str(), r.remaining()), (5, "hi", 0));
        let body = chat_whisper("Bob", "yo");
        let mut r = Reader::new(&body[5..]);
        assert_eq!((r.str_z().unwrap().as_str(), r.str_z().unwrap().as_str(), r.remaining()), ("Bob", "yo", 0));
    }

    #[test]
    fn dialog_select_layout() {
        let body = dialog_select(0x1234, dialog_action::QUEST_SELECT, 0, 10, 1001);
        let mut r = Reader::new(&body[5..]);
        assert_eq!(r.u32().unwrap(), 0x1234);
        assert_eq!(r.u16().unwrap(), 31);
        assert_eq!(r.u16().unwrap(), 0);
        assert_eq!(r.u16().unwrap(), 10);
        assert_eq!(r.u32().unwrap(), 1001);
        assert_eq!(r.u16().unwrap(), 0);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn sell_and_delete_layout() {
        // retail: length 15 + 12n with the 2-byte length (`0x1033ac8c`), 11 for delete (`0x10337a70`)
        let body = sell_items(0x77, &[(0x1000, 3), (0x1001, 1)]);
        assert_eq!(body.len() + 2, 15 + 12 * 2);
        let mut r = Reader::new(&body[5..]);
        assert_eq!(r.u32().unwrap(), 0x77);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(r.u16().unwrap(), 2);
        assert_eq!((r.u32().unwrap(), r.u64().unwrap()), (0x1000, 3));
        let many: Vec<(u32, u64)> = (0..50).map(|i| (i, 1)).collect();
        assert_eq!(sell_items(1, &many).len() + 2, 15 + 12 * 36);
        assert_eq!(delete_item(0x1000).len() + 2, 11);
        assert_eq!(&quest_share(2202)[5..], &2202u32.to_le_bytes());
    }

    #[test]
    fn group_loot_layout() {
        let offer = crate::game::sm::GroupLoot { group: 77, index: 3, count: 1, item_id: 100000094, corpse: 0x4000_0001, mode: 2, player: 0, value: 1 };
        let body = group_loot(&offer, true, 0);
        // CM_GROUP_LOOT.readImpl: 4 × u32, 3 × u8, u32, u8, u32, u64
        assert_eq!(body.len() - 5, 16 + 3 + 4 + 1 + 4 + 8);
        let mut r = Reader::new(&body[5..]);
        assert_eq!((r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap(), r.u32().unwrap()), (77, 3, 1, 100000094));
        r.skip(3).unwrap();
        assert_eq!((r.u32().unwrap(), r.u8().unwrap(), r.u32().unwrap(), r.u64().unwrap()), (0x4000_0001, 2, 1, 0));
        assert_eq!(group_loot(&offer, false, 0)[5 + 24..5 + 28], [0; 4]);
        assert_eq!(instance_info(1).len() - 5, 5);
        assert_eq!(instance_info(1)[5 + 4], 1);
    }

    /// The lengths the retail builders store (length word = body + 2): CM_SUMMON_COMMAND 0x14,
    /// CM_SUMMON_MOVE 0x19 / 0x25 with the destination, CM_SUMMON_ATTACK 0x13,
    /// CM_SUMMON_CASTSPELL 0x16.
    #[test]
    fn summon_layouts() {
        let at = Position { x: 1.0, y: 2.0, z: 3.0, heading: 7 };
        assert_eq!(summon_command(summon_mode::ATTACK, 99).len() + 2, 0x14);
        assert_eq!(&summon_command(summon_mode::ATTACK, 99)[5 + 9..], &99u32.to_le_bytes());
        assert_eq!(summon_move(5, &at, move_type::START_TO_POINT, Some((4.0, 5.0, 6.0))).len() + 2, 0x25);
        assert_eq!(summon_move(5, &at, move_type::UPDATE_TO_POINT, None).len() + 2, 0x19);
        assert_eq!(summon_move(5, &at, move_type::STOP, None).len() + 2, 0x19);
        let attack = summon_attack(5, 99, 3, 700);
        assert_eq!(attack.len() + 2, 0x13);
        let mut r = Reader::new(&attack[5..]);
        assert_eq!((r.u32().unwrap(), r.u32().unwrap(), r.u8().unwrap(), r.u16().unwrap(), r.u8().unwrap()), (5, 99, 3, 700, 0));
        let cast = summon_cast_spell(5, 18000, 2, 99, 0.5);
        assert_eq!(cast.len() + 2, 0x16);
        let mut r = Reader::new(&cast[5..]);
        assert_eq!((r.u32().unwrap(), r.u16().unwrap(), r.u8().unwrap(), r.u32().unwrap(), r.f32().unwrap()), (5, 18000, 2, 99, 0.5));
    }

    #[test]
    fn emotion_layout() {
        let body = emotion(emotion_type::ATTACKMODE_IN_STANDING);
        assert_eq!(body.len(), 5 + 1);
        assert_eq!(body[5], 38);
    }

    #[test]
    fn mac_address_layout() {
        let body = mac_address(&[[10, 0, 0, 1]], "02-B0-00-00-00-01", "SER", [10, 0, 2, 15]);
        let mut r = Reader::new(&body[5..]);
        assert_eq!(r.u8().unwrap(), 0);
        assert_eq!(r.u16().unwrap(), 1);
        assert_eq!(r.bytes(4).unwrap(), &[10, 0, 0, 1]);
        assert_eq!(r.str_z().unwrap(), "02-B0-00-00-00-01");
        assert_eq!(r.str_z().unwrap(), "SER");
        assert_eq!(r.bytes(4).unwrap(), &[10, 0, 2, 15]);
        assert_eq!(r.remaining(), 0);
    }
}
