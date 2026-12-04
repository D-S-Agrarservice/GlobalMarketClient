# GlobalMarket – External Interface Specification & Data Flow: Lua <-> Rust Client XML Bridge

This document is the binding technical specification for the data flow between the FS25 Lua mod (`FS25_GlobalMarket`, and future `FS<YY>_GlobalMarket` editions) and the official cross-platform desktop application **`GlobalMarketClient`** (repository `D-S-Agrarservice/GlobalMarketClient`, built with **Rust + Tauri v2** for Windows, macOS and Linux / Steam Deck), including the online backend (`gm.bydora.de`).

> **Single source of truth:** this file in the client repository (`docs/`) is the authoritative version. The former copy in the mod (`.agents/skills/lua/references/projects/FS25_GlobalMarket_EXE_Backend_Bridge.md`) only points here. Interface changes are maintained here and nowhere else.

The GIANTS Engine Lua sandbox does not allow outgoing HTTP, TCP or WebSocket connections. All communication between the game and the desktop client therefore runs asynchronously and atomically through XML and `.dds` files in the player's local `modSettings` folder.

---

## 1. Directory Layout & File I/O Rules

### 1.1 Shared Exchange Directory (`modSettings/FS25_GlobalMarket/`)
All interface files live in a single folder inside the Farming Simulator user profile (`src-tauri/src/bridge/paths.rs`):

