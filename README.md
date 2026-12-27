# 💎 ExaEconomy — All-in-One Crash-Safe Economy Suite for Pumpkin MC

**Tired of economy plugins that lose player items on server crashes, leak dupes in trades, or bog down your server?**  
**ExaEconomy** is a modern, modular, high-performance economy suite built specifically for **Pumpkin MC** in pure Rust (`#![forbid(unsafe_code)]`, WASI Preview 3 Async ABI).

Whether you run a cozy SMP or a bustling survival network, ExaEconomy gives your players everything they expect — **Balances, P2P Trading, Server Shop with Dynamic Pricing, Auction House, Buy Orders, and a Zero-Loss Mailbox** — all inside sleek, intuitive GUIs.

> 🧩 **100% Modular Design:** Don't need Auctions or Trading? Turn any module off in `config.json`. Disabled modules don't register commands, listeners, or background tasks — zero wasted resources!

---

## ✨ Why Server Owners Choose ExaEconomy

- 🛡️ **Zero-Loss Guarantee:** Crash-safe Write-Ahead Logs (WAL), atomic locks, and a persistent Mailbox ensure items and money never vanish into thin air.
- 🚫 **Anti-Dupe by Design:** Read-only trade & marketplace containers, strict NBT checks, and escrow-backed transactions stop exploits before they happen.
- ⚡ **Blazing Fast & Lightweight:** Compiles to a `< 5 MB` `.wasm` plugin with sharded storage, dirty-only autosaving, and `O(log N)` leaderboards.
- 🎨 **Player-Friendly GUIs:** Clean 6×9 menus, Shulker Box previews, instant chat-input prompts, and clickable notifications.
- 🌍 **Ready for Global Communities:** Automatic English & Russian localization out of the box.

---

## 🚀 Core Features

### 💰 1. Rock-Solid Core Ledger & Optional `PVault` Support
Keep your server's economy accurate down to the last coin — with zero floating-point rounding bugs.
- **Internal Crash-Safe Engine (`internal`):**
  - Integer minor-unit `Money` math (overflow-checked, zero rounding drift).
  - **Sharded Storage (`accounts/<uuid>.bin`):** Batched dirty-only autosave & idle memory eviction.
  - **Crash Recovery (`AtomicTransferWal`):** CRC32 Write-Ahead Log automatically recovers interrupted `/pay` and trade transfers on startup.
  - **Instant Leaderboards (`/baltop`):** Powered by an `O(log N)` `RankedIndex` with live total server supply tracking.
  - **Full Forensic Audit (`/eco history <player>`):** Rotating NDJSON transaction logs in `logs/transactions.ndjson`.
  - **Player Safety & Control:** Account freezing (`/eco freeze`), configurable transfer taxes, `/pay toggle` to block unwanted spam, and `/pay confirm` for high-value transfers.
- **Optional `PVault` Integration (`pvault`):**
  - Already using `PVault`? Compile with `--features pvault` and set `ledger.backend = "pvault"` to route Shop, Trade, Auction, and Buy Order payments directly through `PVault` via IPC — complete with automatic compensation refunds if a transfer partially fails.

---

### 📬 2. Zero-Loss Item & Currency Mailbox (`/exaeconomy mailbox`, `/ah mailbox`)
Full inventory? Player offline? Server crashed mid-trade? **No problem.**
- Every unclaimed item or payout goes straight to the player's **Unified Mailbox** — from expired listings and filled buy orders to interrupted trades.
- **100% NBT / Data Component Preservation:** Enchantments, custom names, armor trims, and full Shulker Box contents stay completely intact.
- Players get an automatic notification on join with a clickable **`[Open Mailbox]`** button and a one-click **Claim All** option.

---

### 🤝 3. Safe & Scam-Proof P2P Trading (`/trade`)
Let your players trade items and money face-to-face without risking scams or dupes.
- **Sleek 6×9 Split-Panel GUI:** 16 item slots per player, quick currency step buttons, plus exact amount input directly via chat (`ChatPromptManager`).
- **Two-Phase Ready System:** Live countdown (`3... 2... 1...`) before finalizing — **any edit to items or money instantly resets both players' ready status** so nobody can swap items last second.
- **Crash & Exploit Protection:** Read-only container architecture backed by `trade_escrow.bin`. If a crash happens mid-trade, orphaned items are automatically returned to each player's Mailbox.
- **Smart Safety Checks:** Automatically cancels and returns all items if a player closes the GUI, disconnects, dies, or takes damage (configurable), plus same-world/distance limits and `/trade toggle`.

---

### 🏪 4. Server Shop & Dynamic Pricing (`/shop`, `/sell`)
A clean, self-balancing server shop that's effortless to configure.
- **Organized JSON Catalogs (`shops/*.json`):** Auto-generates starter categories (`blocks.json`, `ores.json`, `farming.json`, `misc.json`) on first boot and supports instant hot-reloading with `/exaeconomy reload`.
- **Dynamic Supply & Demand:** Prices naturally rise and fall based on player activity, bounded by your limits, with periodic decay back toward `1.0x`.
- **Convenient Selling Options:**
  - **Sell Chest GUI (`/sell`):** Drop items into a 5×9 chest to see your live payout total before confirming — unsellable items are safely returned.
  - **Quick Commands (`/sell hand`, `/sell all`):** Fast bulk selling with **Vanilla Unmodified** protection (never accidentally sells enchanted gear or renamed items!), daily per-item sell quotas, and rank-based sell multipliers (`ExaEconomy:sell.multiplier.<tier>`).

