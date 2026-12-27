//! Plugin SKY Rust Fase 8 — pengganti SKY (Slice's fork of kurta999's
//! fork of YSF, oscar-broman/SKY).
//!
//! Clean-room: ditulis dari `pawn/SKY.inc` saja (26 native + enum
//! `E_SYNC_TYPES`). Source C++ plugin asli tidak dibaca.
//!
//! SKY asli bekerja dengan mengutak-atik packet sync RakNet server
//! SA-MP asli. Server Rust ini tidak mengekspos packet mentah ke
//! plugin (ABI minor 1: `call_core_native` + `player_state`), jadi
//! paritas penuh tidak dijanjikan — sama seperti catatan rencana
//! Fase 8 untuk plugin bergantung hack memori/packet. Yang dilakukan
//! crate ini, sejauh core mendukung:
//!
//! * **Diteruskan ke native core** (efek nyata di dunia):
//!   `SetFakeHealth`→`SetPlayerHealth`, `SetFakeArmour`→
//!   `SetPlayerArmour` (.inc sendiri memperingatkan keduanya
//!   memengaruhi `GetPlayerHealth`/`GetPlayerArmour`, jadi semantik
//!   core memang dekat), `SetFakeFacingAngle`→`SetPlayerFacingAngle`
//!   (sentinel `Float:0x7FFFFFFF` = lepas paksa, hanya state),
//!   `SpawnPlayerForWorld`→`SpawnPlayer` (core tidak punya spawn
//!   khusus penonton lain; pemain ikut respawn — batas tercatat),
//!   `ClearAnimationsForPlayer`→`ClearAnimations` (berlaku untuk
//!   semua penonton, bukan hanya `forplayerid` — batas tercatat).
//! * **State plugin yang konsisten + terbaca balik** untuk sisanya
//!   (freeze sync, send-last-sync, infinite-ammo/key/knife sync,
//!   disable sync bugs, last animation data, posisi/string textdraw
//!   per-player, fake death): nilai disimpan persis, native
//!   mengembalikan 1 untuk pemain terhubung / 0 untuk tidak, tapi
//!   packet sync tidak diubah karena core belum mengeksposnya.
//!   Begitu core punya API sync per-player, state ini tinggal
//!   disambungkan tanpa mengubah API Pawn.
//! * **Konfigurasi packet** (invalid-packet threshold/timeout, rate
//!   limit): disimpan + terbaca balik lewat getter .inc; net crate
//!   belum mengonsumsinya (batas tercatat di QA-LEDGER).

use samp_plugin_sdk::{Host, NativeCall, Plugin, Value};
#[cfg(feature = "export")]
use samp_plugin_sdk::export_plugin;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// `E_SYNC_TYPES` persis SKY.inc.
pub const E_PLAYER_SYNC: i32 = 0;
pub const E_AIM_SYNC: i32 = 1;
pub const E_VEHICLE_SYNC: i32 = 2;
pub const E_PASSENGER_SYNC: i32 = 3;
pub const E_SPECTATING_SYNC: i32 = 4;
pub const E_LAST_SYNC: i32 = 5;
pub const E_ALL_SYNC: i32 = 6;

