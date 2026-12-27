# QA Ledger — plugin SKY

Clean-room: ditulis dari `pawn/SKY.inc` (26 native, enum
`E_SYNC_TYPES`) saja. Source C++ plugin asli tidak dibaca.

SKY asli memanipulasi packet sync RakNet server SA-MP asli. ABI
plugin minor 1 tidak mengekspos packet mentah, jadi paritas penuh
tidak dijanjikan (rencana Fase 8 §2.2/P8: subset core + daftar
tidak-didukung adalah jawaban jujurnya).

Verifikasi: `cargo test -p plugin-sky --offline` — 5 test lulus.
Belum diuji lewat host/Pawn asli; lapisan native tipis di atas
`SkyStore` yang teruji langsung. Native pemain mengembalikan 0
bila host melaporkan pemain tidak terhubung.

## Native (persis SKY.inc, 26)

| Kelompok | Native | Status |
|---|---|---|
| Packet config | Set/GetMaxInvalidPacketsThreshold, Set/GetInvalidPacketTimeout, Set/GetPacketRateLimit, ResetPacketRateLimits | state tersimpan + terbaca balik; **net crate belum mengonsumsinya** (default 0 = tidak diatur, .inc tidak menyebut default) |
| Freeze/send sync | FreezeSyncPacket, SendLastSyncPacket, FreezeSyncData + SendLastSyncData (deprecated) | state per tipe (E_ALL_SYNC = semua; E_LAST_SYNC ditolak 0); **packet sync tidak diubah** — core belum mengekspos sync per-player |
| Sync toggles | SetDisableSyncBugs, SetInfiniteAmmoSync, SetKeySyncBlocked, SetKnifeSync | state tersimpan (knife default on); efek packet belum |
| Fake state | SetFakeHealth, SetFakeArmour, SetFakeFacingAngle | **efek nyata** via core SetPlayerHealth/Armour/FacingAngle; sentinel `Float:0x7FFFFFFF` melepas paksa (state saja) |
| Spawn/death | SpawnPlayerForWorld, SendDeath | Spawn via core SpawnPlayer (**batas:** pemain ikut respawn, bukan hanya penonton lain); SendDeath state saja (kematian palsu murni packet) |
| Animasi | SetLastAnimationData, ClearAnimationsForPlayer | data tersimpan; clear via core ClearAnimations (**batas:** semua penonton, bukan hanya forplayerid) |
| TextDraw | TextDrawSetPosition, PlayerTextDrawSetPosition, TextDrawSetStrForPlayer | state tersimpan; core tidak punya native reposisi/string-per-player untuk textdraw global |

## Belum / batas

- Semua efek packet-level (freeze, fake sync, knife/infinite-ammo/
  key sync, disable sync bugs, rate limit) menunggu API sync
  per-player di core; API Pawn tidak berubah saat itu tiba.
- Uji host/Pawn asli belum.