* **Windows (default and OneDrive `Documents`):**
  `%USERPROFILE%\Documents\My Games\FarmingSimulator2025\modSettings\FS25_GlobalMarket\`
  *(`%OneDriveConsumer%` and `%OneDrive%` are checked first when OneDrive folder backup is active)*
* **macOS (Steam / GIANTS standalone):**
  `~/Library/Application Support/FarmingSimulator2025/modSettings/FS25_GlobalMarket/`
* **macOS (Mac App Store sandbox container):**
  `~/Library/Containers/com.giants-software.farmingsim25/Data/Library/Application Support/FarmingSimulator2025/modSettings/FS25_GlobalMarket/`
* **Linux / SteamOS / Steam Deck (Steam Proton):**
  `<SteamLibrary>/steamapps/compatdata/2300320/pfx/drive_c/users/steamuser/Documents/My Games/FarmingSimulator2025/modSettings/FS25_GlobalMarket/`
  *(secondary Steam libraries are found through `steamapps/libraryfolders.vdf`)*

```rust
// Excerpt from src-tauri/src/bridge/paths.rs (multi-OS and multi-edition path resolution)
pub struct BridgePaths {
    pub game_edition: String,           // e.g. "FS25" (or "FS28" in the future)
    pub profile_dir: PathBuf,           // .../FarmingSimulator2025 (or a custom -profile folder)
    pub bridge_root: PathBuf,           // .../modSettings/FS25_GlobalMarket
    pub online_xml_file: PathBuf,       // .../modSettings/FS25_GlobalMarket/globalMarketOnline.xml
    pub mod_info_file: PathBuf,         // .../modSettings/FS25_GlobalMarket/modInfo.xml
    pub server_whitelist_file: PathBuf, // .../modSettings/FS25_GlobalMarket/server_whitelist.xml
    pub read_dir: PathBuf,              // .../modSettings/FS25_GlobalMarket/read
    pub write_dir: PathBuf,             // .../modSettings/FS25_GlobalMarket/write
    pub logos_dir: PathBuf,             // .../modSettings/FS25_GlobalMarket/logos
    pub staging_dir: PathBuf,           // .../modSettings/FS25_GlobalMarket/.staging
}
```

> [!IMPORTANT]
> **Manual folder selection and `-profile` fallback (`resolve_bridge_paths`):**
> Many players use moved document folders, other drives, or start FS25 with `-profile <path>`. The client settings therefore offer a manual folder picker. It accepts the profile folder (`FarmingSimulator2025`, or any folder containing `gameSettings.xml`), the `modSettings` subfolder, or `modSettings/FS25_GlobalMarket` directly, and stores the choice in `settings.json`.

### 1.2 All Exchange Files & Subfolders

All paths are relative to `.../FarmingSimulator2025/modSettings/FS25_GlobalMarket/`:

| Relative path | Direction | Lifecycle & purpose |
| :--- | :--- | :--- |
| `globalMarketOnline.xml` | **Client -> Lua** | **Persistent status file** (heartbeat, backend connection state, client version, `minVersion`, optional `latestVersion`, 3-tier market branding). The client rewrites it atomically every `3.5 s`; Lua reads it every `2000 ms` (**Lua never deletes it**). On an internal market or token switch the file stays until the new handshake overwrites it (only `read/` and `.staging/` are cleared). On a real client shutdown, when the online connection is switched off, or when the profile folder changes, the client deletes it immediately (`remove_heartbeat_xml`). |
| `logos/logo_<hash12>.dds` | **Client -> Lua** | **Cached branding texture:** a GIANTS-compliant `512x256` `BC3/DXT5` texture with 10 mipmaps (`174,928 bytes`), converted by the client from `.webp` / `.png` / `.jpg` / `.dds` and referenced through `logoFile` in `globalMarketOnline.xml`. |
| `.staging/stage_<pid>_<seq>.tmp` | **Client internal** | **Temporary staging folder** outside `read/`. The client writes and flushes new XML and `.dds` files here completely, then moves them atomically to their target with `std::fs::rename`. |
| `modInfo.xml` | **Lua -> Client** | **Persistent status file** (mod version, mod hash and loaded map, see 3.1.1). Lua rewrites it on every map start on every player PC (never on `g_dedicatedServer`); the client only reads it (**the client never deletes it**). |
| `server_whitelist.xml` | **Lua (server) -> local** | Static reference list of all fill types registered on the loaded map (created at map start in single player, or on the host / dedicated server). |
| `write/whitelist_<date>_<seq>.xml` | **Lua (data host) -> Client** | **Transfer file (`action="updateWhitelist"`):** written by the active data host as soon as it receives the data host token from the server, or after a live market switch in the client. **The client reads and deletes it.** |
| `read/gmDataSync_<ts>[_<seq>].xml` | **Client -> Lua (data host)** | **Transfer file (`action="marketData"`):** incoming global market data. The data host polls every `1000 ms`, reads the files in chronological order and deletes them. While the game is closed the client keeps at most the `3` newest snapshots (`MAX_RETAINED_MARKET_SYNC_FILES = 3`) and clears `read/` on exit. |
| `read/gmContractSync_<ts>[_<seq>].xml` | **Client -> Lua (data host)** | **Transfer file (`action="contractData"`):** incoming online contracts, direct offers, action acks (`actionResults`) and `settlements` (stage 2). Read and deleted by the same `1000 ms` poll. Separate file name class with its own retention limit of `32` unread files (`MAX_RETAINED_CONTRACT_SYNC_FILES`), so the market snapshot pruning never drops unread acks. |
| `write/transaction_<date>_<id>.xml` | **Lua (data host) -> Client** | **Transfer file (`action="transaction"`):** outgoing buy or sell transaction in whole liters. **The client reads it, sends it idempotently to the backend, and deletes it.** |
| `write/marketSwitch_<date>_<seq>.xml` | **Lua (data host) -> Client** | **Transfer file (`action="selectMarket"`, see 3.1.2):** in-game market switch of the active data host to a market profile saved in the client. **The client reads it, validates the profile id, and deletes it.** |
| `write/contractAction_<date>_<id>.xml` | **Lua (data host) -> Client** | **Transfer file (`action="contractAction"`):** outgoing stage 2 action (`CREATE_*`, `CANCEL_*`, `ACCEPT_CONTRACT`, `DELIVER_CONTRACT`, `BUY_OFFER`, `ACK_SETTLEMENT`, `REQUEST_SYNC`). **The client reads it, sends it idempotently to the backend, and deletes it.** |
| `read/gmVehicleSync_<ts>[_<seq>].xml` | **Client -> Lua (data host)** | **Transfer file (`action="vehicleData"`, stage 3, client `0.9.17`+):** incoming online vehicle listings, action acks and `settlements` of the used vehicle market (see 3.6). Read and deleted by the same `1000 ms` poll. Own file name class like `gmContractSync_*` (retention limit `32` unread files, `MAX_RETAINED_VEHICLE_SYNC_FILES`). |
| `write/vehicleAction_<date>_<id>.xml` | **Lua (data host) -> Client** | **Transfer file (`action="vehicleAction"`, stage 3, client `0.9.17`+):** outgoing vehicle market action (`CREATE_LISTING`, `CANCEL_LISTING`, `BUY_LISTING`, `ACK_SETTLEMENT`, `REQUEST_SYNC`). **The client reads it, sends it idempotently to the backend, and deletes it.** |
| `read/gmAnimalSync_<ts>[_<seq>].xml` | **Client -> Lua (data host)** | **Transfer file (`action="animalData"`, stage 4, draft):** incoming online animal listings, action acks and `settlements` of the animal market (see 3.7, auctions 3.8). Read and deleted by the same `1000 ms` poll. Own file name class like `gmVehicleSync_*` (retention limit `32` unread files). |
| `write/animalAction_<date>_<id>.xml` | **Lua (data host) -> Client** | **Transfer file (`action="animalAction"`, stage 4, draft):** outgoing animal market action (`CREATE_LISTING`, `CANCEL_LISTING`, `BUY_LISTING`, `PLACE_BID` (auctions, 3.8), `ACK_SETTLEMENT`, `REQUEST_SYNC`). **The client reads it, sends it idempotently to the backend, and deletes it.** |

### 1.3 Binding File I/O Rules for Rust (`GlobalMarketClient`) & Lua
1. **Atomic writes through `.staging/` (no half-read files, no `getFiles` races):**
   Lua scans `read/` every `1000 ms` with `getFiles()` and reads `globalMarketOnline.xml` every `2000 ms`. The client must therefore never stream into a target file and never place a `.tmp` file inside `read/`.
   * **Rust implementation (`atomic_write_utf8_no_bom`):** write the complete file to `.staging/stage_<pid>_<seq>.tmp`, flush it to disk with `file.sync_all()`, close the handle, then move it atomically with `std::fs::rename(&tmp_path, target_path)`. The rename is retried up to `5x 40 ms` in case the GIANTS Engine locks `globalMarketOnline.xml` on Windows for a few milliseconds.
2. **Encoding: UTF-8 WITHOUT BOM, always:**
   The GIANTS Engine C++ XML parser rejects files with a UTF-8 byte order mark (`0xEF 0xBB 0xBF`). Rust strings (`&str`) are UTF-8 without BOM; the writer also strips any leading `\u{FEFF}` before writing (`debug_assert!(!bytes.starts_with(&[0xEF, 0xBB, 0xBF]))`).
3. **Locale-independent number formatting & 32-bit integer clamping:**
   Floats are written with a decimal point regardless of the system locale (`format!("{trend:.2}")`). Integer liter amounts (`fillLevel`, `greatDemandRemaining`) are clamped to `0..=i32::MAX` (`2_147_483_647`) before export, because `XMLFile:getInt()` in the GIANTS Engine reads signed 32-bit integers.
4. **Wildcard routing in `write/`:**
   The client watcher (`notify` file system events plus a `1 s` polling fallback) handles every `*.xml` file in `write/`. It reads the root attribute `<gmDataSync action="...">` with `quick-xml` (`updateWhitelist`, `transaction`, `selectMarket`, `contractAction`, `vehicleAction`, `animalAction`; unknown actions are ignored).
   * The file is deleted after successful processing (`std::fs::remove_file`).
   * If the backend is unreachable, the file stays in `write/` and is sent again on the next attempt. Repeated sends are safe because every transaction and action carries an idempotent id.

---

## 2. Roles & Network Topology (SP / MP Host / Dedicated Server)

The desktop client (`GlobalMarketClient`) runs **only on player PCs**, never on a rented dedicated server. So that a dedicated server can still take part in the online market, `FS25_GlobalMarket` uses a **dynamic data host token**:

* **Scenario A – single player and locally hosted multiplayer (listen server):**
  The player PC is both `server` and `client` (`"LOCAL_HOST"`). If `GlobalMarketClient` runs on this PC with an active backend connection, it becomes the `data host` directly.
* **Scenario B – dedicated server with a player as data host:**
  No desktop client runs on the dedicated server itself (`g_dedicatedServer ~= nil` skips all local file polling). As soon as an MP client connects whose PC runs `GlobalMarketClient` and reports `isConnected="true"`, it sends `ExeStatusEvent` to the server. The dedicated server assigns the **data host token** to that client with `SyncMarketWhitelistEvent(serverWhitelist, true)` (`isDataHost = true`, **green HUD icon**).
  * **Standby, token withdrawal & failover:** further players with a running client stay in **standby** (**orange HUD icon**). When the data host role changes (disconnect, client shutdown, takeover), the server explicitly withdraws the token from the previous remote data host with `SyncMarketWhitelistEvent(nil, false)` and hands it to the next available standby client. With `0` clients left, it restores the saved local offline stock without loss (`restoreOfflineMarketState`).
  * **Live market switch (quick switch):** if the active data host switches the market profile in `GlobalMarketClient` (`marketName` / `isPrivateMarket`), Lua reports the change to the server right away with `ExeStatusEvent` (`updateActiveDataHostBranding`). The server updates the market header for all players and triggers a new whitelist export (`write/whitelist_*.xml`), so the newly selected market receives all fill types of the running map immediately.
  * **Players without their own client:** all other players on the server see the same synchronized online market (including the private market name in the header and the map spy prices that the server calculates authoritatively) and trade normally. The dedicated server checks and books every transaction authoritatively and forwards the export job to the active data host with `SellBuyMarketGlobalMarketEvent` (`ACTION_EXPORT_TX`).

### Sequence Diagram: Complete Data Flow

```mermaid
sequenceDiagram
    autonumber
    participant Backend as GlobalMarketServer (HTTPS API)
    participant Client as GlobalMarketClient (Rust / Tauri v2)
    participant FS as File system (modSettings/FS25_GlobalMarket)
    participant DH as MP client 1 (data host)
    participant Srv as FS25 server (dedi / host)
    participant C2 as MP client 2 (no app)

    Note over Client,FS: 1. Heartbeat, branding & token assignment
    Client->>FS: Writes logos/logo_<hash>.dds & globalMarketOnline.xml (atomic via .staging/)
    DH->>FS: Reads globalMarketOnline.xml every 2000 ms (anti-zombie check <= 10 s)
    DH->>Srv: ExeStatusEvent(isRunning=true, isConnected=true, marketName, isPrivate)
    Srv->>DH: SyncMarketWhitelistEvent(serverWhitelist, isAssigned=true)
    Note over DH: HUD icon turns GREEN (isDataHost = true)
    DH->>FS: Writes write/whitelist_<date>_<seq>.xml (action="updateWhitelist")
    FS->>Client: Reads & deletes whitelist_*.xml
    Client->>Backend: POST /api/v1/market/whitelist (registers the map's fill types)

    Note over Backend,C2: 2. Incoming market sync (ETag / delta -> XML)
    Backend->>Client: GET /api/v1/market/state (stock, trends, great demand & status)
    Client->>FS: Writes read/gmDataSync_<ts>_<seq>.xml (atomic via .staging/)
    DH->>FS: Polls read/ every 1000 ms, reads & deletes gmDataSync_*.xml
    DH->>Srv: MarketDataSyncEvent(marketData, marketName, isPrivate)
    Note over Srv: Map spy price calculation (normalPrice * trend) & offline snapshot
    Srv->>C2: Broadcast MarketDataSyncEvent.newFromServerState()
    Srv->>DH: Broadcast of authoritative prices & hybrid status (HUD icon pulses 2 s)

    Note over Backend,C2: 3. Buy / sell transaction (with 15 s global lock)
    C2->>Srv: SellBuyOfflineMarketEvent / SellBuyMarketGlobalMarketEvent (BUY / SELL)
    Note over Srv: Checks 15 s cooldown, stock, storage & farm money -> books & sets 15 s lock
    Srv->>C2: Broadcast of stock / price update
    Srv->>DH: SellBuyMarketGlobalMarketEvent (ACTION_EXPORT_TX)
    DH->>FS: Writes write/transaction_<date>_<id>.xml (action="transaction")
    FS->>Client: Reads transaction_*.xml, deletes it after the backend accepted it
    Client->>Backend: POST /api/v1/market/transactions (idempotent transaction_id + liter delta)
```

---

## 3. Binding XML Schemas (File Formats)

### 3.1 Heartbeat, Version Check & 3-Tier Branding (`globalMarketOnline.xml` & `logos/*.dds`)
* **Path:** `modSettings/FS25_GlobalMarket/globalMarketOnline.xml`
* **Writer:** `GlobalMarketClient` (`src-tauri/src/bridge/xml.rs`), every **3.5 seconds** and immediately on a state or profile change.
* **Reader:** `GlobalMarketSync.lua` and `GlobalMarketBranding.lua`, every `2000 ms`. Lua **never** deletes the file.
* **XML structure (default / tier 0 – official market):**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <globalMarketOnline timestamp="1729512000" isConnected="true" brandingTier="0" isPrivateMarket="false" hasCustomLogo="false">
      <version>0.9.19</version>
      <minVersion>0.9.10</minVersion>
  </globalMarketOnline>
  ```
* **XML structure (example tier 3 – own private market with community logo and an optional update recommendation):**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <globalMarketOnline timestamp="1729512005" isConnected="true" brandingTier="3" isPrivateMarket="true" marketName="WeekendFarmers" hasCustomLogo="true" logoFile="logos/logo_9f4b2c10e8a1.dds">
      <version>0.9.19</version>
      <minVersion>0.9.10</minVersion>
      <latestVersion>1.0.0</latestVersion>
  </globalMarketOnline>
  ```
* **Core attributes and nodes (two-tier version and update system):**
  * `globalMarketOnline#timestamp` (`int`, required): current UTC Unix timestamp in seconds (`SystemTime::now().duration_since(UNIX_EPOCH)`).
    * **Anti-zombie rule (FS25 sandbox compliant):** `os.time()` is `nil` in the FS25 Lua sandbox, so on every status poll (`2000 ms`) Lua checks whether `timestamp` has moved on since the last read. If it stays unchanged for more than `10000 ms` (`self.exeStaleMs > 10000`), Lua treats the client as closed or crashed (`isExeRunningLocal = false`). If an old `globalMarketOnline.xml` already exists at the very first poll (e.g. after an earlier PC crash), Lua waits for the first timestamp change before it treats the client as running.
    * **Clean shutdown & switch tolerance (`EXE_SWITCH_GRACE_MS = 4500`):** on a real shutdown of `GlobalMarketClient`, when the online connection is switched off, and when the profile folder changes, the client deletes `globalMarketOnline.xml` immediately (`cleanup_bridge_runtime_files` -> `remove_heartbeat_xml`), so the game switches to offline mode without the 10 s wait. On an internal restart with the same profile folder (live market, token or API key switch, `STOP_RESTART_PRESERVE_HEARTBEAT`) the file stays and the new handshake overwrites it atomically; only `read/` and `.staging/` are cleared. So that such a short reconnect does not hand the data host role to a standby player on dedicated servers, `GlobalMarketSync.lua` also keeps an existing connection stable for up to `4500 ms` (2 status polls). Only hard version blocks (`version < minVersion`) and real game disconnects (`onClientDisconnected`) take effect immediately.
  * `globalMarketOnline#isConnected` (`bool`, required, `"true"` / `"false"`): whether the client has an active backend connection. With `"false"` the in-game HUD icon turns **red**, branding attributes fall back to the defaults, and the market uses the local offline simulation.
  * `globalMarketOnline#contractsSupported` (`bool`, optional, default `"false"`): capability flag for stage 2 (`FS25_GlobalMarket v0.9.9.34+`). Only if the running client explicitly reports `contractsSupported="true"` does the mod enable cross-server online contracts and direct offers (protection against old clients `<= 0.9.11`, which silently delete unknown `write/*.xml` files).
  * `globalMarketOnline#vehiclesSupported` (`bool`, optional, default `"false"`): capability flag for stage 3 (cross-server used vehicle market, see 3.6, `FS25_GlobalMarket#36`). The client reports `"true"` only while it is connected and the backend reports `vehicles_supported: true` (API `2.9.0`+). Only with `"true"` does the mod offer the "Online" switch in the listing dialog and write `write/vehicleAction_*.xml`; without the flag the vehicle market stays local.
  * `globalMarketOnline#animalsSupported` (`bool`, optional, default `"false"`, stage 4, draft): capability flag for the cross-server animal market (see 3.7). Same rule as `vehiclesSupported`: `"true"` only while the client is connected and the backend reports `animals_supported: true`.
  * `globalMarketOnline#animalAuctionsSupported` (`bool`, optional, default `"false"`, draft): capability flag for online animal auctions (see 3.8). `"true"` only while the client is connected and the backend reports `animal_auctions_supported: true`; without it the mod lists online animals with a fixed price only.
  * `globalMarketOnline#marketSwitchSupported` (`bool`, optional, default `"false"`): capability flag for the in-game market switch (`FS25_GlobalMarket v0.11.0.22+`, see 3.1.2). Only with `"true"` and at least one `<profile>` in `<marketProfiles>` does the mod show the "Switch market" button; older clients without the flag are unaffected.
  * `globalMarketOnline.version` (`string`, required): version of the running `GlobalMarketClient`. Strictly numeric SemVer `MAJOR.MINOR.PATCH` such as `0.9.19` in the beta or `1.0.0` from the release on, or 4-part `MAJOR.MINOR.PATCH.BUILD`; missing segments are padded with `0` when Rust and Lua compare versions. The beta state is tracked separately in the client through `IS_BETA_BUILD`, so the Windows installers and the Lua version parser stay strictly numeric.
  * `globalMarketOnline.minVersion` (`string`, required – **tier 1: mandatory update**): hard minimum client version set by the backend in the handshake (`/api/v1/meta/status` -> `min_exe_version`).
    * **Purpose (remote force update and beta shutdown without a mod update):** even when the backend rejects an outdated client (`version < minVersion`, e.g. all `0.9.x` betas once `min_exe_version = "1.0.0"`), the client writes `isConnected="false"` together with `<minVersion>` into `globalMarketOnline.xml`, pauses online trading and shows the red mandatory update banner. If the value is higher than `self.minExeVersion` in the mod (default baseline `GlobalMarket.DEFAULT_MIN_EXE_VERSION = "0.9.10"`), Lua adopts the higher floor at once, persists it outside the `.zip` in `modSettings/FS25_GlobalMarket/clientVersionState.xml` (client / host only, never on `g_dedicatedServer`), blocks online access and shows the blinking in-game warning `ui_gm_warning_exe_outdated`. If the backend later lowers the floor again and the client confirms an active connection (`isConnected="true"`), Lua lowers `self.minExeVersion` and `clientVersionState.xml` back to `max(DEFAULT_MIN_EXE_VERSION, minVersion)`.
  * `globalMarketOnline.latestVersion` (`string`, optional – **tier 2: recommended update**): written by the client only when the backend also sends `latest_exe_version` (alias `recommended_exe_version`) in the handshake (`/api/v1/meta/status`).
    * **Purpose (update announcement without interruption):** if `version >= minVersion` but `version < latestVersion`, `isConnected="true"` stays fully active (trading continues). The client shows a dismissible yellow recommendation banner (including an automatic check for a signed one-click update) and passes `<latestVersion>` on to `globalMarketOnline.xml`. The mod then shows a non-blocking HUD info once per game session and `latestVersion` (`FSBaseMission.INGAME_NOTIFICATION_INFO`, L10N key `ui_gm_info_exe_update_optional`).

* **3-tier online market branding (`FS25_GlobalMarket v0.9.9.22+` & `GlobalMarketClient`):**
  With stored market keys (`X-Market-Token`, kept locally in `tokens.vault`) the bridge supports four display tiers:

  | `brandingTier` | Meaning | `isPrivateMarket` | `marketName` | `hasCustomLogo` / `logoFile` |
  | :---: | :--- | :---: | :--- | :--- |
  | **`0`** | Official global default market | `"false"` | *(not set)* | `"false"` |
  | **`1`** | Official global market + own community logo | `"false"` | *(not set – the global title stays)* | `"true"`, `logos/logo_<hash12>.dds` |
  | **`2`** | Own isolated private market (no logo) | `"true"` | `"<market name>"` (max. `48` UTF-8 bytes) | `"false"` |
  | **`3`** | Own isolated private market + own community logo | `"true"` | `"<market name>"` (max. `48` UTF-8 bytes) | `"true"`, `logos/logo_<hash12>.dds` |

  * **Official default logo & switching it off:** if no community logo is active (tier 0 or 2, or the logo is temporarily unavailable), the client delivers the built-in D-S-Agrarservice logo as `logos/logo_<hash12>.dds` and reports it like a logo (`brandingTier` `1` or `3`, `hasCustomLogo="true"`). Players can switch the official logo off in the client settings (`showOfficialLogo`, on by default, client `0.9.16`+); then `hasCustomLogo` / `logoFile` are omitted and the mod hides the logo. Market name, online state and community logos are not affected.
  * **Sanitizing & MP sync (`marketName`):** control characters and repeated spaces are removed. Rust cuts `marketName` at a valid UTF-8 code point boundary to at most `48` bytes (`MAX_MARKET_NAME_BYTES = 48`), so `string.sub(clean, 1, 48)` in Lua never splits a multi-byte character. The market name of the active data host is synchronized to all MP clients through the server.
  * **Pure-Rust `.dds` logo pipeline (`src-tauri/src/bridge/dds.rs`):** UI overlays in the GIANTS Engine need power-of-two `.dds` textures with precomputed mipmaps. The client converts `.webp`, `.png`, `.jpg` or `.dds` logos loaded from the backend (max. `8 MiB`, strict HTTPS origin pinning to the API host) entirely in Rust without external tools:
    * Target canvas: `512 x 256` pixels (`2:1`, transparent `[0, 0, 0, 0]`).
    * Scaling and alignment: proportional premultiplied-alpha `Lanczos3` scaling without distortion, anchored **bottom left** (`x = 0`, `y = 256 - scaled_height`), so wide banners and square crests both sit flush above the market title in the in-game header (`240x120`).
    * Encoding and cache: complete 10-level mipmap chain (`512x256` down to `1x1`) in `BC3` / `DXT5` (`174,928 bytes`), cached deterministically as `logos/logo_<12char_sha256>.dds`. On standby MP clients a local logo is shown only if their client is connected to the same market as the active data host.


### 3.1.1 Mod Version, Mod Hash & Loaded Map (`modInfo.xml`, `FS25_GlobalMarket v0.11.0.21`+, map from `v0.11.0.43`)
* **Path:** `modSettings/FS25_GlobalMarket/modInfo.xml`
* **Writer:** `GlobalMarketOnline.lua` (`GlobalMarket:writeModInfo()`), once on every map start on every player PC (single player, MP host and MP clients), **never** on a dedicated server. Atomic writing is not needed: the file only changes at map start.
* **Reader:** `GlobalMarketClient` `0.9.18`+ (map, D-S-Agrarservice/GlobalMarketClient#14). The client checks the file every `2 s` and treats any changed content as a new map start. The client **never** deletes the file.
* **XML structure:**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <gmModInfo modName="FS25_GlobalMarket" modVersion="0.11.0.43" modHash="3f2a9c..." mapId="FS25_ExampleMap.ExampleMap" mapModName="FS25_ExampleMap" mapHash="8b1d07..." updatedAt="2026-11-27 14:05:12" />
  ```
* **Attributes:**
  * `gmModInfo#modName` (`string`): internal mod name (`FS25_GlobalMarket`).
  * `gmModInfo#modVersion` (`string`): `<version>` from the `modDesc.xml` of the loaded mod.
  * `gmModInfo#modHash` (`string`): file hash of the mod ZIP from the engine's ModManager (the same source as the mod hash check on MP join and the mod check in the used vehicle market). An unpacked mod folder has no hash and reports `dev`.
  * `gmModInfo#mapId` (`string`, `v0.11.0.43`+): `missionInfo.mapId` of the loaded map.
  * `gmModInfo#mapModName` (`string`, `v0.11.0.43`+): mod name of a mod map; empty for base game and DLC maps.
  * `gmModInfo#mapHash` (`string`, `v0.11.0.43`+): file hash of the map mod from the ModManager; empty for base game and DLC maps, `dev` for an unpacked map folder.
  * `gmModInfo#updatedAt` (`string`): local time of writing (`YYYY-MM-DD HH:MM:SS`), for diagnostics only.
* **Use in the client (`0.9.18`+, D-S-Agrarservice/GlobalMarketClient#14):** the client sends the map with every request as the optional headers `X-Map-Id`, `X-Map-Mod` and `X-Map-Hash`. Empty values are left out; only printable ASCII up to `128` characters is sent, anything else is dropped. Without the file or without `mapId` (mod before `v0.11.0.43`) the client sends none of the three headers. The client does not send `modVersion` and `modHash`: a self-reported hash is public and can be copied, so that check was dropped in favor of request signing (D-S-Agrarservice/GlobalMarketClient#13).
* **Savegame identity on every request:** once a board request (`/contracts/*`, `/vehicles/*`) with `serverId` and secret succeeds (or the backend issues a secret with it), the client remembers the pair and sends it as `X-Server-Id` + `X-Server-Secret` with **every** request, including the handshake and the market routes. This lets a savegame on content that is no longer supported still settle its open contracts and listings before it is blocked. The secret is never sent without its `X-Server-Id`. The client forgets the pair on a new map start (changed `modInfo.xml`), on a market or profile switch, and when the handshake reports `SERVER_SECRET_INVALID`.
* **Unsupported content (`403 CONTENT_NOT_SUPPORTED`, backend API `2.12.0`+):** every route, including `GET /api/v1/meta/status`, can answer with `{"detail": {"code": "CONTENT_NOT_SUPPORTED", "label": "..."}}`. Which content this affects and why is decided by the backend alone. The client then stays offline, does **not** retry until another map is loaded (new `modInfo.xml`) or the client restarts, and writes `offlineReason="unsupportedContent"` into the heartbeat (3.1.3). `label` may be shown as the name of the content (cleaned, max. `64` characters), nothing else. On board actions `CONTENT_NOT_SUPPORTED` also appears as a `REJECTED` reason (3.5, 3.6, 3.7).
* **Dedicated server:** the data host is always a player PC. Its hash comes from its local mod ZIP, which matches the server's thanks to the mod hash check on join.

> [!IMPORTANT]
> A self-reported hash is a hurdle, not proof: a modified mod can write the original value. The real protection is the plausibility limits in the backend.


### 3.1.2 In-Game Market Switch (`marketProfiles` in the heartbeat & `write/marketSwitch_<date>_<seq>.xml`, `FS25_GlobalMarket v0.11.0.22`+, client `0.9.16`+)
The active data host can switch in game (instant market, "Switch market" button left of the category button) between the official Global Market and the market profiles saved in the client, without going to the client. The mod only writes a request; the switch itself uses the same path as the quick switch in the client (`select_active_market_token`).

* **Heartbeat extension (Client -> Lua, `globalMarketOnline.xml`):**
  ```xml
  <globalMarketOnline timestamp="1729512005" isConnected="true" brandingTier="2" isPrivateMarket="true" marketName="WeekendFarmers" marketSwitchSupported="true">
      <version>0.9.19</version>
      <minVersion>0.9.10</minVersion>
      <marketProfiles activeId="a1b2c3d4e5f6">
          <profile id="a1b2c3d4e5f6" label="Weekend server" marketName="WeekendFarmers" brandingTier="2" />
          <profile id="0f9e8d7c6b5a" label="Test market" />
      </marketProfiles>
  </globalMarketOnline>
  ```
  * `marketProfiles#activeId` (`string`): id of the active profile; empty or missing = official Global Market.
  * `profile#id` (`string`, required): profile id from `tokens.vault` (hex, max. `32` characters; currently `12`). The mod ignores profiles without a valid id and reads at most `32` profiles.
  * `profile#label` (`string`, optional): the profile's own name in the client. Sanitized like `marketName` (max. `48` UTF-8 bytes).
  * `profile#marketName` (`string`, optional): market name detected in the last handshake (private markets only, tier 2/3).
  * `profile#brandingTier` (`int`, optional): last confirmed branding tier; missing while the profile has not had a handshake yet. Without `brandingTier` and `marketName` the mod shows "(not connected yet)" after the name.
  * **No tokens, no `maskedHint`:** only non-sensitive metadata goes into the file.
  * The client rewrites the heartbeat immediately when profiles are added, renamed or deleted.
* **Request (Lua -> Client, `write/marketSwitch_<date>_<seq>.xml`):**
  ```xml
  <gmDataSync action="selectMarket" profileId="0f9e8d7c6b5a" />
  ```
  * `profileId` (`string`): target profile; empty = official Global Market.
  * The client reads and deletes the file like every `write/` file, accepts only ids from `tokens.vault` (otherwise it logs and ignores the request) and calls `select_active_market_token` (internal restart with the heartbeat kept, branding update).
  * Client rate limit: at most one request per `30 s`. Requests are processed after all other `write/` files, so actions written before still reach the previous market. Live backend only; in mock mode the client exports no profiles.
* **Mod behavior:**
  * The button is visible only to the active data host who is an in-game admin (single player / host always), with `marketSwitchSupported="true"` and at least one profile.
  * In multiplayer a confirmation dialog ("The market changes for all players … open online actions expire"); in single player the switch happens directly.
  * After a request the button is locked for `30 s` and shows the remaining time. If the heartbeat does not report the requested `activeId` within `20 s`, the mod shows an error (dialog while the menu is open, otherwise HUD).
  * After that the existing path takes over (`ExeStatusEvent` -> `updateActiveDataHostBranding`): header, whitelist export, contract state and prices. No new MP event.
  * Running auctions are not affected: local auctions live in the savegame. Online auctions do not exist yet.


### 3.1.3 Server Notices & Maintenance (`serverNotice` & `offlineReason` in the heartbeat, client `0.9.16`+, `FS25_GlobalMarket v0.11.0.38`+)
The backend can announce planned maintenance, short restarts and general notices. The client shows them itself (banner, OS notification, activity log) and passes them on to the mod, so they also reach players who keep the client in the tray. When the backend is down, the client also reports the reason (`offlineReason`), so the mod can show "maintenance" instead of just "no connection".

* **Source (Backend -> Client, `GET /api/v1/meta/status`):** optional object `notice` (missing or `null` = no notice). There is at most one active notice; the backend sends the most important one.
  ```json
  "notice": {
    "id": "2026-12-01-maintenance",
    "type": "maintenance",
    "starts_at": 1764621000,
    "ends_at": 1764624600,
    "message": { "de": "Datenbank-Umzug", "en": "Database migration" }
  }
  ```
  * `id` (`string`, required): stable id (max. `64` characters). Client and mod remember shown notices per `id`; a changed announcement needs a new `id`.
  * `type` (`string`, required): `maintenance` (planned downtime with a time window), `restart` (short restart, a few minutes) or `info` (notice without downtime). Client and mod treat unknown types like `info`.
  * `starts_at` (`int`, required for `maintenance` / `restart`): start as UTC Unix seconds.
  * `ends_at` (`int`, optional): expected end as UTC Unix seconds. If it is missing for `restart`, the client assumes `starts_at + 600`.
  * `message` (`object`, optional): short extra text per language (`de`, `en`, ...). The notice itself always comes from translated keys in client and mod; `message` only adds details.
* **Maintenance response (Backend -> Client, during maintenance):** as long as the backend can still answer, it answers every endpoint with `HTTP 503`, a `Retry-After` header and
  ```json
  { "detail": { "code": "MAINTENANCE", "notice_id": "2026-12-01-maintenance", "until": 1764624600 } }
  ```
  `notice_id` and `until` are optional. If the app itself is stopped, the reverse proxy should serve the same response statically (instead of `502`).
* **Client behavior:**
  * It stores the last notice and the already announced `id` (`server_notice.json` next to `settings.json`), so a client restart during maintenance neither loses it nor announces it again. It drops expired notices (end + `30 min` passed; without `ends_at`, `restart` counts as `starts_at + 10 min` and `maintenance` as `starts_at + 6 h`).
  * **Banner** like the recommended update, dismissible per `id`; times in local time. During maintenance a non-dismissible banner replaces the announcement ("Maintenance in progress, expected until 23:30").
  * **OS notification** once per `id`, also from the tray (only with `notifications_enabled`). **Activity log:** info entry on first receipt, warning when the state switches to maintenance.
  * **Classifying an outage:** `503` with `MAINTENANCE`, or a network error inside the announced window (`starts_at - 5 min` to `ends_at + 30 min`), counts as `maintenance`; any other network error as `unreachable`. Other errors (e.g. a rejected key) set no `offlineReason`. If a 503 with `MAINTENANCE` arrives without a known notice, the client creates a `maintenance` notice itself (start now, end from `until`). During `maintenance` the client keeps checking at the normal offline interval (`5 s`) but does not log an error per attempt.
  * Language of `message`: game language from the last whitelist file (`lang`), otherwise the client language, otherwise `en`.
* **Heartbeat extension (Client -> Lua, `globalMarketOnline.xml`):**
  ```xml
  <globalMarketOnline timestamp="1764620000" isConnected="true" brandingTier="0" isPrivateMarket="false" hasCustomLogo="false">
      <version>0.9.19</version>
      <minVersion>0.9.10</minVersion>
      <serverNotice id="2026-12-01-maintenance" type="maintenance" startsAt="1764621000" endsAt="1764624600" message="Database migration" />
  </globalMarketOnline>
  ```
  During maintenance:
  ```xml
  <globalMarketOnline timestamp="1764621300" isConnected="false" offlineReason="maintenance" brandingTier="0" isPrivateMarket="false" hasCustomLogo="false">
      <version>0.9.19</version>
      <minVersion>0.9.10</minVersion>
      <serverNotice id="2026-12-01-maintenance" type="maintenance" startsAt="1764621000" endsAt="1764624600" message="Database migration" />
  </globalMarketOnline>
  ```
  * `globalMarketOnline#offlineReason` (`string`, optional, only with `isConnected="false"`): `maintenance`, `unreachable` or (client `0.9.18`+) `unsupportedContent` (the backend rejects the loaded map, 3.1.1). Missing means the plain offline case. Version blocks still go through `minVersion`.
  * `serverNotice` (optional, at most one): written as long as an unexpired notice is known, regardless of `isConnected`. Attributes as in the backend (`startsAt` / `endsAt` in UTC Unix seconds). `message` is cleaned like `marketName`, but with max. `120` UTF-8 bytes.
  * **Time calculation in Lua:** `os.time()` is `nil` in the sandbox. The mod calculates remaining times relative to the `timestamp` of the same file (`startsAt - timestamp`) and shows only relative values ("in 45 min", "about 60 min").
* **Mod behavior:**
  * HUD info (`FSBaseMission.INGAME_NOTIFICATION_INFO`) when a new `id` is read for the first time, plus a reminder once `startsAt - timestamp <= 600`. Translated keys per `type` (e.g. `ui_gm_notice_maintenance`, `ui_gm_notice_restart`, `ui_gm_notice_info`); `message` is appended.
  * With `offlineReason="maintenance"` the market menu and HUD tooltip show "Maintenance, about X min left" instead of the general offline text. The offline simulation keeps running.
  * Multiplayer: every player PC with its own client reads its own file. The active data host can optionally pass the notice to all players with `ExeStatusEvent`, so players without a client see it too.

---

### 3.2 Whitelist, Map Discovery & Backend Moderation Workflow (`write/whitelist_<date>_<seq>.xml` & `server_whitelist.xml`)
* **Path 1 (primary trigger for the client in `write/`):**
  `modSettings/FS25_GlobalMarket/write/whitelist_<YYYYMMDD_HHMMSS>_<counter>.xml`
* **Path 2 (static backup directly in the modSettings folder, server / SP only):**
  `modSettings/FS25_GlobalMarket/server_whitelist.xml`
* **Background & purpose (dynamic fill type discovery with a moderation gate):**
  At game start `FS25_GlobalMarket` discovers **all** fill types registered by the map and by active mods. So that useful mod goods (such as `SPELT`, `RYE`, `LUPROSIL`, `LAVENDER`) can join the online backend without a client or mod update, while unchecked fun fill types do not flood the global market, the active data host sends all locally registered fill types with their origin and category metadata to the client and the backend.
* **XML structure of `write/whitelist_<date>_<seq>.xml` (read and deleted by the client):**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <gmDataSync action="updateWhitelist" lang="de">
      <whitelist>
          <item name="WHEAT" title="Weizen" category="GRAINS" type="BULK" basePrice="0.333000" source="BASEGAME" />
          <item name="LUPROSIL" title="Luprosil" category="LIQUIDS" type="PALLET" basePrice="1.200000" source="FS25_CCM_Production_Pack" />
          <item name="SPELT" title="Dinkel" category="GRAINS" type="BULK" basePrice="0.360000" source="FS25_MapName" />
      </whitelist>
  </gmDataSync>
  ```
* **XML structure of `server_whitelist.xml` (static reference file):**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <gmServerWhitelist lang="de">
      <item name="WHEAT" title="Weizen" category="GRAINS" type="BULK" basePrice="0.333000" source="BASEGAME" />
      <item name="LUPROSIL" title="Luprosil" category="LIQUIDS" type="PALLET" basePrice="1.200000" source="FS25_CCM_Production_Pack" />
  </gmServerWhitelist>
  ```
* **Attributes:**
  * `lang` (`string` on the root node, e.g. `"de"`, `"en"`, `"fr"`, `"es"`, `"pl"`): current game language of the data host (`g_languageShort`), so the backend can map localized display names per language.
  * `name` (`string`): internal GIANTS fill type identifier (upper case; primary key between game, client and backend).
  * `title` (`string`): localized display name in the language given by `lang`.
  * `category` (`string`): product group (`"GRAINS"`, `"ROOT_VEG"`, `"GREENS_SPECIAL"`, `"BALES_SILAGE"`, `"LIQUIDS"`, `"INPUTS_FERT"`, `"PRODUCTS_PALLETS"`).
  * `type` (`string`): primary packaging (`"BULK"` = bulk / liquid, `"BALE"` = bale, `"PALLET"` = pallet / big bag).
  * `basePrice` (`float`): unmodified base price per liter from the fill type definition (`fillTypeDesc.pricePerLiter`).
  * `source` (`string`): `"BASEGAME"` for original GIANTS fill types, otherwise the exact mod folder name (e.g. `"FS25_CCM_Production_Pack"`).

* **3-state moderation model in the backend:**
  1. **`APPROVED`:** the fill type is active in the online market -> the backend sends stock (`fillLevel`) and `trend` in the `marketData` sync.
  2. **`PENDING`** (also accepted as `NEED_REVIEW`): an unknown fill type enters the backend moderation queue automatically.
  3. **`REJECTED`:** permanently excluded from online trading; it stays tradable locally in game.

* **Counts per market:** each market only knows the fill types that a savegame on that market has registered through its whitelist. The client's "approved" count therefore covers the active market only and can be lower than the backend's global count of approved fill types.

---

### 3.3 Incoming Market Data Sync & Hybrid Mode (`read/gmDataSync_<ts>[_<seq>].xml`)
* **Path:** `modSettings/FS25_GlobalMarket/read/gmDataSync_<timestamp>_<seq>.xml`
* **Writer:** `GlobalMarketClient`, on every changed market state from the backend (`ETag` / `304 Not Modified` aware), and right after a market switch or a confirmed transaction.
* **Reader:** `GlobalMarketSync.lua`; the data host reads the files in order every `1000 ms` and deletes them right away.
* **XML structure:**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <gmDataSync action="marketData">
      <fillTypes>
          <fillType fillType="WHEAT" fillLevel="1450000" trend="0.92" greatDemand="false" status="APPROVED" />
          <fillType fillType="BARLEY" fillLevel="450000" trend="1.05" greatDemand="true" greatDemandBonus="0.25" greatDemandRemaining="200000" status="APPROVED" />
          <fillType fillType="SPELT" fillLevel="0" trend="1.00" greatDemand="false" status="PENDING" />
          <fillType fillType="CUSTOM_JUNK" fillLevel="0" trend="1.00" greatDemand="false" status="REJECTED" />
      </fillTypes>
  </gmDataSync>
  ```
* **Attributes per `<fillType>`:**
  * `fillType` (`string`, required): internal GIANTS fill type name (e.g. `"WHEAT"`). Lua ignores fill types that do not exist on the current map.
  * `status` (`string`, optional, default `"APPROVED"`): moderation state in the backend (`"APPROVED"`, `"PENDING"` / `"NEED_REVIEW"`, `"REJECTED"`). Lua treats every local map fill type that is missing from the `marketData` packet as `"PENDING"`.
  * `fillLevel` (`int`, required for `APPROVED`): current global market stock in **liters** (`0..=2_147_483_647`). Limits the amount that can be bought in game.
  * `trend` (`float`, required / recommended for `APPROVED`): price multiplier calculated by the backend, relative to the local map's normal price (`1.00 = 100%`):
    * `0.70` = market saturated / full (`-30%`)
    * `< 0.95` = **red arrow down** (more than `-5%` below the normal price)
    * `0.95 .. 1.05` = neutral range (no arrow)
    * `> 1.05` = **green arrow up** (more than `+5%` above the normal price)
    * `1.30+` = market scarce / empty (`+30%` or more during a great demand)
  * `greatDemand` (`bool`, optional, default `"false"`): in online mode the backend is the **only authority** for great demands. With `"true"` Lua marks the good as a great demand (blue arrow + a one-time HUD notification to all players); the client can also raise a desktop notification.
    * The backend starts them on its own: a roll every `23–67 min` with a `12 %` chance, at most `2` at a time, only for `APPROVED` fill types whose stock is at most `85 %` of capacity. A great demand lasts `2 h` or ends earlier once its volume is sold. Rolls only happen while requests come in, so quiet hours produce none.
  * `greatDemandBonus` (`float`, optional, e.g. `"0.25"` for `+25%`): extra bonus during an active online great demand.
  * `greatDemandRemaining` (`int`, optional, e.g. `"200000"`): remaining global demand volume in liters.

> [!TIP]
> **In-game hybrid mode for `PENDING` & `REJECTED` fill types:**
> Fill types of a mod map with status `"PENDING"` or `"REJECTED"` stay tradable in game through the local offline simulation. They trigger **no** 15 s online cooldown and **never** produce a `transaction_*.xml` for the client. As soon as a `"PENDING"` good is switched to `"APPROVED"` in the backend, it moves to online trading with the next sync (the previous offline stock is kept in the background for later offline phases).

> [!NOTE]
> **Anti-arbitrage & map spy architecture:**
> Neither backend nor client ever send fixed euro prices. Through the **map spy** (`getMapBasePricePerLiter`) the FS25 server determines the real local average price of the loaded map, including difficulty and season (`normalPrice`), and multiplies it by the `trend` factor (`price = normalPrice * trend`). In multiplayer `MarketDataSyncEvent.newFromServerState` sends these authoritative server prices to all connected clients.

---

### 3.4 Outgoing Transaction Export, Idempotency & 15 s Lock (`write/transaction_<date>_<counter>.xml`)
* **Path:** `modSettings/FS25_GlobalMarket/write/transaction_<YYYYMMDD_HHMMSS>_<counter>.xml` (e.g. `transaction_20261114_031500_1.xml`)
* **Writer:** `GlobalMarketSync.lua` (`GlobalMarket:exportTransaction`), after every online transaction of an `APPROVED` good that the FS25 server has checked and booked authoritatively.
* **Global 15-second transaction lock (`transactionCooldown = 15000 ms` via `g_time`):**
  After every online transaction the FS25 server blocks further online purchases and sales (`APPROVED`) server-wide for **15 seconds**, so client and backend can process the liter delta and mirror the updated market stock back.
* **Reader & idempotency (`GlobalMarketClient`):**
  The client reads the file and builds a globally unique `transaction_id` from its stable `client_id` and the file stem (`<clientId16>_<stem>`, `qualify_transaction_id`). It sends the delta to `POST /api/v1/market/transactions` and deletes the XML file once the backend has accepted it. If the request fails (backend unreachable, maintenance), the file stays in `write/` and is sent again on the next attempt; the idempotent `transaction_id` guarantees that it is never booked twice.
* **XML structure:**
  ```xml
  <?xml version="1.0" encoding="utf-8" standalone="no"?>
  <gmDataSync action="transaction">
      <entry fillType="WHEAT" amount="50000" type="BUY" />
  </gmDataSync>
  ```
* **Attributes of `<entry>`:**
  * `fillType` (`string`, required): internal GIANTS fill type name (e.g. `"WHEAT"`).
  * `amount` (`int`, required): traded amount in **whole liters** (`> 0`). Lua converts piece goods (pallets, big bags, bales) to their exact liter volume before export.
  * `type` (`string`, required):
    * `"BUY"` = the player buys from the market -> **the backend lowers the stock by `amount` liters.**
    * `"SELL"` = the player sells to the market -> **the backend raises the stock by `amount` liters.**

---

### 3.5 Cross-Server Delivery Contracts & Direct Offers (Stage 2: `contractAction` & `contractData`)

From `FS25_GlobalMarket v0.9.9.34` the mod supports cross-server exchange of player delivery contracts (`#25`) and `±10 %` direct offers through two complementary XML packets (enabled by `globalMarketOnline#contractsSupported="true"`):

* **Anti-arbitrage & real-time deadlines:** euro amounts are **never** transferred. Contracts use `baseTrendFactor` (`float`, relative to the local map spy normal price) + `bonusPct`; direct offers use `priceDeltaPct` (`-10..+10`, relative to the current spot price of the target map). Deadlines are kept in real time as `durationHours` (outgoing) and `remainingSeconds` (incoming).
* **Persistent server id (`serverInstanceId`):** every savegame creates a persistent 16-digit hex id in `globalMarket.xml`, so the mapping `(serverId, farmId)` stays stable across a data host failover.
* **Server secret per savegame (`serverSecret`, client `v0.9.16`+, backend API `2.8.0`+, `D-S-Agrarservice/GlobalMarketServer#25`, client `D-S-Agrarservice/GlobalMarketClient#9`, mod `D-S-Agrarservice/FS25_GlobalMarket#42`):** the `serverId` is not secret and therefore no proof. The backend registers an unknown `serverId` with its first action and issues a secret **once** (opaque token, max. `256` characters from `A-Z a-z 0-9 - _ . ~ + / =`). After that it requires the `X-Server-Secret` header on every request for this `serverId`, otherwise `403 SERVER_SECRET_INVALID`.
  * **Lua -> Client:** every `<request>` carries `serverSecret="..."` (empty or missing while none is known). Lua stores the secret in the savegame next to the `serverInstanceId`.
  * **Client -> Lua:** as long as the mod has not sent an issued secret itself, **every** `gmContractSync_*.xml` contains `<serverIdentity serverId="..." serverSecret="..." />` directly under the root. Lua accepts it only for its own `serverId` and overwrites an older value. If the mod loses the value (e.g. the game was closed without saving), the same client delivers it again.
  * **Client rules:** issued secrets are stored per backend and `serverId` in `tokens.vault`, never in logs, diagnostics or `settings.json`. A secret that has not been delivered yet takes precedence over the value from the XML (actions from before carry none or an old one); otherwise the XML value applies. If one of the two is rejected, the client tries the other once.
  * **Query without secret:** without a valid secret the client queries the board without `server_id` and uses it **only for its own display**. It is never written to the bridge: without own `serverId`s and active contracts, the merge in the mod would drop its own contracts including escrow. The mod receives the board with the answer to its next action and must therefore send `REQUEST_SYNC` as soon as it becomes data host **and** as soon as `contractsSupported` switches to `true`.
  * **Rejected (`403`):** the client discards the action and writes `<result ... status="REJECTED" reason="SERVER_SECRET_INVALID" />`, here also for `REQUEST_SYNC` and `ACK_SETTLEMENT`. Without a confirmed state the file contains only `<actionResults>`. **If `<contracts>` and `<directOffers>` are missing, Lua leaves its board unchanged.** Support can reset a savegame on the server; the next action registers it again.
  * **Foreign ids:** the backend sends `issuerServerId`, `contractorServerId` and `sellerServerId` only for the own savegame, otherwise `""`.

1. **Outgoing actions (`write/contractAction_<date>_<seq>.xml`, `action="contractAction"`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="contractAction">
       <request subAction="CREATE_CONTRACT" actionId="a3f901c48b2e7d10_12000_1" serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" farmId="1" farmName="Hof Meier [Dedi EU]" fillType="WHEAT" liters="50000" baseTrendFactor="1.00" bonusPct="12" durationHours="48" />
   </gmDataSync>
   ```
   Supported `subAction` values: `CREATE_CONTRACT`, `CANCEL_CONTRACT`, `ACCEPT_CONTRACT`, `DELIVER_CONTRACT`, `CREATE_OFFER`, `BUY_OFFER`, `CANCEL_OFFER`, `ACK_SETTLEMENT` (with `settlementIds="s1,s2"`), `REQUEST_SYNC`.

2. **Incoming sync (`read/gmContractSync_<ts>_<seq>.xml`, `action="contractData"`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="contractData">
       <serverIdentity serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" /> <!-- only until the mod sends it itself -->
       <contracts>
           <contract remoteId="c_101" origin="ONLINE" isNpc="false" issuerServerId="" issuerFarmId="1" issuerName="Nordhof" contractorServerId="" contractorFarmId="0" fillType="WHEAT" totalLiters="50000" deliveredLiters="0" baseTrendFactor="1.00" bonusPct="12" remainingSeconds="172800" status="OPEN" />
       </contracts>
       <directOffers>
           <offer remoteId="o_205" origin="ONLINE" isNpc="false" sellerServerId="" sellerFarmId="2" sellerName="Südhof" fillType="BARLEY" totalLiters="25000" remainingLiters="25000" priceDeltaPct="-5" allowPartial="true" remainingSeconds="86400" wasBale="false" wasPallet="false" status="OPEN" />
       </directOffers>
       <actionResults>
           <result actionId="a3f901c48b2e7d10_12000_1" subAction="BUY_OFFER" status="ACCEPTED" reason="" remoteId="o_205" grantedLiters="10000" baseTrendFactor="1.00" bonusPct="0" remainingSeconds="0" />
       </actionResults>
       <settlements>
           <settlement settlementId="set_901" type="CONTRACT_DELIVERY" targetServerId="a3f901c48b2e7d10" targetFarmId="1" remoteId="c_101" fillType="WHEAT" liters="20000" missingLiters="0" baseTrendFactor="1.00" priceDeltaPct="0" sourceLabel="#c_101 (Südhof)" />
       </settlements>
   </gmDataSync>
   ```
   Supported `settlement#type` values: `CONTRACT_DELIVERY`, `CONTRACT_COMPLETED_ISSUER`, `CONTRACT_EXPIRED_OPEN`, `CONTRACT_DEFAULT_REFUND`, `CONTRACT_PENALTY_DEBIT` (`15 %` penalty), `OFFER_SOLD`, `OFFER_RETURNED`. Lua processes every `settlementId` idempotently and acknowledges it with `ACK_SETTLEMENT`, but only after the savegame has been saved (as in 3.6). Unacknowledged settlements over one autosave interval are therefore normal; until then the client delivers them again regularly, and Lua books repeats only once.

   **Rejection reasons (`result#reason`):** `INVALID_REQUEST`, `UNKNOWN_SUB_ACTION`, `FILLTYPE_NOT_GLOBAL_APPROVED`, `LIMIT_REACHED` (20 open entries per farm), `NOT_FOUND`, `NOT_OWNER`, `OWN_LISTING`, `ALREADY_ACCEPTED`, `NOT_ACTIVE`, `ALREADY_DELIVERED`, `EXPIRED`, `OFFER_SOLD_OUT`, `INSUFFICIENT_LITERS`, `NOT_OPEN`, `RATE_LIMITED` (too many actions per minute), `CONTENT_NOT_SUPPORTED` (map not supported, 3.1.1); from the client: `SERVER_SECRET_INVALID`, `CONTRACTS_NOT_SUPPORTED`. `baseTrendFactor` is limited to `0.5..2.0`.

### 3.6 Cross-Server Used Vehicle Market (Stage 3: `vehicleAction` & `vehicleData`)

> **Status:** implemented. Mod: `FS25_GlobalMarket v0.11.0.25`–`v0.11.0.37` (`D-S-Agrarservice/FS25_GlobalMarket#36`, `#43`; testable without the client through the debug console command `gmTestOnlineVehicles`). Backend: API `2.9.0` (`D-S-Agrarservice/GlobalMarketServer#26`, `#35`, `/api/v1/vehicles/*`). Client: `0.9.17`+ (`D-S-Agrarservice/GlobalMarketClient#4`, `#11`). The local used vehicle market (stage 1) is finished in the mod from `FS25_GlobalMarket v0.10.0.5` (mod issue `D-S-Agrarservice/FS25_GlobalMarket#16`). Enabled through `globalMarketOnline#vehiclesSupported="true"` (same capability principle as `contractsSupported`): the client sets the flag only while it is connected and the backend reports `vehicles_supported: true` in `/api/v1/meta/status` (default `false`).

* **Relative prices:** `priceFactor` (`float`, `0.70..1.30`) relative to the vehicle's **local dealer value** (base game formula `Vehicle.calculateSellPrice` from new price, age, hours, damage and wear). Euro amounts are **never** transferred; every server calculates on its own. If the dealer values of two servers differ (e.g. a map or mod with its own shop prices), seller and buyer pay different euro amounts; that is intended.
* **Vehicle snapshot (`<vehicle>`):** `xmlFilename` in network form (`data/...`, `$pdlcdir$...`, `$moddir$FS25_Name/...`); for mods also `modName` + `modFileHash` (file hash from `g_modManager`; a modified mod with the same name has a different hash). Configurations by `saveId`, including custom paint (`color="r g b"`, `materialTemplate`). Condition: `ageMonths`, `operatingHours`, `damage` (`0..1`), `wear` (`0..1`). **Not** transferred: license plates, cargo, attached implements, mod-specific state outside the configurations.
* **Limits:** at most `64` `<config>` entries and `16 KB` (as JSON) per vehicle. The client checks both before sending and answers an oversized `CREATE_LISTING` itself with `REJECTED`, `reason="INVALID_REQUEST"`, so Lua returns the vehicle from escrow. At most `20` open online listings per farm (`LIMIT_REACHED`), separate from the 20 entries of the contract board (3.5).
* **Filtering in game:** the client passes all listings through. Lua shows only listings whose store item exists locally, whose mod hash matches and whose `saveId`s resolve exactly (no fallback to similar configurations).
* **Escrow & concurrency (as in stage 2):** on `CREATE_LISTING` Lua removes the vehicle from the world and keeps the snapshot locally as `PENDING_CREATE`; on `REJECTED`, withdrawal or expiry it is restored at the dealer pickup spot. On `BUY_LISTING` Lua does not charge the buyer on the action result; payment and delivery happen only through the `LISTING_BOUGHT` settlement (see below).
* **Deadlines:** outgoing `durationHours` (`1..168`), incoming `remainingSeconds` (real time, independent of the in-game month length).
* **One pool for all markets:** like stage 2, vehicle listings do not depend on `X-Market-Token`; the official market and all private markets share one pool. A market switch (3.1.2) leaves listings, escrow and open settlements untouched.
* **Local or online:** when listing, the player chooses "Local" (this server only, in-game months, no bridge traffic) or "Online" (this section). Own online listings come back in the snapshot and are sold to farms on the same server only through `BUY_LISTING`. Local NPC dealers never touch online listings.
* **Field mapping in the mod:** `ageMonths` = `Vehicle.age` (months), `operatingHours` = `operatingTime / 3 600 000`, `materialTemplate` = `materialTemplateName` of the configuration.
* **Server secret (as in 3.5, one secret per savegame for all boards):** vehicles use **the same savegame registration and the same secret** as contracts. The first action of an unknown `serverId` registers it, on whichever board; if the secret comes through `/vehicles/actions`, it reaches the mod the same way as in 3.5. All rules from 3.5 apply unchanged:
  * Every `<request>` in `vehicleAction_*.xml` carries `serverSecret="..."` (empty or missing while none is known). The client sends it only as the `X-Server-Secret` header (`POST /api/v1/vehicles/actions` and `GET /api/v1/vehicles/state?server_id=...`).
  * As long as the mod has not sent the issued secret itself, every `gmVehicleSync_*.xml` (and every `gmContractSync_*.xml`) contains `<serverIdentity serverId="..." serverSecret="..." />` directly under the root. Once the mod sends it on one board, it counts as delivered for all.
  * The client keeps secrets per backend and `serverId` in `tokens.vault`, shared by contracts and vehicles.
  * **Query without secret:** without a valid secret the client queries the board without `server_id` and uses it **only for its own display**. Such a board is never written to the bridge: without `serverId`, own listings would look foreign. The mod sends `REQUEST_SYNC` as soon as it becomes data host **and** as soon as `vehiclesSupported` switches to `true`.
  * **Rejected (`403 SERVER_SECRET_INVALID`):** the client writes `<result ... status="REJECTED" reason="SERVER_SECRET_INVALID" />`, also for `REQUEST_SYNC` and `ACK_SETTLEMENT`. Without a confirmed state the file contains only `<actionResults>`. **A missing `<listings>` leaves the board in Lua unchanged, an empty `<listings>` clears it.** Files with results only must therefore not contain an empty `<listings>`.
* **Foreign ids (masking):** the backend never sends another savegame's `serverId`. On foreign listings **`sellerServerId` and `createActionId` are empty (`""`)**, because `createActionId` starts with the seller's `serverId`. The client passes `""` through unchanged and never invents values. Lua treats listings with a non-empty `sellerServerId` as its own (e.g. for the limit of 200 foreign listings). In settlements `targetServerId` is always the own `serverId`.
* **No return without backend confirmation (`PENDING_CREATE`):** a listed vehicle stays in the seller server's escrow without a time limit (also across save / load and data host changes) until the backend has decided its fate:
  * `CREATE_LISTING` -> `ACCEPTED` (with `remoteId`): the listing is live. `REJECTED`: Lua restores the vehicle from the local snapshot. Every result carries `createActionId` (for `CREATE_LISTING` its own `actionId`, for `CANCEL_LISTING` the listing's).
  * Every own listing in the snapshot carries `createActionId` (the `actionId` of its `CREATE_LISTING` request). If the `actionResult` is missing, Lua matches a `PENDING_CREATE` to its `remoteId` through it. For this the client delivers a complete `gmVehicleSync_*.xml` with `<listings>` on **every** `REQUEST_SYNC`, even if nothing changed.
  * If a `PENDING_CREATE` remains without a result and without a listing after a `REQUEST_SYNC`, Lua sends `CANCEL_LISTING` with `createActionId` instead of `remoteId`. Only after the answer does Lua return the vehicle.
  * If a `CANCEL_LISTING` gets no answer for `120 s`, Lua sends it again with a **new** `actionId` (with `remoteId` or `createActionId`; from mod `v0.11.0.37` also for contract and offer withdrawals). The client forwards every repeat to the backend and does not drop it as a duplicate; only the same `actionId` is idempotent.
* **Answers to `CANCEL_LISTING` and `BUY_LISTING`:**
  * Open listing withdrawn: `ACCEPTED` with `<vehicle>`.
  * Listing **already withdrawn** by the same seller (the first answer may have been lost, e.g. a game crash before saving): `ACCEPTED` with `<vehicle>` again.
  * Listing **expired** or removed by an admin: `REJECTED`, `reason="EXPIRED"`; the vehicle comes with the `LISTING_EXPIRED` settlement. `BUY_LISTING` on such a listing: also `REJECTED`, `reason="EXPIRED"`.
  * Listing already sold: `REJECTED`, `reason="LISTING_SOLD"`; the payout follows as a `LISTING_SOLD` settlement.
  * `CANCEL_LISTING` by `createActionId` whose `CREATE_LISTING` never arrived or was rejected: `ACCEPTED`, `reason="NOT_CREATED"`, without `<vehicle>` (again on repeats). The backend blocks the `createActionId` permanently: a late `CREATE_LISTING` with this `actionId` gets `REJECTED`, `reason="NOT_CREATED"`; this result appears in `actionResults` right away, next to the cancel result.
  * Withdrawing a listing of another savegame or farm: `REJECTED`, `reason="NOT_OWNER"`.
  * An admin can remove an open listing; the seller then gets a normal `LISTING_EXPIRED` settlement.
* **Purchase only through settlement (`LISTING_BOUGHT`):** on `BUY_LISTING` the backend answers with an `actionResult` (`ACCEPTED` / `REJECTED`, feedback for the UI only) **and**, on success, with a `LISTING_BOUGHT` settlement for the buyer server (with `<vehicle>`, `priceFactor`, `buyActionId`). Lua charges the buyer and builds the vehicle **only** through this settlement; it is delivered again until `ACK_SETTLEMENT` and is therefore not lost on outages. Until then Lua reserves the purchase price against further purchases by the same farm. If there is no room at the dealer, the buyer server delivers later (Lua internal).
* **Ack only after saving:** Lua acknowledges settlements (`ACK_SETTLEMENT`, vehicles **and** contracts) only after the savegame has been saved. Unacknowledged settlements over a whole autosave interval or longer are normal; Lua books repeats only once. The client rewrites a `gmVehicleSync_*.xml` or `gmContractSync_*.xml` (3.5) with open settlements at most every `120 s` (and only when no unread file is left in `read/`), otherwise on every change.
* **Rejection reasons (`reason`):** from the backend `INVALID_REQUEST`, `UNKNOWN_SUB_ACTION`, `LISTING_NOT_FOUND`, `LISTING_SOLD`, `OWN_LISTING` (same server and farm), `LIMIT_REACHED`, `NOT_OWNER`, `EXPIRED`, `NOT_CREATED` (`REJECTED` for a `CREATE_LISTING` after its cancel; `ACCEPTED` for `CANCEL_LISTING` with `createActionId`), `RATE_LIMITED`, `CONTENT_NOT_SUPPORTED` (3.1.1, or a vehicle of a mod that is not supported); from the client `SERVER_SECRET_INVALID`, `VEHICLES_NOT_SUPPORTED` (the backend does not offer the vehicle market), `INVALID_REQUEST` (limits above exceeded). `LISTING_BUSY` is reserved for auctions and never sent.
* **JSON mapping (Client <-> Backend):** the JSON mirrors the XML 1:1 (camelCase attribute = snake_case field). `<vehicle>` is a **nested `vehicle` object** in the request (`CREATE_LISTING`), in every listing, in results and in settlements. `<config>` elements become `vehicle.configurations[]` with `name`, `save_id`, `is_active`, `is_bought`, `color` (`[r, g, b]` or missing; in XML `color="r g b"`) and `material_template`. `mod_name` / `mod_file_hash` are missing for base game and DLC. Settlements carry `create_action_id` (`LISTING_SOLD`, `LISTING_EXPIRED`), `buy_action_id` (`LISTING_BOUGHT`), `buyer_name` (`LISTING_SOLD`) and `seller_name` (`LISTING_BOUGHT`); unused fields are `""` (also `""` in XML). Vehicle settlement ids start with `vs_` and are acknowledged through `/vehicles/actions` (`set_` belongs to contracts). The client does not use the optional query parameters `limit` and `compact`; it always passes the complete board through.

1. **Outgoing actions (`write/vehicleAction_<date>_<seq>.xml`, `action="vehicleAction"`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="vehicleAction">
       <request subAction="CREATE_LISTING" actionId="a3f901c48b2e7d10_15000_1" serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" farmId="1" farmName="Hof Meier [Dedi EU]" saleMode="FIXED" priceFactor="1.10" durationHours="72">
           <vehicle xmlFilename="$moddir$FS25_ExampleTractor/tractor.xml" modName="FS25_ExampleTractor" modFileHash="3f1c...e9" group="DRIVABLES" ageMonths="26" operatingHours="412.5" damage="0.18" wear="0.31">
               <config name="wheel" saveId="3" isActive="true" isBought="true" />
               <config name="baseColor" saveId="4" isActive="true" isBought="true" color="0.62 0.05 0.04" materialTemplate="" />
           </vehicle>
       </request>
   </gmDataSync>
   ```
   Supported `subAction` values: `CREATE_LISTING` (with `<vehicle>`), `CANCEL_LISTING` (`remoteId`, or `createActionId` when reconciling a `PENDING_CREATE`), `BUY_LISTING` (`remoteId`), `ACK_SETTLEMENT` (`settlementIds="vs_1,vs_2"`), `REQUEST_SYNC`. `saleMode` is always `FIXED` for now; `AUCTION` is reserved for a later stage.

2. **Incoming sync (`read/gmVehicleSync_<ts>_<seq>.xml`, `action="vehicleData"`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="vehicleData">
       <serverIdentity serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" /> <!-- only until the mod sends it itself -->
       <listings>
           <listing remoteId="v_301" createActionId="" saleMode="FIXED" sellerServerId="" sellerFarmId="1" sellerName="Nordhof" priceFactor="1.12" remainingSeconds="259200" status="OPEN"> <!-- foreign listing: ids masked -->
               <vehicle xmlFilename="data/vehicles/fendt/vario700/vario700.xml" group="DRIVABLES" ageMonths="14" operatingHours="230" damage="0.05" wear="0.12">
                   <config name="motor" saveId="2" isActive="true" isBought="true" />
               </vehicle>
           </listing>
           <listing remoteId="v_305" createActionId="a3f901c48b2e7d10_15000_1" saleMode="FIXED" sellerServerId="a3f901c48b2e7d10" sellerFarmId="1" sellerName="Hof Meier [Dedi EU]" priceFactor="1.1" remainingSeconds="258000" status="OPEN"> <!-- own listing -->
               <vehicle xmlFilename="$moddir$FS25_ExampleTractor/tractor.xml" modName="FS25_ExampleTractor" modFileHash="3f1c...e9" group="DRIVABLES" ageMonths="26" operatingHours="412.5" damage="0.18" wear="0.31">
                   <config name="wheel" saveId="3" isActive="true" isBought="true" />
                   <config name="baseColor" saveId="4" isActive="true" isBought="true" color="0.62 0.05 0.04" materialTemplate="" />
               </vehicle>
           </listing>
       </listings>
       <actionResults>
           <result actionId="a3f901c48b2e7d10_15000_2" subAction="BUY_LISTING" status="ACCEPTED" reason="" remoteId="v_301" createActionId="" remainingSeconds="0">
               <vehicle xmlFilename="data/vehicles/fendt/vario700/vario700.xml" group="DRIVABLES" ageMonths="14" operatingHours="230" damage="0.05" wear="0.12">
                   <config name="motor" saveId="2" isActive="true" isBought="true" />
               </vehicle>
           </result>
           <result actionId="a3f901c48b2e7d10_16000_1" subAction="CANCEL_LISTING" status="ACCEPTED" reason="NOT_CREATED" remoteId="" createActionId="a3f901c48b2e7d10_12000_4" remainingSeconds="0" />
       </actionResults>
       <settlements>
           <settlement settlementId="vs_77" type="LISTING_SOLD" targetServerId="a3f901c48b2e7d10" targetFarmId="1" remoteId="v_288" createActionId="a3f901c48b2e7d10_9000_3" buyActionId="" priceFactor="1.05" buyerName="Südhof" sellerName="" />
           <settlement settlementId="vs_78" type="LISTING_BOUGHT" targetServerId="a3f901c48b2e7d10" targetFarmId="2" remoteId="v_301" createActionId="" buyActionId="a3f901c48b2e7d10_15000_2" priceFactor="1.12" buyerName="" sellerName="Nordhof">
               <vehicle xmlFilename="data/vehicles/fendt/vario700/vario700.xml" group="DRIVABLES" ageMonths="14" operatingHours="230" damage="0.05" wear="0.12">
                   <config name="motor" saveId="2" isActive="true" isBought="true" />
               </vehicle>
           </settlement>
       </settlements>
   </gmDataSync>
   ```
   Supported `settlement#type` values: `LISTING_SOLD` (the seller server pays out `priceFactor × dealer value` locally), `LISTING_EXPIRED` (with `<vehicle>`; the seller server restores the vehicle), `LISTING_BOUGHT` (with `<vehicle>`; the buyer server charges `priceFactor × dealer value` and builds the vehicle). `CANCEL_LISTING` results with `status="ACCEPTED"` also contain the `<vehicle>` for restoring it (except with `reason="NOT_CREATED"`). `LISTING_SOLD` and `LISTING_EXPIRED` also carry the listing's `createActionId`, so the seller server can match a listing whose `CREATE_LISTING` result was lost (`remoteId` still unknown locally). Lua processes every `settlementId` idempotently and acknowledges it with `ACK_SETTLEMENT` (after saving, see above). The client writes floats without trailing zeros (`230`, `1.1`) and a `<vehicle>` without `<config>` as an empty element (`<vehicle ... />`).

### 3.7 Cross-Server Animal Market (Stage 4: `animalAction` & `animalData`)

> **Status:** implemented on all three sides (spec drafted by the mod side, 2026-11-30). Client: released in `0.9.20-beta`, including the client's mock mode, which simulates the animal market so the mod side can test without a backend. Mod: implemented from `FS25_GlobalMarket v0.11.0.59` and tested against the client's mock mode (2026-11-30). Backend: released in server `v2.14.0`; tested end to end in game against the dev server (single player and dedicated server, 2026-12-01). Mod: `D-S-Agrarservice/FS25_GlobalMarket#37`. Backend: `D-S-Agrarservice/GlobalMarketServer#28` (`/api/v1/animals/*`). Client: `D-S-Agrarservice/GlobalMarketClient#7`. The local animal market (fixed price, great demand, auctions, NPC dealers) is finished in the mod from `FS25_GlobalMarket v0.11.0.16` and tested in game (`D-S-Agrarservice/FS25_GlobalMarket#15`). Enabled through `globalMarketOnline#animalsSupported="true"` (same capability principle as `contractsSupported` / `vehiclesSupported`): the client sets the flag only while it is connected and the backend reports `animals_supported: true` in `/api/v1/meta/status` (default `false`).

The flow deliberately matches the used vehicle market (3.6): the same sub-actions, the same escrow, reconciliation and settlement rules, the same server secret. Differences exist only in the content (`<animals>` instead of `<vehicle>`), the price range and the delivery on the buyer side. Anything not stated otherwise here works as in 3.6.

* **Relative prices:** `priceFactor` (`float`, `0.80..2.00`, as in the local animal market) relative to the **local dealer value of exactly these animals**: the dealer's sell price for breed and age × health factor (horses also fitness), multiplied by the number of animals. Euro amounts are **never** transferred; every server calculates on its own. Different dealer prices on two servers (map, mods) are intended.
* **Animal snapshot (`<animals>`):** exactly one herd (cluster) of one breed. Required attributes:
  * `subType` (`string`): breed name as in the savegame, e.g. `COW_HOLSTEIN`, `PIG_LANDRACE`, `HORSE_GRAY`.
  * `type` (`string`): animal type, e.g. `COW`, `PIG`, `HORSE`. Only for display and filtering in client and backend; `subType` is authoritative.
  * `numAnimals` (`int`, `1..250`), `age` (`int`, months `0..60`), `health` (`int`, `0..100`), `reproduction` (`int`, `0..100`, pregnancy progress).
  * **Breed-specific values:** further attributes the game stores for this breed, e.g. for horses `name`, `fitness`, `riding`, `dirt`, and pack animals' own values. Lua writes the `<animals>` element with the **cluster's own save function** (`AnimalCluster:saveToXMLFile`) and reads it back on the target server with `loadFromXMLFile`. Pack and mod breeds are covered without special cases.
  * **Client and backend pass all attributes of `<animals>` through unchanged.** The required attributes are validated; all others end up as text pairs in the field `extra`. Limits: at most `16` extra attributes, name `^[A-Za-z][A-Za-z0-9_]{0,31}$`, value at most `128` characters. If a `CREATE_LISTING` exceeds them, the client answers it itself with `REJECTED`, `reason="INVALID_REQUEST"`.
  * **Not** transferred: origin barn, ids of individual animals, feed or barn state.
* **Whole listings:** a listing is always bought completely (all `numAnimals`), as in the local animal market. Horses and other single-animal breeds have `numAnimals="1"`.
* **Filtering in game:** the client passes all listings through. Lua shows only listings whose `subType` exists locally (map, DLC, pack, mod). If the breed is missing, the listing stays invisible; own listings with a breed missing locally stay in escrow.
* **Limits:** at most `20` open online animal listings per farm (`LIMIT_REACHED`), separate from contracts (3.5) and vehicles (3.6).
* **Deadlines:** outgoing `durationHours` (`1..168`), incoming `remainingSeconds` (real time). Animals in escrow do not age and their pregnancy does not progress (as locally).
* **Escrow & reconciliation (as in 3.6):** on `CREATE_LISTING` Lua takes the animals out of the barn or livestock trailer and keeps the snapshot as `PENDING_CREATE`, without a time limit, until the backend has decided. `createActionId`, reconciliation through `REQUEST_SYNC`, `CANCEL_LISTING` by `remoteId` or `createActionId`, the repeat after `120 s` with a new `actionId`, and all answers to `CANCEL_LISTING` / `BUY_LISTING` (including `NOT_CREATED`, `EXPIRED`, `LISTING_SOLD`, `NOT_OWNER`) work exactly as in 3.6; where 3.6 says `<vehicle>`, read `<animals>`. Return to the seller as locally: origin barn, otherwise a barn of the same breed, otherwise the pickup slot at the livestock dealer.
* **Purchase only through settlement (`LISTING_BOUGHT`, as in 3.6):** Lua charges the buyer and delivers the animals only through this settlement. Delivery on the buyer side follows the buyer's choice in game and is purely local: into a matching own barn (plus the base game transport fee) or into the pickup slot at the livestock dealer (for loading onto a livestock trailer). The choice is **not** transferred. Until the settlement Lua reserves the purchase price against further purchases by the same farm.
* **Ack only after saving** and repeated delivery of open settlements: as in 3.6.
* **Server secret (as in 3.5 / 3.6):** the same savegame registration and the same secret for all three boards. `<serverIdentity>` also appears in every `gmAnimalSync_*.xml` as long as the mod has not sent the secret itself. The mod sends `REQUEST_SYNC` as soon as it becomes data host **and** as soon as `animalsSupported` switches to `true`.
* **Foreign ids (masking, as in 3.6):** on foreign listings `sellerServerId` and `createActionId` are empty (`""`). Lua treats listings with a non-empty `sellerServerId` as its own.
* **A missing `<listings>` leaves the board in Lua unchanged, an empty `<listings>` clears it** (as in 3.6). Files with results only must not contain an empty `<listings>`.
* **Local or online:** when listing, the player chooses "Local" (in-game months, no bridge traffic) or "Online". Local NPC dealers never touch online listings. Online auctions (`saleMode="AUCTION"`) are described in 3.8; without `animalAuctionsSupported` `saleMode` is always `FIXED`.
* **Animal system mods** (e.g. EAS, RealisticLivestock): for now the animal market is switched off there, locally and online; Lua writes no `animalAction` files. Support is planned (`D-S-Agrarservice/FS25_GlobalMarket#55`); they are excluded only because the integration is not done yet.
  * The limits of this section follow the base game: `AnimalCluster` clamps `age` to `0..60` months on load and on aging and sends it with 6 bits in multiplayer. With the integration of such mods, the `<animals>` format and its limits (age, herd size, extra values) are extended together in this spec, the client and the backend.
* **Rejection reasons (`reason`):** as in 3.6 (`INVALID_REQUEST`, `UNKNOWN_SUB_ACTION`, `LISTING_NOT_FOUND`, `LISTING_SOLD`, `OWN_LISTING`, `LIMIT_REACHED`, `NOT_OWNER`, `EXPIRED`, `NOT_CREATED`, `RATE_LIMITED`, `CONTENT_NOT_SUPPORTED`); from the client `SERVER_SECRET_INVALID`, `ANIMALS_NOT_SUPPORTED`, `INVALID_REQUEST` (limits above exceeded).
* **JSON mapping (Client <-> Backend):** as in 3.6 (camelCase attribute = snake_case field). `<animals>` becomes the nested object `animals` with `sub_type`, `type`, `num_animals`, `age`, `health`, `reproduction` and `extra` (object of text pairs, e.g. `{"name": "Blitz", "fitness": "80"}`). The client writes `extra` back as attributes on `<animals>`. Animal settlement ids start with `as_` and are acknowledged through `/animals/actions`. Routes: `GET /api/v1/animals/state?server_id=...` and `POST /api/v1/animals/actions` (baseline in `D-S-Agrarservice/GlobalMarketServer#28`).

1. **Outgoing actions (`write/animalAction_<date>_<seq>.xml`, `action="animalAction"`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="animalAction">
       <request subAction="CREATE_LISTING" actionId="a3f901c48b2e7d10_17000_1" serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" farmId="1" farmName="Hof Meier [Dedi EU]" saleMode="FIXED" priceFactor="1.15" durationHours="72">
           <animals subType="HORSE_GRAY" type="HORSE" numAnimals="1" age="38" health="96" reproduction="0" name="Blitz" fitness="82" riding="64" dirt="10" />
       </request>
   </gmDataSync>
   ```
   Supported `subAction` values: `CREATE_LISTING` (with `<animals>`), `CANCEL_LISTING` (`remoteId`, or `createActionId` when reconciling a `PENDING_CREATE`), `BUY_LISTING` (`remoteId`), `ACK_SETTLEMENT` (`settlementIds="as_1,as_2"`), `REQUEST_SYNC`.

2. **Incoming sync (`read/gmAnimalSync_<ts>_<seq>.xml`, `action="animalData"`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="animalData">
       <serverIdentity serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" /> <!-- only until the mod sends it itself -->
       <listings>
           <listing remoteId="a_401" createActionId="" saleMode="FIXED" sellerServerId="" sellerFarmId="2" sellerName="Nordhof" priceFactor="1.2" remainingSeconds="172800" status="OPEN"> <!-- foreign listing: ids masked -->
               <animals subType="COW_HOLSTEIN" type="COW" numAnimals="8" age="26" health="100" reproduction="45" />
           </listing>
           <listing remoteId="a_405" createActionId="a3f901c48b2e7d10_17000_1" saleMode="FIXED" sellerServerId="a3f901c48b2e7d10" sellerFarmId="1" sellerName="Hof Meier [Dedi EU]" priceFactor="1.15" remainingSeconds="259000" status="OPEN"> <!-- own listing -->
               <animals subType="HORSE_GRAY" type="HORSE" numAnimals="1" age="38" health="96" reproduction="0" name="Blitz" fitness="82" riding="64" dirt="10" />
           </listing>
       </listings>
       <actionResults>
           <result actionId="a3f901c48b2e7d10_17000_2" subAction="BUY_LISTING" status="ACCEPTED" reason="" remoteId="a_401" createActionId="" remainingSeconds="0" />
           <result actionId="a3f901c48b2e7d10_18000_1" subAction="CANCEL_LISTING" status="ACCEPTED" reason="" remoteId="a_399" createActionId="a3f901c48b2e7d10_12000_7" remainingSeconds="0">
               <animals subType="PIG_LANDRACE" type="PIG" numAnimals="20" age="14" health="90" reproduction="0" />
           </result>
       </actionResults>
       <settlements>
           <settlement settlementId="as_51" type="LISTING_SOLD" targetServerId="a3f901c48b2e7d10" targetFarmId="1" remoteId="a_388" createActionId="a3f901c48b2e7d10_9000_5" buyActionId="" priceFactor="1.1" buyerName="Südhof" sellerName="" />
           <settlement settlementId="as_52" type="LISTING_BOUGHT" targetServerId="a3f901c48b2e7d10" targetFarmId="2" remoteId="a_401" createActionId="" buyActionId="a3f901c48b2e7d10_17000_2" priceFactor="1.2" buyerName="" sellerName="Nordhof">
               <animals subType="COW_HOLSTEIN" type="COW" numAnimals="8" age="26" health="100" reproduction="45" />
           </settlement>
       </settlements>
   </gmDataSync>
   ```
   Supported `settlement#type` values: `LISTING_SOLD` (the seller server pays out `priceFactor × dealer value` locally; the dealer value is calculated from its own escrow snapshot), `LISTING_EXPIRED` (with `<animals>`; the seller server returns the animals), `LISTING_BOUGHT` (with `<animals>`; the buyer server charges `priceFactor × dealer value` and delivers the animals). `CANCEL_LISTING` results with `status="ACCEPTED"` also contain `<animals>` (except with `reason="NOT_CREATED"`). Lua processes every `settlementId` idempotently and acknowledges it with `ACK_SETTLEMENT` after saving. The client writes floats without trailing zeros (`1.2`).

3. **Decisions on the former open points (2026-11-30, client view, baseline posted on `D-S-Agrarservice/GlobalMarketServer#28`):**
   * The backend accepts any `subType` matching `^[A-Z][A-Z0-9_]{0,63}$` (pack and mod breeds); there is no list of known breeds. Lua filters.
   * At most `250` animals per listing (`numAnimals`).
   * `gmAnimalSync_*` is its own file name class with its own retention limit of `32` unread files, like `gmVehicleSync_*`.

### 3.8 Cross-Server Animal Auctions (extension of 3.7)

> **Status:** implemented on all three sides (spec drafted by the mod side, 2026-11-30); not yet tested end to end against a real backend. Client: released in `0.9.20-beta`, including auctions in the mock mode (foreign bidders, outbid and raise refunds, late-bid extension, buy-now, end of auction). Mod: implemented from `FS25_GlobalMarket v0.11.0.60` and tested against the client's mock mode (2026-11-30). Backend: released in server `v2.15.0` (2026-12-02); `animal_auctions_supported` is `true` only when the server enables both animals and animal auctions. Mod: `D-S-Agrarservice/FS25_GlobalMarket#57`. Client: `D-S-Agrarservice/GlobalMarketClient#7`. Backend: `D-S-Agrarservice/GlobalMarketServer#49`. The local animal auctions are finished in the mod from `FS25_GlobalMarket v0.11.0.15` and tested in game (`D-S-Agrarservice/FS25_GlobalMarket#15`). Enabled through its own capability `globalMarketOnline#animalAuctionsSupported="true"`, so a backend can offer fixed-price animal listings (3.7) without auctions: the client sets the flag only while it is connected and the backend reports `animal_auctions_supported: true` in `/api/v1/meta/status` (default `false`). Without the flag Lua offers online animal listings with a fixed price only.

Auctions use the files, sub-actions, escrow, reconciliation, settlements and the server secret of 3.7. Only the differences are described here. The rules are those of the local animal auctions; the backend runs the auction, because bidders on several servers bid at the same time.

* **Rules (all values are factors relative to the local dealer value, as in 3.7):**
  * `startFactor` `0.50..1.50`; `buyNowFactor` `0` (none) or `startFactor + 0.05 .. 2.50`; `durationHours` `6`, `12`, `24` or `48` (real time).
  * Minimum bid: `startFactor` without a bid, otherwise `highFactor + 0.05`. Highest possible bid `2.50`. While the buy-now price is available (no bid has reached it), a bid must stay below `buyNowFactor`; buy-now is a `BUY_LISTING` (see below).
  * **Late bids:** a bid accepted with less than `300 s` left moves the end to `300 s` after this bid, so other bidders can still react.
  * An auction with bids cannot be withdrawn (`CANCEL_LISTING` -> `REJECTED`, `reason="AUCTION_HAS_BIDS"`). Without a bid it ends with `LISTING_EXPIRED` (animals back to the seller).
  * Only players bid. The NPC bidders of the local auctions stay local. A farm can bid on auctions of other farms of its own server, not on its own (`OWN_LISTING`).
  * At most `20` active bids per farm (`LIMIT_REACHED`); auction listings count towards the `20` open online animal listings per farm of 3.7.
* **Listing (`CREATE_LISTING`):** `saleMode="AUCTION"`, `priceFactor` = start factor, optional `buyNowFactor`, `durationHours` from the list above, `<animals>` as in 3.7.
* **Bidding (new sub-action `PLACE_BID`):** `remoteId`, `bidFactor`, `farmId`, `farmName`. Every accepted bid stands on its own. To raise, the farm sends a new `PLACE_BID`; its earlier bid then ends with `BID_REFUND` (`reason="RAISED"`); until that refund Lua holds both amounts. Results: `ACCEPTED` (with the new `remainingSeconds`) or `REJECTED` with `BID_TOO_LOW`, `EXPIRED`, `LISTING_NOT_FOUND`, `OWN_LISTING`, `LIMIT_REACHED`, `NOT_AN_AUCTION` or `INVALID_REQUEST` (bid at or above an available buy-now price, outside the range).
* **Buy-now (`BUY_LISTING` on an auction):** only while the buy-now price is available, otherwise `REJECTED` with `reason="BUY_NOW_UNAVAILABLE"`. Ends the auction at once at `buyNowFactor`; all open bids end with `BID_REFUND` (`reason="AUCTION_ENDED"`).
* **Money on the bidder's server:** Lua reserves the amount of the bid (`bidFactor` x local dealer value) when it sends `PLACE_BID` or a buy-now `BUY_LISTING`, takes it into escrow on `ACCEPTED` and releases the reservation on `REJECTED`. Money comes back **only** through `BID_REFUND`; the win comes **only** through `LISTING_BOUGHT` (`buyActionId` = `actionId` of the winning `PLACE_BID` or of the buy-now `BUY_LISTING`, `priceFactor` = winning factor). If the `ACCEPTED` result was lost, Lua charges the amount with `LISTING_BOUGHT` and ignores a `BID_REFUND` without escrow. **Every accepted bid ends with exactly one settlement: `BID_REFUND` or `LISTING_BOUGHT`.**
* **Delivery to the winner:** as with the local auctions: into the winner's barns (plus the transport fee for the animals placed there), what does not fit into the pickup box at the animal dealer. The choice of 3.7 (barn or pickup) does not exist for auctions; it is purely local anyway.
* **Seller:** `LISTING_SOLD` with `priceFactor` = winning factor (seller server pays `priceFactor` x its own escrow dealer value), `LISTING_EXPIRED` without a bid.
* **Board (`<listing>` with `saleMode="AUCTION"`):** additional attributes `startFactor`, `buyNowFactor` (`0` = none), `buyNowAvailable` (`bool`), `highFactor` (`0` = no bid yet), `bidCount`, `highBidServerId` and `highBidFarmId`. `priceFactor` carries the current factor (highest bid, otherwise start). **Masking:** `highBidServerId` / `highBidFarmId` are filled only on the server whose farm holds the highest bid, elsewhere `""` / `0`, like the seller ids in 3.6.
* **New settlement `BID_REFUND`:** `settlementId` (`as_...`), `targetServerId`, `targetFarmId`, `remoteId`, `bidActionId` (the `actionId` of the refunded bid), `priceFactor` (factor of the refunded bid), `reason` (`OUTBID`, `RAISED`, `AUCTION_ENDED`, `CANCELLED` when the backend removes the auction). No `<animals>`. Delivered until `ACK_SETTLEMENT` and acknowledged after saving, like every other settlement.
* **New reasons:** `BID_TOO_LOW`, `AUCTION_HAS_BIDS`, `BUY_NOW_UNAVAILABLE`, `NOT_AN_AUCTION`; from the client `AUCTIONS_NOT_SUPPORTED`.
* **JSON mapping (Client <-> Backend):** as in 3.7 (camelCase attribute = snake_case field): `start_factor`, `buy_now_factor`, `buy_now_available`, `high_factor`, `bid_count`, `high_bid_server_id`, `high_bid_farm_id`, `bid_factor`; settlement fields `bid_action_id` and `reason`.

1. **Outgoing actions (`write/animalAction_<date>_<seq>.xml`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="animalAction">
       <request subAction="CREATE_LISTING" actionId="a3f901c48b2e7d10_17000_3" serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" farmId="1" farmName="Hof Meier [Dedi EU]" saleMode="AUCTION" priceFactor="0.80" buyNowFactor="1.60" durationHours="24">
           <animals subType="COW_HOLSTEIN" type="COW" numAnimals="12" age="30" health="100" reproduction="60" />
       </request>
       <request subAction="PLACE_BID" actionId="a3f901c48b2e7d10_17000_4" serverId="a3f901c48b2e7d10" serverSecret="Jx3k...Q8w" farmId="2" farmName="Nordhof [Dedi EU]" remoteId="a_512" bidFactor="1.05" />
   </gmDataSync>
   ```

2. **Incoming sync (`read/gmAnimalSync_<ts>_<seq>.xml`):**
   ```xml
   <?xml version="1.0" encoding="utf-8" standalone="no"?>
   <gmDataSync action="animalData">
       <listings>
           <listing remoteId="a_512" createActionId="" saleMode="AUCTION" sellerServerId="" sellerFarmId="3" sellerName="Südhof" priceFactor="1.05" startFactor="0.80" buyNowFactor="1.60" buyNowAvailable="true" highFactor="1.05" bidCount="3" highBidServerId="a3f901c48b2e7d10" highBidFarmId="2" remainingSeconds="5400" status="OPEN">
               <animals subType="COW_HOLSTEIN" type="COW" numAnimals="12" age="30" health="100" reproduction="60" />
           </listing>
       </listings>
       <actionResults>
           <result actionId="a3f901c48b2e7d10_17000_4" subAction="PLACE_BID" status="ACCEPTED" reason="" remoteId="a_512" createActionId="" remainingSeconds="5400" />
       </actionResults>
       <settlements>
           <settlement settlementId="as_77" type="BID_REFUND" targetServerId="a3f901c48b2e7d10" targetFarmId="1" remoteId="a_512" createActionId="" buyActionId="" bidActionId="a3f901c48b2e7d10_16000_9" priceFactor="1.00" reason="OUTBID" buyerName="" sellerName="Südhof" />
       </settlements>
   </gmDataSync>
   ```

3. **Decisions on the open points (2026-11-30, client view, posted on `D-S-Agrarservice/FS25_GlobalMarket#57`; the backend can still object on `D-S-Agrarservice/GlobalMarketServer#28`):**
   * **Late bids:** `300 s` stays. The client polls `/animals/state` with the backend's `poll_interval_sec` (`2..120 s`, default `10 s`), so other bidders see a late bid well inside the window.
   * **Active bids:** at most `20` per farm. The mod checks this before sending a bid (from `FS25_GlobalMarket v0.11.0.65`); a raise on an auction the farm already bids on and buy-now don't count.
   * **Raising:** a raise is a new bid; the farm's earlier bid ends with `BID_REFUND`, `reason="RAISED"`.
   * **`buyNowAvailable`:** a bid at or above an available buy-now price is rejected (`INVALID_REQUEST`), so no bid can reach it. The flag stays `true` for the whole auction whenever `buyNowFactor > 0`. It stays in the format, so a backend could later hide buy-now after the first bid without a format change.
   * **No capability:** if Lua sends `saleMode="AUCTION"` or `PLACE_BID` while `animalAuctionsSupported` is not `true`, the client answers it itself with `REJECTED`, `reason="AUCTIONS_NOT_SUPPORTED"`; Lua releases the escrow or the bid reservation. `PLACE_BID` in a `vehicleAction` file is not a known sub-action and is dropped.
   * **Auction removed by the backend:** the bidders get `BID_REFUND` with `reason="CANCELLED"`, the seller gets `LISTING_EXPIRED` with `<animals>`, as with an auction without bids.
   * **No automatic repeat of `PLACE_BID`:** the `120 s` repeat with a new `actionId` (3.6) would place a second bid. A `PLACE_BID` without a result is cleared by `REQUEST_SYNC` and the settlements (`BID_REFUND` or `LISTING_BOUGHT`), as described above for a lost `ACCEPTED`.
   * **Local checks in the client** before anything is sent: for `AUCTION`, `priceFactor` (start) `0.50..1.50`, `buyNowFactor` `0` or `start + 0.05 .. 2.50`, `durationHours` `6`, `12`, `24` or `48`; for `PLACE_BID`, a non-empty `remoteId` and `bidFactor` `0.50..2.50`. Violations get `REJECTED`, `reason="INVALID_REQUEST"`. Whether a bid is high enough only the backend decides (`BID_TOO_LOW`).
   * **Attributes on the mod side:** the client writes the auction attributes of a `<listing>` only for `saleMode="AUCTION"`, and `bidActionId` / `reason` of a `<settlement>` only when they are set (`BID_REFUND`).

---

## 4. In-Game HUD Status Icon (`GameInfoDisplay`)

Left of the top right HUD bar the mod shows the current connection state of `GlobalMarketClient` as a colored icon (can be switched off in the mod settings):

| Color | RGB value | Meaning |
| :--- | :--- | :--- |
| **Green** | `0.3, 0.8, 0.0` | Local `GlobalMarketClient` is running (`timestamp` current), `isConnected="true"`, and this player client holds the **data host token**. |
| **Orange** | `1.0, 0.5, 0.0` | Local `GlobalMarketClient` is running and `isConnected="true"`, but another player currently holds the data host token (**standby / failover ready**). |
| **Red** | `1.0, 0.0, 0.0` | Local `GlobalMarketClient` is running but reports `isConnected="false"` (no connection to the backend). |
| **Gray** | `0.5, 0.5, 0.5` | No local `GlobalMarketClient` active (offline mode, or a regular MP client without its own companion app). |

* **Pulse:** on every processed `gmDataSync_*.xml` packet the HUD icon pulses for `2 seconds` (if `isIconPulseActive` is enabled in the settings).

---

## 5. Console Commands for Testing the Interface in Game

File polling in `GlobalMarket.lua` is active by default (`GlobalMarket.ENABLE_ONLINE_SYNC = true`) and starts automatically on player clients / hosts as soon as the mission has fully started (`g_currentMission.isMissionStarted == true`).

With the **GM debug mode** enabled (`GlobalMarketSettings.current.isDebugActive == true` in the in-game settings), the FS25 developer console (`^` / `~`) offers these bridge-related commands:
1. **`gmToggleOnlineSync [true|false]`**: switches online synchronization on or off at runtime (needs server / admin rights; switching off restores the saved offline market stock immediately).
2. **`gmTestStatus <0|1|2|3>`**: simulates the 4 HUD icon states locally (`0 = gray / off`, `1 = orange / standby`, `2 = green / data host`, `3 = red / backend disconnected`).
3. **`gmTestBranding <0|off | 1 [logoFile] | 2 [marketName] | 3 [marketName] [logoFile]>`**: tests the online branding tiers including the `.dds` logo reload live in the open market menu, without a backend round trip.
4. **`gmTestNotice <planned [minutes] [duration] | restart [minutes] | info [text] | maintenance [minutes left] | unsupported | off>`**: shows a backend notice or offline reason (3.1.3) without a client.
5. **`gmTestOnlineContracts <on|off|mock|secret|secretoff|reject>`**: tests the stage 2 capability and mock packets (3.5).
6. **`gmTestOnlineVehicles`**: tests the stage 3 vehicle market without a client (3.6).

The mod has further `gm*` commands for its local markets (vehicles, animals, auctions, great demand, storage); they do not touch the bridge and are documented in the mod repository.

---

## 6. Rust Reference Implementation (`GlobalMarketClient`)

The production implementation of the XML bridge lives in the `GlobalMarketClient` repository under `src-tauri/src/` and uses `quick-xml` (streaming reader and escaping without DOM overhead) and `serde`. The source files are the reference; this section only points to them, so it cannot drift from the code:

| Topic | Source |
| :--- | :--- |
| Path resolution per OS and edition (`BridgePaths`, `resolve_bridge_paths`) | `src-tauri/src/bridge/paths.rs` |
| Reading `write/` packets (`IncomingPacket`: `UpdateWhitelist`, `Transactions`, `ContractActions`, `VehicleActions`, `AnimalActions`, `SelectMarket`, `IgnoredUnknownAction`), writing `read/` files and the heartbeat, retention limits, atomic writes | `src-tauri/src/bridge/xml.rs` |
| Main loop: polling, backend calls, retries, capability flags, map / identity handling | `src-tauri/src/bridge/coordinator.rs` |
| Offline reasons and server notices (3.1.3) | `src-tauri/src/bridge/notice.rs` |
| Logo conversion to `.dds` (3.1) | `src-tauri/src/bridge/dds.rs` |
| Backend DTOs (`MarketItemDto`, `TransactionRequest`, contract / vehicle / animal DTOs, `LoadedMap`) | `src-tauri/src/api/types.rs` |
| Animal market and auctions: HTTP routes, bridge logic, mock simulation | `src-tauri/src/api/fastapi/animals.rs`, `src-tauri/src/bridge/coordinator/animals.rs`, `src-tauri/src/api/mock/animals.rs`, `src-tauri/src/api/mock/animals/auctions.rs` |
| HTTP client for the FastAPI backend (routes, headers, error codes) | `src-tauri/src/api/fastapi.rs` |
| Integration tests of the bridge (mock backend on `127.0.0.1`) | `src-tauri/tests/bridge_suite.rs` |

### 6.1 Atomic UTF-8 Writes Without BOM (`atomic_write_utf8_no_bom`, `bridge/xml.rs`)
In short (see 1.3): write the complete content to `.staging/stage_<pid>_<seq>.tmp` without a leading `\u{FEFF}`, `sync_all()`, close, then `fs::rename` to the target, retried up to `5` times with `40 ms` pauses while the GIANTS Engine holds a short read handle on Windows. On final failure the temp file is removed and the error is logged; the next cycle writes again.

### 6.2 Token Vault & Write-Only Security (`config/vault.rs`)
Market keys (`X-Market-Token`) for tiers 1 to 3 and savegame secrets are **never** written to the XML exchange files or in plain text to `settings.json`:
* **OS-protected storage (`tokens.vault`):** on Windows the client encrypts stored market profiles with the native **Windows Data Protection API (`CryptProtectData` / `CryptUnprotectData`)**, bound to the current Windows user account (`CRYPTPROTECT_UI_FORBIDDEN = 0x01`, no UAC prompts, no embedded app secrets). On Linux / macOS the vault is written atomically with strict `0600` file permissions.
* **Write-only IPC:** the TypeScript / WebView frontend receives only non-sensitive profile metadata through Tauri IPC (`id`, `label`, `marketName`, `brandingTier`, `maskedHint`), never stored token strings in plain text.

---

## 7. Outlook: Extensibility through `<gmDataSync action="...">`

The XML parser in `GlobalMarketSync.lua` and the streaming parser in `src-tauri/src/bridge/xml.rs` dispatch on the root attribute `<gmDataSync action="...">`. The client skips unknown `action` values through `IncomingPacket::IgnoredUnknownAction` and removes the file from `write/`.

The same `read/` and `write/` folder structure therefore carries every trading area without changes to the atomic file transport: market data (3.3), transactions (3.4), contracts (`contractData`, 3.5), used vehicles (`vehicleData`, 3.6) and animals (`animalData`, 3.7, with online auctions in 3.8, drafts).