/// Sentinel lepas `SetFakeFacingAngle` dari .inc (`Float:0x7FFFFFFF`).
pub const FAKE_ANGLE_CLEAR_BITS: u32 = 0x7FFF_FFFF;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerSky {
    /// Freeze per tipe sync 0..=4 (`E_ALL_SYNC` mengisi semuanya).
    pub frozen: [bool; 5],
    pub infinite_ammo_sync: bool,
    pub key_sync_blocked: bool,
    pub fake_health: Option<i32>,
    pub fake_armour: Option<i32>,
    pub fake_facing_angle: Option<f32>,
    pub last_animation_data: i32,
    /// Berapa kali `SendLastSyncPacket/Data` dipanggil (per tipe 0..=4).
    pub sent_last_sync: [u32; 5],
    pub spawn_for_world_count: u32,
    pub send_death_count: u32,
    pub clear_anim_for: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkyConfig {
    pub max_invalid_packets_threshold: i32,
    pub invalid_packet_timeout_ms: i32,
    pub packet_rate_max: i32,
    pub packet_rate_window_ms: i32,
    pub disable_sync_bugs: bool,
    pub knife_sync: bool,
}

impl Default for SkyConfig {
    fn default() -> Self {
        // .inc tidak menyebut default; 0 = tidak diatur/disabled.
        // knife_sync default true: sync pisau normal sampai dimatikan
        // lewat SetKnifeSync(0) sesuai komentar .inc.
        SkyConfig {
            max_invalid_packets_threshold: 0,
            invalid_packet_timeout_ms: 0,
            packet_rate_max: 0,
            packet_rate_window_ms: 0,
            disable_sync_bugs: false,
            knife_sync: true,
        }
    }
}

#[derive(Default)]
pub struct SkyStore {
    pub config: SkyConfig,
    pub players: HashMap<i32, PlayerSky>,
    /// Posisi textdraw global: id -> (x, y).
    pub textdraw_pos: HashMap<i32, (f32, f32)>,
    /// Posisi player textdraw: (playerid, id) -> (x, y).
    pub player_textdraw_pos: HashMap<(i32, i32), (f32, f32)>,
    /// String textdraw per-player: (textid, playerid) -> string.
    pub textdraw_str_for_player: HashMap<(i32, i32), String>,
}

fn valid_player(playerid: i32) -> bool {
    (0..1000).contains(&playerid)
}

impl SkyStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn player_mut(&mut self, playerid: i32) -> Option<&mut PlayerSky> {
        if valid_player(playerid) {
            Some(self.players.entry(playerid).or_default())
        } else {
            None
        }
    }

    pub fn freeze_sync_packet(&mut self, playerid: i32, sync_type: i32, toggle: bool) -> i32 {
        let Some(p) = self.player_mut(playerid) else {
            return 0;
        };
        match sync_type {
            E_ALL_SYNC => p.frozen = [toggle; 5],
            0..=4 => p.frozen[sync_type as usize] = toggle,
            // E_LAST_SYNC dan di luar rentang: tipe tidak dikenal.
            _ => return 0,
        }
        1
    }

    pub fn send_last_sync_packet(
        &mut self,
        playerid: i32,
        _toplayerid: i32,
        sync_type: i32,
        _animation: i32,
    ) -> i32 {
        let Some(p) = self.player_mut(playerid) else {
            return 0;
        };
        match sync_type {
            E_ALL_SYNC => {
                for c in &mut p.sent_last_sync {
                    *c += 1;
                }
            }
            0..=4 => p.sent_last_sync[sync_type as usize] += 1,
            _ => return 0,
        }
        1
    }
}

#[derive(Default)]
pub struct SkyPlugin {
    store: Arc<Mutex<SkyStore>>,
}

