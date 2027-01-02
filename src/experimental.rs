//! Independently authored compatibility primitives supported by static evidence.
//!
//! The separate loopback labs exercise short handshake framing and, in
//! `peer_lab`, inferred per-peer packet state. The normal server enables
//! `peer_lab` only through the opt-in, loopback-only `[network]` section
//! (`crate::network`). `admission` mirrors only the engine's login approval
//! decisions.

pub mod actor_channel;
pub mod actor_open;
pub mod admission;
pub mod archive;
pub mod character_move;
pub mod class_checksum;
pub mod component;
pub mod control;
pub mod control_messages;
pub mod control_receive;
pub(crate) mod door;
pub mod game_state_open;
pub mod handshake;
pub mod handshake_lab;
pub mod int_array;
pub mod inventory_restore;
pub mod inventory_weight;
pub mod manager_open;
pub mod modifier_lifecycle;
pub mod modifier_restore;
pub mod modifier_timing;
pub mod packet;
pub mod packet_lab;
pub mod pawn_open;
pub mod pawn_restore;
pub mod peer_lab;
pub mod ping;
pub mod probe_client;
pub mod probe_initialise;
mod profile_exchange;
pub mod property_tree;
pub mod prospect_info;
pub mod quest_open;
pub mod quest_table;
pub mod recorders;
pub mod release;
pub mod rep_layout;
pub mod rep_rpc;
pub mod rep_text;
pub mod restore_rules;
pub mod selected_rpc_capture;
pub mod selected_visibility_replay;
pub mod sequencing;
pub mod server_fps;
pub mod server_query;
pub mod session_churn;
pub mod session_hold;
pub mod session_open;
pub mod stat_restore;
pub mod steam_auth;
pub mod struct_array;
pub mod tag_dictionary;
pub mod tag_query;
pub mod tagged;
pub mod temperature;
pub mod time_of_day;
pub mod typed_value;
pub mod visibility;
pub mod visibility_gather;
pub mod visibility_state;

/// Reflected CRC-32 of zero-extended UTF-16 units in little-endian order.
///
/// Each unit contributes four bytes, not two. Processing stops before the first
/// zero unit. `seed` is a finalized prior CRC, so an empty input returns it.
/// Arbitrary UTF-16 units are accepted without Unicode normalization.
pub fn checksum_utf16(units: &[u16], seed: u32) -> u32 {
    checksum_units(units.iter().copied(), seed)
}

/// Apply ASCII-only lowercasing before the checksum used in default construction.
///
/// This does not select the actual version string, engine/game version numbers,
/// cache state or optional callbacks. It cannot determine client compatibility.
pub fn default_version_string_checksum(text: &str) -> u32 {
    checksum_ascii_lowercase(text, 0)
}

pub(crate) fn checksum_ascii_lowercase(text: &str, seed: u32) -> u32 {
    checksum_units(
        text.encode_utf16().map(|unit| match unit {
            0x41..=0x5a => unit + 0x20,
            _ => unit,
        }),
        seed,
    )
}

fn checksum_units(units: impl IntoIterator<Item = u16>, seed: u32) -> u32 {
    let mut crc = !seed;
    for unit in units.into_iter().take_while(|unit| *unit != 0) {
        for byte in u32::from(unit).to_le_bytes() {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & 0_u32.wrapping_sub(crc & 1));
            }
        }
    }
    !crc
}