---

### 🏛️ 5. Unified Marketplace: Auction House (`/ah`) & Buy Orders (`/orders`)
Give your players a full Wall Street experience in **one seamless 6×9 GUI** with 4 tabs: **Auction Listings**, **Buy Orders**, **My Deals**, and **Mailbox**.

- **🏷️ Buy-Now Auction House (`/ah`):**
  - Full NBT preservation, category filters, multi-mode sorting, and chat keyword search.
  - **Read-Only Shulker Box Preview:** Right-click any Shulker Box listing to inspect all 27 slots safely before buying!
  - Configurable listing fees, sales taxes, tier slot limits (`ExaEconomy:ah.limit.<N>`), item/world blacklists, and `ConfirmScreen` protection for pricey purchases.
  - Atomic `Active -> Buying` locking prevents double-buys and recovers stuck purchases after crashes.
- **📈 Buy Orders Exchange (`/orders`):**
  - Players can post standing buy requests (`/orders create <item> <qty> <unit_price>`) backed by upfront **Escrow** funds.
  - Anyone can fill orders partially or completely via `/orders fill <id> [qty]` or fast GUI clicks (**LMB = 1**, **Shift+LMB = 64**, **RMB = All**).
  - **VanillaStrict Protection:** Only accepts unmodified vanilla items (no damaged, enchanted, or renamed items; Shulker Boxes blacklisted).
  - Unspent Escrow is automatically refunded when an order is cancelled or expires.

---

### 🌍 6. Built-in Multi-Language Support
- Ships with **English (`en_us`)** and **Russian (`ru_ru`)** locales out of the box.
- Automatically matches each player's Minecraft client language, or lets them switch manually via `/exaeconomy lang [auto|en_us|ru_ru]`.
- Want to translate or customize messages? Edit the files directly in `plugins/ExaEconomy/locales/`.

---

### 🔌 7. Built for Server Ecosystems (IPC v2 API)
Developing custom plugins?  
ExaEconomy exposes a typed **Public IPC v2 API (`ExaIpcRouter`)** with idempotency keys and machine-readable error codes:
- `eco.balance` · `eco.has` · `eco.deposit` · `eco.withdraw` · `eco.transfer` · `eco.mailbox.deliver_item`

---

## 🔐 Permissions

| Permission Node | Default | Description |
| --- | :---: | --- |
| `ExaEconomy:use` | Allow | Base `/exaeconomy` command access |
| `ExaEconomy:balance` | Allow | View your own balance |
| `ExaEconomy:balance.others` | Allow | View another player's balance |
| `ExaEconomy:pay` | Allow | Send money and toggle incoming payments |
| `ExaEconomy:baltop` | Allow | View the richest players leaderboard |
| `ExaEconomy:trade` | Allow | Use P2P trading (`/trade`) |
| `ExaEconomy:shop` | Allow | Browse and buy from the Server Shop |
| `ExaEconomy:sell` | Allow | Sell items via `/sell` |
| `ExaEconomy:ah.use` | Allow | Browse and buy on the Auction House |
| `ExaEconomy:ah.sell` | Allow | List items on the Auction House |
| `ExaEconomy:orders.use` | Allow | Browse and fill Buy Orders |
| `ExaEconomy:orders.create` | Allow | Create new Buy Orders |
| `ExaEconomy:tax.exempt` | OP 2 | Exempt from transfer, trade, auction & order taxes/fees |
| `ExaEconomy:ah.limit.<N>` | Deny | Override max active auction listings (tiers in `config.json`) |
| `ExaEconomy:orders.limit.<N>` | Deny | Override max active buy orders (tiers in `config.json`) |
| `ExaEconomy:sell.multiplier.<tier>` | Deny | Apply shop sell bonus multiplier (configured in `config.json`) |
| `ExaEconomy:admin` | OP 2 | Full admin control (`/eco`, `/exaeconomy reload`, `/exaeconomy status`, admin cancel) |

---

## 🛠️ Installation & Building from Source

> **Target Platform:** Pumpkin MC (`pumpkin:plugin@0.2.1`, WASI Preview 3 Async ABI, Rust Edition 2024)

### Build Commands (`.wasm`)

```bash
# Standard build (Internal crash-safe ledger, < 5 MB .wasm)
cd Plugins/ExaEconomy
cargo build --release --target wasm32-wasip3

# Optional build with PVault IPC adapter enabled
cargo build --release --target wasm32-wasip3 --features pvault
```

### Installing on Your Server
1. Download `ExaEconomy.wasm` into your Pumpkin server's `plugins/` folder.
2. Start or restart the server to generate `config.json`, default `shops/*.json` catalogs, and `locales/`.
3. Customize modules and prices to fit your server, then run `/exaeconomy reload`!