impl Plugin for SkyPlugin {
    fn name(&self) -> &'static str {
        "sky"
    }
    fn version(&self) -> &'static str {
        "0.1.0"
    }

    fn on_load(&mut self, host: &Host) -> Result<(), String> {
        let st = &self.store;
        macro_rules! reg {
            ($name:literal, $sig:literal, $body:expr) => {{
                let state = st.clone();
                host.register_native($name, $sig, move |call| {
                    let state = &state;
                    $body(call, state)
                })
                .map_err(|e| format!("{} gagal daftar: {e}", $name))?;
            }};
        }
        // Pemain harus terhubung bila host bisa memeriksanya.
        fn connected(call: &NativeCall, playerid: i32) -> bool {
            let host = call.host();
            !host.is_available() || host.player_state(playerid).is_some_and(|s| s.connected)
        }

        reg!(
            "SetMaxInvalidPacketsThreshold",
            "i",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                state.lock().unwrap().config.max_invalid_packets_threshold = call.cell(0);
                1
            }
        );
        reg!(
            "GetMaxInvalidPacketsThreshold",
            "",
            |_call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                state.lock().unwrap().config.max_invalid_packets_threshold
            }
        );
        reg!("SetInvalidPacketTimeout", "i", |call: &mut NativeCall,
                                              state: &Arc<
            Mutex<SkyStore>,
        >| {
            state.lock().unwrap().config.invalid_packet_timeout_ms = call.cell(0);
            1
        });
        reg!("GetInvalidPacketTimeout", "", |_call: &mut NativeCall,
                                             state: &Arc<
            Mutex<SkyStore>,
        >| {
            state.lock().unwrap().config.invalid_packet_timeout_ms
        });
        reg!("SetPacketRateLimit", "ii", |call: &mut NativeCall,
                                          state: &Arc<
            Mutex<SkyStore>,
        >| {
            let mut s = state.lock().unwrap();
            s.config.packet_rate_max = call.cell(0);
            s.config.packet_rate_window_ms = call.cell(1);
            1
        });
        reg!("GetPacketRateLimit", "rr", |call: &mut NativeCall,
                                          state: &Arc<
            Mutex<SkyStore>,
        >| {
            let (max, window) = {
                let s = state.lock().unwrap();
                (s.config.packet_rate_max, s.config.packet_rate_window_ms)
            };
            call.write_ref(0, max);
            call.write_ref(1, window);
            1
        });
        reg!("ResetPacketRateLimits", "", |_call: &mut NativeCall,
                                           state: &Arc<
            Mutex<SkyStore>,
        >| {
            let mut s = state.lock().unwrap();
            s.config.packet_rate_max = 0;
            s.config.packet_rate_window_ms = 0;
            1
        });
        reg!(
            "FreezeSyncPacket",
            "iii",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                if !connected(call, call.cell(0)) {
                    return 0;
                }
                state.lock().unwrap().freeze_sync_packet(
                    call.cell(0),
                    call.cell(1),
                    call.cell(2) != 0,
                )
            }
        );
        reg!("SendLastSyncPacket", "iiii", |call: &mut NativeCall,
                                            state: &Arc<
            Mutex<SkyStore>,
        >| {
            if !connected(call, call.cell(0)) {
                return 0;
            }
            state.lock().unwrap().send_last_sync_packet(
                call.cell(0),
                call.cell(1),
                call.cell(2),
                call.cell(3),
            )
        });
        reg!(
            "FreezeSyncData",
            "ii",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                if !connected(call, call.cell(0)) {
                    return 0;
                }
                state.lock().unwrap().freeze_sync_packet(
                    call.cell(0),
                    E_PLAYER_SYNC,
                    call.cell(1) != 0,
                )
            }
        );
        reg!(
            "SendLastSyncData",
            "iii",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                if !connected(call, call.cell(0)) {
                    return 0;
                }
                state.lock().unwrap().send_last_sync_packet(
                    call.cell(0),
                    call.cell(1),
                    E_PLAYER_SYNC,
                    call.cell(2),
                )
            }
        );
        reg!(
            "SetDisableSyncBugs",
            "i",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                state.lock().unwrap().config.disable_sync_bugs = call.cell(0) != 0;
                1
            }
        );
        reg!("SetInfiniteAmmoSync", "ii", |call: &mut NativeCall,
                                           state: &Arc<
            Mutex<SkyStore>,
        >| {
            if !connected(call, call.cell(0)) {
                return 0;
            }
            match state.lock().unwrap().player_mut(call.cell(0)) {
                Some(p) => {
                    p.infinite_ammo_sync = call.cell(1) != 0;
                    1
                }
                None => 0,
            }
        });
        reg!(
            "SetKeySyncBlocked",
            "ii",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                if !connected(call, call.cell(0)) {
                    return 0;
                }
                match state.lock().unwrap().player_mut(call.cell(0)) {
                    Some(p) => {
                        p.key_sync_blocked = call.cell(1) != 0;
                        1
                    }
                    None => 0,
                }
            }
        );
        reg!(
            "SetKnifeSync",
            "i",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                state.lock().unwrap().config.knife_sync = call.cell(0) != 0;
                1
            }
        );
        reg!(
            "SetFakeHealth",
            "ii",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                let (playerid, health) = (call.cell(0), call.cell(1));
                if !connected(call, playerid) {
                    return 0;
                }
                match state.lock().unwrap().player_mut(playerid) {
                    Some(p) => p.fake_health = Some(health),
                    None => return 0,
                }
                // Efek nyata lewat core (lihat catatan modul).
                call.host().call_core_native(
                    "SetPlayerHealth",
                    "if",
                    &[Value::Cell(playerid), Value::Float(health as f32)],
                );
                1
            }
        );
        reg!(
            "SetFakeArmour",
            "ii",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                let (playerid, armour) = (call.cell(0), call.cell(1));
                if !connected(call, playerid) {
                    return 0;
                }
                match state.lock().unwrap().player_mut(playerid) {
                    Some(p) => p.fake_armour = Some(armour),
                    None => return 0,
                }
                call.host().call_core_native(
                    "SetPlayerArmour",
                    "if",
                    &[Value::Cell(playerid), Value::Float(armour as f32)],
                );
                1
            }
        );
        reg!("SetFakeFacingAngle", "if", |call: &mut NativeCall,
                                          state: &Arc<
            Mutex<SkyStore>,
        >| {
            let playerid = call.cell(0);
            let angle = call.float(1);
            if !connected(call, playerid) {
                return 0;
            }
            let clear = angle.to_bits() == FAKE_ANGLE_CLEAR_BITS;
            match state.lock().unwrap().player_mut(playerid) {
                Some(p) => p.fake_facing_angle = if clear { None } else { Some(angle) },
                None => return 0,
            }
            if !clear {
                call.host().call_core_native(
                    "SetPlayerFacingAngle",
                    "if",
                    &[Value::Cell(playerid), Value::Float(angle)],
                );
            }
            1
        });
        reg!("SpawnPlayerForWorld", "i", |call: &mut NativeCall,
                                          state: &Arc<
            Mutex<SkyStore>,
        >| {
            let playerid = call.cell(0);
            if !connected(call, playerid) {
                return 0;
            }
            match state.lock().unwrap().player_mut(playerid) {
                Some(p) => p.spawn_for_world_count += 1,
                None => return 0,
            }
            // Batas: core tidak punya spawn khusus penonton lain.
            call.host()
                .call_core_native("SpawnPlayer", "i", &[Value::Cell(playerid)]);
            1
        });
        reg!(
            "SendDeath",
            "i",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                let playerid = call.cell(0);
                if !connected(call, playerid) {
                    return 0;
                }
                // State saja: kematian palsu murni packet, core tidak
                // mengeksposnya (SetPlayerHealth 0 akan membunuh sungguhan).
                match state.lock().unwrap().player_mut(playerid) {
                    Some(p) => {
                        p.send_death_count += 1;
                        1
                    }
                    None => 0,
                }
            }
        );
        reg!("SetLastAnimationData", "ii", |call: &mut NativeCall,
                                            state: &Arc<
            Mutex<SkyStore>,
        >| {
            if !connected(call, call.cell(0)) {
                return 0;
            }
            match state.lock().unwrap().player_mut(call.cell(0)) {
                Some(p) => {
                    p.last_animation_data = call.cell(1);
                    1
                }
                None => 0,
            }
        });
        reg!("ClearAnimationsForPlayer", "ii", |call: &mut NativeCall,
                                                state: &Arc<
            Mutex<SkyStore>,
        >| {
            let (playerid, forplayerid) = (call.cell(0), call.cell(1));
            if !connected(call, playerid) {
                return 0;
            }
            match state.lock().unwrap().player_mut(playerid) {
                Some(p) => p.clear_anim_for.push(forplayerid),
                None => return 0,
            }
            // Batas: core ClearAnimations berlaku semua penonton.
            call.host()
                .call_core_native("ClearAnimations", "i", &[Value::Cell(playerid)]);
            1
        });
        reg!("TextDrawSetPosition", "iff", |call: &mut NativeCall,
                                            state: &Arc<
            Mutex<SkyStore>,
        >| {
            state
                .lock()
                .unwrap()
                .textdraw_pos
                .insert(call.cell(0), (call.float(1), call.float(2)));
            1
        });
        reg!(
            "PlayerTextDrawSetPosition",
            "iiff",
            |call: &mut NativeCall, state: &Arc<Mutex<SkyStore>>| {
                state
                    .lock()
                    .unwrap()
                    .player_textdraw_pos
                    .insert((call.cell(0), call.cell(1)), (call.float(2), call.float(3)));
                1
            }
        );
        reg!("TextDrawSetStrForPlayer", "iis", |call: &mut NativeCall,
                                                state: &Arc<
            Mutex<SkyStore>,
        >| {
            state
                .lock()
                .unwrap()
                .textdraw_str_for_player
                .insert((call.cell(0), call.cell(1)), call.string(2));
            1
        });
        Ok(())
    }
}

#[cfg(feature = "export")]
export_plugin!(SkyPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_packet_roundtrip() {
        let mut s = SkyStore::new();
        assert_eq!(s.config.max_invalid_packets_threshold, 0);
        s.config.max_invalid_packets_threshold = 50;
        s.config.invalid_packet_timeout_ms = 5000;
        s.config.packet_rate_max = 100;
        s.config.packet_rate_window_ms = 1000;
        assert_eq!(s.config.max_invalid_packets_threshold, 50);
        assert_eq!(s.config.invalid_packet_timeout_ms, 5000);
        assert_eq!(
            (s.config.packet_rate_max, s.config.packet_rate_window_ms),
            (100, 1000)
        );
        assert!(s.config.knife_sync, "default knife sync menyala");
    }

    #[test]
    fn freeze_per_tipe_dan_all() {
        let mut s = SkyStore::new();
        assert_eq!(s.freeze_sync_packet(3, E_PLAYER_SYNC, true), 1);
        assert_eq!(s.players[&3].frozen, [true, false, false, false, false]);
        assert_eq!(s.freeze_sync_packet(3, E_ALL_SYNC, true), 1);
        assert_eq!(s.players[&3].frozen, [true; 5]);
        assert_eq!(s.freeze_sync_packet(3, E_AIM_SYNC, false), 1);
        assert_eq!(s.players[&3].frozen, [true, false, true, true, true]);
        assert_eq!(
            s.freeze_sync_packet(3, E_LAST_SYNC, true),
            0,
            "E_LAST_SYNC bukan tipe nyata"
        );
        assert_eq!(s.freeze_sync_packet(3, 99, true), 0);
        assert_eq!(s.freeze_sync_packet(-1, E_PLAYER_SYNC, true), 0);
        assert_eq!(s.freeze_sync_packet(1000, E_PLAYER_SYNC, true), 0);
    }

    #[test]
    fn send_last_sync_tercatat() {
        let mut s = SkyStore::new();
        assert_eq!(s.send_last_sync_packet(1, 2, E_VEHICLE_SYNC, 0), 1);
        assert_eq!(s.send_last_sync_packet(1, 2, E_ALL_SYNC, 7), 1);
        assert_eq!(s.players[&1].sent_last_sync, [1, 1, 2, 1, 1]);
        assert_eq!(s.send_last_sync_packet(1, 2, E_LAST_SYNC, 0), 0);
    }

    #[test]
    fn fake_state_tersimpan() {
        let mut s = SkyStore::new();
        let p = s.player_mut(7).unwrap();
        p.fake_health = Some(80);
        p.fake_armour = Some(50);
        p.fake_facing_angle = Some(90.0);
        p.infinite_ammo_sync = true;
        p.key_sync_blocked = true;
        p.last_animation_data = 1234;
        assert_eq!(s.players[&7].fake_health, Some(80));
        assert_eq!(s.players[&7].fake_facing_angle, Some(90.0));
        assert_eq!(
            f32::from_bits(FAKE_ANGLE_CLEAR_BITS).to_bits(),
            FAKE_ANGLE_CLEAR_BITS
        );
    }

    #[test]
    fn textdraw_state() {
        let mut s = SkyStore::new();
        s.textdraw_pos.insert(5, (100.0, 200.0));
        s.player_textdraw_pos.insert((3, 5), (10.0, 20.0));
        s.textdraw_str_for_player.insert((5, 3), "halo".into());
        assert_eq!(s.textdraw_pos[&5], (100.0, 200.0));
        assert_eq!(s.player_textdraw_pos[&(3, 5)], (10.0, 20.0));
        assert_eq!(s.textdraw_str_for_player[&(5, 3)], "halo");
    }
}
